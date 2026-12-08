param(
    [string]$PackageDir = (Join-Path (Split-Path -Parent $PSScriptRoot) "optimized_driver\hp1200_turbo_v4"),
    [string]$QueueName = "HP DeskJet 1200 Turbo (Rust)",
    [string]$PortName = ""
)

# Installs the signed side-by-side V4 driver package using official PnPUtil + PrintManagement APIs.
# Does NOT modify the original HP DriverStore package or existing HP DeskJet 1200 queue.

$ErrorActionPreference = "Stop"

$id = [Security.Principal.WindowsIdentity]::GetCurrent()
$p = New-Object Security.Principal.WindowsPrincipal($id)
if (-not $p.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
    throw "Please run this script as Administrator."
}

$inf = Join-Path $PackageDir "hp1200turbo_v4.inf"
$cat = Join-Path $PackageDir "hp1200turbo_v4.cat"
if (-not (Test-Path $inf)) { throw "Missing INF: $inf. Run scripts\build_side_by_side_v4.ps1 first." }
if (-not (Test-Path $cat)) { throw "Missing signed catalog: $cat. Generate and sign with WDK Inf2Cat + SignTool first." }

$sig = Get-AuthenticodeSignature -FilePath $cat
if ($sig.Status -ne "Valid") {
    throw "Catalog signature is not trusted/valid (Status=$($sig.Status)). Refusing to install unsigned/untrusted package."
}

if (-not $PortName) {
    $origPrinter = Get-Printer -Name "HP DeskJet 1200 series" -ErrorAction SilentlyContinue
    $PortName = if ($origPrinter) { $origPrinter.PortName } else { "USB001" }
}

Write-Host "[1/3] Staging driver package into DriverStore via pnputil..."
$pnpOut = & pnputil /add-driver $inf
Write-Host ($pnpOut -join "`n")
if ($LASTEXITCODE -ne 0) { throw "pnputil /add-driver failed with exit code $LASTEXITCODE" }

Write-Host "[2/3] Registering printer driver 'HP DJ 1200 Turbo (Rust)'..."
Add-PrinterDriver -Name "HP DJ 1200 Turbo (Rust)"

Write-Host "[3/3] Creating side-by-side printer queue '$QueueName' on port '$PortName'..."
if (-not (Get-Printer -Name $QueueName -ErrorAction SilentlyContinue)) {
    Add-Printer -Name $QueueName -DriverName "HP DJ 1200 Turbo (Rust)" -PortName $PortName
}

Write-Host "[OK] Side-by-side printer queue '$QueueName' is ready. Original HP queue is untouched."
