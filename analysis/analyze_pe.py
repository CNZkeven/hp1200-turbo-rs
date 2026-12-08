import struct
import os
import sys
import subprocess
from collections import defaultdict

REPO_ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
DRIVER_DIR = os.path.join(REPO_ROOT, "original_driver", "hpygid31_v4.inf_amd64_f2dde855107a5815", "amd64")

class PE64:
    def __init__(self, path):
        self.path = path
        self.name = os.path.basename(path)
        with open(path, "rb") as f:
            self.data = f.read()
        e_lfanew = struct.unpack_from("<I", self.data, 0x3C)[0]
        assert self.data[e_lfanew:e_lfanew+4] == b"PE\0\0"
        self.machine, num_sec, self.timestamp, _, _, opt_size, _ = struct.unpack_from("<HHIIIHH", self.data, e_lfanew + 4)
        opt_off = e_lfanew + 24
        magic = struct.unpack_from("<H", self.data, opt_off)[0]
        assert magic == 0x20B, f"Not PE64: {hex(magic)}"
        self.image_base = struct.unpack_from("<Q", self.data, opt_off + 24)[0]
        self.size_of_image = struct.unpack_from("<I", self.data, opt_off + 56)[0]
        # Data directories
        dd_off = opt_off + 112
        self.data_dirs = []
        for i in range(16):
            rva, sz = struct.unpack_from("<II", self.data, dd_off + i * 8)
            self.data_dirs.append((rva, sz))
        # Sections
        sec_off = opt_off + opt_size
        self.sections = []
        for i in range(num_sec):
            o = sec_off + i * 40
            name = self.data[o:o+8].rstrip(b"\0").decode("ascii", errors="replace")
            vsize, vaddr, rsize, rptr, _, _, _, _, chars = struct.unpack_from("<IIIIIIHHI", self.data, o + 8)
            self.sections.append({
                "name": name, "vsize": vsize, "vaddr": vaddr,
                "rsize": rsize, "rptr": rptr, "chars": chars
            })
        self.pdata = self._parse_pdata()
        self.exports = self._parse_exports()

    def rva_to_off(self, rva):
        for s in self.sections:
            if s["vaddr"] <= rva < s["vaddr"] + max(s["vsize"], s["rsize"]):
                off = s["rptr"] + (rva - s["vaddr"])
                if off < len(self.data):
                    return off
        return None

    def va_to_off(self, va):
        if va < self.image_base:
            return None
        return self.rva_to_off(va - self.image_base)

    def read_u32_rva(self, rva):
        off = self.rva_to_off(rva)
        if off is None or off + 4 > len(self.data):
            return None
        return struct.unpack_from("<I", self.data, off)[0]

    def read_u64_rva(self, rva):
        off = self.rva_to_off(rva)
        if off is None or off + 8 > len(self.data):
            return None
        return struct.unpack_from("<Q", self.data, off)[0]

    def get_section(self, name):
        for s in self.sections:
            if s["name"] == name:
                return s
        return None

    def is_text_va(self, va):
        t = self.get_section(".text")
        if not t:
            return False
        return self.image_base + t["vaddr"] <= va < self.image_base + t["vaddr"] + t["vsize"]

    def _parse_pdata(self):
        rva, sz = self.data_dirs[3] # Exception Table
        if not rva or not sz:
            return []
        off = self.rva_to_off(rva)
        funcs = []
        for i in range(0, sz, 12):
            if off + i + 12 > len(self.data):
                break
            begin, end, unwind = struct.unpack_from("<III", self.data, off + i)
            if begin == 0:
                continue
            funcs.append((begin, end, unwind))
        return funcs

    def find_func(self, rva):
        # binary search in pdata
        lo, hi = 0, len(self.pdata) - 1
        while lo <= hi:
            mid = (lo + hi) // 2
            b, e, _ = self.pdata[mid]
            if rva < b:
                hi = mid - 1
            elif rva >= e:
                lo = mid + 1
            else:
                return (b, e)
        return None

    def _parse_exports(self):
        rva, sz = self.data_dirs[0]
        if not rva:
            return {}
        off = self.rva_to_off(rva)
        _, _, _, _, _, base, num_funcs, num_names, addr_funcs, addr_names, addr_ords = struct.unpack_from("<IIHHIIIIIII", self.data, off)
        res = {}
        f_off = self.rva_to_off(addr_funcs)
        n_off = self.rva_to_off(addr_names)
        o_off = self.rva_to_off(addr_ords)
        for i in range(num_names):
            name_rva = struct.unpack_from("<I", self.data, n_off + i * 4)[0]
            ord_idx = struct.unpack_from("<H", self.data, o_off + i * 2)[0]
            func_rva = struct.unpack_from("<I", self.data, f_off + ord_idx * 4)[0]
            noff = self.rva_to_off(name_rva)
            end = self.data.find(b"\0", noff)
            name = self.data[noff:end].decode("ascii", errors="replace")
            res[name] = func_rva
        return res

    def find_rtti_vtables(self):
        # MSVC x64 RTTI:
        # TypeDescriptor in .data: [vftable ptr (8B)][spare (8B)][name ".?AV..."]
        # CompleteObjectLocator (COL) in .rdata:
        #   +0x00 signature == 1
        #   +0x04 offset
        #   +0x08 cdOffset
        #   +0x0C pTypeDescriptor (RVA!)
        #   +0x10 pClassDescriptor (RVA)
        #   +0x14 pSelf (RVA of COL itself!)
        # vftable[-1] (8 bytes before vftable[0]) points to VA of COL!
        rdata = self.get_section(".rdata")
        data_sec = self.get_section(".data")
        if not rdata or not data_sec:
            return {}

        # Step 1: find all TypeDescriptors in .data
        td_by_rva = {}
        d_start = data_sec["rptr"]
        d_end = d_start + data_sec["rsize"]
        idx = d_start
        while True:
            pos = self.data.find(b".?AV", idx, d_end)
            if pos == -1:
                break
            end = self.data.find(b"\0", pos, d_end)
            if end != -1 and pos - d_start >= 16:
                name = self.data[pos:end].decode("ascii", errors="replace")
                td_rva = data_sec["vaddr"] + (pos - 16 - d_start)
                td_by_rva[td_rva] = name
            idx = pos + 4

        # Step 2: scan .rdata for CompleteObjectLocators (signature=1, pSelf == col_rva, pTypeDescriptor in td_by_rva)
        r_start = rdata["rptr"]
        r_size = rdata["rsize"]
        col_by_va = {}
        for off in range(0, r_size - 24, 4):
            sig, voff, cdoff, td_rva, chd_rva, self_rva = struct.unpack_from("<IIIIII", self.data, r_start + off)
            col_rva = rdata["vaddr"] + off
            if sig == 1 and self_rva == col_rva and td_rva in td_by_rva:
                col_by_va[self.image_base + col_rva] = (td_by_rva[td_rva], voff)

        # Step 3: scan .rdata for pointers to COL VA (vftable - 8)
        vtables = defaultdict(list)
        for off in range(0, r_size - 16, 8):
            ptr = struct.unpack_from("<Q", self.data, r_start + off)[0]
            if ptr in col_by_va:
                cls_name, voff = col_by_va[ptr]
                vt_rva = rdata["vaddr"] + off + 8
                # Read consecutive function pointers in .text
                methods = []
                moff = r_start + off + 8
                while moff + 8 <= r_start + r_size:
                    mva = struct.unpack_from("<Q", self.data, moff)[0]
                    if not self.is_text_va(mva):
                        break
                    mrva = mva - self.image_base
                    finfo = self.find_func(mrva)
                    fsize = (finfo[1] - finfo[0]) if finfo else -1
                    methods.append((mrva, fsize))
                    moff += 8
                if methods:
                    vtables[cls_name].append((vt_rva, voff, methods))
        return vtables

    def check_od_and_simd(self, sample_funcs=None):
        # Scan .text bytes for:
        # 1) AVX/VEX prefixes (0xC4/0xC5 followed by valid patterns - approximate via objdump sample)
        # 2) Check optimization level using objdump on largest 20 functions in .pdata!
        if sample_funcs is None:
            sorted_f = sorted(self.pdata, key=lambda x: x[1] - x[0], reverse=True)[:30]
        else:
            sorted_f = sample_funcs
        # Disassemble top functions via objdump
        od_hits = 0
        simd_sse = 0
        simd_avx = 0
        total_insns = 0
        func_stats = []
        for b, e, _ in sorted_f[:15]:
            start_va = self.image_base + b
            end_va = self.image_base + e
            out = subprocess.check_output(
                ["objdump", "-d", "-M", "intel", f"--start-address={hex(start_va)}", f"--stop-address={hex(end_va)}", self.path],
                text=True, stderr=subprocess.DEVNULL
            )
            lines = [l for l in out.splitlines() if "\t" in l and ":" in l]
            n = len(lines)
            total_insns += n
            # Check classic /Od patterns: rsp-relative reload right after store, or imul reg, reg, 0/1
            rsp_refs = sum(1 for l in lines if "[rsp+" in l)
            sse = sum(1 for l in lines if any(k in l for k in ["xmm", "movaps", "movups", "movdqa", "movdqu", "padd", "psub", "pmul", "punpck", "pshuf", "mulps", "addps"]))
            avx = sum(1 for l in lines if any(k in l for k in ["ymm", "zmm", "vmov", "vpadd", "vmul", "vadd"]))
            imul_triv = sum(1 for l in lines if "imul" in l and (",0x0" in l or ",0x1" in l))
            simd_sse += sse
            simd_avx += avx
            if rsp_refs / max(n, 1) > 0.35 or imul_triv > 0:
                od_hits += 1
            func_stats.append((b, e - b, n, rsp_refs, sse, avx, imul_triv))
        return {
            "total_insns_sampled": total_insns,
            "od_like_funcs": od_hits,
            "sampled_count": len(func_stats),
            "sse_insns": simd_sse,
            "avx_insns": simd_avx,
            "top_funcs": func_stats
        }

if __name__ == "__main__":
  for fname in ["hpygiddrv31.dll", "hpfime53.dll", "hpbxpsv431.dll"]:
    p = os.path.join(DRIVER_DIR, fname)
    pe = PE64(p)
    print(f"\n==================== {fname} ====================")
    print(f"ImageBase={hex(pe.image_base)}, .pdata funcs={len(pe.pdata)}, exports={len(pe.exports)}")
    stats = pe.check_od_and_simd()
    print(f"Top-15 largest funcs profile: sampled_insns={stats['total_insns_sampled']}, /Od-like={stats['od_like_funcs']}/{stats['sampled_count']}, SSE/XMM insns={stats['sse_insns']}, AVX/YMM insns={stats['avx_insns']}")
    print("  Top 10 largest functions (RVA, bytes, insns, [rsp+] refs, XMM, AVX, trivial-imul):")
    for rva, sz, n, rsp, sse, avx, imul in stats["top_funcs"][:10]:
        print(f"    {hex(rva):>10}  size={sz:6d}B  insns={n:5d}  rsp_ratio={rsp/max(n,1):.2f}  xmm={sse:4d}  avx={avx:3d}  triv_imul={imul}")

    if fname in ("hpygiddrv31.dll", "hpfime53.dll"):
        vts = pe.find_rtti_vtables()
        print(f"RTTI vtables found: {len(vts)} classes")
        for cls in sorted(vts.keys()):
            if any(skip in cls for skip in ["error_category", "facet", "ctype", "codecvt", "num_", "ios", "basic_", "type_info", "exception", "bad_", "logic_error", "runtime_error", "invalid_argument", "length_error", "out_of_range"]):
                continue
            for vt_rva, voff, methods in vts[cls]:
                m_str = ", ".join(f"{hex(mr)}({ms}B)" for mr, ms in methods[:12])
                if len(methods) > 12:
                    m_str += f", ... ({len(methods)} total)"
                print(f"  {cls} [vt={hex(vt_rva)} off={voff}]: {m_str}")
    else:
        print("Key exports in hpbxpsv431.dll (RVA + .pdata size):")
        for ename in sorted(pe.exports.keys()):
            erva = pe.exports[ename]
            finfo = pe.find_func(erva)
            fsz = (finfo[1] - finfo[0]) if finfo else -1
            print(f"  {ename:30s} RVA={hex(erva):>10}  size={fsz}B")
