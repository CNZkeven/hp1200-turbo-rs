param(
    [Parameter(Mandatory=$true)]
    [ValidateSet('Setup','Cleanup')]
    [string]$Mode
)

# ASCII-only helper: configures or removes WER LocalDumps for
# printfilterpipelinesvc.exe. Requires Administrator. Results are written to
# install_logs\wer_localdumps_<mode>_<stamp>.txt so the calling (non-elevated)
# session can read them. Windows PowerShell 5.1 compatible.

$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent $PSScriptRoot
$logDir = Join-Path $repo 'install_logs'
New-Item -ItemType Directory -Path $logDir -Force | Out-Null
$stamp = Get-Date -Format 'yyyyMMdd_HHmmss'
$logFile = Join-Path $logDir ("wer_localdumps_{0}_{1}.txt" -f $Mode.ToLowerInvariant(), $stamp)

function Log {
    param([string]$Message)
    $line = "[{0}] {1}" -f (Get-Date -Format 'HH:mm:ss'), $Message
    Add-Content -Path $logFile -Value $line -Encoding UTF8
    Write-Host $line
}

$id = [Security.Principal.WindowsIdentity]::GetCurrent()
$isAdmin = (New-Object Security.Principal.WindowsPrincipal($id)).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
Log "Mode=$Mode User=$($id.Name) IsAdmin=$isAdmin"
if (-not $isAdmin) { Log 'ERROR: must run elevated'; exit 1 }

$dumpDir = 'C:\ProgramData\HP1200CrashDumps'
$key = 'HKLM:\SOFTWARE\Microsoft\Windows\Windows Error Reporting\LocalDumps\printfilterpipelinesvc.exe'

try {
    if ($Mode -eq 'Setup') {
        New-Item -ItemType Directory -Path $dumpDir -Force | Out-Null
        Log "Dump folder ready: $dumpDir"
        # Grant Everyone full control so the crashing host can write the dump
        # regardless of its service identity (SID form avoids locale issues).
        $aclOut = & icacls $dumpDir /grant '*S-1-1-0:(OI)(CI)F' 2>&1
        Log ("icacls rc={0}: {1}" -f $LASTEXITCODE, (($aclOut | Out-String).Trim()))
        if ($LASTEXITCODE -ne 0) { throw "icacls grant failed rc=$LASTEXITCODE" }

        New-Item -Path $key -Force | Out-Null
        New-ItemProperty -Path $key -Name 'DumpFolder' -Value $dumpDir -PropertyType ExpandString -Force | Out-Null
        New-ItemProperty -Path $key -Name 'DumpType' -Value 2 -PropertyType DWord -Force | Out-Null
        New-ItemProperty -Path $key -Name 'DumpCount' -Value 10 -PropertyType DWord -Force | Out-Null
        $vals = Get-ItemProperty -Path $key
        Log ("DumpFolder={0} DumpType={1} DumpCount={2}" -f $vals.DumpFolder, $vals.DumpType, $vals.DumpCount)
        try {
            $wer = Get-ItemProperty 'HKLM:\SOFTWARE\Microsoft\Windows\Windows Error Reporting' -ErrorAction Stop
            Log ("WER Disabled={0} DontShowUI={1}" -f $wer.Disabled, $wer.DontShowUI)
        } catch { Log 'WER root key not readable' }
        Log 'SETUP OK'
        exit 0
    } else {
        if (Test-Path $key) {
            Remove-Item -Path $key -Recurse -Force
            Log 'LocalDumps key removed'
        } else {
            Log 'LocalDumps key already absent'
        }
        Log ("Key still exists: {0}" -f (Test-Path $key))
        Log ("Dump folder kept: {0}" -f (Test-Path $dumpDir))
        if (Test-Path $dumpDir) {
            Get-ChildItem $dumpDir -File | ForEach-Object { Log ("dump: {0} {1} bytes" -f $_.Name, $_.Length) }
        }
        Log 'CLEANUP OK'
        exit 0
    }
} catch {
    Log ("ERROR: " + $_.Exception.Message)
    exit 1
}