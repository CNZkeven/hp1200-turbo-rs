import os
import re
import struct
import subprocess
from analyze_pe import PE64, DRIVER_DIR

OUT_DIR = os.path.join(os.path.dirname(os.path.abspath(__file__)), "disasm")
os.makedirs(OUT_DIR, exist_ok=True)

def build_iat_map(pe):
    # Parse imports from objdump -p to map IAT VA -> "DLL!Func"
    out = subprocess.check_output(["objdump", "-p", pe.path], text=True, stderr=subprocess.DEVNULL)
    iat = {}
    cur_dll = None
    # objdump -p doesn't always print exact IAT VA for each func easily; parse PE import directory directly!
    rva, sz = pe.data_dirs[1]
    if not rva:
        return iat
    off = pe.rva_to_off(rva)
    while off + 20 <= len(pe.data):
        ilt_rva, ts, fwd, name_rva, iat_rva = struct.unpack_from("<IIIII", pe.data, off)
        if ilt_rva == 0 and name_rva == 0 and iat_rva == 0:
            break
        noff = pe.rva_to_off(name_rva)
        dll_name = pe.data[noff:pe.data.find(b"\0", noff)].decode("ascii", errors="replace")
        thunk_rva = ilt_rva if ilt_rva else iat_rva
        toff = pe.rva_to_off(thunk_rva)
        idx = 0
        while toff is not None and toff + idx * 8 + 8 <= len(pe.data):
            val = struct.unpack_from("<Q", pe.data, toff + idx * 8)[0]
            if val == 0:
                break
            entry_va = pe.image_base + iat_rva + idx * 8
            if val & (1 << 63):
                iat[entry_va] = f"{dll_name}!Ordinal_{val & 0xFFFF}"
            else:
                hoff = pe.rva_to_off(val & 0x7FFFFFFF)
                if hoff is not None:
                    fname = pe.data[hoff+2:pe.data.find(b"\0", hoff+2)].decode("ascii", errors="replace")
                    iat[entry_va] = f"{dll_name}!{fname}"
            idx += 1
        off += 20
    return iat

def try_read_string(pe, va):
    off = pe.va_to_off(va)
    if off is None or off >= len(pe.data) - 4:
        return None
    # Try ASCII
    chunk = pe.data[off:off+120]
    if len(chunk) >= 4 and all(32 <= b < 127 or b in (9, 10, 13) for b in chunk[:4]):
        nul = chunk.find(b"\0")
        if nul >= 3:
            s = chunk[:nul]
            if all(32 <= b < 127 or b in (9, 10, 13) for b in s):
                return repr(s.decode("ascii"))
    # Try UTF-16LE
    if len(chunk) >= 8 and chunk[1] == 0 and chunk[3] == 0 and 32 <= chunk[0] < 127 and 32 <= chunk[2] < 127:
        chars = []
        for i in range(0, min(len(chunk)-1, 160), 2):
            lo, hi = chunk[i], chunk[i+1]
            if lo == 0 and hi == 0:
                break
            if hi == 0 and (32 <= lo < 127 or lo in (9, 10, 13)):
                chars.append(chr(lo))
            else:
                return None
        if len(chars) >= 3:
            return "L" + repr("".join(chars))
    return None

def disasm_annotated(pe, iat, start_rva, end_rva=None, label=""):
    if end_rva is None:
        fi = pe.find_func(start_rva)
        if fi:
            start_rva, end_rva = fi
        else:
            end_rva = start_rva + 0x200
    s_va = pe.image_base + start_rva
    e_va = pe.image_base + end_rva
    out = subprocess.check_output(
        ["objdump", "-d", "-M", "intel", f"--start-address={hex(s_va)}", f"--stop-address={hex(e_va)}", pe.path],
        text=True, stderr=subprocess.DEVNULL
    )
    res_lines = [f"; ==== {label} RVA {hex(start_rva)}..{hex(end_rva)} ({end_rva - start_rva} bytes) ===="]
    hex_re = re.compile(r"#\s*0x([0-9a-fA-F]+)")
    for line in out.splitlines():
        if "\t" not in line:
            continue
        m = hex_re.search(line)
        annot = ""
        if m:
            va = int(m.group(1), 16)
            if va in iat:
                annot = f"  ;; IAT: {iat[va]}"
            else:
                s = try_read_string(pe, va)
                if s:
                    annot = f"  ;; STR: {s}"
        res_lines.append(line + annot)
    return "\n".join(res_lines)

def main():
    ocm = PE64(os.path.join(DRIVER_DIR, "hpygiddrv31.dll"))
    iat = build_iat_map(ocm)
    vts = ocm.find_rtti_vtables()

    # 1. Inspect vtables in full for PCL3Receiver, PCLmsReceiver, CM9, CM10, imoProvider_impl, Printer
    summary = []
    for cls in [".?AVCM10@@", ".?AVCM9@@", ".?AVPCL3Receiver@@", ".?AVPCLmsReceiver@@", ".?AVimoProvider_impl@@", ".?AVPrinter@@"]:
        summary.append(f"\n=== VTABLE {cls} ===")
        for vt_rva, voff, methods in vts.get(cls, []):
            for idx, (mrva, msz) in enumerate(methods):
                summary.append(f"  slot[{idx:2d}] (+{hex(idx*8):>4}): RVA={hex(mrva)} size={msz}B")
    with open(os.path.join(OUT_DIR, "ocm_vtables.txt"), "w") as f:
        f.write("\n".join(summary))
    print("\n".join(summary))

    # 2. Disassemble CM10, CM9, and the mysterious 0x162c0 function!
    cm10_txt = disasm_annotated(ocm, iat, 0x12d60, None, "CM10::vtable[0]")
    # Also scan surrounding functions in 0x12000..0x162c0 to get all CM10 and CM9 helpers!
    cm_funcs = [fi for fi in ocm.pdata if 0x12800 <= fi[0] < 0x16400]
    cm_all = []
    for b, e, _ in cm_funcs:
        cm_all.append(disasm_annotated(ocm, iat, b, e, f"CM_region_{hex(b)}"))
    with open(os.path.join(OUT_DIR, "ocm_cm9_cm10.asm"), "w") as f:
        f.write("\n\n".join(cm_all))
    print(f"\nWrote {len(cm_funcs)} functions in CM9/CM10 region (0x12800..0x16400) to ocm_cm9_cm10.asm")

    # 3. Disassemble first 200 lines of 0x162c0 and find callers / strings in 0x162c0..0x1f900
    f162 = disasm_annotated(ocm, iat, 0x162c0, 0x162c0 + 0x500, "Func_0x162c0_head")
    with open(os.path.join(OUT_DIR, "ocm_func_162c0_head.asm"), "w") as f:
        f.write(f162)

    # 4. Disassemble IMO exports + imoProvider_impl
    imo_parts = []
    for ename, erva in sorted(ocm.exports.items()):
        imo_parts.append(disasm_annotated(ocm, iat, erva, None, f"Export:{ename}"))
    for vt_rva, voff, methods in vts.get(".?AVimoProvider_impl@@", []):
        for idx, (mrva, msz) in enumerate(methods):
            imo_parts.append(disasm_annotated(ocm, iat, mrva, None, f"imoProvider_impl::slot[{idx}]"))
    with open(os.path.join(OUT_DIR, "ocm_imo_abi.asm"), "w") as f:
        f.write("\n\n".join(imo_parts))
    print("Wrote ocm_imo_abi.asm")

    # 5. Disassemble PCL3Receiver key methods
    pcl3_parts = []
    seen = set()
    for vt_rva, voff, methods in vts.get(".?AVPCL3Receiver@@", []):
        for idx, (mrva, msz) in enumerate(methods):
            if mrva in seen:
                continue
            seen.add(mrva)
            pcl3_parts.append(disasm_annotated(ocm, iat, mrva, None, f"PCL3Receiver::slot[{idx}]"))
    with open(os.path.join(OUT_DIR, "ocm_pcl3_receiver.asm"), "w") as f:
        f.write("\n\n".join(pcl3_parts))
    print(f"Wrote {len(seen)} unique PCL3Receiver methods to ocm_pcl3_receiver.asm")

if __name__ == "__main__":
    main()
