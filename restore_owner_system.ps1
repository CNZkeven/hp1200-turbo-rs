$pkg = "C:\Windows\System32\DriverStore\FileRepository\hpygid31_v4.inf_amd64_f2dde855107a5815"
$logDir = "C:\Users\76234\Desktop\test\install_logs"
New-Item -ItemType Directory -Path $logDir -Force | Out-Null
$log = Join-Path $logDir ("owner_" + (Get-Date -Format "yyyyMMdd_HHmmss") + ".log")
function L {
    param([string]$m)
    $line = "[{0}] {1}" -f (Get-Date -Format "HH:mm:ss"), $m
    Write-Host $line
    Add-Content -Path $log -Value $line -Encoding UTF8
}

Add-Type -TypeDefinition @"
using System;
using System.Runtime.InteropServices;
public static class TokenPriv {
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

$okRestore = [TokenPriv]::Enable("SeRestorePrivilege")
$okTake = [TokenPriv]::Enable("SeTakeOwnershipPrivilege")
L "SeRestorePrivilege enabled=$okRestore; SeTakeOwnershipPrivilege enabled=$okTake"

$system = New-Object System.Security.Principal.NTAccount("NT AUTHORITY\SYSTEM")
$items = @()
$items += Get-Item -LiteralPath $pkg -Force
$items += Get-ChildItem -LiteralPath $pkg -Recurse -Force
$success = 0
$failed = 0
foreach ($item in $items) {
    try {
        $acl = Get-Acl -LiteralPath $item.FullName
        $acl.SetOwner($system)
        Set-Acl -LiteralPath $item.FullName -AclObject $acl
        $success++
    } catch {
        $failed++
        L ("FAILED owner set: {0} -> {1}" -f $item.FullName, $_.Exception.Message)
    }
}
L "Owner set results: success=$success failed=$failed total=$($items.Count)"
$rootAcl = Get-Acl -LiteralPath $pkg
L ("Root owner now: " + $rootAcl.Owner)
$rs = Join-Path $pkg "amd64\hpfime53_rs.dll"
if (Test-Path $rs) { L ("rs dll owner: " + (Get-Acl -LiteralPath $rs).Owner) }
L "Done."
exit 0