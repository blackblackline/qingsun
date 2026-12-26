[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$MakeNSIS,
    [Parameter(Mandatory)][string]$AppExe,
    [Parameter(Mandatory)][string]$OutDir,
    [ValidateSet('Registered','Denied','SimulatedDenial','PrivateHive')][string]$Registration = 'Registered'
)
$ErrorActionPreference = 'Stop'
# Only exercise a fresh, randomly namespaced QA build in its own new folder.
$privateHive = $Registration -eq 'PrivateHive'
$expectsEntry = $privateHive -or $Registration -eq 'Registered'
$setup = & (Join-Path $PSScriptRoot 'build.ps1') -MakeNSIS $MakeNSIS -AppExe $AppExe -OutDir $OutDir -TestPackage -TestHive:$privateHive
if ($setup.BaseName -notmatch '^TestOnly-([a-f0-9]{10})$') { throw 'Expected an isolated test package' }
$id = $Matches[1]
$registry = "HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\Qingsun.Test.$id"
$dir = Join-Path $setup.DirectoryName "QA $id"
$install = Join-Path $dir '自定义目录 青隼'
$workspace = Join-Path $install 'workspace'
$app = Join-Path $install 'apiclient.exe'
$uninstall = Join-Path $install '卸载青隼.exe'
$uninstallLink = Join-Path $install 'uninstall-test.lnk'
$marker = Join-Path $install '.qingsun-install'
$foreign = Join-Path $dir '预览版'
$sentinel = Join-Path $foreign 'workspace\keep.txt'
$sample = Join-Path $workspace 'scenarios\project\example.json'
if ((Test-Path -LiteralPath $dir) -or (Test-Path -LiteralPath $registry)) { throw 'Test identity exists' }
if ($privateHive -and !('QingsunQaHive' -as [type])) {
    Add-Type -TypeDefinition @'
using System.Runtime.InteropServices;
using Microsoft.Win32.SafeHandles;
public static class QingsunQaHive {
    [DllImport("advapi32.dll", CharSet = CharSet.Unicode, ExactSpelling = true)]
    public static extern int RegLoadAppKeyW(string path, out SafeRegistryHandle key, int access, int options, int reserved);
}
'@
}
function Get-TestRegistration([string]$ChildAction = '') {
    if (!$privateHive) {
        if (Test-Path -LiteralPath $registry) { Get-ItemProperty -LiteralPath $registry }
        return
    }
    if (Test-Path -LiteralPath $registry) { throw 'Private test touched the Windows uninstall list' }
    $file = Join-Path $dir 'registration.hiv'
    if (!(Test-Path -LiteralPath $file)) { throw 'Test hive is missing' }
    $handle = $root = $key = $null
    try {
        $access = if ($ChildAction) { 0xF003F } else { 0x20019 }
        $result = [QingsunQaHive]::RegLoadAppKeyW($file, [ref]$handle, $access, 1, 0)
        if ($result) { throw "Cannot read test hive ($result)" }
        $root = [Microsoft.Win32.RegistryKey]::FromHandle($handle, [Microsoft.Win32.RegistryView]::Registry64)
        $key = $root.OpenSubKey($registry.Substring(6), [bool]$ChildAction)
        if ($ChildAction -eq 'add') {
            $key.CreateSubKey('foreign-test-child').Dispose()
            return
        }
        if ($ChildAction -eq 'remove') {
            $key.DeleteSubKey('foreign-test-child', $true)
            return
        }
        if ($key) {
            $properties = @{}
            foreach ($field in $key.GetValueNames()) { $properties[$field] = $key.GetValue($field) }
            return [pscustomobject]$properties
        }
    } finally {
        if ($key) { $key.Dispose() }
        if ($root) { $root.Dispose() }
        if ($handle) { $handle.Dispose() }
    }
}
function Invoke-InstallerTest([string]$Exe, [string]$Arguments, [int]$Expected = 0) {
    if (($Exe -ne $setup.FullName) -and ($Exe -ne $uninstall)) { throw 'Unexpected test executable' }
    if ($Exe -eq $uninstall) {
        # Run a private copy so NSIS need not relaunch. The actual child status
        # (including a refused delete) is then observable to the test.
        $Exe = Join-Path $dir 'qa-uninstall.exe'
        Copy-Item -LiteralPath $uninstall -Destination $Exe -Force
        $Arguments = "/S _?=$install"
    }
    $start = New-Object System.Diagnostics.ProcessStartInfo
    $start.FileName = $Exe
    $start.UseShellExecute = $false
    $start.Arguments = $Arguments
    $start.WindowStyle = 'Hidden'
    $start.CreateNoWindow = $true
    $p = [Diagnostics.Process]::Start($start)
    if (!$p.WaitForExit(45000)) { throw "Test installer timed out: $($p.Id)" }
    if ($p.ExitCode -ne $Expected) {
        Get-Content -LiteralPath (Join-Path $setup.DirectoryName "diag-$id.log") -ErrorAction SilentlyContinue | Out-Host
        throw "Unexpected installer result $($p.ExitCode), expected $Expected in $dir" }
}
function Assert-SetupState([bool]$Ok, [string]$Check) {
    if (!$Ok) { throw "Failed: $Check in $dir" }
    Write-Output "PASS $Check"
}
New-Item -ItemType Directory -Path (Split-Path $sentinel) | Out-Null
if ($Registration -eq 'SimulatedDenial') {
    Set-Content -LiteralPath (Join-Path $dir 'deny-registration') -Value 'test'
}
Set-Content -LiteralPath $sentinel -Value 'retain'
$nested = Join-Path $dir '不允许的层级\测试版'
Invoke-InstallerTest $setup.FullName "/S /D=$nested" 2
Assert-SetupState (!(Test-Path -LiteralPath $nested)) 'test package refuses destinations outside its allowed level'
Invoke-InstallerTest $setup.FullName "/S /D=$foreign" 2
Assert-SetupState (((Get-Content -LiteralPath $sentinel) -eq 'retain') -and !(Test-Path -LiteralPath $registry)) 'preview folder rejected'
Invoke-InstallerTest $setup.FullName "/S /D=$install"
function Assert-Registration([string]$Phase) {
    $state = Get-Content -LiteralPath $marker -Force
    if (!$expectsEntry) {
        Assert-SetupState (!(Test-Path -LiteralPath $registry) -and $state -contains 'registration=5') "$Phase records access denied with no partial entry"
        Assert-SetupState (Test-Path -LiteralPath $uninstallLink) "$Phase provides a fallback shortcut"
        # Read the existing link with the Windows Shell. WScript.Shell can
        # convert Chinese paths through the host's ANSI code page.
        $folder = (New-Object -ComObject Shell.Application).NameSpace($install)
        $link = $folder.ParseName('uninstall-test.lnk').GetLink
        $target = $link.Path
        $arguments = $link.Arguments
        if (!$target -or $target -ne $uninstall -or $arguments) {
            throw "Unexpected $Phase uninstall link. Target=[$target] Expected=[$uninstall] Arguments=[$arguments]"
        }
        Assert-SetupState (Test-Path -LiteralPath $target -PathType Leaf) "$Phase shortcut targets the interactive uninstaller"
        return
    }
    $record = Get-TestRegistration
    $status = $state | Where-Object { $_ -match '^registration=' }
    Assert-SetupState ($null -ne $record) "$Phase creates the uninstall entry ($Registration, $status)"
    Assert-SetupState ($state -contains 'registration=0' -and !(Test-Path -LiteralPath $uninstallLink)) "$Phase needs no fallback shortcut"
    $identity = Get-Content -LiteralPath (Join-Path $install '.qingsun-install') -Force | Where-Object { $_ -match '^id=' }
    Assert-SetupState ($record.InstallationId -and $identity -eq "id=$($record.InstallationId)" -and
        $record.InstallLocation -eq $install -and $record.DisplayName -eq "青隼安装验收-$id" -and
        $record.DisplayIcon -eq $app -and $record.DisplayVersion -and $record.Publisher -eq '青隼' -and
        $record.NoModify -eq 1 -and $record.NoRepair -eq 1 -and
        $record.UninstallString -eq ('"' + $uninstall + '"')) "$Phase registers this installation and its quoted uninstaller"
}
Assert-Registration 'fresh install'
if ($expectsEntry) {
    $different = Join-Path $dir '其他目录'
    Invoke-InstallerTest $setup.FullName "/S /D=$different" 2
    Assert-SetupState (!(Test-Path -LiteralPath $different)) 'an explicit second destination does not redirect to the registered installation'
}
Assert-SetupState ((Test-Path -LiteralPath $uninstall) -and (Test-Path -LiteralPath (Join-Path $install '.qingsun-install'))) 'custom directory and uninstaller'
Assert-SetupState (Test-Path -LiteralPath (Join-Path $install 'menu-test.lnk')) 'shortcut'
Assert-SetupState ((Get-FileHash -LiteralPath $app).Hash -eq (Get-FileHash -LiteralPath $AppExe).Hash) 'exact binary'
Assert-SetupState (@(Get-ChildItem -LiteralPath $workspace -Force | Where-Object Name -ne '.qingsun-workspace').Count -eq 0) 'empty workspace'
New-Item -ItemType Directory -Path (Split-Path $sample) | Out-Null
New-Item -ItemType Directory -Path (Join-Path $workspace 'empty') | Out-Null
Set-Content -LiteralPath $sample -Value '{"case":42}'
$initial = (Get-FileHash -LiteralPath $sample).Hash
$markerBytes = [IO.File]::ReadAllBytes($marker)
try {
    [IO.File]::SetAttributes($marker,[IO.FileAttributes]::Normal)
    [IO.File]::WriteAllText($marker, '[install]')
    Invoke-InstallerTest $setup.FullName "/S /D=$install" 2
    Invoke-InstallerTest $uninstall '/S' 4
    Assert-SetupState (((Get-FileHash -LiteralPath $app).Hash -eq (Get-FileHash -LiteralPath $AppExe).Hash) -and ((Get-FileHash -LiteralPath $sample).Hash -eq $initial)) 'invalid installation identity prevents both upgrade and uninstall'
} finally {
    [IO.File]::WriteAllBytes($marker,$markerBytes)
    [IO.File]::SetAttributes($marker,[IO.FileAttributes]::Hidden)
}
Invoke-InstallerTest $setup.FullName "/S /D=$install"
Assert-SetupState ((Get-FileHash -LiteralPath $sample).Hash -eq $initial) 'in-place upgrade keeps data'
Assert-Registration 'upgrade'
$busyApp = [IO.File]::Open($app, [IO.FileMode]::Open, [IO.FileAccess]::Read, [IO.FileShare]::Read)
try {
    Invoke-InstallerTest $uninstall '/S' 5
    Assert-SetupState ((Test-Path -LiteralPath $app) -and (Test-Path -LiteralPath $uninstall) -and
        (Get-FileHash -LiteralPath $sample).Hash -eq $initial) 'a locked program leaves data and uninstaller in place'
    Assert-Registration 'busy program'
} finally {
    $busyApp.Dispose()
}
if ($privateHive) {
    Get-TestRegistration 'add'
    Invoke-InstallerTest $uninstall '/S' 9
    Assert-SetupState ((Test-Path -LiteralPath $marker) -and (Test-Path -LiteralPath $uninstall) -and
        (Get-FileHash -LiteralPath $sample).Hash -eq $initial) 'unexpected registry children protect data and leave a working retry path'
    Get-TestRegistration 'remove'
}
Invoke-InstallerTest $uninstall '/S'
Assert-SetupState ($null -eq (Get-TestRegistration)) "removes the uninstall entry after retaining data ($Registration)"
Assert-SetupState (!(Test-Path -LiteralPath $uninstallLink) -and !(Test-Path -LiteralPath $marker)) 'removes its uninstall shortcut and identity on uninstall'
Assert-SetupState ((Get-FileHash -LiteralPath $sample).Hash -eq $initial -and !(Test-Path -LiteralPath $registry) -and !(Test-Path -LiteralPath $app) -and !(Test-Path -LiteralPath $uninstall) -and !(Test-Path -LiteralPath (Join-Path $install 'menu-test.lnk'))) 'uninstall defaults to retaining workspace'
Invoke-InstallerTest $setup.FullName "/S /D=$install" 8
Assert-SetupState (!(Test-Path -LiteralPath $app)) 'retained workspace requires confirmation'
Set-Content -LiteralPath (Join-Path $workspace "qa-reuse-$id") -Value 'test'
Invoke-InstallerTest $setup.FullName "/S /D=$install"
Assert-SetupState ((Get-FileHash -LiteralPath $sample).Hash -eq $initial) 'opt-in reinstall keeps existing data'
Assert-Registration 'reinstall'
if (!$expectsEntry) {
    [IO.File]::WriteAllText($uninstallLink, 'replacement uninstall shortcut')
    [IO.File]::SetLastWriteTimeUtc($uninstallLink, [DateTime]::new(2002,1,1,0,0,0,[DateTimeKind]::Utc))
}
Set-Content -LiteralPath (Join-Path $install "qa-confirm-$id") -Value 'test'
$outside = Join-Path $install 'keep.txt'
Set-Content -LiteralPath $outside -Value 'unrelated'
$owner = Join-Path $workspace '.qingsun-workspace'
$ownerText = [IO.File]::ReadAllBytes($owner)
[IO.File]::SetAttributes($owner,[IO.FileAttributes]::Normal)
[IO.File]::WriteAllText($owner, '[workspace]')
Invoke-InstallerTest $uninstall '/S' 7
Assert-SetupState ((Test-Path -LiteralPath $sample) -and (Test-Path -LiteralPath $app)) 'missing workspace ownership fails closed'
[IO.File]::WriteAllBytes($owner,$ownerText)
[IO.File]::SetAttributes($owner,[IO.FileAttributes]::Hidden)
$replacement = Join-Path $install 'menu-test.lnk'
[IO.File]::WriteAllText($replacement, 'user replacement')
[IO.File]::SetLastWriteTimeUtc($replacement, [DateTime]::new(2001,1,1,0,0,0,[DateTimeKind]::Utc))
Invoke-InstallerTest $uninstall '/S'
Assert-SetupState ([IO.File]::ReadAllText($replacement) -eq 'user replacement') 'replaced shortcut is preserved'
Assert-SetupState ($null -eq (Get-TestRegistration)) "removes the uninstall entry after clearing data ($Registration)"
if (!$expectsEntry) {
    Assert-SetupState ([IO.File]::ReadAllText($uninstallLink) -eq 'replacement uninstall shortcut') 'replaced uninstall shortcut is preserved'
}
Assert-SetupState (!(Test-Path -LiteralPath $workspace) -and !(Test-Path -LiteralPath $app) -and !(Test-Path -LiteralPath $registry)) 'explicit cleanup removes nested workspace and registration'
Assert-SetupState (((Get-Content -LiteralPath $outside) -eq 'unrelated') -and ((Get-Content -LiteralPath $sentinel) -eq 'retain')) 'unrelated files in installation and preview directories remain'
