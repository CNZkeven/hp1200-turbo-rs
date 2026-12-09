param(
    [string]$QueueName = "HP DeskJet 1200 series",
    [string]$OutFile = "",
    [int]$Dpi = 1200,
    [ValidateSet("Color","Grayscale","Monochrome")][string]$Mode = "Monochrome",
    [string]$PaperSize = "",
    [string]$JobName = ""
)

# Prints a per-job DEVMODE-controlled test page to a file (no paper) and parses
# the resulting PCL3GUI stream to prove which DPI / color path the driver used.
# ASCII-only, Windows PowerShell 5.1 compatible. No admin required.

$ErrorActionPreference = "Stop"
$stamp = Get-Date -Format "yyyyMMdd_HHmmss"
if (-not $OutFile) { $OutFile = Join-Path $env:TEMP ("hp1200_${Mode}_${Dpi}_$stamp.pcl3") }
if (-not $JobName) { $JobName = "HP1200 $Mode $Dpi $stamp" }

$printer = Get-Printer -Name $QueueName -ErrorAction Stop
Write-Output ("Queue: " + $printer.Name + " | Driver: " + $printer.DriverName + " | Port: " + $printer.PortName)
Write-Output ("Request: Mode=$Mode Dpi=$Dpi")
if (Test-Path $OutFile) { Remove-Item $OutFile -Force }

Add-Type -AssemblyName System.Drawing
$script:testJobName = $JobName
$doc = New-Object System.Drawing.Printing.PrintDocument
$doc.PrinterSettings.PrinterName = $QueueName
$doc.PrinterSettings.PrintToFile = $true
$doc.PrinterSettings.PrintFileName = $OutFile
$doc.DocumentName = $JobName
$doc.PrintController = New-Object System.Drawing.Printing.StandardPrintController

# Per-job DEVMODE: color flag + resolution (does NOT change queue defaults)
$doc.DefaultPageSettings.Color = ($Mode -eq "Color")
$res = New-Object System.Drawing.Printing.PrinterResolution
$res.Kind = [System.Drawing.Printing.PrinterResolutionKind]::Custom
$res.X = $Dpi
$res.Y = $Dpi
$doc.DefaultPageSettings.PrinterResolution = $res

# Optional per-job paper size (Letter / Legal / A5 ...); empty keeps queue default (A4).
if ($PaperSize) {
    $ps = $doc.PrinterSettings.PaperSizes | Where-Object { $_.PaperName -like "*$PaperSize*" } | Select-Object -First 1
    if ($ps) {
        $doc.DefaultPageSettings.PaperSize = $ps
        Write-Output ("PaperSize: " + $ps.PaperName + " (" + $ps.Width + "x" + $ps.Height + " hundredths-inch)")
    } else {
        Write-Output ("PaperSize '" + $PaperSize + "' not found; using queue default")
    }
}

$doc.add_PrintPage({
    param($sender, $e)
    $g = $e.Graphics
    $g.Clear([System.Drawing.Color]::White)
    $black = [System.Drawing.Brushes]::Black
    $fTitle = New-Object System.Drawing.Font("Arial", 28, [System.Drawing.FontStyle]::Bold)
    $fBody  = New-Object System.Drawing.Font("Arial", 12)
    $g.DrawString("HP1200 GRAYSCALE/1200 DPI TEST", $fTitle, $black, 40, 40)
    $g.DrawString($script:testJobName, $fBody, $black, 40, 100)
    # black text block (pure K path)
    for ($i = 0; $i -lt 12; $i++) {
        $g.DrawString("The quick brown fox jumps over the lazy dog 0123456789 line $i", $fBody, $black, 40, (150 + $i * 22))
    }
    # gray ramp bars (halftone path for grayscale composite)
    for ($b = 0; $b -lt 8; $b++) {
        $v = [int](255 - $b * 32)
        $br = New-Object System.Drawing.SolidBrush([System.Drawing.Color]::FromArgb($v, $v, $v))
        $g.FillRectangle($br, (40 + $b * 90), 460, 80, 120)
        $br.Dispose()
    }
    $fTitle.Dispose(); $fBody.Dispose()
    $e.HasMorePages = $false
})

Write-Output ("Submitting: " + $JobName)
$doc.Print()
$doc.Dispose()

$deadline = (Get-Date).AddSeconds(120)
$stable = 0; $lastLen = -1; $jobErrored = $false
while ((Get-Date) -lt $deadline) {
    $jobs = @(Get-PrintJob -PrinterName $QueueName -ErrorAction SilentlyContinue | Where-Object { $_.DocumentName -like "$JobName*" })
    $bad = @($jobs | Where-Object { $_.JobStatus -match "Error|Offline|Blocked|PaperOut|UserIntervention" })
    if ($bad.Count -gt 0) {
        $jobErrored = $true
        Write-Output ("JOB ERROR STATE: " + ($bad | ForEach-Object { $_.JobStatus }) -join ",")
        foreach ($j in $bad) { try { Remove-PrintJob -PrinterName $QueueName -Id $j.Id -ErrorAction SilentlyContinue } catch {} }
        break
    }
    if (Test-Path $OutFile) {
        $len = (Get-Item $OutFile).Length
        if ($len -gt 0 -and $len -eq $lastLen) { $stable++; if ($stable -ge 3) { break } } else { $stable = 0 }
        $lastLen = $len
    }
    if ($jobs.Count -eq 0 -and (Test-Path $OutFile)) { break }
    Start-Sleep -Milliseconds 500
}

if (-not (Test-Path $OutFile)) { Write-Output "RESULT: NO OUTPUT FILE CREATED"; exit 2 }
$len = (Get-Item $OutFile).Length
$bytes = [IO.File]::ReadAllBytes($OutFile)
$ascii = [Text.Encoding]::ASCII.GetString($bytes)
Write-Output ("Output: " + $OutFile)
Write-Output ("Size: " + $len + " bytes")
Write-Output ("JobErrored: " + $jobErrored)

# Parse PCL3GUI / PJL evidence
$hasPcl3 = $ascii.Contains("@PJL ENTER LANGUAGE=PCL3GUI")
Write-Output ("PCL3GUI header: " + $hasPcl3)
$pjl = [regex]::Matches($ascii, "@PJL[^\x1b]*") | ForEach-Object { $_.Value.Trim() } | Select-Object -First 12
Write-Output "--- PJL lines ---"; $pjl | ForEach-Object { Write-Output ("  " + $_) }
$uDpi = [regex]::Match($ascii, "\x1b&u(\d+)D"); if ($uDpi.Success) { Write-Output ("Declared unit DPI (ESC&u): " + $uDpi.Groups[1].Value) }
$tRes = [regex]::Match($ascii, "\x1b\*t(\d+)R"); if ($tRes.Success) { Write-Output ("Declared resolution (ESC*t): " + $tRes.Groups[1].Value) }
$crd = [regex]::Matches($ascii, "\x1b\*g(\d+)W") | ForEach-Object { $_.Groups[1].Value } | Select-Object -Unique
Write-Output ("CRD sizes (ESC*g N W): " + ($crd -join ",") + "   [20=dual-plane color, 12=single-black mono]")
$vCount = ([regex]::Matches($ascii, "\x1b\*b\d+V")).Count
$wCount = ([regex]::Matches($ascii, "\x1b\*b\d+W")).Count
$yCount = ([regex]::Matches($ascii, "\x1b\*b\d+Y")).Count
Write-Output ("Row cmds: K-dual(V)=" + $vCount + "  W=" + $wCount + "  Y-skip=" + $yCount)
$rS = [regex]::Match($ascii, "\x1b\*r(\d+)S"); if ($rS.Success) { Write-Output ("Raster width (ESC*r S): " + $rS.Groups[1].Value) }
$lA = [regex]::Match($ascii, "\x1b&l(\d+)A"); if ($lA.Success) { Write-Output ("Paper-size cmd (ESC&l A): " + $lA.Groups[1].Value + "   [26=A4,2=Letter,3=Legal,25=A5]") }

if ($jobErrored) { Write-Output "RESULT: JOB ERROR (driver/pipeline rejected the job)"; exit 3 }
if ($len -lt 1000) { Write-Output "RESULT: OUTPUT TOO SMALL (likely Query gate abort / E_FAIL)"; exit 4 }
if (-not $hasPcl3) { Write-Output "RESULT: NOT PCL3GUI"; exit 5 }
Write-Output "RESULT: OUTPUT PRODUCED (inspect DPI/CRD above to confirm path)"
exit 0