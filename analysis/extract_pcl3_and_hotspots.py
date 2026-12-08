import os
import re
import struct
import subprocess
from analyze_pe import PE64, DRIVER_DIR
from disasm_ocm import build_iat_map, disasm_annotated, OUT_DIR

def main():
    ocm = PE64(os.path.join(DRIVER_DIR, "hpygiddrv31.dll"))
    ocm_iat = build_iat_map(ocm)

    # 1. Extract all PCL/PJL strings in hpygiddrv31.dll .rdata
    rdata = ocm.get_section(".rdata")
    rb = ocm.data[rdata["rptr"]:rdata["rptr"]+rdata["rsize"]]
    print("=== PCL3GUI / PJL / Telemetry / FDU strings in hpygiddrv31.dll ===")
    for m in re.finditer(rb"[\x1b\x20-\x7e\r\n]{4,}", rb):
        s = m.group(0)
        if any(k in s for k in [b"\x1b", b"@PJL", b"*b", b"*r", b"*g", b"*o", b"*p", b"*t", b"&l", b"&u", b"Pepto", b"Telemetry", b"FwDevUpd", b"Pdsmq", b"PCL3", b"PCLm", b"genPCLm", b"Ernie", b"ERNIE"]):
            rva = rdata["vaddr"] + m.start()
            txt = repr(s.decode("ascii", errors="replace"))
            if len(txt) < 160:
                print(f"  {hex(rva)}: {txt}")

    # 2. Disassemble ERNIE helpers: 0x28e70..0x28eb0 (GetR/G/B), 0x29ab0, 0x29bd0, 0x29db0, 0x2a850, 0x2ab90
    ernie_helpers = [0x28e70, 0x28e80, 0x28ea0, 0x29ab0, 0x29bd0, 0x29db0, 0x2a850, 0x2ab90]
    parts = []
    for rva in ernie_helpers:
        fi = ocm.find_func(rva)
        if fi:
            parts.append(disasm_annotated(ocm, ocm_iat, fi[0], fi[1], f"ErnieHelper_{hex(rva)}"))
        else:
            parts.append(disasm_annotated(ocm, ocm_iat, rva, rva + 0x40, f"ErnieHelper_{hex(rva)}"))
    with open(os.path.join(OUT_DIR, "ocm_ernie_helpers.asm"), "w") as f:
        f.write("\n\n".join(parts))
    print(f"\nWrote {len(parts)} ERNIE helpers to ocm_ernie_helpers.asm")

    # 3. Inspect PCL3Receiver::slot[1], slot[2], slot[5], slot[11] calls & constants
    # Also find where PCL3 sends ESC sequences (functions around 0x2d000..0x32b00)
    pcl3_str_funcs = []
    for b, e, _ in ocm.pdata:
        if 0x2d000 <= b < 0x32b00 and (e - b) >= 100:
            asm = disasm_annotated(ocm, ocm_iat, b, e, f"PCL3_{hex(b)}")
            strs = [l for l in asm.splitlines() if ";; STR:" in l or ";; IAT:" in l]
            if strs:
                pcl3_str_funcs.append(f"Func {hex(b)} ({e-b}B):\n" + "\n".join("  " + s.split(";;")[1].strip() for s in strs))
    with open(os.path.join(OUT_DIR, "ocm_pcl3_commands_map.txt"), "w") as f:
        f.write("\n\n".join(pcl3_str_funcs))
    print(f"Wrote PCL3 commands map ({len(pcl3_str_funcs)} funcs) to ocm_pcl3_commands_map.txt")

    # 4. Find genPCLm / RLE / Flate / JPEG functions in hpygiddrv31.dll
    pclm_str_funcs = []
    for b, e, _ in ocm.pdata:
        if 0x32b00 <= b < 0x47000 and (e - b) >= 100:
            asm = disasm_annotated(ocm, ocm_iat, b, e, f"PCLm_{hex(b)}")
            strs = [l for l in asm.splitlines() if ";; STR:" in l or ";; IAT:" in l]
            if strs:
                pclm_str_funcs.append(f"Func {hex(b)} ({e-b}B):\n" + "\n".join("  " + s.split(";;")[1].strip() for s in strs[:20]))
    with open(os.path.join(OUT_DIR, "ocm_pclm_and_misc_map.txt"), "w") as f:
        f.write("\n\n".join(pclm_str_funcs))
    print(f"Wrote PCLm/misc map ({len(pclm_str_funcs)} funcs) to ocm_pclm_and_misc_map.txt")

    # 5. Check hpfime53.dll CMHApi vtable methods (0x64002730 constructor)
    fime = PE64(os.path.join(DRIVER_DIR, "hpfime53.dll"))
    fime_iat = build_iat_map(fime)
    fime_vts = fime.find_rtti_vtables()
    with open(os.path.join(OUT_DIR, "hpfime_vtables.txt"), "w") as f:
        for cls in sorted(fime_vts.keys()):
            if any(k in cls for k in ["CMHApi", "CMHImpl", "MHApi2", "CPhotoPop", "CResSynth", "RecursiveBlur", "CDownSample", "C3DTransform", "Ernie"]):
                f.write(f"\n=== {cls} ===\n")
                for vt_rva, voff, methods in fime_vts[cls]:
                    for idx, (mrva, msz) in enumerate(methods):
                        f.write(f"  slot[{idx:2d}] (+{hex(idx*8):>4}): RVA={hex(mrva)} size={msz}B\n")
    print("Wrote hpfime_vtables.txt")

if __name__ == "__main__":
    main()
