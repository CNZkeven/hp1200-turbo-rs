param(
    [string]$Repo = "C:\Users\76234\Desktop\test"
)

# Installs Windows SDK + WDK (Inf2Cat + signtool) via winget.
# ASCII-only, Windows PowerShell 5.1 compatible. Requires elevation.

$ErrorActionPreference = "Continue"
$stamp = Get-Date -Format "yyyyMMdd_HHmmss"
$logDir = Join-Path $Repo "install_logs"
New-Item -ItemType Directory -Path $logDir -Force | Out-Null
$log = Join-Path $logDir "toolchain_$stamp.log"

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

$winget = "C:\Users\76234\AppData\Local\Microsoft\WindowsApps\winget.exe"
if (-not (Test-Path $winget)) {
    $cmd = Get-Command winget -ErrorAction SilentlyContinue
    if ($cmd) { $winget = $cmd.Source }
}
if (-not $winget -or -not (Test-Path $winget)) {
    L "winget not found."
    exit 1
}

L "Toolchain install started."
L "winget: $winget"
L ("winget version: " + (& $winget --version 2>&1))

$common = @("install", "--exact", "--silent", "--accept-package-agreements", "--accept-source-agreements", "--disable-interactivity", "--source", "winget")

L "=== Installing Microsoft.WindowsSDK.10.0.26100 (signtool) ==="
$out = & $winget @common --id "Microsoft.WindowsSDK.10.0.26100" 2>&1
$rcSdk = $LASTEXITCODE
$out | ForEach-Object { L ("[sdk] " + $_) }
L "SDK winget exit code: $rcSdk"

L "=== Installing Microsoft.WindowsWDK.10.0.26100 (Inf2Cat) ==="
$out = & $winget @common --id "Microsoft.WindowsWDK.10.0.26100" 2>&1
$rcWdk = $LASTEXITCODE
$out | ForEach-Object { L ("[wdk] " + $_) }
L "WDK winget exit code: $rcWdk"

L "=== Verifying tools ==="
$inf2cat = Get-ChildItem "C:\Program Files (x86)\Windows Kits\10\bin" -Recurse -Filter "Inf2Cat.exe" -ErrorAction SilentlyContinue |
    Select-Object -First 1 -ExpandProperty FullName
$signtool = Get-ChildItem "C:\Program Files (x86)\Windows Kits\10\bin" -Recurse -Filter "signtool.exe" -ErrorAction SilentlyContinue |
    Where-Object { $_.FullName -match "\\x64\\" } |
    Select-Object -First 1 -ExpandProperty FullName

L ("Inf2Cat: " + $(if ($inf2cat) { $inf2cat } else { "MISSING" }))
L ("signtool: " + $(if ($signtool) { $signtool } else { "MISSING" }))

if ($inf2cat -and $signtool) {
    L "TOOLCHAIN OK"
    exit 0
} else {
    L "TOOLCHAIN INCOMPLETE"
    exit 1
}