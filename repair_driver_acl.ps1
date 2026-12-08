$pkg = "C:\Windows\System32\DriverStore\FileRepository\hpygid31_v4.inf_amd64_f2dde855107a5815"
$logDir = "C:\Users\76234\Desktop\test\install_logs"
New-Item -ItemType Directory -Path $logDir -Force | Out-Null
$log = Join-Path $logDir ("repair_acl_" + (Get-Date -Format "yyyyMMdd_HHmmss") + ".log")
function L {
    param([string]$m)
    $line = "[{0}] {1}" -f (Get-Date -Format "HH:mm:ss"), $m
    Write-Host $line
    Add-Content -Path $log -Value $line -Encoding UTF8
}
$old = $ErrorActionPreference
$ErrorActionPreference = "Continue"
L "Resetting package DACL to inherited defaults..."
& icacls $pkg /reset /t /c 2>&1 | ForEach-Object { L $_ }
$rc1 = $LASTEXITCODE
L "Setting owner back to NT AUTHORITY\SYSTEM..."
& icacls $pkg /setowner "NT AUTHORITY\SYSTEM" /t /c 2>&1 | ForEach-Object { L $_ }
$rc2 = $LASTEXITCODE
$ErrorActionPreference = $old
$acl = Get-Acl $pkg
L "reset_rc=$rc1 setowner_rc=$rc2 owner=$($acl.Owner)"
$acl.Access | ForEach-Object { L ("ACE: {0} | {1} | inherited={2}" -f $_.IdentityReference, $_.FileSystemRights, $_.IsInherited) }
L "Done."
exit 0