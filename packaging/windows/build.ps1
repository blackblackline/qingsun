# Build a per-user Windows x64 setup. Only -Sign produces a release candidate.
[CmdletBinding()]
param(
    [string]$MakeNSIS = "makensis.exe",
    [string]$AppExe,
    [string]$OutDir,
    [switch]$TestPackage,
    [switch]$TestHive,
    [switch]$Sign,
    [string]$CertificateThumbprint,
    [string]$TimestampUrl,
    [string]$SignTool
)
$ErrorActionPreference = "Stop"
if ($Sign -and $TestPackage) { throw "Cannot sign a test package" }
if ($TestHive -and !$TestPackage) { throw "Private registry hives are only for test packages" }
if (!$Sign -and ($PSBoundParameters.ContainsKey('CertificateThumbprint') -or
                 $PSBoundParameters.ContainsKey('TimestampUrl') -or
                 $PSBoundParameters.ContainsKey('SignTool'))) {
    throw "Signing parameters require -Sign"
}

function Resolve-QingsunAppBinary([string]$Path, [switch]$AllowFixture) {
    $file = (Resolve-Path -LiteralPath $Path).ProviderPath
    # The early installer smoke test uses a text payload. Real EXEs in
    # test packages must pass the same gate as the distributable build.
    if ($AllowFixture -and [IO.Path]::GetExtension($file) -eq '.bin') { return $file }

    $invalid = 'Expected -AppExe to be a Windows x64 PE executable'
    $reader = [IO.BinaryReader]::new([IO.File]::OpenRead($file))
    try {
        $stream = $reader.BaseStream
        if ($stream.Length -lt 64 -or $reader.ReadUInt16() -ne 0x5A4D) { throw $invalid }
        $stream.Position = 0x3C
        $pe = [long]$reader.ReadUInt32()
        $optional = $pe + 24 # PE signature and COFF file header
        if ($pe -lt 64 -or $optional -gt $stream.Length) { throw $invalid }
        $stream.Position = $pe
        if ($reader.ReadUInt32() -ne 0x4550 -or $reader.ReadUInt16() -ne 0x8664) { throw $invalid }
        $stream.Position = $pe + 20
        $size = $reader.ReadUInt16()
        $flags = $reader.ReadUInt16()
        # An executable PE32+ image, excluding DLLs, with a complete Subsystem field.
        if (($flags -band 0x2002) -ne 2 -or $size -lt 70 -or $optional + $size -gt $stream.Length -or
            $reader.ReadUInt16() -ne 0x20B) { throw $invalid }
        $stream.Position = $optional + 68
        $subsystem = $reader.ReadUInt16()
        if ($subsystem -ne 2) {
            throw "Expected Windows GUI subsystem 2 for -AppExe, found subsystem $subsystem. Rebuild apiclient.exe with cargo build --release."
        }
    } finally {
        $reader.Dispose()
    }
    return $file
}

# Reject a stale input before looking up credentials or preparing the output.
if ($AppExe) { $AppExe = Resolve-QingsunAppBinary $AppExe -AllowFixture:$TestPackage }
if ($Sign) {
    $signScript = Join-Path $PSScriptRoot 'sign.ps1'
    . $signScript
    $signing = Get-QingsunSigningConfig $CertificateThumbprint $TimestampUrl $SignTool
    $shellName = if ($PSVersionTable.PSEdition -eq 'Desktop') { 'powershell.exe' } else { 'pwsh.exe' }
    $shell = Join-Path $PSHOME $shellName
    if (!(Test-Path -LiteralPath $shell -PathType Leaf)) { throw "PowerShell executable not found" }
}
$project = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot "../..")).Path
if (!$OutDir) { $OutDir = Join-Path $project "target/setup" }
if (!$AppExe) {
    Push-Location -LiteralPath $project
    try {
        cargo build --locked --release --package apiclient-ui --bin apiclient -j 1
        if ($LASTEXITCODE) { throw "Cargo build failed" }
        $target = (cargo metadata --format-version 1 --no-deps --locked | ConvertFrom-Json).target_directory
        $AppExe = Resolve-QingsunAppBinary (Join-Path $target "release/apiclient.exe")
    } finally { Pop-Location }
}
if (!(Test-Path -LiteralPath $OutDir)) { New-Item -ItemType Directory -Path $OutDir | Out-Null }
$OutDir = (Resolve-Path -LiteralPath $OutDir).Path
$version = (Select-String -LiteralPath (Join-Path $project 'Cargo.toml') -Pattern '^version = "([0-9]+\.[0-9]+\.[0-9]+)"$' | Select-Object -First 1).Matches.Groups[1].Value
if (!$version) { throw "Workspace version is missing" }
$compiler = (Get-Command $MakeNSIS -CommandType Application).Source
$output = Join-Path $OutDir "Qingsun-Setup-$version-x64.exe"
$options = @('/V2','/WX','/INPUTCHARSET','UTF8',"/DVERSION=$version")
if ($TestPackage) {
    $id = [guid]::NewGuid().ToString('N').Substring(0,10)
    $output = Join-Path $OutDir "TestOnly-$id.exe"
    $options += "/DTEST_BUILD=$id"
    if ($TestHive) { $options += '/DTEST_HIVE' }
} elseif ($Sign) {
    $release = Join-Path $OutDir 'signed'
    $output = Join-Path $release ([IO.Path]::GetFileName($output))
    if (Test-Path -LiteralPath $output) { throw "Signed output already exists. Use a fresh -OutDir" }
    # Only the staging directory and the current PowerShell enter the NSIS shell hook.
    if (($OutDir + $shell) -match '[%$!&^|<>]' -or $OutDir -notmatch '^[A-Za-z]:\\') {
        throw "Use a simple local -OutDir without shell expansion characters"
    }
}
# NSIS memory maps input files in TEMP. Use an isolated writable folder on
# the output volume so large builds also work on restricted workstations.
$originalTemp = $env:TEMP
$originalTmp = $env:TMP
$scratch = Join-Path $OutDir ('.nsis-' + [guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $scratch | Out-Null
try {
    $env:TEMP = $scratch
    $env:TMP = $scratch
    $candidate = Join-Path $scratch ('Qingsun-' + [guid]::NewGuid().ToString('N') + '.exe')
    if ($Sign) {
        $inputCopy = Join-Path $scratch 'apiclient.exe'
        [IO.File]::Copy($AppExe, $inputCopy)
        Invoke-QingsunSigning $inputCopy $signing
        $AppExe = $inputCopy
        $hook = Join-Path $scratch 'sign.ps1'
        [IO.File]::Copy($signScript, $hook)
        [IO.File]::WriteAllText((Join-Path $scratch 'signing.json'), ($signing | ConvertTo-Json -Compress))
        $options += @("/DPOWERSHELL_EXE=$shell","/DSIGN_UNINSTALLER=$hook")
    }
    $options += @("/DAPP_EXE=$AppExe","/DSETUP_FILE=$candidate",(Join-Path $PSScriptRoot 'qingsun.nsi'))
    & $compiler @options | Out-Host
    if ($LASTEXITCODE -ne 0 -or !(Test-Path -LiteralPath $candidate -PathType Leaf)) { throw "NSIS build failed" }
    if ($Sign) {
        # Missing hook output must fail even if the compiler returned success.
        Assert-QingsunSignature (Join-Path $scratch 'uninstaller.exe') $signing
        Invoke-QingsunSigning $candidate $signing
        [IO.Directory]::CreateDirectory($release) | Out-Null
        [IO.File]::Move($candidate, $output)
    } else {
        [IO.File]::Copy($candidate, $output, $true)
    }
} finally {
    $env:TEMP = $originalTemp
    $env:TMP = $originalTmp
    [IO.File]::Delete($candidate)
    foreach ($file in 'apiclient.exe','sign.ps1','signing.json','uninstaller.exe') {
        [IO.File]::Delete((Join-Path $scratch $file))
    }
    if (!(Get-ChildItem -LiteralPath $scratch -Force)) { [IO.Directory]::Delete($scratch, $false) }
}
Get-Item -LiteralPath $output
