param(
    [string]$QueueName = "HP DeskJet 1200 Turbo (Rust)"
)

# Cleanly removes the side-by-side HP DeskJet 1200 Turbo (Rust) queue, driver, and DriverStore package.

$ErrorActionPreference = "Stop"

$id = [Security.Principal.WindowsIdentity]::GetCurrent()
$p = New-Object Security.Principal.WindowsPrincipal($id)
if (-not $p.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
    throw "Please run this script as Administrator."
}

if (Get-Printer -Name $QueueName -ErrorAction SilentlyContinue) {
    Write-Host "[1/3] Removing printer queue '$QueueName'..."
    Remove-Printer -Name $QueueName
}

if (Get-PrinterDriver -Name "HP DJ 1200 Turbo (Rust)" -ErrorAction SilentlyContinue) {
    Write-Host "[2/3] Removing printer driver 'HP DJ 1200 Turbo (Rust)'..."
    Remove-PrinterDriver -Name "HP DJ 1200 Turbo (Rust)"
}

Write-Host "[3/3] Checking DriverStore for staged hp1200turbo_v4.inf..."
$enum = & pnputil /enum-drivers
$currentOem = ""
foreach ($line in $enum) {
    if ($line -match 'Published Name\s*:\s*(\S+)') { $currentOem = $Matches[1] }
    if ($line -match 'Original Name\s*:\s*hp1200turbo_v4\.inf' -and $currentOem) {
        Write-Host "Deleting $currentOem (hp1200turbo_v4.inf)..."
        & pnputil /delete-driver $currentOem
    }
}

Write-Host "[OK] Side-by-side driver removed cleanly."
