# Offline negative tests. Do not open the certificate store, sign or timestamp.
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
