param(
    [string]$Repo = (Split-Path -Parent $PSScriptRoot),
    [string]$PackageDir = "",
    [string]$PrinterName = "HP DeskJet 1200 series",
    [string]$DriverName = "HP DJ 1200 series PCL-3",
    [switch]$SkipBaseline,
    [switch]$SkipModuleCheck
)

# Overwrite-installs the complete pure-Rust OCM (hpygiddrv31.dll) from the
# side-by-side package into the live HP DJ 1200 V4 DriverStore package.
#
# This does NOT require WDK Inf2Cat or a code-signing certificate, but it does
# modify the live DriverStore package. A full package backup is always created
# and the script automatically rolls back if the patched pipeline test fails.
#
# ASCII-only, Windows PowerShell 5.1 compatible. Requires Administrator.

$ErrorActionPreference = "Stop"
$ProgressPreference = "SilentlyContinue"

$stamp = Get-Date -Format "yyyyMMdd_HHmmss"
$logDir = Join-Path $Repo "install_logs"
New-Item -ItemType Directory -Path $logDir -Force | Out-Null
$logFile = Join-Path $logDir "install_complete_ocm_$stamp.log"
$script:exitCode = 1

if (-not $PackageDir) {
    $PackageDir = Join-Path $Repo "optimized_driver\hp1200_turbo_v4"
}

function Log {
    param([string]$Message)
    $line = "[{0}] {1}" -f (Get-Date -Format "HH:mm:ss"), $Message
    # File-only logging: Write-Host can block indefinitely if the elevated
    # console enters QuickEdit text-selection mode ("选择 ...").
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

function Normalize-Path {
    param([string]$Path)
    try { return [IO.Path]::GetFullPath($Path).ToLowerInvariant() } catch { return $Path.ToLowerInvariant() }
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

function Stop-PrintHosts {
    foreach ($pn in @("printfilterpipelinesvc", "PrintIsolationHost", "splwow64")) {
        Get-Process -Name $pn -ErrorAction SilentlyContinue | Stop-Process -Force -ErrorAction SilentlyContinue
    }
}

function Reset-PackageAcl {
    param([string]$Path)
    $oldEAP = $ErrorActionPreference
    $ErrorActionPreference = "Continue"
    & icacls $Path /reset /t /c 2>&1 | Out-Null
    $rc = $LASTEXITCODE
    $ErrorActionPreference = $oldEAP
    Log "ACL reset rc=$rc"
    Restore-PackageOwner -Path $Path
    Log ("Package owner after restore: " + (Get-Acl $Path).Owner)
}

function Invoke-PatchedPrint {
    param([string]$OutFile, [string]$JobName, [int]$TimeoutSec = 180)

    $testScript = Join-Path $Repo "scripts\test_turbo_queue.ps1"
    if (-not (Test-Path -LiteralPath $testScript)) {
        Fail "Missing print test script: $testScript"
    }
    if (Test-Path -LiteralPath $OutFile) { Remove-Item -LiteralPath $OutFile -Force }
    if (Test-Path -LiteralPath $pollOut) { Remove-Item -LiteralPath $pollOut -Force }

    $job = Start-Job -FilePath $testScript -ArgumentList @($PrinterName, $OutFile, $JobName)
    $deadline = (Get-Date).AddSeconds($TimeoutSec)
    while ($job.State -eq "Running" -and (Get-Date) -lt $deadline) {
        Poll-ModulesOnce
        Start-Sleep -Milliseconds 100
    }

    if ($job.State -eq "Running") {
        Stop-Job -Job $job -Force -ErrorAction SilentlyContinue
        Remove-Job -Job $job -Force -ErrorAction SilentlyContinue
        Fail "Patched print test timed out after $TimeoutSec seconds."
    }

    # A few final polls to catch a short-lived filter host.
    for ($i = 0; $i -lt 20; $i++) {
        Poll-ModulesOnce
        Start-Sleep -Milliseconds 50
    }

    $state = $job.State
    $jobErrors = @($job.ChildJobs[0].Error)
    $jobOutput = @(Receive-Job -Job $job -ErrorAction SilentlyContinue)
    Remove-Job -Job $job -Force -ErrorAction SilentlyContinue

    foreach ($line in $jobOutput) { Log ("PRINT: " + $line) }
    if ($state -ne "Completed") {
        Fail ("Print test job state=$state errors=" + (($jobErrors | Out-String).Trim()))
    }

    if (-not (Test-Path -LiteralPath $OutFile)) {
        Fail "Print test output file was not created: $OutFile"
    }
    $len = (Get-Item -LiteralPath $OutFile).Length
    if ($len -lt 1000) {
        Fail "Print test output too small ($len bytes): $OutFile"
    }
    $bytes = [IO.File]::ReadAllBytes($OutFile)
    $ascii = [Text.Encoding]::ASCII.GetString($bytes)
    if (-not $ascii.Contains("@PJL ENTER LANGUAGE=PCL3GUI")) {
        Fail "Print output does not contain '@PJL ENTER LANGUAGE=PCL3GUI'."
    }

    return [pscustomobject]@{
        Path = $OutFile
        Length = $len
        Sha256 = Get-Sha256 $OutFile
    }
}

$script:seenModules = @{}
$pollOut = Join-Path $logDir "modules_complete_ocm_$stamp.txt"

function Poll-ModulesOnce {
    foreach ($pn in @("printfilterpipelinesvc", "PrintIsolationHost", "spoolsv", "splwow64")) {
        $procs = @(Get-Process -Name $pn -ErrorAction SilentlyContinue)
        foreach ($proc in $procs) {
            try {
                $mods = @($proc.Modules)
                foreach ($m in $mods) {
                    if ($m.ModuleName -match "hpygiddrv31") {
                        $key = ("{0}|{1}|{2}" -f $pn, $proc.Id, $m.FileName)
                        if (-not $script:seenModules.ContainsKey($key)) {
                            $script:seenModules[$key] = $true
                            $line = ("HIT {0} pid={1} {2}" -f $pn, $proc.Id, $m.FileName)
                            Log $line
                            Add-Content -Path $pollOut -Value $line -Encoding UTF8
                        }
                    }
                }
            } catch {
                $msg = ("MODERR {0} pid={1}: {2}" -f $pn, $proc.Id, $_.Exception.Message)
                if (-not $script:seenModules.ContainsKey($msg)) {
                    $script:seenModules[$msg] = $true
                    Log $msg
                    Add-Content -Path $pollOut -Value $msg -Encoding UTF8
                }
            }
        }
    }
}

function Get-LiveOcmHits {
    param([string]$LiveDllPath)
    $norm = Normalize-Path $LiveDllPath
    $hits = @()
    if (-not (Test-Path -LiteralPath $pollOut)) { return $hits }
    foreach ($line in @(Get-Content -LiteralPath $pollOut -ErrorAction SilentlyContinue)) {
        if ($line -match '^HIT \S+ pid=\d+ (.+)$') {
            $path = $Matches[1].Trim()
            if ((Normalize-Path $path) -eq $norm) {
                $hits += $line
            }
        }
    }
    return $hits
}

# ---------------------------------------------------------------------------
# Entry point
# ---------------------------------------------------------------------------

if (-not (Test-Admin)) {
    Log "This script must be run as Administrator."
    exit 1
}

$ExpectedPkgName = "hpygid31_v4.inf_amd64_f2dde855107a5815"
$LivePkg = ""
$driver = Get-PrinterDriver -Name $DriverName -ErrorAction SilentlyContinue
if (-not $driver -or -not $driver.InfPath) {
    Fail "Printer driver '$DriverName' not found."
}
$LivePkg = Split-Path -Parent $driver.InfPath
$livePkgLeaf = Split-Path $LivePkg -Leaf

$srcDll = Join-Path $PackageDir "amd64\hpygiddrv31.dll"
$srcGpd = Join-Path $PackageDir "amd64\hpdj_1200_v4.gpd"
$srcJs  = Join-Path $PackageDir "hpgid31v4-bidiUSB-CCB.js"
$srcXml = Join-Path $PackageDir "hpgid31v4-bidiUSB-CCB.xml"
$liveDll = Join-Path $LivePkg "amd64\hpygiddrv31.dll"
$liveGpd = Join-Path $LivePkg "amd64\hpdj_1200_v4.gpd"
$liveJs  = Join-Path $LivePkg "hpgid31v4-bidiUSB-CCB.js"
$liveXml = Join-Path $LivePkg "hpgid31v4-bidiUSB-CCB.xml"
$liveRsDll = Join-Path $LivePkg "amd64\hpfime53_rs.dll"

Log "HP1200 complete Rust OCM overwrite install started."
Log "Repository: $Repo"
Log "Package: $PackageDir"
Log "Live package: $LivePkg"
Log ("Current user: " + [Security.Principal.WindowsIdentity]::GetCurrent().Name)

if (-not (Test-Path -LiteralPath (Join-Path $LivePkg "hpygid31_v4.inf"))) {
    Fail "Live package INF not found: $LivePkg"
}
if ($livePkgLeaf -ne $ExpectedPkgName) {
    Fail ("Unexpected printer driver package: {0}. Expected genuine package {1}." -f $LivePkg, $ExpectedPkgName)
}
foreach ($p in @($srcDll, $srcGpd, $srcJs, $srcXml)) {
    if (-not (Test-Path -LiteralPath $p)) { Fail "Missing package file: $p" }
}
foreach ($p in @($liveDll, $liveGpd, $liveJs, $liveXml)) {
    if (-not (Test-Path -LiteralPath $p)) { Fail "Missing live driver file: $p" }
}

$printer = Get-Printer -Name $PrinterName -ErrorAction SilentlyContinue
if (-not $printer) { Fail "Printer '$PrinterName' not found." }
if ($printer.DriverName -ne $DriverName) {
    Fail ("Printer '{0}' uses driver '{1}', expected '{2}'." -f $PrinterName, $printer.DriverName, $DriverName)
}

$releaseDll = Join-Path $Repo "hp1200_rust_driver\target\release\hpygiddrv31_rs.dll"
$srcDllHash = Get-Sha256 $srcDll
$liveDllHashOld = Get-Sha256 $liveDll
Log ("Source Rust OCM: {0} bytes SHA256={1}" -f (Get-Item $srcDll).Length, $srcDllHash)
Log ("Live OCM before: {0} bytes SHA256={1}" -f (Get-Item $liveDll).Length, $liveDllHashOld)
if (Test-Path -LiteralPath $releaseDll) {
    $relHash = Get-Sha256 $releaseDll
    Log ("Release Rust OCM: {0} bytes SHA256={1}" -f (Get-Item $releaseDll).Length, $relHash)
    if ($relHash -ne $srcDllHash) {
        Fail "Package hpygiddrv31.dll does not match the latest release build. Rebuild the side-by-side package first."
    }
}

$baselineFile = Join-Path $logDir "baseline_complete_ocm_$stamp.pcl3"
$afterFile = Join-Path $logDir "after_complete_ocm_$stamp.pcl3"
$BackupDir = Join-Path $Repo "install_backup_${stamp}_pre_complete_ocm"
$patched = $false

try {
    if (-not $SkipBaseline) {
        Log "--- Baseline pipeline test (current driver, print to file) ---"
        $baselineTestScript = Join-Path $Repo "scripts\test_turbo_queue.ps1"
        if (-not (Test-Path -LiteralPath $baselineTestScript)) { Fail "Missing print test script: $baselineTestScript" }
        if (Test-Path -LiteralPath $baselineFile) { Remove-Item -LiteralPath $baselineFile -Force }
        $baselineJobName = "HP1200 CPL Baseline $stamp"
        $bjob = Start-Job -FilePath $baselineTestScript -ArgumentList @($PrinterName, $baselineFile, $baselineJobName)
        $bdone = $bjob | Wait-Job -Timeout 150
        if (-not $bdone) {
            Stop-Job -Job $bjob -Force -ErrorAction SilentlyContinue
            Remove-Job -Job $bjob -Force -ErrorAction SilentlyContinue
            Fail "Baseline print test timed out."
        }
        $bstate = $bjob.State
        $berr = @($bjob.ChildJobs[0].Error)
        $bout = @(Receive-Job -Job $bjob -ErrorAction SilentlyContinue)
        Remove-Job -Job $bjob -Force -ErrorAction SilentlyContinue
        foreach ($line in $bout) { Log ("BASELINE: " + $line) }
        if ($bstate -ne "Completed") {
            Fail ("Baseline print test failed: state=$bstate errors=" + (($berr | Out-String).Trim()))
        }
        if (-not (Test-Path -LiteralPath $baselineFile)) { Fail "Baseline output missing." }
        $blen = (Get-Item -LiteralPath $baselineFile).Length
        if ($blen -lt 1000) { Fail "Baseline output too small ($blen bytes)." }
        Log ("Baseline OK: {0} bytes SHA256={1}" -f $blen, (Get-Sha256 $baselineFile))
    } else {
        Log "Baseline test skipped by request."
    }

    Log "--- Backup live driver package ---"
    New-Item -ItemType Directory -Path $BackupDir -Force | Out-Null
    Copy-Item -Path (Join-Path $LivePkg '*') -Destination $BackupDir -Recurse -Force
    $backupCount = @(Get-ChildItem -LiteralPath $BackupDir -Recurse -File).Count
    Log ("Backup created: {0} ({1} files)" -f $BackupDir, $backupCount)
    if ($backupCount -lt 30) { Fail "Backup incomplete: only $backupCount files." }

    $keyFiles = @(
        "amd64\hpygiddrv31.dll",
        "amd64\hpdj_1200_v4.gpd",
        "hpgid31v4-bidiUSB-CCB.js",
        "hpgid31v4-bidiUSB-CCB.xml",
        "amd64\hpfime53.dll",
        "hpygid31_v4.inf",
        "hpygid31_v4.cat"
    )
    foreach ($rel in $keyFiles) {
        $liveHash = Get-Sha256 (Join-Path $LivePkg $rel)
        $bakHash = Get-Sha256 (Join-Path $BackupDir $rel)
        if (-not $liveHash -or $liveHash -ne $bakHash) { Fail "Backup hash mismatch: $rel" }
    }
    if (Test-Path -LiteralPath $liveRsDll) {
        $rsHash = Get-Sha256 $liveRsDll
        $rsBak = Get-Sha256 (Join-Path $BackupDir "amd64\hpfime53_rs.dll")
        if ($rsHash -ne $rsBak) { Fail "Backup hash mismatch: amd64\hpfime53_rs.dll" }
    }
    Log "Backup hash verification passed."

    $info = @(
        "timestamp=$stamp",
        "live_package=$LivePkg",
        "backup_dir=$BackupDir",
        "printer=$PrinterName",
        "driver=$DriverName",
        "port=$($printer.PortName)",
        "source_dll_sha256=$srcDllHash",
        "live_dll_before_sha256=$liveDllHashOld",
        "source_gpd_sha256=$(Get-Sha256 $srcGpd)",
        "source_js_sha256=$(Get-Sha256 $srcJs)",
        "source_xml_sha256=$(Get-Sha256 $srcXml)"
    )
    Set-Content -Path (Join-Path $BackupDir "install_info.txt") -Value $info -Encoding ASCII

    Log "--- Patching live driver package ---"
    $spoolerWasRunning = ((Get-Service Spooler).Status -eq "Running")
    if ($spoolerWasRunning) { Stop-Service Spooler -Force }
    Wait-Spooler -State "Stopped"
    Stop-PrintHosts
    Start-Sleep -Milliseconds 500

    $patched = $true
    & takeown /f $LivePkg /r /d Y 2>&1 | Out-Null
    if ($LASTEXITCODE -ne 0) { Fail "takeown failed with exit code $LASTEXITCODE." }
    & icacls $LivePkg /grant "*S-1-5-32-544:(OI)(CI)F" /t /c 2>&1 | Out-Null
    if ($LASTEXITCODE -ne 0) { Fail "icacls grant failed with exit code $LASTEXITCODE." }

    Copy-Item -LiteralPath $srcDll -Destination $liveDll -Force
    Copy-Item -LiteralPath $srcGpd -Destination $liveGpd -Force
    Copy-Item -LiteralPath $srcJs -Destination $liveJs -Force
    Copy-Item -LiteralPath $srcXml -Destination $liveXml -Force
    if (Test-Path -LiteralPath $liveRsDll) {
        Remove-Item -LiteralPath $liveRsDll -Force
        Log "Removed obsolete hpfime53_rs.dll from the live package."
    }
    Log "Complete Rust OCM and optimized GPD/Bidi files copied."

    Reset-PackageAcl -Path $LivePkg

    $checks = @(
        @{ Live = $liveDll; Src = $srcDll; Name = "amd64\hpygiddrv31.dll" },
        @{ Live = $liveGpd; Src = $srcGpd; Name = "amd64\hpdj_1200_v4.gpd" },
        @{ Live = $liveJs;  Src = $srcJs;  Name = "hpgid31v4-bidiUSB-CCB.js" },
        @{ Live = $liveXml; Src = $srcXml; Name = "hpgid31v4-bidiUSB-CCB.xml" }
    )
    foreach ($c in $checks) {
        $h1 = Get-Sha256 $c.Live
        $h2 = Get-Sha256 $c.Src
        if ($h1 -ne $h2) { Fail "Installed hash mismatch: $($c.Name)" }
        Log ("Hash OK: {0} {1}" -f $c.Name, $h1)
    }
    $origNow = Get-Sha256 (Join-Path $LivePkg "amd64\hpfime53.dll")
    $origBak = Get-Sha256 (Join-Path $BackupDir "amd64\hpfime53.dll")
    if ($origNow -ne $origBak) { Fail "Original hpfime53.dll was modified unexpectedly." }
    Log "Original hpfime53.dll preserved."

    Start-Service Spooler
    Wait-Spooler -State "Running"
    Log "Spooler restarted."

    Log "--- Patched pipeline test (complete Rust OCM, print to file) ---"
    $after = Invoke-PatchedPrint -OutFile $afterFile -JobName "HP1200 CPL After $stamp"

    $hits = @(Get-LiveOcmHits -LiveDllPath $liveDll)
    if ($hits.Count -gt 0) {
        foreach ($h in $hits) { Log ("LIVE OCM HIT: " + $h) }
    } else {
        if ($SkipModuleCheck) {
            Log "WARNING: live Rust OCM module was not observed (module check skipped by request)."
        } else {
            Fail "The live Rust OCM module was not observed in the V4 filter host. Output exists but module activation is unconfirmed."
        }
    }

    try {
        $since = (Get-Date).AddMinutes(-3)
        $events = Get-WinEvent -FilterHashtable @{ LogName = "Microsoft-Windows-PrintService/Operational"; StartTime = $since } -ErrorAction SilentlyContinue | Select-Object -First 15
        foreach ($ev in $events) {
            Log ("PrintService event {0} {1}: {2}" -f $ev.Id, $ev.LevelDisplayName, ($ev.Message -replace "`r?`n", " "))
        }
    } catch {}

    Log ("After output: {0} bytes SHA256={1}" -f $after.Length, $after.Sha256)
    Log "INSTALL SUCCESS: complete pure-Rust OCM is active in the live HP DJ 1200 package."
    Log "Backup retained at: $BackupDir"
    $script:exitCode = 0
}
catch {
    Log "FAILED: $($_.Exception.Message)"
    try {
        if ($patched) {
            Log "--- Rollback ---"
            $svc = Get-Service Spooler -ErrorAction SilentlyContinue
            if ($svc -and $svc.Status -eq "Running") {
                Stop-Service Spooler -Force -ErrorAction SilentlyContinue
                Wait-Spooler -State "Stopped" -TimeoutSec 30
            }
            Stop-PrintHosts
            Start-Sleep -Milliseconds 500

            # The successful patch path reset the package ACL to inherited
            # (Administrators read-only). Re-take ownership before restoring.
            & takeown /f $LivePkg /r /d Y 2>&1 | Out-Null
            if ($LASTEXITCODE -ne 0) { Log "Rollback takeown failed with exit code $LASTEXITCODE." }
            & icacls $LivePkg /grant "*S-1-5-32-544:(OI)(CI)F" /t /c 2>&1 | Out-Null
            if ($LASTEXITCODE -ne 0) { Log "Rollback icacls grant failed with exit code $LASTEXITCODE." }

            $restore = @(
                @{ Rel = "amd64\hpygiddrv31.dll"; Required = $true },
                @{ Rel = "amd64\hpdj_1200_v4.gpd"; Required = $true },
                @{ Rel = "hpgid31v4-bidiUSB-CCB.js"; Required = $true },
                @{ Rel = "hpgid31v4-bidiUSB-CCB.xml"; Required = $true },
                @{ Rel = "amd64\hpfime53_rs.dll"; Required = $false }
            )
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
                    Log ("MISSING BACKUP: " + $r.Rel)
                }
            }

            Reset-PackageAcl -Path $LivePkg

            foreach ($r in $restore) {
                $bak = Join-Path $BackupDir $r.Rel
                $live = Join-Path $LivePkg $r.Rel
                if (Test-Path -LiteralPath $bak) {
                    $h1 = Get-Sha256 $live
                    $h2 = Get-Sha256 $bak
                    if ($h1 -eq $h2) { Log ("Rollback hash OK: " + $r.Rel) }
                    else { Log ("ROLLBACK HASH MISMATCH: " + $r.Rel) }
                }
            }
            Log "Original files restored."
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