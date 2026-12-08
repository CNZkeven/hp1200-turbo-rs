param(
    [string]$Repo = (Split-Path -Parent $PSScriptRoot),
    [string]$SourceDriverDir = "",
    [string]$OutDir = "",
    [string]$CertThumbprint = "",
    [string]$PfxPath = "",
    [string]$PfxPassword = "",
    [string]$TimestampUrl = "http://timestamp.digicert.com"
)

# Builds a clean, side-by-side Windows V4 printer driver package for HP DeskJet 1200
# WITHOUT modifying the original HP DriverStore package.
# Requires WDK Inf2Cat.exe and Windows SDK SignTool.exe to produce an installable signed .cat.

$ErrorActionPreference = "Stop"

if (-not $OutDir) {
    $OutDir = Join-Path $Repo "optimized_driver\hp1200_turbo_v4"
}

if (-not $SourceDriverDir) {
    $localOrig = Join-Path $Repo "original_driver\hpygid31_v4.inf_amd64_f2dde855107a5815"
    if (Test-Path $localOrig) {
        $SourceDriverDir = $localOrig
    } else {
        $drv = Get-PrinterDriver -Name "HP DJ 1200 series PCL-3" -ErrorAction SilentlyContinue
        if ($drv -and $drv.InfPath) {
            $SourceDriverDir = Split-Path -Parent $drv.InfPath
        }
    }
}

if (-not $SourceDriverDir -or -not (Test-Path $SourceDriverDir)) {
    throw "Original HP DJ 1200 V4 driver directory not found. Install the official HP driver first or pass -SourceDriverDir."
}

$rustOcmDll = Join-Path $Repo "hp1200_rust_driver\target\release\hpygiddrv31_rs.dll"
if (-not (Test-Path $rustOcmDll)) {
    throw "Missing Rust OCM DLL: $rustOcmDll. Run 'cargo build --release --workspace' in hp1200_rust_driver/ first."
}

$optDir = Join-Path $Repo "optimized_driver"
$optGpd = Join-Path $optDir "amd64\hpdj_1200_v4.gpd"
$optJs  = Join-Path $optDir "hpgid31v4-bidiUSB-CCB.js"
$optXml = Join-Path $optDir "hpgid31v4-bidiUSB-CCB.xml"

Write-Host "[1/4] Staging side-by-side V4 package at: $OutDir"
if (Test-Path $OutDir) { Remove-Item $OutDir -Recurse -Force }
New-Item -ItemType Directory -Path (Join-Path $OutDir "amd64") -Force | Out-Null

# Copy original HP V4 files (excluding original .inf, .cat, .PNF)
Get-ChildItem -Path $SourceDriverDir -File | Where-Object {
    $_.Extension -notin @(".inf", ".cat", ".PNF", ".pnf")
} | ForEach-Object {
    Copy-Item $_.FullName (Join-Path $OutDir $_.Name) -Force
}
Get-ChildItem -Path (Join-Path $SourceDriverDir "amd64") -File | ForEach-Object {
    Copy-Item $_.FullName (Join-Path $OutDir ("amd64\" + $_.Name)) -Force
}

# Replace original /Od hpygiddrv31.dll with standalone pure-Rust OCM (zero dependency on original OCM)
Copy-Item $rustOcmDll (Join-Path $OutDir "amd64\hpygiddrv31.dll") -Force

# Apply verified GPD and Bidi JS/XML optimizations if present
if (Test-Path $optGpd) { Copy-Item $optGpd (Join-Path $OutDir "amd64\hpdj_1200_v4.gpd") -Force }
if (Test-Path $optJs)  { Copy-Item $optJs  (Join-Path $OutDir "hpgid31v4-bidiUSB-CCB.js") -Force }
if (Test-Path $optXml) { Copy-Item $optXml (Join-Path $OutDir "hpgid31v4-bidiUSB-CCB.xml") -Force }

# EasyColor is inert in the current V4 pipeline (HP removed the EasyColorPrefilter),
# and the side-by-side package ships the signed original hpfime53.dll. Point the
# GPD back to that included file so the package has no missing DLL reference.
$gpdOut = Join-Path $OutDir "amd64\hpdj_1200_v4.gpd"
if (Test-Path $gpdOut) {
    $cp1252 = [Text.Encoding]::GetEncoding(1252)
    $gpdText = [IO.File]::ReadAllText($gpdOut, $cp1252)
    $gpdText = $gpdText.Replace('*EasyColorLibraryName: "hpfime53_rs.dll"', '*EasyColorLibraryName: "hpfime53.dll"')
    [IO.File]::WriteAllText($gpdOut, $gpdText, $cp1252)
}

# Generate distinct PrinterDriverID in manifest so it does not collide with HP's certified driver
$turboGuid = "{7f2a1d90-8b4c-4e11-9c52-120000001200}"
$manifestPath = Join-Path $OutDir "hpygid31_dj1200-manifest.ini"
$manifest = Get-Content -Path $manifestPath -Raw
$manifest = $manifest -replace '\{09004f91-4df0-4cde-bfb1-b767bef2499e\}', $turboGuid
Set-Content -Path $manifestPath -Value $manifest -Encoding ASCII

# Generate clean V4 INF (amd64)
Write-Host "[2/4] Generating side-by-side V4 INF (hp1200turbo_v4.inf)"
$infContent = @"
[Version]
Signature="`$Windows NT`$"
ClassGUID={4D36E979-E325-11CE-BFC1-08002BE10318}
Class=Printer
ClassVer=4.0
Provider=%OEM%
DriverVer=12/08/2026,31.02.2001.9295
CatalogFile=hp1200turbo_v4.cat

[Manufacturer]
%OEM%=OEM,NTamd64.10.0

[OEM.NTamd64.10.0]
"HP DJ 1200 Turbo (Rust)"=INSTALL_DJ1200_TURBO,USBPRINT\HPDeskJet_1200_serieED05
"HP DJ 1200 Turbo (Rust)"=INSTALL_DJ1200_TURBO,HPDeskJet_1200_serieED05
"HP DJ 1200 Turbo (Rust)"=INSTALL_DJ1200_TURBO,$turboGuid

[INSTALL_DJ1200_TURBO]
CopyFiles=COMMON_FILES_DRIVER_COPY,FILES_DJ1200

[COMMON_FILES_DRIVER_COPY]
hpygidFwDevUpd31.exe
hpgid31v4-PipelineConfig.xml
hpgid31v4cfg.gdl
hpbxpsv431.dll
hpygiddrv31.dll
hpUIMDDialog31.dll
hpgid31v4PE.exe
hpygidres31.dll
hpgid31v4_symbols.gpd
hpgid31v4map.xml
hpgid31v4que.xml
hpgid31v4-constraints.js
hpgid31v4-bidiEvent.xml
hpgid31v4-bidiSPM.xml
hpgid31v4-bidiWSD.xml
userfors.dll
hpgid31v4help.cab
hpbuio.dll
hpbuiodm.dll
hpgid31v4PELib.dll
hpfime53.dll
HPPdsmqConnector31.exe
HPPdsmqConnector31.PdsmqConfig.xml

[FILES_DJ1200]
hpdj1200.bag
hpygid31_dj1200-manifest.ini
hpdj_1200_v4.gpd
hpgid31v4-bidiUSB-CCB.xml
hpgid31v4-bidiUSB-CCB.js
hpdj_1200.dat

[SourceDisksFiles.amd64]
hpygidFwDevUpd31.exe=1
hpgid31v4-PipelineConfig.xml=0
hpgid31v4cfg.gdl=0
hpbxpsv431.dll=1
hpygiddrv31.dll=1
hpUIMDDialog31.dll=1
hpgid31v4PE.exe=1
hpygidres31.dll=1
hpgid31v4_symbols.gpd=1
hpgid31v4map.xml=0
hpgid31v4que.xml=0
hpgid31v4-constraints.js=0
hpgid31v4-bidiEvent.xml=0
hpgid31v4-bidiSPM.xml=0
hpgid31v4-bidiWSD.xml=0
userfors.dll=1
hpgid31v4help.cab=0
hpbuio.dll=1
hpbuiodm.dll=1
hpgid31v4PELib.dll=1
hpfime53.dll=1
HPPdsmqConnector31.exe=1
HPPdsmqConnector31.PdsmqConfig.xml=1
hpdj1200.bag=0
hpygid31_dj1200-manifest.ini=0
hpdj_1200_v4.gpd=1
hpgid31v4-bidiUSB-CCB.xml=0
hpgid31v4-bidiUSB-CCB.js=0
hpdj_1200.dat=1

[SourceDisksNames]
1=%DISK%,,,amd64
0=%DISK%

[PrinterPackageInstallation.amd64]
PackageAware=TRUE
CoreDriverDependencies={D20EA372-DD35-4950-9ED8-A6335AFE79F5}

[DestinationDirs]
DefaultDestDir=66000

[Strings]
OEM="HP1200-Turbo-RS"
DISK="HP DeskJet 1200 Turbo V4 Driver"
"@
Set-Content -Path (Join-Path $OutDir "hp1200turbo_v4.inf") -Value $infContent -Encoding ASCII

# Locate WDK Inf2Cat.exe and SDK SignTool.exe
Write-Host "[3/4] Checking WDK Inf2Cat.exe and SDK SignTool.exe..."
$inf2cat = Get-ChildItem "C:\Program Files (x86)\Windows Kits\10\bin" -Recurse -Filter "Inf2Cat.exe" -ErrorAction SilentlyContinue | Select-Object -First 1 -ExpandProperty FullName
$signtool = Get-ChildItem "C:\Program Files (x86)\Windows Kits\10\bin" -Recurse -Filter "signtool.exe" -ErrorAction SilentlyContinue | Where-Object { $_.FullName -match '\\x64\\' } | Select-Object -First 1 -ExpandProperty FullName

if (-not $inf2cat) {
    Write-Warning "WDK Inf2Cat.exe was not found on this machine."
    Write-Host "Package staged at: $OutDir (UNSIGNED)."
    Write-Host "Note: PowerShell New-FileCatalog does NOT produce a valid driver catalog for PnP/V4 installation."
    Write-Host "To generate and sign hp1200turbo_v4.cat:"
    Write-Host "  1. Install Windows SDK + WDK (Inf2Cat.exe & signtool.exe)."
    Write-Host "  2. Re-run this script with -CertThumbprint <thumbprint> or -PfxPath <file.pfx>."
    exit 0
}

Write-Host "[4/4] Running Inf2Cat..."
& $inf2cat "/driver:$OutDir" "/os:10_X64"
if ($LASTEXITCODE -ne 0) { throw "Inf2Cat failed with exit code $LASTEXITCODE" }

$catFile = Join-Path $OutDir "hp1200turbo_v4.cat"
if ($signtool -and ($CertThumbprint -or $PfxPath)) {
    # IMPORTANT: Sign only the catalog here. Inf2Cat already hashed every file,
    # including hpygiddrv31.dll; signing the DLL after Inf2Cat would change its
    # hash and invalidate the catalog entry.
    $signTargets = @($catFile)
    foreach ($t in $signTargets) {
        if ($CertThumbprint) {
            if ($TimestampUrl) {
                & $signtool sign /v /fd SHA256 /sha1 $CertThumbprint /tr $TimestampUrl /td SHA256 $t
            } else {
                & $signtool sign /v /fd SHA256 /sha1 $CertThumbprint $t
            }
        } else {
            if ($TimestampUrl) {
                & $signtool sign /v /fd SHA256 /f $PfxPath /p $PfxPassword /tr $TimestampUrl /td SHA256 $t
            } else {
                & $signtool sign /v /fd SHA256 /f $PfxPath /p $PfxPassword $t
            }
        }
        if ($LASTEXITCODE -ne 0) { throw "SignTool failed on $t with exit code $LASTEXITCODE" }
    }
    Write-Host "[OK] Signed side-by-side V4 package ready at: $OutDir"
} else {
    Write-Host "[OK] Unsigned catalog generated at: $catFile"
    Write-Host "Pass -CertThumbprint or -PfxPath to sign with SignTool before running scripts\install_side_by_side_v4.ps1."
}
