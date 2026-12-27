# Offline build and signing tests. Do not open the certificate store, sign or timestamp.
[CmdletBinding()]
param()
$ErrorActionPreference = 'Stop'
$build = Join-Path $PSScriptRoot 'build.ps1'
. (Join-Path $PSScriptRoot 'sign.ps1')
$thumb = 'A' * 40
$tsa = 'https://tsa.example.invalid/rfc3161'

function Assert-SigningRejected([string]$Expected, [scriptblock]$Operation) {
    try { & $Operation } catch {
        if ($_.Exception.Message -notmatch $Expected) { throw }
        Write-Output "PASS rejection matching $Expected"
        return
    }
    throw "Expected rejection matching $Expected"
}

Assert-SigningRejected 'Cannot sign a test' { & $build -Sign -TestPackage }
Assert-SigningRejected 'only for test packages' { & $build -TestHive }
Assert-SigningRejected 'require -Sign' { & $build -CertificateThumbprint $thumb }
Assert-SigningRejected 'CertificateThumbprint' { & $build -Sign }
Assert-SigningRejected 'CertificateThumbprint' { & $build -Sign -CertificateThumbprint ($thumb + ' ') }
Assert-SigningRejected 'TimestampUrl' { & $build -Sign -CertificateThumbprint $thumb }
foreach ($bad in 'file:///local','https://user@host.invalid','https://host.invalid/?id=1') {
    Assert-SigningRejected 'TimestampUrl' {
        & $build -Sign -CertificateThumbprint $thumb -TimestampUrl $bad
    }
}
Assert-SigningRejected 'SignTool' {
    & $build -Sign -CertificateThumbprint $thumb -TimestampUrl $tsa -SignTool '.\signtool.exe'
}

# A deliberately missing compiler stops accepted inputs before NSIS runs.
$temp = Join-Path ([IO.Path]::GetTempPath()) ('qs-pe-' + [guid]::NewGuid().ToString('N'))
$app = Join-Path $temp 'apiclient.exe'
$fixture = Join-Path $temp 'fixture.bin'
$options = @{ MakeNSIS = (Join-Path $temp 'missing-makensis.exe'); OutDir = $temp }
New-Item -ItemType Directory -Path $temp | Out-Null
try {
    [IO.File]::WriteAllText($fixture, 'Qingsun installer smoke test')
    Assert-SigningRejected 'Windows x64 PE' { & $build @options -AppExe $fixture }
    Assert-SigningRejected 'missing-makensis\.exe' { & $build @options -TestPackage -AppExe $fixture }

    # Header-only PE32+ fixture. No executable code is written or launched.
    $header = [byte[]]::new(512)
    $header[0] = 0x4D; $header[1] = 0x5A # MZ
    $header[0x3C] = 0x80
    $header[0x80] = 0x50; $header[0x81] = 0x45 # PE
    $header[0x84] = 0x64; $header[0x85] = 0x86 # AMD64
    $header[0x94] = 0xF0 # SizeOfOptionalHeader
    $header[0x96] = 2 # Executable image
    $header[0x98] = 0x0B; $header[0x99] = 2 # PE32+
    $header[0xDC] = 3 # Windows console
    [IO.File]::WriteAllBytes($app, $header)
    Assert-SigningRejected 'GUI subsystem 2 for -AppExe, found subsystem 3' { & $build @options -AppExe $app }
    Assert-SigningRejected 'GUI subsystem 2' { & $build @options -AppExe $app -Sign }
    Assert-SigningRejected 'GUI subsystem 2' { & $build @options -AppExe $app -TestPackage }

    $header[0xDC] = 2 # Windows GUI
    [IO.File]::WriteAllBytes($app, $header)
    Assert-SigningRejected 'missing-makensis\.exe' { & $build @options -AppExe $app }
    $header[0x94] = 68 # Truncated before Subsystem
    [IO.File]::WriteAllBytes($app, $header)
    Assert-SigningRejected 'Windows x64 PE' { & $build @options -AppExe $app }
    Write-Output 'PASS Windows GUI subsystem and isolated test fixture checks'
} finally {
    [IO.File]::Delete($app)
    [IO.File]::Delete($fixture)
    [IO.Directory]::Delete($temp, $false)
}

$sample = [pscustomobject]@{
    Status = 'Valid'
    SignatureType = 'Authenticode'
    SignerCertificate = [pscustomobject]@{ Thumbprint = $thumb }
    TimeStamperCertificate = [pscustomobject]@{}
}
Assert-QingsunSignatureInfo $sample $thumb
Assert-SigningRejected 'Invalid Authenticode' { Assert-QingsunSignatureInfo $sample ('B' * 40) }
foreach ($field in 'Status','SignatureType','TimeStamperCertificate') {
    $badSignature = $sample.psobject.Copy()
    $badSignature.$field = $null
    Assert-SigningRejected 'Invalid Authenticode' { Assert-QingsunSignatureInfo $badSignature $thumb }
}
Write-Output 'PASS offline signing gate tests'
