<#
    Signs glint.exe on THIS PC so Windows grants it UIAccess. Run by setup, elevated.
    (Same method as the author's Wind, issue #261.)

    UIAccess (hotkey and overlay over apps that run as administrator) is only granted to a binary
    in a secure folder whose signature chains to a root the PC trusts. Glint has no commercial
    certificate, so the PC makes its own:

      1. a fresh code-signing certificate, CN=Glint Local Signing, in LocalMachine\My
      2. its public half trusted in LocalMachine\Root and LocalMachine\TrustedPublisher
      3. the staged glint.exe signed with it
      4. the certificate and its PRIVATE KEY deleted from LocalMachine\My

    After step 4 the signature stays valid, but the key that made it no longer exists, so nothing
    else can ever be signed with this root. Earlier Glint Local Signing roots are removed, and on
    failure the new one is removed too.

    Output: the new thumbprint, exit 0. Anything else is exit 1 with the reason on stderr.
    -Remove (the uninstaller) removes every Glint Local Signing root and signs nothing.
#>
param(
    [string]$Stage,
    [switch]$Remove
)

$ErrorActionPreference = 'Stop'

# Started from a pwsh 7 window, Windows PowerShell inherits pwsh's PSModulePath and then cannot
# load its own certificate modules. Only the in-box modules are needed.
$env:PSModulePath = "$env:SystemRoot\system32\WindowsPowerShell\v1.0\Modules;$env:ProgramFiles\WindowsPowerShell\Modules"
Import-Module Microsoft.PowerShell.Security, PKI

# Must stay Glint's own: every certificate with this subject gets removed.
$subject = 'CN=Glint Local Signing'
$trustStores = 'Root', 'TrustedPublisher'
$new = $null

function Remove-GlintTrust([string]$Keep) {
    foreach ($s in $trustStores + 'My') {
        Get-ChildItem "Cert:\LocalMachine\$s" |
            Where-Object { $_.Subject -eq $subject -and $_.Thumbprint -ne $Keep } |
            ForEach-Object {
                $p = "Cert:\LocalMachine\$s\$($_.Thumbprint)"
                if ($s -eq 'My') { Remove-Item $p -DeleteKey -Force } else { Remove-Item $p -Force }
            }
    }
}

if ($Remove) {
    Remove-GlintTrust ''
    exit 0
}

$ok = $false
try {
    if (-not $Stage -or -not (Test-Path $Stage)) { throw "not found: $Stage" }

    # 50 years: no timestamp (setup should not need the network), so the signature is valid
    # exactly as long as the certificate.
    $cert = New-SelfSignedCertificate -Type CodeSigningCert -Subject $subject `
        -FriendlyName 'Glint, signed on this PC by its installer (private key deleted)' `
        -CertStoreLocation 'Cert:\LocalMachine\My' -KeyExportPolicy NonExportable `
        -KeyAlgorithm RSA -KeyLength 3072 -HashAlgorithm SHA256 `
        -NotAfter (Get-Date).AddYears(50)
    $new = $cert.Thumbprint

    $cer = Join-Path $PSScriptRoot 'glint-local-signing.cer'
    Export-Certificate -Cert $cert -FilePath $cer | Out-Null
    foreach ($s in $trustStores) {
        Import-Certificate -FilePath $cer -CertStoreLocation "Cert:\LocalMachine\$s" | Out-Null
    }
    Remove-Item $cer -Force

    $sig = Set-AuthenticodeSignature -FilePath $Stage -Certificate $cert -HashAlgorithm SHA256
    if ($sig.Status -ne 'Valid') { throw "signing failed: $($sig.Status) $($sig.StatusMessage)" }

    # The private key goes now. -DeleteKey removes the key itself, not just the store entry.
    Remove-Item "Cert:\LocalMachine\My\$new" -DeleteKey -Force
    if (Test-Path "Cert:\LocalMachine\My\$new") { throw 'the signing key could not be deleted' }

    # Verify again from the file, after the key is gone: this is what Windows will check.
    $v = Get-AuthenticodeSignature -FilePath $Stage
    if ($v.Status -ne 'Valid' -or $v.SignerCertificate.Thumbprint -ne $new) {
        throw "verification failed: $($v.Status) $($v.StatusMessage)"
    }
    $ok = $true
} catch {
    [Console]::Error.WriteLine("local signing failed: $_")
} finally {
    Remove-GlintTrust $(if ($ok) { $new } else { '' })
}

if (-not $ok) { exit 1 }
[Console]::Out.Write($new)
exit 0
