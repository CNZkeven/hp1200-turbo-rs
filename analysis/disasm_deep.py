import os
import re
import subprocess
from analyze_pe import PE64, DRIVER_DIR
from disasm_ocm import build_iat_map, disasm_annotated, OUT_DIR

def main():
    ocm = PE64(os.path.join(DRIVER_DIR, "hpygiddrv31.dll"))
    ocm_iat = build_iat_map(ocm)

    # 1. CM10 core loop (0x11e00..0x12c20)
    cm10_core = [fi for fi in ocm.pdata if 0x11e00 <= fi[0] < 0x12c20]
    with open(os.path.join(OUT_DIR, "ocm_cm10_core.asm"), "w") as f:
        f.write("\n\n".join(disasm_annotated(ocm, ocm_iat, b, e, f"CM10_core_{hex(b)}") for b, e, _ in cm10_core))
    print(f"CM10 core: {len(cm10_core)} funcs ({sum(e-b for b,e,_ in cm10_core)} bytes)")

    # 2. Check CM9 core functions (0x13600..0x162c0) summary
    cm9_funcs = [fi for fi in ocm.pdata if 0x13600 <= fi[0] < 0x162c0]
    print("CM9 region funcs:", [(hex(b), e-b) for b, e, _ in cm9_funcs])

    # 3. Check callers & callees of 0x162c0 and helper 0x28e70..0x2ad00
    pixel_helpers = [fi for fi in ocm.pdata if 0x28e00 <= fi[0] <= 0x2ae00]
    with open(os.path.join(OUT_DIR, "ocm_pixel_helpers.asm"), "w") as f:
        f.write("\n\n".join(disasm_annotated(ocm, ocm_iat, b, e, f"PixelHelper_{hex(b)}") for b, e, _ in pixel_helpers[:25]))
    print(f"Pixel helpers (0x28e00..0x2ae00): {len(pixel_helpers)} funcs")

    # 4. Extract all string references and calls from ocm_pcl3_receiver.asm
    with open(os.path.join(OUT_DIR, "ocm_pcl3_receiver.asm")) as f:
        pcl3_asm = f.read()
    print("\n=== PCL3Receiver strings & IAT calls ===")
    for line in pcl3_asm.splitlines():
        if line.startswith("; ====") or ";; STR:" in line or ";; IAT:" in line:
            print(line)

    # 5. Disassemble key IMX functions in hpbxpsv431.dll
    xps = PE64(os.path.join(DRIVER_DIR, "hpbxpsv431.dll"))
    xps_iat = build_iat_map(xps)
    imx_targets = [
        "ImxCpuCapsGet",
        "ImxCmmWorldApplyImage",
        "ImxCmmWorldApplyColor",
        "ImxErrDiffImage",
        "ImxHalftoneTextureImage",
        "ImxJBIGImageBandAdd",
    ]
    imx_out = []
    for name in imx_targets:
        rva = xps.exports[name]
        fi = xps.find_func(rva)
        if fi:
            imx_out.append(disasm_annotated(xps, xps_iat, fi[0], min(fi[1], fi[0] + 0x500), f"hpbxps:{name}"))
        else:
            imx_out.append(disasm_annotated(xps, xps_iat, rva, rva + 0x120, f"hpbxps:{name}"))
    with open(os.path.join(OUT_DIR, "hpbxps_imx_exports.asm"), "w") as f:
        f.write("\n\n".join(imx_out))
    print("\nWrote hpbxps_imx_exports.asm")

    # 6. Disassemble Matterhorn exports & top scalar hotspot (0x25de1) in hpfime53.dll
    fime = PE64(os.path.join(DRIVER_DIR, "hpfime53.dll"))
    fime_iat = build_iat_map(fime)
    fime_out = []
    for name in sorted(fime.exports.keys()):
        rva = fime.exports[name]
        fi = fime.find_func(rva)
        if fi:
            fime_out.append(disasm_annotated(fime, fime_iat, fi[0], min(fi[1], fi[0] + 0x300), f"hpfime:{name}"))
        else:
            fime_out.append(disasm_annotated(fime, fime_iat, rva, rva + 0x80, f"hpfime:{name}"))
    fime_out.append(disasm_annotated(fime, fime_iat, 0x25de1, 0x25de1 + 0x400, "hpfime:Hotspot_0x25de1_head"))
    with open(os.path.join(OUT_DIR, "hpfime_exports.asm"), "w") as f:
        f.write("\n\n".join(fime_out))
    print("Wrote hpfime_exports.asm")

if __name__ == "__main__":
    main()
