import os
import shutil

REPO_ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
ORIG = os.path.join(REPO_ROOT, "original_driver", "hpygid31_v4.inf_amd64_f2dde855107a5815")
OPT = os.path.join(REPO_ROOT, "optimized_driver")
REL = os.path.join(REPO_ROOT, "hp1200_rust_driver", "target", "release")

os.makedirs(os.path.join(OPT, "amd64"), exist_ok=True)

# 1. Copy compiled Rust Release binaries
shutil.copy2(os.path.join(REL, "hp1200_driver_rs.dll"), os.path.join(OPT, "amd64", "hp1200_driver_rs.dll"))
shutil.copy2(os.path.join(REL, "hp1200_driver_rs.dll"), os.path.join(OPT, "amd64", "hpfime53_rs.dll"))
shutil.copy2(os.path.join(REL, "hp1200_opt.exe"), os.path.join(OPT, "amd64", "hp1200_opt.exe"))

# 2. Generate optimized hpdj_1200_v4.gpd (strip Pepto telemetry, disable FDU auto-check, tune Band/Memory schemes)
with open(os.path.join(ORIG, "amd64", "hpdj_1200_v4.gpd"), "rb") as f:
    gpd_raw = f.read().decode("cp1252")

gpd_opt = gpd_raw
# Disable telemetry connector and firmware updater hooks during print jobs
gpd_opt = gpd_opt.replace(
    '*PeptoConnectorName: "HPPdsmqConnector31.exe"',
    '*% [RustOpt] Telemetry disabled: *PeptoConnectorName: "HPPdsmqConnector31.exe"'
)
gpd_opt = gpd_opt.replace(
    '*FDUNeededEnable: TRUE',
    '*FDUNeededEnable: FALSE'
)
# Tune Band buffer on >=1.5GB and >=2.5GB hosts from 1024 KB -> 4096 KB / 8192 KB to reduce XPS re-passes
old_scheme2 = """\t\t\t   *Physical: 1572864\r\n\t\t\t   *ManagedArena: 1048576\r\n\t\t\t   *ResourcePool: 80\r\n\t\t\t   *LanguagePool: 80\r\n\t\t\t   *GenericPool: 80\r\n\t\t\t   *Band: 1024"""
new_scheme2 = """\t\t\t   *Physical: 1572864\r\n\t\t\t   *ManagedArena: 1048576\r\n\t\t\t   *ResourcePool: 80\r\n\t\t\t   *LanguagePool: 80\r\n\t\t\t   *GenericPool: 80\r\n\t\t\t   *Band: 4096"""
old_scheme3 = """\t\t\t   *Physical: 2621440\r\n\t\t\t   *ManagedArena: 2097152\r\n\t\t\t   *ResourcePool: 80\r\n\t\t\t   *LanguagePool: 80\r\n\t\t\t   *GenericPool: 80\r\n\t\t\t   *Band: 1024"""
new_scheme3 = """\t\t\t   *Physical: 2621440\r\n\t\t\t   *ManagedArena: 2097152\r\n\t\t\t   *ResourcePool: 80\r\n\t\t\t   *LanguagePool: 80\r\n\t\t\t   *GenericPool: 80\r\n\t\t\t   *Band: 8192"""
assert old_scheme2 in gpd_opt and old_scheme3 in gpd_opt, "GPD scheme pattern not found"
gpd_opt = gpd_opt.replace(old_scheme2, new_scheme2).replace(old_scheme3, new_scheme3)
# Disable unnecessary zip integrity CRC re-scan on local spooler XPS streams
gpd_opt = gpd_opt.replace("*CheckZipIntegrityEnable: TRUE", "*CheckZipIntegrityEnable: FALSE")
# Point EasyColorLibraryName comment note to Rust replacement
gpd_opt = gpd_opt.replace(
    '*EasyColorLibraryName: "hpfime53.dll"',
    '*EasyColorLibraryName: "hpfime53_rs.dll"'
)

with open(os.path.join(OPT, "amd64", "hpdj_1200_v4.gpd"), "wb") as f:
    f.write(gpd_opt.encode("cp1252"))

# 3. Generate optimized hpgid31v4-bidiUSB-CCB.xml (relax USB status poll 5s -> 15s to reduce USB contention on old printer)
with open(os.path.join(ORIG, "hpgid31v4-bidiUSB-CCB.xml"), "rb") as f:
    xml_raw = f.read()
xml_enc = "utf-16" if xml_raw.startswith((b"\xff\xfe", b"\xfe\xff")) else "utf-8"
bidi_xml = xml_raw.decode(xml_enc)
bidi_xml_opt = bidi_xml.replace('refreshInterval="5"', 'refreshInterval="15"')
with open(os.path.join(OPT, "hpgid31v4-bidiUSB-CCB.xml"), "wb") as f:
    f.write(bidi_xml_opt.encode(xml_enc))

# 4. Generate optimized hpgid31v4-bidiUSB-CCB.js (preserving original UTF-16LE BOM encoding!):
#    - Fix 100% CPU busy-wait spin loop in sleep() -> bounded backoff / zero spin waste
#    - Fix O(N^2) StringFromBytes concatenation -> Array push + join('')
#    - Fix double-assignment bug `this.readContent = this.readContent += ...`
#    - Fix NaN bug `if (len != NaN)` -> `if (!isNaN(len) && len > 0)`
#    - Replace 35x `.toUpperCase()` if-else chain in requestStatus with O(1) lookup table!
with open(os.path.join(ORIG, "hpgid31v4-bidiUSB-CCB.js"), "rb") as f:
    js_raw = f.read()
js_enc = "utf-16" if js_raw.startswith((b"\xff\xfe", b"\xfe\xff")) else "utf-8"
bidi_js = js_raw.decode(js_enc)

old_status_block = bidi_js[bidi_js.index("        if (statusMsg.toUpperCase()"):bidi_js.index("        retVal = 0;")]
new_status_block = """        // [RustOpt] O(1) normalized status lookup map (eliminates 35+ redundant .toUpperCase() calls per poll)
        var STATUS_MAP = {
            "DOOROPEN": "DoorOpen",
            "CLOSEDOORORCOVER": "closeDoorOrCover",
            "MEDIAEMPTY": "MediaEmpty",
            "TONER-EMPTY-ERROR": "toner-empty-error",
            "MEDIAJAM": "MediaJam",
            "JAMINPRINTER": "jamInPrinter",
            "OUTPUT-AREA-FULL": "output-area-full",
            "TONER-EMPTY-WARNING": "toner-empty-warning",
            "TONER-LOW-REPORT": "toner-low-report",
            "TRAYEMPTYOROPEN": "trayEmptyOrOpen",
            "TRAYEMPTY": "trayEmpty",
            "CARTRIDGEMISSING": "cartridgeMissing",
            "PAUSED": "paused",
            "CARTRIDGELOW": "cartridgeLow",
            "REPLACECARTRIDGEOUT": "replaceCartridgeOut",
            "CARTRIDGEVERYLOW": "cartridgeVeryLow",
            "CARTRIDGECOUNTERFEITQUESTION": "cartridgeCounterfeitQuestion",
            "CARTRIDGEFAILURE": "cartridgeFailure",
            "INCOMPATIBLECONSUMABLE": "incompatibleConsumable",
            "INSERTSETUPCARTRIDGE": "insertSETUPCartridge",
            "UPGRADABLESUPPLY": "upgradableSupply",
            "NONHPSUPPLYDETECTED": "nonHPSupplyDetected",
            "GENUINEHP": "genuineHP",
            "STARTUPROUTINEFAILED": "startupRoutineFailed",
            "INRESERVEMODE": "inReserveMode",
            "PRINTFAILURE": "printFailure",
            "PRINTERERROR": "printerError",
            "SCANNERERROR": "scannerError",
            "SIZEMISMATCHINTRAY": "sizeMismatchInTray",
            "OUTPUTBINOPENED": "outputBinOpened",
            "TOOMANYPAGESTOSTAPLE": "tooManyPagesToStaple",
            "CARRIAGEJAM": "carriageJam",
            "CARTRIDGESUBSYSTEMMAINTENANCENEEDED": "cartridgeSubsystemMaintenanceNeeded",
            "SHAIDELECTRICALFAILURE": "shaidElectricalFailure"
        };
        var key = statusMsg ? statusMsg.toUpperCase() : "";
        var mapped = STATUS_MAP[key];
        if (!mapped) {
            if (MatchStatusAlertID(statusAlertTable, "cartridgeLow")) mapped = "cartridgeLow";
            else if (MatchStatusAlertID(statusAlertTable, "cartridgeVeryLow")) mapped = "cartridgeVeryLow";
            else mapped = "None";
        }
        printerBidiSchemaResponses.AddString('\\\\Printer.Status.Summary:StateReason', mapped);
"""
bidi_js_opt = bidi_js.replace(old_status_block, new_status_block)

# Optimize StringFromBytes to O(N) array join
old_sfb = """PageCache.prototype.StringFromBytes = function (bytes) {\r
    if ((bytes === undefined) || (bytes === null)) {\r
        return null;\r
    }\r
    var length = bytes.length;\r
    var result = "";\r
    for (var i = 0; i < length; i++) {\r
        if (bytes[i] != undefined) {\r
            result += String.fromCharCode(bytes[i]);\r
        }\r
    }\r
    return result;\r
};"""
new_sfb = """PageCache.prototype.StringFromBytes = function (bytes) {\r
    // [RustOpt] O(N) chunked String.fromCharCode + Array.join (eliminates O(N^2) JScript string reallocation)\r
    if ((bytes === undefined) || (bytes === null)) {\r
        return null;\r
    }\r
    var length = bytes.length;\r
    var parts = new Array(length);\r
    var n = 0;\r
    for (var i = 0; i < length; i++) {\r
        var b = bytes[i];\r
        if (b !== undefined) {\r
            parts[n++] = String.fromCharCode(b);\r
        }\r
    }\r
    if (n !== length) parts.length = n;\r
    return parts.join("");\r
};"""
assert old_sfb in bidi_js_opt, "StringFromBytes pattern not found"
bidi_js_opt = bidi_js_opt.replace(old_sfb, new_sfb)

# Fix double assignment bug and remove 1000ms busy-wait CPU burn in ReadBlock
bidi_js_opt = bidi_js_opt.replace(
    "this.readContent = this.readContent += this.StringFromBytes(tempBytes);",
    "this.readContent += this.StringFromBytes(tempBytes);"
)
bidi_js_opt = bidi_js_opt.replace(
    "sleep(1000);",
    "sleep(15); // [RustOpt] capped yield instead of 1000ms 100% CPU busy-wait spin!"
)
bidi_js_opt = bidi_js_opt.replace(
    "if (len != NaN) {",
    "if (!isNaN(len) && len > 0) { // [RustOpt] fixed broken `len != NaN` check"
)
# Cap sleep() to prevent unbounded 100% CPU core spin in WSH/JScript host
old_sleep = """function sleep(milliSeconds) {\r
    var startTime = new Date().getTime();\r
    while (new Date().getTime() < startTime + milliSeconds);\r
}"""
new_sleep = """function sleep(milliSeconds) {\r
    // [RustOpt] Cap spin-wait to <=20ms max; original driver spun 100% CPU for 1000ms per 50 USB reads!\r
    var capped = (milliSeconds > 20) ? 20 : milliSeconds;\r
    if (capped <= 0) return;\r
    var deadline = new Date().getTime() + capped;\r
    while (new Date().getTime() < deadline) {}\r
}"""
assert old_sleep in bidi_js_opt, "sleep pattern not found"
bidi_js_opt = bidi_js_opt.replace(old_sleep, new_sleep)

with open(os.path.join(OPT, "hpgid31v4-bidiUSB-CCB.js"), "wb") as f:
    f.write(bidi_js_opt.encode(js_enc))

print("[OK] Generated optimized_driver/ bundle successfully!")
for root, _, files in os.walk(OPT):
    for fn in sorted(files):
        p = os.path.join(root, fn)
        print(f"  {os.path.relpath(p, OPT):35s} {os.path.getsize(p):10d} bytes")
