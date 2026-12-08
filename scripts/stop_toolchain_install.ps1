# Stops the in-flight winget Windows SDK/WDK installation chain.
# ASCII-only, Windows PowerShell 5.1 compatible. Requires elevation.

$ErrorActionPreference = "Continue"
$stamp = Get-Date -Format "yyyyMMdd_HHmmss"
$logDir = "C:\Users\76234\Desktop\test\install_logs"
New-Item -ItemType Directory -Path $logDir -Force | Out-Null
$log = Join-Path $logDir "stop_toolchain_$stamp.log"

function L {
    param([string]$m)
    $line = "[{0}] {1}" -f (Get-Date -Format "HH:mm:ss"), $m
    Write-Host $line
    Add-Content -Path $log -Value $line -Encoding UTF8
}

$id = [Security.Principal.WindowsIdentity]::GetCurrent()
$pr = New-Object Security.Principal.WindowsPrincipal($id)
if (-not $pr.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
    L "This script must run as Administrator."
    exit 1
}

L "Stopping SDK/WDK installer chain..."

$targets = @()
$targets += Get-CimInstance Win32_Process | Where-Object { $_.Name -match "^(winsdksetup|wdksetup|winget)\.exe$" }
$targets += Get-CimInstance Win32_Process | Where-Object { $_.Name -eq "powershell.exe" -and $_.CommandLine -match "install_toolchain" }

$pidsToStop = @()
foreach ($t in $targets) { $pidsToStop += [int]$t.ProcessId }
# Known PIDs from the observed installer tree, in case command lines are hidden.
foreach ($known in @(31880, 5772, 10680, 2132, 37192)) {
    if (Get-Process -Id $known -ErrorAction SilentlyContinue) { $pidsToStop += $known }
}
$pidsToStop = @($pidsToStop | Sort-Object -Unique)

foreach ($procId in $pidsToStop) {
    try {
        $p = Get-Process -Id $procId -ErrorAction Stop
        L ("Stopping PID {0} ({1})" -f $procId, $p.ProcessName)
        Stop-Process -Id $procId -Force -ErrorAction Stop
    } catch {
        L ("Stop PID {0} failed/skipped: {1}" -f $procId, $_.Exception.Message)
    }
}

Start-Sleep -Seconds 3

L "=== Remaining installer processes ==="
$remaining = @(Get-CimInstance Win32_Process | Where-Object { $_.Name -match "^(winsdksetup|wdksetup|winget)\.exe$" })
if ($remaining.Count -eq 0) { L "none" } else {
    foreach ($r in $remaining) { L ("PID {0} {1} parent={2}" -f $r.ProcessId, $r.Name, $r.ParentProcessId) }
}

L "=== msiexec processes (inspection only) ==="
$msi = @(Get-CimInstance Win32_Process -Filter "Name='msiexec.exe'")
if ($msi.Count -eq 0) { L "none" } else {
    foreach ($m in $msi) {
        L ("PID {0} parent={1} cmd={2}" -f $m.ProcessId, $m.ParentProcessId, $m.CommandLine)
    }
}

L "=== Tool state ==="
$inf2cat = Get-ChildItem "C:\Program Files (x86)\Windows Kits\10\bin" -Recurse -Filter "Inf2Cat.exe" -ErrorAction SilentlyContinue | Select-Object -First 1 -ExpandProperty FullName
$signtool = Get-ChildItem "C:\Program Files (x86)\Windows Kits\10\bin" -Recurse -Filter "signtool.exe" -ErrorAction SilentlyContinue | Where-Object { $_.FullName -match "\\x64\\" } | Select-Object -First 1 -ExpandProperty FullName
L ("Inf2Cat: " + $(if ($inf2cat) { $inf2cat } else { "MISSING" }))
L ("signtool: " + $(if ($signtool) { $signtool } else { "MISSING" }))

L "=== winget list (SDK/WDK) ==="
$winget = "C:\Users\76234\AppData\Local\Microsoft\WindowsApps\winget.exe"
if (Test-Path $winget) {
    (& $winget list --id Microsoft.WindowsSDK.10.0.26100 --exact 2>&1) | ForEach-Object { L $_ }
    (& $winget list --id Microsoft.WindowsWDK.10.0.26100 --exact 2>&1) | ForEach-Object { L $_ }
} else {
    L "winget not found"
}

L "Done. Log: $log"
exit 0