param(
    [string]$LogPath = "C:\Users\76234\Desktop\test\install_logs\module_poll.log",
    [int]$TimeoutSec = 60
)

$ErrorActionPreference = "Continue"
$deadline = (Get-Date).AddSeconds($TimeoutSec)
$found = $false

function Note {
    param([string]$m)
    Add-Content -Path $LogPath -Value $m -Encoding UTF8
}

Note ("[{0}] poller started" -f (Get-Date -Format "HH:mm:ss.fff"))
while ((Get-Date) -lt $deadline -and -not $found) {
    foreach ($pn in @("printfilterpipelinesvc", "spoolsv", "PrintIsolationHost", "splwow64")) {
        $procs = @(Get-Process -Name $pn -ErrorAction SilentlyContinue)
        if ($procs.Count -eq 0) {
            Note ("[{0}] {1}: not running" -f (Get-Date -Format "HH:mm:ss.fff"), $pn)
            continue
        }
        foreach ($proc in $procs) {
            try {
                $mods = @($proc.Modules)
                Note ("[{0}] {1} pid={2}: {3} modules" -f (Get-Date -Format "HH:mm:ss.fff"), $pn, $proc.Id, $mods.Count)
                $hits = @($mods | Where-Object { $_.ModuleName -match "hpfime53|hp1200" })
                if ($hits.Count -gt 0) {
                    foreach ($h in $hits) {
                        Note ("HIT {0} pid={1}: {2}" -f $pn, $proc.Id, $h.FileName)
                    }
                    $found = $true
                }
            } catch {
                Note ("[{0}] {1} pid={2}: module enum error: {3}" -f (Get-Date -Format "HH:mm:ss.fff"), $pn, $proc.Id, $_.Exception.Message)
            }
        }
    }
    if (-not $found) { Start-Sleep -Milliseconds 150 }
}
Note ("[{0}] poller finished found={1}" -f (Get-Date -Format "HH:mm:ss.fff"), $found)
exit 0