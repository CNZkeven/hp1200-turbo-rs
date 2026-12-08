param(
    [string]$Repo = (Split-Path -Parent $PSScriptRoot),
    [string]$BackupDir = "",
    [string]$LivePkg = "C:\Windows\System32\DriverStore\FileRepository\hpygid31_v4.inf_amd64_f2dde855107a5815",
    [string]$PrinterName = "HP DeskJet 1200 series",
    [switch]$SkipTest
)

# Restores the live HP DJ 1200 V4 DriverStore package from a full backup
# created by install_complete_ocm_overwrite.ps1.
#
# ASCII-only, Windows PowerShell 5.1 compatible. Requires Administrator.

$ErrorActionPreference = "Stop"
$ProgressPreference = "SilentlyContinue"
$stamp = Get-Date -Format "yyyyMMdd_HHmmss"
$logDir = Join-Path $Repo "install_logs"
New-Item -ItemType Directory -Path $logDir -Force | Out-Null
$logFile = Join-Path $logDir "restore_complete_ocm_$stamp.log"
$script:exitCode = 1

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
    if (-not (Test-Path -LiteralPath $Path)) { return "" }
    return (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash.ToLowerInvariant()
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

function Stop-PrintHosts {
    foreach ($pn in @("printfilterpipelinesvc", "PrintIsolationHost", "splwow64")) {
        Get-Process -Name $pn -ErrorAction SilentlyContinue | Stop-Process -Force -ErrorAction SilentlyContinue
    }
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

if (-not (Test-Admin)) {
    Log "This script must be run as Administrator."
    exit 1
}

if (-not $BackupDir) {
    $BackupDir = Get-ChildItem -LiteralPath $Repo -Directory -Filter "install_backup_*_pre_complete_ocm" -ErrorAction SilentlyContinue |
        Sort-Object LastWriteTime -Descending | Select-Object -First 1 -ExpandProperty FullName
}
if (-not $BackupDir -or -not (Test-Path -LiteralPath $BackupDir)) {
    Fail "Backup directory not found. Pass -BackupDir explicitly."
}

Log "HP1200 complete OCM restore started."
Log "Repository: $Repo"
Log "Backup: $BackupDir"
Log "Live package: $LivePkg"

$backupOcm = Join-Path $BackupDir "amd64\hpygiddrv31.dll"
if (-not (Test-Path -LiteralPath $backupOcm)) { Fail "Backup does not contain amd64\hpygiddrv31.dll." }
if (-not (Test-Path -LiteralPath (Join-Path $BackupDir "amd64\hpfime53.dll"))) { Fail "Backup does not contain amd64\hpfime53.dll." }
if (-not (Test-Path -LiteralPath (Join-Path $LivePkg "hpygid31_v4.inf"))) { Fail "Live package INF not found." }

$restore = @(
    @{ Rel = "amd64\hpygiddrv31.dll"; Required = $true },
    @{ Rel = "amd64\hpdj_1200_v4.gpd"; Required = $true },
    @{ Rel = "hpgid31v4-bidiUSB-CCB.js"; Required = $true },
    @{ Rel = "hpgid31v4-bidiUSB-CCB.xml"; Required = $true },
    @{ Rel = "amd64\hpfime53_rs.dll"; Required = $false }
)

Log ("Backup OCM: {0} bytes SHA256={1}" -f (Get-Item $backupOcm).Length, (Get-Sha256 $backupOcm))
Log ("Live OCM before restore: {0} bytes SHA256={1}" -f (Get-Item (Join-Path $LivePkg "amd64\hpygiddrv31.dll")).Length, (Get-Sha256 (Join-Path $LivePkg "amd64\hpygiddrv31.dll")))

try {
    Log "--- Stopping spooler ---"
    $wasRunning = ((Get-Service Spooler).Status -eq "Running")
    if ($wasRunning) { Stop-Service Spooler -Force }
    Wait-Spooler -State "Stopped"
    Stop-PrintHosts
    Start-Sleep -Milliseconds 500

    Log "--- Taking ownership of live package ---"
    & takeown /f $LivePkg /r /d Y 2>&1 | Out-Null
    if ($LASTEXITCODE -ne 0) { Fail "takeown failed with exit code $LASTEXITCODE." }
    & icacls $LivePkg /grant "*S-1-5-32-544:(OI)(CI)F" /t /c 2>&1 | Out-Null
    if ($LASTEXITCODE -ne 0) { Fail "icacls grant failed with exit code $LASTEXITCODE." }

    Log "--- Restoring files ---"
    foreach ($r in $restore) {
        $bak = Join-Path $BackupDir $r.Rel
        $live = Join-Path $LivePkg $r.Rel
        if (Test-Path -LiteralPath $bak) {
            Copy-Item -LiteralPath $bak -Destination $live -Force
            Log ("Restored: " + $r.Rel)
        } elseif (-not $r.Required) {
            if (Test-Path -LiteralPath $live) {
                Remove-Item -LiteralPath $live -Force -ErrorAction SilentlyContinue
                Log ("Removed unbacked file: " + $r.Rel)
            }
        } else {
            Fail ("Missing backup file: " + $r.Rel)
        }
    }

    Log "--- Restoring ACL and owner ---"
    $oldEAP = $ErrorActionPreference
    $ErrorActionPreference = "Continue"
    & icacls $LivePkg /reset /t /c 2>&1 | Out-Null
    $resetRc = $LASTEXITCODE
    $ErrorActionPreference = $oldEAP
    Log "ACL reset rc=$resetRc"
    Restore-PackageOwner -Path $LivePkg
    Log ("Package owner after restore: " + (Get-Acl $LivePkg).Owner)

    Log "--- Verifying restored hashes ---"
    $okAll = $true
    foreach ($r in $restore) {
        $bak = Join-Path $BackupDir $r.Rel
        $live = Join-Path $LivePkg $r.Rel
        if (Test-Path -LiteralPath $bak) {
            $h1 = Get-Sha256 $live
            $h2 = Get-Sha256 $bak
            if ($h1 -eq $h2) {
                Log ("Hash OK: {0} {1}" -f $r.Rel, $h1)
            } else {
                $okAll = $false
                Log ("HASH MISMATCH: {0} live={1} backup={2}" -f $r.Rel, $h1, $h2)
            }
        } elseif ($r.Required) {
            $okAll = $false
            Log ("MISSING: " + $r.Rel)
        }
    }
    if (-not $okAll) { Fail "Restored hash verification failed." }

    Start-Service Spooler
    Wait-Spooler -State "Running"
    Log "Spooler restarted."

    if (-not $SkipTest) {
        Log "--- Restored pipeline test (print to file) ---"
        $testScript = Join-Path $Repo "scripts\test_turbo_queue.ps1"
        if (-not (Test-Path -LiteralPath $testScript)) { Fail "Missing print test script: $testScript" }
        $outFile = Join-Path $logDir "restored_complete_ocm_$stamp.pcl3"
        if (Test-Path -LiteralPath $outFile) { Remove-Item -LiteralPath $outFile -Force }
        $jobName = "HP1200 CPL Restored $stamp"
        $job = Start-Job -FilePath $testScript -ArgumentList @($PrinterName, $outFile, $jobName)
        $done = $job | Wait-Job -Timeout 150
        if (-not $done) {
            Stop-Job -Job $job -Force -ErrorAction SilentlyContinue
            Remove-Job -Job $job -Force -ErrorAction SilentlyContinue
            Fail "Restored print test timed out."
        }
        $state = $job.State
        $err = @($job.ChildJobs[0].Error)
        $out = @(Receive-Job -Job $job -ErrorAction SilentlyContinue)
        Remove-Job -Job $job -Force -ErrorAction SilentlyContinue
        foreach ($line in $out) { Log ("TEST: " + $line) }
        if ($state -ne "Completed") {
            Fail ("Restored print test failed: state=$state errors=" + (($err | Out-String).Trim()))
        }
        if (-not (Test-Path -LiteralPath $outFile)) { Fail "Restored output file missing." }
        $len = (Get-Item -LiteralPath $outFile).Length
        if ($len -lt 1000) { Fail "Restored output too small ($len bytes)." }
        Log ("Restored output OK: {0} bytes SHA256={1}" -f $len, (Get-Sha256 $outFile))
    } else {
        Log "Print test skipped by request."
    }

    Log "RESTORE SUCCESS: original HP OCM and pre-install files are active."
    $script:exitCode = 0
}
catch {
    Log "FAILED: $($_.Exception.Message)"
    try {
        $svc = Get-Service Spooler -ErrorAction SilentlyContinue
        if ($svc -and $svc.Status -ne "Running") {
            Start-Service Spooler -ErrorAction SilentlyContinue
        }
    } catch {}
    $script:exitCode = 1
}
finally {
    try {
        $jobs = @(Get-PrintJob -PrinterName $PrinterName -ErrorAction SilentlyContinue | Where-Object { $_.DocumentName -like "HP1200 CPL*" })
        foreach ($j in $jobs) {
            try { Remove-PrintJob -PrinterName $PrinterName -Id $j.Id -ErrorAction SilentlyContinue } catch {}
        }
        $svc = Get-Service Spooler -ErrorAction SilentlyContinue
        if ($svc -and $svc.Status -ne "Running") { Start-Service Spooler -ErrorAction SilentlyContinue }
    } catch {}
    Log "Exit code: $script:exitCode"
    Log "Log file: $logFile"
}

exit $script:exitCode