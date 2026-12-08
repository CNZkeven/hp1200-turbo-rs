$ErrorActionPreference = "Stop"
$dll = "C:\Users\76234\Desktop\test\optimized_driver\hp1200_turbo_v4\amd64\hpygiddrv31.dll"

Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
public delegate int DllCanUnloadNowFn();
public static class HpNative {
    [DllImport("kernel32", CharSet=CharSet.Unicode, SetLastError=true)]
    public static extern IntPtr LoadLibraryW(string path);
    [DllImport("kernel32", CharSet=CharSet.Ansi, SetLastError=true)]
    public static extern IntPtr GetProcAddress(IntPtr h, string name);
    [DllImport("kernel32", SetLastError=true)]
    public static extern bool FreeLibrary(IntPtr h);
}
'@

$h = [HpNative]::LoadLibraryW($dll)
if ($h -eq [IntPtr]::Zero) {
    Write-Output ("LoadLibraryW FAILED: " + [Runtime.InteropServices.Marshal]::GetLastWin32Error())
    exit 1
}
Write-Output ("LoadLibraryW OK: 0x{0:X}" -f $h.ToInt64())

foreach ($n in @("DllCanUnloadNow", "DllMain", "DrvPopulateFilterServices", "ImoDeinitialize", "ImoInitialize", "ImoInitializeEx")) {
    $p = [HpNative]::GetProcAddress($h, $n)
    if ($p -eq [IntPtr]::Zero) {
        Write-Output ("{0,-32} MISSING" -f $n)
    } else {
        Write-Output ("{0,-32} 0x{1:X}" -f $n, $p.ToInt64())
    }
}

$p = [HpNative]::GetProcAddress($h, "DllCanUnloadNow")
if ($p -ne [IntPtr]::Zero) {
    $del = [Runtime.InteropServices.Marshal]::GetDelegateForFunctionPointer($p, [DllCanUnloadNowFn])
    try {
        $rc = $del.Invoke()
        Write-Output ("DllCanUnloadNow() = " + $rc)
    } catch {
        Write-Output ("DllCanUnloadNow call failed: " + $_.Exception.Message)
    }
}

Write-Output "=== loaded modules ==="
Get-Process -Id $PID | ForEach-Object {
    $_.Modules | Where-Object { $_.ModuleName -match 'hpygiddrv31' } | Select-Object ModuleName, FileName | Format-Table -AutoSize
}

[HpNative]::FreeLibrary($h) | Out-Null
Write-Output "Done."