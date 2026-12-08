param(
    [string]$LogPath = "C:\Users\76234\Desktop\test\install_logs\turbo_ocm_poll.log",
    [int]$TimeoutSec = 45,
    [string]$StopFile = ""
)

# Polls print-related host processes and records every loaded hpygiddrv31*
# module (proxy and original) with its full path. Requires elevation.
# ASCII-only, Windows PowerShell 5.1 compatible.

$ErrorActionPreference = "Continue"
$deadline = (Get-Date).AddSeconds($TimeoutSec)
$seen = @{}

function Note {
    param([string]$m)
    Add-Content -Path $LogPath -Value $m -Encoding UTF8
}

Note ("[{0}] poller started" -f (Get-Date -Format "HH:mm:ss.fff"))
while ((Get-Date) -lt $deadline) {
    if ($StopFile -and (Test-Path $StopFile)) { break }
    foreach ($pn in @("printfilterpipelinesvc", "spoolsv", "PrintIsolationHost", "splwow64")) {
        $procs = @(Get-Process -Name $pn -ErrorAction SilentlyContinue)
        foreach ($proc in $procs) {
            try {
                $mods = @($proc.Modules)
                foreach ($m in $mods) {
                    if ($m.ModuleName -match "hpygiddrv31") {
                        $key = ("{0}|{1}" -f $pn, $m.FileName)
                        if (-not $seen.ContainsKey($key)) {
                            $seen[$key] = $true
                            Note ("HIT {0} pid={1}: {2}" -f $pn, $proc.Id, $m.FileName)
                        }
                    }
                }
            } catch {
                Note ("[{0}] {1} pid={2}: module enum error: {3}" -f (Get-Date -Format "HH:mm:ss.fff"), $pn, $proc.Id, $_.Exception.Message)
            }
        }
    }
    Start-Sleep -Milliseconds 150
}
Note ("[{0}] poller finished; unique hits={1}" -f (Get-Date -Format "HH:mm:ss.fff"), $seen.Count)
exit 0