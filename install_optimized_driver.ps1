param(
    [string]$Repo = $PSScriptRoot
)

# DEPRECATED / UNSAFE: Direct DriverStore hot-patching is disabled.
# Modifying files inside C:\Windows\System32\DriverStore\FileRepository breaks
# the WHQL .cat catalog hash integrity and does NOT enable Rust SIMD for normal
# app printing (printfilterpipelinesvc never loads hpfime53.dll / hpfime53_rs.dll,
# and hpygiddrv31.dll remains original /Od).
Write-Error @"
Direct DriverStore hot-patching is disabled because it invalidates the WHQL .cat signature
and does not accelerate normal V4 app printing.

Recommended safe usage (no admin / no testsigning / no DriverStore modification):
  1. Use hp1200_opt.exe encode-ppm / spool for Rust SIMD PCL3GUI printing.
  2. If you previously hot-patched DriverStore, run .\rollback_optimized_driver.ps1 as Administrator.
"@
exit 1

# HP DeskJet 1200 optimized driver hot-patch + file-port validation.
# ASCII-only script for Windows PowerShell 5.1 compatibility.

$ErrorActionPreference = "Stop"
$ProgressPreference = "SilentlyContinue"
$stamp = Get-Date -Format "yyyyMMdd_HHmmss"
$logDir = Join-Path $Repo "install_logs"
New-Item -ItemType Directory -Path $logDir -Force | Out-Null
$logFile = Join-Path $logDir "install_$stamp.log"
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

function Invoke-TestPrint {
    param([string]$OutFile, [string]$JobName)

    if (Test-Path $OutFile) { Remove-Item $OutFile -Force }
    Add-Type -AssemblyName System.Drawing

    $script:testJobName = $JobName
    $doc = New-Object System.Drawing.Printing.PrintDocument
    $doc.PrinterSettings.PrinterName = "HP DeskJet 1200 series"
    $doc.PrinterSettings.PrintToFile = $true
    $doc.PrinterSettings.PrintFileName = $OutFile
    $doc.DocumentName = $JobName
    $doc.PrintController = New-Object System.Drawing.Printing.StandardPrintController

    $doc.add_PrintPage({
        param($sender, $e)
        $w = 800
        $h = 1000
        $bmp = New-Object System.Drawing.Bitmap($w, $h)
        $g = [System.Drawing.Graphics]::FromImage($bmp)
        $rect = New-Object System.Drawing.Rectangle(0, 0, $w, $h)
        $bg = New-Object System.Drawing.Drawing2D.LinearGradientBrush($rect, [System.Drawing.Color]::FromArgb(255, 20, 40, 200), [System.Drawing.Color]::FromArgb(255, 240, 200, 40), 45.0)
        $g.FillRectangle($bg, $rect)
        $accent = New-Object System.Drawing.Drawing2D.LinearGradientBrush($rect, [System.Drawing.Color]::FromArgb(110, 255, 0, 0), [System.Drawing.Color]::FromArgb(110, 0, 255, 0), 135.0)
        $g.FillRectangle($accent, $rect)
        $font = New-Object System.Drawing.Font("Arial", 28, [System.Drawing.FontStyle]::Bold)
        $font2 = New-Object System.Drawing.Font("Arial", 14)
        $g.DrawString("HP1200 OPT PIPELINE TEST", $font, [System.Drawing.Brushes]::White, 40, 40)
        $g.DrawString($script:testJobName, $font2, [System.Drawing.Brushes]::White, 40, 120)
        $g.DrawRectangle([System.Drawing.Pens]::White, 40, 180, 720, 120)
        $g.Dispose()
        $e.Graphics.DrawImage($bmp, 0, 0, $e.PageBounds.Width, $e.PageBounds.Height)
        $bmp.Dispose()
        $font.Dispose()
        $font2.Dispose()
        $bg.Dispose()
        $accent.Dispose()
        $e.HasMorePages = $false
    })

    Log "Submitting test print: $JobName"
    $doc.Print()
    $doc.Dispose()

    $deadline = (Get-Date).AddSeconds(120)
    $stable = 0
    $lastLen = -1
    while ((Get-Date) -lt $deadline) {
        $jobs = @(Get-PrintJob -PrinterName "HP DeskJet 1200 series" -ErrorAction SilentlyContinue | Where-Object { $_.DocumentName -like "$JobName*" })
        $bad = @($jobs | Where-Object { $_.JobStatus -match 'Error|Offline|Blocked|PaperOut|UserIntervention' })
        if ($bad.Count -gt 0) {
            foreach ($j in $bad) {
                try { Remove-PrintJob -PrinterName "HP DeskJet 1200 series" -Id $j.Id -ErrorAction SilentlyContinue } catch {}
            }
            throw "Print job entered error state: $($bad | Out-String)"
        }
        if (Test-Path $OutFile) {
            $len = (Get-Item $OutFile).Length
            if ($len -gt 1000 -and $len -eq $lastLen) {
                $stable++
                if ($stable -ge 3) { break }
            } else {
                $stable = 0
            }
            $lastLen = $len
        }
        if ($jobs.Count -eq 0 -and (Test-Path $OutFile) -and ((Get-Item $OutFile).Length -gt 1000)) { break }
        Start-Sleep -Milliseconds 500
    }

    if (-not (Test-Path $OutFile)) { throw "Test output file was not created: $OutFile" }
    $len = (Get-Item $OutFile).Length
    if ($len -lt 1000) { throw "Test output too small ($len bytes): $OutFile" }

    $bytes = [IO.File]::ReadAllBytes($OutFile)
    $ascii = [Text.Encoding]::ASCII.GetString($bytes)
    $hasPcl3 = $ascii.Contains("@PJL ENTER LANGUAGE=PCL3GUI")
    $hasPjl = $ascii.Contains("%-12345X") -or $ascii.Contains("@PJL")
    $sha = Get-Sha256 $OutFile
    Log "Test output: $OutFile ($len bytes), PCL3GUI=$hasPcl3, PJL=$hasPjl, SHA256=$sha"
    if (-not $hasPcl3) { throw "Output does not contain '@PJL ENTER LANGUAGE=PCL3GUI': $OutFile" }

    return [pscustomobject]@{
        Path = $OutFile
        Length = $len
        HasPcl3 = $hasPcl3
        HasPjl = $hasPjl
        Sha256 = $sha
    }
}

function Invoke-ModulePoll {
    param([string]$OutFile, [string]$StopFile, [int]$TimeoutSec = 90)
    if (Test-Path $OutFile) { Remove-Item $OutFile -Force }
    if (Test-Path $StopFile) { Remove-Item $StopFile -Force }
    return Start-Job -ScriptBlock {
        param($outPath, $stopPath, $timeoutSec)
        $found = @()
        $deadline = (Get-Date).AddSeconds($timeoutSec)
        while ((Get-Date) -lt $deadline -and -not (Test-Path $stopPath)) {
            foreach ($pn in @('PrintIsolationHost', 'spoolsv')) {
                $procs = Get-Process -Name $pn -ErrorAction SilentlyContinue
                foreach ($proc in $procs) {
                    try {
                        foreach ($m in $proc.Modules) {
                            if ($m.ModuleName -match 'hpfime53|hp1200') {
                                $found += ("{0}: {1}" -f $proc.ProcessName, $m.FileName)
                            }
                        }
                    } catch {}
                }
            }
            if ($found.Count -gt 0) { break }
            Start-Sleep -Milliseconds 100
        }
        $found | Sort-Object -Unique | Set-Content -Path $outPath -Encoding UTF8
    } -ArgumentList $OutFile, $StopFile, $TimeoutSec
}

# ---------------------------------------------------------------------------
# Entry point
# ---------------------------------------------------------------------------

if (-not (Test-Admin)) {
    Log "This script must be run as Administrator."
    exit 1
}

$LivePkg = "C:\Windows\System32\DriverStore\FileRepository\hpygid31_v4.inf_amd64_f2dde855107a5815"
$OptDir = Join-Path $Repo "optimized_driver"
$BackupDir = Join-Path $Repo "install_backup_$stamp"
$DriverName = "HP DJ 1200 series PCL-3"
$RealPrinter = "HP DeskJet 1200 series"

$optGpd = Join-Path $OptDir "amd64\hpdj_1200_v4.gpd"
$optRsDll = Join-Path $OptDir "amd64\hpfime53_rs.dll"
$optJs = Join-Path $OptDir "hpgid31v4-bidiUSB-CCB.js"
$optXml = Join-Path $OptDir "hpgid31v4-bidiUSB-CCB.xml"

Log "HP1200 optimized driver install started."
Log "Repository: $Repo"
Log "Live package: $LivePkg"

if (-not (Test-Path $LivePkg)) { Fail "Live driver package not found." }
foreach ($p in @($optGpd, $optRsDll, $optJs, $optXml)) {
    if (-not (Test-Path $p)) { Fail "Missing optimized file: $p" }
}
if (-not (Get-Printer -Name $RealPrinter -ErrorAction SilentlyContinue)) {
    Fail "Printer '$RealPrinter' not found."
}

$patched = $false
$printTested = $false
$pollJob = $null
$stopFile = Join-Path $logDir "poll_stop_$stamp"
$pollOut = Join-Path $logDir "modules_$stamp.txt"
$baselineFile = Join-Path $logDir "baseline_$stamp.pcl3"
$afterFile = Join-Path $logDir "after_$stamp.pcl3"

try {
    # Baseline must work before we touch the driver package.
    Log "--- Baseline pipeline test (unpatched driver, print to file) ---"
    $baseline = Invoke-TestPrint -OutFile $baselineFile -JobName "HP1200 OPT Baseline $stamp"
    Log "Baseline OK: $($baseline.Length) bytes."

    # Backup the live package.
    Log "--- Backup ---"
    New-Item -ItemType Directory -Path $BackupDir -Force | Out-Null
    Copy-Item -Path (Join-Path $LivePkg '*') -Destination $BackupDir -Recurse -Force
    $backupCount = (Get-ChildItem -Recurse -File $BackupDir | Measure-Object).Count
    Log "Backup created: $BackupDir ($backupCount files)"
    if ($backupCount -lt 30) { Fail "Backup incomplete: only $backupCount files." }

    $keyFiles = @(
        "amd64\hpdj_1200_v4.gpd",
        "amd64\hpfime53.dll",
        "hpgid31v4-bidiUSB-CCB.js",
        "hpgid31v4-bidiUSB-CCB.xml",
        "hpygid31_v4.inf",
        "hpygid31_v4.cat"
    )
    foreach ($rel in $keyFiles) {
        $liveHash = Get-Sha256 (Join-Path $LivePkg $rel)
        $bakHash = Get-Sha256 (Join-Path $BackupDir $rel)
        if ($liveHash -ne $bakHash) { Fail "Backup hash mismatch: $rel" }
    }
    Log "Backup hash verification passed."

    $aclFile = Join-Path $BackupDir "acl_save.txt"
    & icacls $LivePkg /save $aclFile /t /c | Out-Null
    Log "ACL snapshot saved: $aclFile"

    # Stop the spooler and take ownership.
    Log "--- Patching live driver package ---"
    $spoolerWasRunning = ((Get-Service Spooler).Status -eq "Running")
    if ($spoolerWasRunning) { Stop-Service Spooler -Force }
    Wait-Spooler -State "Stopped"
    Get-Process PrintIsolationHost -ErrorAction SilentlyContinue | Stop-Process -Force -ErrorAction SilentlyContinue

    & takeown /f $LivePkg /r /d Y 2>&1 | Out-Null
    if ($LASTEXITCODE -ne 0) { Fail "takeown failed with exit code $LASTEXITCODE." }
    & icacls $LivePkg /grant "*S-1-5-32-544:(OI)(CI)F" /t /c 2>&1 | Out-Null
    if ($LASTEXITCODE -ne 0) { Fail "icacls grant failed with exit code $LASTEXITCODE." }

    Copy-Item $optGpd (Join-Path $LivePkg "amd64\hpdj_1200_v4.gpd") -Force
    $patched = $true
    Copy-Item $optRsDll (Join-Path $LivePkg "amd64\hpfime53_rs.dll") -Force
    Copy-Item $optJs (Join-Path $LivePkg "hpgid31v4-bidiUSB-CCB.js") -Force
    Copy-Item $optXml (Join-Path $LivePkg "hpgid31v4-bidiUSB-CCB.xml") -Force
    Log "Optimized files copied."

    # Original package DACL is fully inherited; /reset restores it.
    $oldEAP = $ErrorActionPreference
    $ErrorActionPreference = "Continue"
    & icacls $LivePkg /reset /t /c 2>&1 | Out-Null
    $resetRc = $LASTEXITCODE
    $ErrorActionPreference = $oldEAP
    Log "ACL reset rc=$resetRc"
    Restore-PackageOwner -Path $LivePkg
    Log ("Package owner after restore: " + (Get-Acl $LivePkg).Owner)

    # Verify installed hashes.
    $checks = @(
        @{ Live = "amd64\hpdj_1200_v4.gpd"; Src = $optGpd },
        @{ Live = "amd64\hpfime53_rs.dll"; Src = $optRsDll },
        @{ Live = "hpgid31v4-bidiUSB-CCB.js"; Src = $optJs },
        @{ Live = "hpgid31v4-bidiUSB-CCB.xml"; Src = $optXml }
    )
    foreach ($c in $checks) {
        $h1 = Get-Sha256 (Join-Path $LivePkg $c.Live)
        $h2 = Get-Sha256 $c.Src
        if ($h1 -ne $h2) { Fail "Installed hash mismatch: $($c.Live)" }
        Log "Hash OK: $($c.Live) $h1"
    }
    $origNow = Get-Sha256 (Join-Path $LivePkg "amd64\hpfime53.dll")
    $origBak = Get-Sha256 (Join-Path $BackupDir "amd64\hpfime53.dll")
    if ($origNow -ne $origBak) { Fail "Original hpfime53.dll was modified unexpectedly." }
    Log "Original hpfime53.dll preserved."

    Start-Service Spooler
    Wait-Spooler -State "Running"
    Log "Spooler restarted."

    # Start module polling, then run the patched pipeline test.
    Log "--- Optimized pipeline test (patched driver, print to file) ---"
    $pollJob = Invoke-ModulePoll -OutFile $pollOut -StopFile $stopFile -TimeoutSec 90
    $after = Invoke-TestPrint -OutFile $afterFile -JobName "HP1200 OPT After $stamp"
    $printTested = $true
    New-Item -ItemType File -Path $stopFile -Force | Out-Null
    Wait-Job $pollJob -Timeout 20 | Out-Null
    Remove-Job $pollJob -Force -ErrorAction SilentlyContinue
    $pollJob = $null

    if (Test-Path $pollOut) {
        $mods = @(Get-Content $pollOut -ErrorAction SilentlyContinue | Where-Object { $_.Trim().Length -gt 0 })
        if ($mods.Count -gt 0) {
            Log ("Loaded modules observed: " + ($mods -join "; "))
        } else {
            Log "WARNING: hpfime53_rs.dll was not observed in process modules. The job completed, but EasyColor use is unconfirmed."
        }
    } else {
        Log "WARNING: module polling output file missing."
    }

    # Best-effort PrintService events.
    try {
        $since = (Get-Date).AddMinutes(-3)
        $events = Get-WinEvent -FilterHashtable @{ LogName = "Microsoft-Windows-PrintService/Operational"; StartTime = $since } -ErrorAction SilentlyContinue | Select-Object -First 15
        foreach ($ev in $events) {
            Log ("PrintService event {0} {1}: {2}" -f $ev.Id, $ev.LevelDisplayName, ($ev.Message -replace "`r?`n", " "))
        }
    } catch {}

    Log "Baseline: $($baseline.Path) ($($baseline.Length) bytes) SHA256=$($baseline.Sha256)"
    Log "After:    $($after.Path) ($($after.Length) bytes) SHA256=$($after.Sha256)"
    Log "INSTALL SUCCESS: optimized files are active in the live driver package."
    Log "Backup retained at: $BackupDir"
    $script:exitCode = 0
}
catch {
    Log "FAILED: $($_.Exception.Message)"
    try {
        Log "--- Rollback ---"
        $svc = Get-Service Spooler -ErrorAction SilentlyContinue
        if ($svc -and $svc.Status -eq "Running") {
            Stop-Service Spooler -Force -ErrorAction SilentlyContinue
            Wait-Spooler -State "Stopped" -TimeoutSec 30
        }
        if ($patched -and (Test-Path $BackupDir)) {
            Copy-Item (Join-Path $BackupDir "amd64\hpdj_1200_v4.gpd") (Join-Path $LivePkg "amd64\hpdj_1200_v4.gpd") -Force
            Copy-Item (Join-Path $BackupDir "hpgid31v4-bidiUSB-CCB.js") (Join-Path $LivePkg "hpgid31v4-bidiUSB-CCB.js") -Force
            Copy-Item (Join-Path $BackupDir "hpgid31v4-bidiUSB-CCB.xml") (Join-Path $LivePkg "hpgid31v4-bidiUSB-CCB.xml") -Force
            Remove-Item (Join-Path $LivePkg "amd64\hpfime53_rs.dll") -Force -ErrorAction SilentlyContinue
            $oldEAP = $ErrorActionPreference
            $ErrorActionPreference = "Continue"
            & icacls $LivePkg /reset /t /c 2>&1 | Out-Null
            $ErrorActionPreference = $oldEAP
            Restore-PackageOwner -Path $LivePkg
            Log "Original files restored."
            foreach ($rel in @("amd64\hpdj_1200_v4.gpd", "amd64\hpfime53.dll", "hpgid31v4-bidiUSB-CCB.js", "hpgid31v4-bidiUSB-CCB.xml")) {
                $h1 = Get-Sha256 (Join-Path $LivePkg $rel)
                $h2 = Get-Sha256 (Join-Path $BackupDir $rel)
                if ($h1 -eq $h2) { Log "Rollback hash OK: $rel" } else { Log "ROLLBACK HASH MISMATCH: $rel" }
            }
        } else {
            Log "No patched files to roll back."
        }
    } catch {
        Log "ROLLBACK ERROR: $($_.Exception.Message)"
    }
    finally {
        try { Start-Service Spooler -ErrorAction SilentlyContinue; Wait-Spooler -State "Running" -TimeoutSec 30 } catch {}
    }
    $script:exitCode = 1
}
finally {
    # Clean up any test jobs, polling job, and ensure the spooler is running.
    try {
        if ($pollJob) { Stop-Job $pollJob -ErrorAction SilentlyContinue; Remove-Job $pollJob -Force -ErrorAction SilentlyContinue }
        if (Test-Path $stopFile) { Remove-Item $stopFile -Force -ErrorAction SilentlyContinue }
        $jobs = @(Get-PrintJob -PrinterName "HP DeskJet 1200 series" -ErrorAction SilentlyContinue | Where-Object { $_.DocumentName -like "HP1200 OPT*" })
        foreach ($j in $jobs) {
            try { Remove-PrintJob -PrinterName "HP DeskJet 1200 series" -Id $j.Id -ErrorAction SilentlyContinue } catch {}
        }
        $svc = Get-Service Spooler -ErrorAction SilentlyContinue
        if ($svc -and $svc.Status -ne "Running") { Start-Service Spooler -ErrorAction SilentlyContinue }
    } catch {}
    Log "Exit code: $script:exitCode"
    Log "Log file: $logFile"
}

exit $script:exitCode