param(
    [string]$Repo = $PSScriptRoot,
    [string]$BackupDir = ""
)

if (-not $BackupDir) {
    $latest = Get-ChildItem -Path $Repo -Directory -Filter "install_backup_*" -ErrorAction SilentlyContinue |
        Sort-Object Name -Descending | Select-Object -First 1
    if ($latest) { $BackupDir = $latest.FullName }
}

# Standalone rollback for the HP1200 optimized driver hot-patch.
# ASCII-only, Windows PowerShell 5.1 compatible. Requires elevation.

$ErrorActionPreference = "Stop"
$stamp = Get-Date -Format "yyyyMMdd_HHmmss"
$logDir = Join-Path $Repo "install_logs"
New-Item -ItemType Directory -Path $logDir -Force | Out-Null
$logFile = Join-Path $logDir "rollback_$stamp.log"

function Log {
    param([string]$Message)
    $line = "[{0}] {1}" -f (Get-Date -Format "HH:mm:ss"), $Message
    Write-Host $line
    Add-Content -Path $logFile -Value $line -Encoding UTF8
}

function Fail {
    param([string]$Message)
    Log "ERROR: $Message"
    throw $Message
}

function Test-Admin {
    $id = [Security.Principal.WindowsIdentity]::GetCurrent()
    $p = New-Object Security.Principal.WindowsPrincipal($id)
    return $p.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
}

function Get-Sha256 {
    param([string]$Path)
    $o = & certutil -hashfile $Path SHA256 2>&1
    $h = $o | Where-Object { (($_ -replace '\s', '') -match '^[0-9a-fA-F]{64}$') } | Select-Object -First 1
    if (-not $h) { $h = $o | Select-Object -Index 1 }
    return (($h -replace '\s', '').ToLower())
}

function Restore-PackageOwner {
    param([string]$Path)

    $typeName = "Hp1200TokenPriv"
    if (-not ([System.Management.Automation.PSTypeName]$typeName).Type) {
        Add-Type -TypeDefinition @"
using System;
using System.Runtime.InteropServices;
public static class Hp1200TokenPriv {
    [DllImport("advapi32.dll", SetLastError=true)]
    static extern bool OpenProcessToken(IntPtr ProcessHandle, uint DesiredAccess, out IntPtr TokenHandle);
    [DllImport("advapi32.dll", SetLastError=true)]
    static extern bool LookupPrivilegeValue(string lpSystemName, string lpName, out long lpLuid);
    [DllImport("advapi32.dll", SetLastError=true)]
    static extern bool AdjustTokenPrivileges(IntPtr TokenHandle, bool DisableAllPrivileges, ref TOKEN_PRIVILEGES NewState, uint BufferLength, IntPtr PreviousState, IntPtr ReturnLength);
    [DllImport("kernel32.dll")]
    static extern IntPtr GetCurrentProcess();
    [StructLayout(LayoutKind.Sequential)]
    struct TOKEN_PRIVILEGES { public uint PrivilegeCount; public long Luid; public uint Attributes; }
    public static bool Enable(string name) {
        IntPtr token;
        if (!OpenProcessToken(GetCurrentProcess(), 0x0020 | 0x0008, out token)) return false;
        long luid;
        if (!LookupPrivilegeValue(null, name, out luid)) return false;
        TOKEN_PRIVILEGES tp = new TOKEN_PRIVILEGES();
        tp.PrivilegeCount = 1;
        tp.Luid = luid;
        tp.Attributes = 0x00000002;
        bool ok = AdjustTokenPrivileges(token, false, ref tp, 0, IntPtr.Zero, IntPtr.Zero);
        int err = Marshal.GetLastWin32Error();
        return ok && err == 0;
    }
}
"@
    }
    $null = [Hp1200TokenPriv]::Enable("SeRestorePrivilege")
    $null = [Hp1200TokenPriv]::Enable("SeTakeOwnershipPrivilege")

    $system = New-Object System.Security.Principal.NTAccount("NT AUTHORITY\SYSTEM")
    $items = @()
    $items += Get-Item -LiteralPath $Path -Force
    $items += Get-ChildItem -LiteralPath $Path -Recurse -Force
    $ok = 0
    $failed = 0
    foreach ($item in $items) {
        try {
            $acl = Get-Acl -LiteralPath $item.FullName
            $acl.SetOwner($system)
            Set-Acl -LiteralPath $item.FullName -AclObject $acl
            $ok++
        } catch {
            $failed++
            Log ("Owner set failed: {0}: {1}" -f $item.FullName, $_.Exception.Message)
        }
    }
    Log "Owner restore: success=$ok failed=$failed total=$($items.Count)"
}

function Wait-Spooler {
    param([string]$State, [int]$TimeoutSec = 60)
    $deadline = (Get-Date).AddSeconds($TimeoutSec)
    while ((Get-Date) -lt $deadline) {
        $svc = Get-Service Spooler -ErrorAction SilentlyContinue
        if ($svc -and $svc.Status -eq $State) { return }
        Start-Sleep -Milliseconds 250
    }
    throw "Spooler did not reach state '$State' within $TimeoutSec seconds"
}

if (-not (Test-Admin)) {
    Log "This script must be run as Administrator."
    exit 1
}

$LivePkg = "C:\Windows\System32\DriverStore\FileRepository\hpygid31_v4.inf_amd64_f2dde855107a5815"
if (-not (Test-Path $LivePkg)) { Fail "Live driver package not found." }
if (-not (Test-Path $BackupDir)) { Fail "Backup directory not found: $BackupDir" }

$keyFiles = @(
    "amd64\hpdj_1200_v4.gpd",
    "amd64\hpfime53.dll",
    "hpgid31v4-bidiUSB-CCB.js",
    "hpgid31v4-bidiUSB-CCB.xml"
)
foreach ($rel in $keyFiles) {
    if (-not (Test-Path (Join-Path $BackupDir $rel))) { Fail "Backup missing: $rel" }
}

Log "Rollback started."
Log "Live package: $LivePkg"
Log "Backup: $BackupDir"

try {
    $svc = Get-Service Spooler -ErrorAction SilentlyContinue
    if ($svc -and $svc.Status -eq "Running") {
        Log "Stopping spooler..."
        Stop-Service Spooler -Force
        Wait-Spooler -State "Stopped"
    }
    Get-Process PrintIsolationHost -ErrorAction SilentlyContinue | Stop-Process -Force -ErrorAction SilentlyContinue

    Log "Taking ownership for rollback..."
    & takeown /f $LivePkg /r /d Y 2>&1 | Out-Null
    if ($LASTEXITCODE -ne 0) { Fail "takeown failed with exit code $LASTEXITCODE." }
    & icacls $LivePkg /grant "*S-1-5-32-544:(OI)(CI)F" /t /c 2>&1 | Out-Null

    Log "Restoring original files..."
    Copy-Item (Join-Path $BackupDir "amd64\hpdj_1200_v4.gpd") (Join-Path $LivePkg "amd64\hpdj_1200_v4.gpd") -Force
    Copy-Item (Join-Path $BackupDir "amd64\hpfime53.dll") (Join-Path $LivePkg "amd64\hpfime53.dll") -Force
    Copy-Item (Join-Path $BackupDir "hpgid31v4-bidiUSB-CCB.js") (Join-Path $LivePkg "hpgid31v4-bidiUSB-CCB.js") -Force
    Copy-Item (Join-Path $BackupDir "hpgid31v4-bidiUSB-CCB.xml") (Join-Path $LivePkg "hpgid31v4-bidiUSB-CCB.xml") -Force
    Remove-Item (Join-Path $LivePkg "amd64\hpfime53_rs.dll") -Force -ErrorAction SilentlyContinue

    $oldEAP = $ErrorActionPreference
    $ErrorActionPreference = "Continue"
    & icacls $LivePkg /reset /t /c 2>&1 | Out-Null
    $ErrorActionPreference = $oldEAP
    Restore-PackageOwner -Path $LivePkg

    foreach ($rel in $keyFiles) {
        $liveHash = Get-Sha256 (Join-Path $LivePkg $rel)
        $bakHash = Get-Sha256 (Join-Path $BackupDir $rel)
        if ($liveHash -eq $bakHash) { Log "Rollback hash OK: $rel" } else { Fail "Rollback hash mismatch: $rel" }
    }
    if (Test-Path (Join-Path $LivePkg "amd64\hpfime53_rs.dll")) { Fail "hpfime53_rs.dll still present." }
    Log ("Package owner: " + (Get-Acl $LivePkg).Owner)

    Start-Service Spooler
    Wait-Spooler -State "Running"
    Log "ROLLBACK SUCCESS: original driver files restored; spooler running."
}
catch {
    Log "ROLLBACK FAILED: $($_.Exception.Message)"
    try { Start-Service Spooler -ErrorAction SilentlyContinue } catch {}
    exit 1
}

Log "Log file: $logFile"
exit 0