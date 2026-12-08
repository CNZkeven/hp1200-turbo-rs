param(
    [string]$Repo = "C:\Users\76234\Desktop\test"
)

# Creates a local-only test PKI (root CA + code-signing leaf) for signing the
# side-by-side HP1200 Turbo V4 driver package. Adds the root/leaf to the
# LocalMachine trust stores so the catalog signature is valid on this machine.
# The private keys stay in the current user's certificate store; no PFX is exported.
# ASCII-only, Windows PowerShell 5.1 compatible. Requires elevation.

$ErrorActionPreference = "Stop"
$stamp = Get-Date -Format "yyyyMMdd_HHmmss"
$logDir = Join-Path $Repo "install_logs"
New-Item -ItemType Directory -Path $logDir -Force | Out-Null
$log = Join-Path $logDir "cert_$stamp.log"

function L {
    param([string]$m)
    $line = "[{0}] {1}" -f (Get-Date -Format "HH:mm:ss"), $m
    Write-Host $line
    Add-Content -Path $log -Value $line -Encoding UTF8
}

$id = [Security.Principal.WindowsIdentity]::GetCurrent()
$pr = New-Object Security.Principal.WindowsPrincipal($id)
if (-not $pr.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
    L "This script must run as Administrator (to import the root into LocalMachine trust stores)."
    exit 1
}

$certDir = Join-Path $Repo "certs"
New-Item -ItemType Directory -Path $certDir -Force | Out-Null

L "Creating local test root CA..."
$root = New-SelfSignedCertificate `
    -Type Custom `
    -Subject "CN=HP1200 Turbo Local Test Root" `
    -KeyUsage CertSign,CRLSign,DigitalSignature `
    -TextExtension @("2.5.29.19={text}CA=true&pathlength=1") `
    -KeyExportPolicy Exportable `
    -CertStoreLocation "Cert:\CurrentUser\My" `
    -NotAfter (Get-Date).AddYears(5) `
    -FriendlyName "HP1200 Turbo Local Test Root"

L "Creating code-signing leaf..."
$leaf = New-SelfSignedCertificate `
    -Type CodeSigningCert `
    -Subject "CN=HP1200 Turbo Local Test" `
    -Signer $root `
    -KeyUsage DigitalSignature `
    -KeyExportPolicy Exportable `
    -CertStoreLocation "Cert:\CurrentUser\My" `
    -NotAfter (Get-Date).AddYears(3) `
    -FriendlyName "HP1200 Turbo Local Test Code Signing"

$rootCer = Join-Path $certDir "HP1200_Turbo_Local_Test_Root.cer"
$leafCer = Join-Path $certDir "HP1200_Turbo_Local_Test_Leaf.cer"
Export-Certificate -Cert $root -FilePath $rootCer -Type CERT | Out-Null
Export-Certificate -Cert $leaf -FilePath $leafCer -Type CERT | Out-Null

L "Importing root into LocalMachine\\Root and LocalMachine\\TrustedPublisher..."
Import-Certificate -FilePath $rootCer -CertStoreLocation "Cert:\LocalMachine\Root" | Out-Null
Import-Certificate -FilePath $rootCer -CertStoreLocation "Cert:\LocalMachine\TrustedPublisher" | Out-Null
L "Importing leaf into LocalMachine\\TrustedPublisher..."
Import-Certificate -FilePath $leafCer -CertStoreLocation "Cert:\LocalMachine\TrustedPublisher" | Out-Null

L ("Root subject: " + $root.Subject)
L ("Root thumbprint: " + $root.Thumbprint)
L ("Leaf subject: " + $leaf.Subject)
L ("Leaf thumbprint: " + $leaf.Thumbprint)

$rootInRoot = Get-ChildItem "Cert:\LocalMachine\Root" | Where-Object { $_.Thumbprint -eq $root.Thumbprint }
$leafInTp = Get-ChildItem "Cert:\LocalMachine\TrustedPublisher" | Where-Object { $_.Thumbprint -eq $leaf.Thumbprint }
L ("Root present in LocalMachine\\Root: " + [bool]$rootInRoot)
L ("Leaf present in LocalMachine\\TrustedPublisher: " + [bool]$leafInTp)

Set-Content -Path (Join-Path $certDir "leaf_thumbprint.txt") -Value $leaf.Thumbprint -Encoding ASCII
Set-Content -Path (Join-Path $certDir "root_thumbprint.txt") -Value $root.Thumbprint -Encoding ASCII

L "Certificates created. Private keys remain in Cert:\\CurrentUser\\My."
L "To remove later: delete the two certs from CurrentUser\\My and from LocalMachine\\Root / TrustedPublisher."
L "Done."
exit 0