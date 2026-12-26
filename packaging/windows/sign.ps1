# Dot-sourced by build.ps1. The NSIS hook runs a private staging copy with -File.
[CmdletBinding()]
param([string]$Uninstaller)
$ErrorActionPreference = 'Stop'

function Get-QingsunSigningConfig([string]$Thumbprint, [string]$Url, [string]$Tool) {
    if ($Thumbprint -notmatch '\A[0-9A-Fa-f]{40}\z') {
        throw 'Specify -CertificateThumbprint as exactly 40 hexadecimal characters'
    }
    $uri = $null
    if (![Uri]::TryCreate($Url, [UriKind]::Absolute, [ref]$uri) -or
        $uri.Scheme -notin 'http','https' -or !$uri.Host -or $uri.UserInfo -or
        $uri.Fragment -or $uri.Query -or $Url -match '[\s"\\]') {
        throw 'Specify -TimestampUrl as an explicit HTTP(S) RFC 3161 endpoint without credentials, query or fragment'
    }
    if ($Tool -notmatch '^[A-Za-z]:\\' -or [IO.Path]::GetFileName($Tool) -ne 'signtool.exe' -or
        !(Test-Path -LiteralPath $Tool -PathType Leaf)) {
        throw 'Specify -SignTool as the absolute local path to Windows SDK signtool.exe'
    }
    # Never enumerate the store, use a PFX/password, or select a certificate automatically.
    $cert = Get-Item -LiteralPath "Cert:\CurrentUser\My\$Thumbprint" -ErrorAction Stop
    $now = Get-Date
    if ($cert.Thumbprint -ne $Thumbprint -or !$cert.HasPrivateKey -or
        $cert.Subject -eq $cert.Issuer -or $cert.NotBefore -gt $now -or $cert.NotAfter -le $now -or
        '1.3.6.1.5.5.7.3.3' -notin $cert.EnhancedKeyUsageList.ObjectId) {
        throw 'A current, issuer-signed code signing certificate with a private key is required'
    }
    return [pscustomobject]@{ Thumbprint = $Thumbprint; TimestampUrl = $Url; Tool = $Tool }
}

function Assert-QingsunSignature([string]$Path, $Config) {
    # /tw makes a missing timestamp a warning. Treat warnings as errors too.
    & $Config.Tool verify /pa /all /tw $Path | Out-Host
    if ($LASTEXITCODE -ne 0) { throw 'Windows Authenticode verification failed' }
    Assert-QingsunSignatureInfo (Get-AuthenticodeSignature -LiteralPath $Path) $Config.Thumbprint
}

function Assert-QingsunSignatureInfo($Signature, [string]$Thumbprint) {
    if ($Signature.Status -ne 'Valid' -or $Signature.SignatureType -ne 'Authenticode' -or
        $Signature.SignerCertificate.Thumbprint -ne $Thumbprint -or
        !$Signature.TimeStamperCertificate) {
        throw 'Invalid Authenticode signature, unexpected signer or missing trusted timestamp'
    }
}

function Invoke-QingsunSigning([string]$Path, $Config) {
    & $Config.Tool sign /s My /sha1 $Config.Thumbprint /fd SHA256 /tr $Config.TimestampUrl /td SHA256 $Path | Out-Host
    if ($LASTEXITCODE -ne 0) { throw 'Signing or RFC 3161 timestamping failed' }
    Assert-QingsunSignature $Path $Config
}

if ($PSBoundParameters.ContainsKey('Uninstaller')) {
    # NSIS may use a temporary extension. Sign an EXE, copy it back, and
    # check that NSIS receives exactly the bytes verified above.
    $config = [IO.File]::ReadAllText((Join-Path $PSScriptRoot 'signing.json')) | ConvertFrom-Json
    $source = Get-Item -LiteralPath $Uninstaller -Force
    if ($source.DirectoryName -ne $PSScriptRoot -or ($source.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
        throw 'Expected an NSIS temporary uninstaller in this build directory'
    }
    $signed = Join-Path $PSScriptRoot 'uninstaller.exe'
    [IO.File]::Copy($source.FullName, $signed)
    Invoke-QingsunSigning $signed $config
    [IO.File]::Copy($signed, $source.FullName, $true)
    if ((Get-FileHash -LiteralPath $signed).Hash -ne (Get-FileHash -LiteralPath $source.FullName).Hash) {
        throw 'Uninstaller bytes changed during packaging'
    }
}
