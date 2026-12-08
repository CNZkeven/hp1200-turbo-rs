$logDir = "C:\Users\76234\Desktop\test\install_logs"
New-Item -ItemType Directory -Path $logDir -Force | Out-Null
$log = Join-Path $logDir ("modules_now_" + (Get-Date -Format "yyyyMMdd_HHmmss") + ".log")
function L { param([string]$m) Add-Content -Path $log -Value $m -Encoding UTF8 }
L ("Query time: " + (Get-Date -Format "yyyy-MM-dd HH:mm:ss"))
foreach ($pn in @("printfilterpipelinesvc", "spoolsv", "PrintIsolationHost", "splwow64")) {
    $procs = @(Get-Process -Name $pn -ErrorAction SilentlyContinue)
    if ($procs.Count -eq 0) { L "${pn}: not running"; continue }
    foreach ($p in $procs) {
        L ("=== {0} pid={1} ===" -f $pn, $p.Id)
        try {
            $mods = @($p.Modules)
            L ("module count: " + $mods.Count)
            $hits = @($mods | Where-Object { $_.ModuleName -match "hpfime|hp1200|hpbxpsv|hpygiddrv|hpgid" })
            if ($hits.Count -eq 0) { L "no HP filter modules found" }
            foreach ($h in $hits) { L ("MODULE {0} -> {1}" -f $h.ModuleName, $h.FileName) }
        } catch {
            L ("module enum error: " + $_.Exception.Message)
        }
    }
}
L "Done."
exit 0