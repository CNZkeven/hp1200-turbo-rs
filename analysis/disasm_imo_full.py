import os
import sys
import struct
import re
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from analyze_pe import PE64, DRIVER_DIR
from disasm_ocm import build_iat_map, disasm_annotated, OUT_DIR

def main():
    ocm = PE64(os.path.join(DRIVER_DIR, "hpygiddrv31.dll"))
    ocm_iat = build_iat_map(ocm)

    # 1. Disassemble ALL 17 IMO callbacks registered in ImoInitialize (0x474c8..0x4762a)
    # Offset in callback table -> RVA
    cb_table = [
        (0x00, 0x46fa0),
        (0x08, 0x46fe0),
        (0x40, 0x47790),
        (0x58, 0x47d40),
        (0x60, 0x47900),
        (0x78, 0x47b90),
        (0x98, 0x47870),
        (0xc0, 0x47110),
        (0xc8, 0x47170),
        (0xd0, 0x47660),
        (0xd8, 0x479a0),
        (0xe0, 0x47a40),
        (0xe8, 0x47bf0),
        (0xf0, 0x47c50),
        (0xf8, 0x47da0),
        (0x100, 0x47e20),
        (0x140, 0x47ea0),
    ]

    parts = []
    callees = set()
    call_re = re.compile(r"call\s+0x1800([0-9a-fA-F]+)")
    for off, rva in cb_table:
        asm = disasm_annotated(ocm, ocm_iat, rva, None, f"IMO_CB[+0x{off:03x}] RVA={hex(rva)}")
        parts.append(asm)
        for m in call_re.finditer(asm):
            callees.add(int(m.group(1), 16))

    with open(os.path.join(OUT_DIR, "imo_all_17_callbacks.asm"), "w") as f:
        f.write("\n\n".join(parts))
    print(f"Wrote 17 IMO callbacks ({len(callees)} direct callees)")

    # 2. Disassemble key direct callees of IMO callbacks (especially +0xe0/+0xf0/+0xd0/+0xc0/+0xc8/+0xd8/+0xe8/+0x40/+0x00/+0x08)
    # Skip CRT alloc/memcpy/free (0x48190, 0x481e0, 0x59b90, 0x5a030) and giant 0x3c370
    skip = {0x48190, 0x481e0, 0x59b90, 0x5a030, 0x3c370, 0x3b8c0}
    cparts = []
    for c_rva in sorted(callees):
        if c_rva in skip:
            continue
        fi = ocm.find_func(c_rva)
        sz = (fi[1] - fi[0]) if fi else 0x100
        if sz <= 2500:
            cparts.append(disasm_annotated(ocm, ocm_iat, c_rva, None, f"Callee_{hex(c_rva)}"))
        else:
            cparts.append(disasm_annotated(ocm, ocm_iat, c_rva, c_rva + 0x200, f"Callee_{hex(c_rva)}_head"))
    with open(os.path.join(OUT_DIR, "imo_callback_callees.asm"), "w") as f:
        f.write("\n\n".join(cparts))
    print(f"Wrote {len(cparts)} callback callees to imo_callback_callees.asm")

    # 3. Also inspect imoProvider_impl::slot[2..6] and the GUIDs referenced at 0x18007dac0, 0x1800b5b90, 0x1800cb000
    print("\n=== GUIDs & Provider globals in hpygiddrv31.dll ===")
    for label, rva in [("GUID_0x7dac0", 0x7dac0), ("GUID_0xb5b90", 0xb5b90)]:
        off = ocm.rva_to_off(rva)
        b = ocm.data[off:off+16]
        d1, d2, d3 = struct.unpack_from("<IHH", b, 0)
        d4 = b[8:16]
        print(f"  {label}: {{{d1:08x}-{d2:04x}-{d3:04x}-{d4[0]:02x}{d4[1]:02x}-{''.join(f'{x:02x}' for x in d4[2:])}}}")

    # 0x1800cb000 is a pointer to a wide string in .rdata (property bag key for DrvPopulateFilterServices!)
    ptr_va = ocm.read_u64_rva(0xcb000)
    if ptr_va:
        poff = ocm.va_to_off(ptr_va)
        if poff:
            raw = ocm.data[poff:poff+128]
            s = raw.decode("utf-16le", errors="ignore").split("\0")[0]
            print(f"  PropertyBagKey @ 0xcb000 -> {hex(ptr_va)}: L{s!r}")

    # Disassemble imoProvider_impl slots 2..6
    vts = ocm.find_rtti_vtables()
    prov_parts = []
    for vt_rva, voff, methods in vts.get(".?AVimoProvider_impl@@", []):
        for idx, (mrva, msz) in enumerate(methods):
            prov_parts.append(disasm_annotated(ocm, ocm_iat, mrva, mrva + (msz if msz > 0 else 0x50), f"imoProvider_impl::slot[{idx}]"))
    with open(os.path.join(OUT_DIR, "imo_provider_impl.asm"), "w") as f:
        f.write("\n\n".join(prov_parts))
    print("Wrote imo_provider_impl.asm")

    # 4. Find where hpbxpsv431.dll references ImoInitialize / ImoInitializeEx / ImoDeinitialize
    xps = PE64(os.path.join(DRIVER_DIR, "hpbxpsv431.dll"))
    print("\n=== hpbxpsv431.dll strings mentioning Imo / OCM / FilterService ===")
    rdata = xps.get_section(".rdata")
    rb = xps.data[rdata["rptr"]:rdata["rptr"]+rdata["rsize"]]
    for m in re.finditer(rb"[ -~]{4,}", rb):
        s = m.group(0).decode("ascii", errors="ignore")
        if any(k in s for k in ["ImoInit", "ImoDeinit", "ImoQuery", "imoProvider", "Ocm", "OCM", "HybridRaster", "FilterService", "hpygid"]):
            if len(s) < 120:
                print(f"  {hex(rdata['vaddr'] + m.start())}: {s!r}")

if __name__ == "__main__":
    main()
