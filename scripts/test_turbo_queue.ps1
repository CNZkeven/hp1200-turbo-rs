param(
    [string]$QueueName = "HP DeskJet 1200 Turbo (Rust)",
    [string]$OutFile = "",
    [string]$JobName = ""
)

# Prints a color test page to a file through the selected queue (no paper).
# ASCII-only, Windows PowerShell 5.1 compatible. No admin required.

$ErrorActionPreference = "Stop"
$stamp = Get-Date -Format "yyyyMMdd_HHmmss"
if (-not $OutFile) {
    $OutFile = Join-Path $env:TEMP ("hp1200_queue_test_$stamp.pcl3")
}
if (-not $JobName) {
    $JobName = "HP1200 Queue Test $stamp"
}

$printer = Get-Printer -Name $QueueName -ErrorAction Stop
Write-Output ("Queue: " + $printer.Name + " | Driver: " + $printer.DriverName + " | Port: " + $printer.PortName)
if (Test-Path $OutFile) { Remove-Item $OutFile -Force }

Add-Type -AssemblyName System.Drawing
$script:testJobName = $JobName
$doc = New-Object System.Drawing.Printing.PrintDocument
$doc.PrinterSettings.PrinterName = $QueueName
$doc.PrinterSettings.PrintToFile = $true
$doc.PrinterSettings.PrintFileName = $OutFile
$doc.DocumentName = $JobName
$doc.PrintController = New-Object System.Drawing.Printing.StandardPrintController

$doc.add_PrintPage({
    param($sender, $e)
    $w = 1200
    $h = 1500
    $bmp = New-Object System.Drawing.Bitmap($w, $h)
    $g = [System.Drawing.Graphics]::FromImage($bmp)
    $rect = New-Object System.Drawing.Rectangle(0, 0, $w, $h)
    $bg = New-Object System.Drawing.Drawing2D.LinearGradientBrush($rect, [System.Drawing.Color]::FromArgb(255, 10, 90, 220), [System.Drawing.Color]::FromArgb(255, 250, 190, 20), 35.0)
    $g.FillRectangle($bg, $rect)
    $accent = New-Object System.Drawing.Drawing2D.LinearGradientBrush($rect, [System.Drawing.Color]::FromArgb(110, 255, 0, 0), [System.Drawing.Color]::FromArgb(110, 0, 255, 0), 125.0)
    $g.FillRectangle($accent, $rect)
    $font = New-Object System.Drawing.Font("Arial", 34, [System.Drawing.FontStyle]::Bold)
    $font2 = New-Object System.Drawing.Font("Arial", 16)
    $g.DrawString("HP1200 TURBO V4 QUEUE TEST", $font, [System.Drawing.Brushes]::White, 50, 50)
    $g.DrawString($script:testJobName, $font2, [System.Drawing.Brushes]::White, 50, 140)
    $g.DrawRectangle([System.Drawing.Pens]::White, 50, 210, 1100, 160)
    $g.Dispose()
    $e.Graphics.DrawImage($bmp, 0, 0, $e.PageBounds.Width, $e.PageBounds.Height)
    $bmp.Dispose()
    $font.Dispose()
    $font2.Dispose()
    $bg.Dispose()
    $accent.Dispose()
    $e.HasMorePages = $false
})

Write-Output ("Submitting test print: " + $JobName)
$doc.Print()
$doc.Dispose()

$deadline = (Get-Date).AddSeconds(120)
$stable = 0
$lastLen = -1
while ((Get-Date) -lt $deadline) {
    $jobs = @(Get-PrintJob -PrinterName $QueueName -ErrorAction SilentlyContinue | Where-Object { $_.DocumentName -like "$JobName*" })
    $bad = @($jobs | Where-Object { $_.JobStatus -match "Error|Offline|Blocked|PaperOut|UserIntervention" })
    if ($bad.Count -gt 0) {
        foreach ($j in $bad) {
            try { Remove-PrintJob -PrinterName $QueueName -Id $j.Id -ErrorAction SilentlyContinue } catch {}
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
Write-Output ("Output: " + $OutFile)
Write-Output ("Size: " + $len + " bytes")
Write-Output ("PCL3GUI: " + $hasPcl3)
if (-not $hasPcl3) { throw "Output does not contain '@PJL ENTER LANGUAGE=PCL3GUI'." }
Write-Output "TEST OK"