//! Runtime x86-64 CPU capability detection.
//!
//! Replaces `hpbxpsv431.dll!ImxCpuCapsGet` (RVA `0x3bee0`), which was disassembled
//! as `xor eax, eax; ret` (permanently returning 0 and disabling SIMD acceleration).

/// Bitmask flags modeled after IMX CPU capability flags, extended with modern ISAs.
pub const CPU_CAP_SSE2: u32 = 1 << 0;
pub const CPU_CAP_SSSE3: u32 = 1 << 1;
pub const CPU_CAP_SSE41: u32 = 1 << 2;
pub const CPU_CAP_AVX: u32 = 1 << 3;
pub const CPU_CAP_AVX2: u32 = 1 << 4;
pub const CPU_CAP_FMA: u32 = 1 << 5;
pub const CPU_CAP_BMI2: u32 = 1 << 6;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CpuCaps {
    pub flags: u32,
    pub sse2: bool,
    pub ssse3: bool,
    pub sse41: bool,
    pub avx: bool,
    pub avx2: bool,
    pub fma: bool,
    pub bmi2: bool,
}

impl CpuCaps {
    /// Detect host CPU SIMD features dynamically at runtime.
    pub fn detect() -> Self {
        #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
        {
            let sse2 = std::is_x86_feature_detected!("sse2");
            let ssse3 = std::is_x86_feature_detected!("ssse3");
            let sse41 = std::is_x86_feature_detected!("sse4.1");
            let avx = std::is_x86_feature_detected!("avx");
            let avx2 = std::is_x86_feature_detected!("avx2");
            let fma = std::is_x86_feature_detected!("fma");
            let bmi2 = std::is_x86_feature_detected!("bmi2");

            let mut flags = 0u32;
            if sse2 { flags |= CPU_CAP_SSE2; }
            if ssse3 { flags |= CPU_CAP_SSSE3; }
            if sse41 { flags |= CPU_CAP_SSE41; }
            if avx { flags |= CPU_CAP_AVX; }
            if avx2 { flags |= CPU_CAP_AVX2; }
            if fma { flags |= CPU_CAP_FMA; }
            if bmi2 { flags |= CPU_CAP_BMI2; }

            Self {
                flags,
                sse2,
                ssse3,
                sse41,
                avx,
                avx2,
                fma,
                bmi2,
            }
        }
        #[cfg(not(any(target_arch = "x86", target_arch = "x86_64")))]
        {
            Self {
                flags: 0,
                sse2: false,
                ssse3: false,
                sse41: false,
                avx: false,
                avx2: false,
                fma: false,
                bmi2: false,
            }
        }
    }

    pub fn best_simd_label(&self) -> &'static str {
        if self.avx2 {
            "AVX2 (256-bit)"
        } else if self.sse41 {
            "SSE4.1 (128-bit)"
        } else if self.sse2 {
            "SSE2 (128-bit)"
        } else {
            "Scalar"
        }
    }
}

/// Fast SIMD check whether an entire byte slice equals a constant fill byte (e.g. `0xFF` for RGB white or `0x00` for K empty).
#[inline]
pub fn is_all_byte(buf: &[u8], val: u8) -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        if std::is_x86_feature_detected!("avx2") {
            // SAFETY: runtime AVX2 check passed.
            return unsafe { is_all_byte_avx2(buf, val) };
        }
        if std::is_x86_feature_detected!("sse2") {
            // SAFETY: runtime SSE2 check passed.
            return unsafe { is_all_byte_sse2(buf, val) };
        }
    }
    is_all_byte_scalar(buf, val)
}

#[inline]
pub fn is_all_byte_scalar(buf: &[u8], val: u8) -> bool {
    let word = u64::from_ne_bytes([val; 8]);
    let mut chunks = buf.chunks_exact(8);
    for c in &mut chunks {
        if u64::from_ne_bytes(c.try_into().unwrap()) != word {
            return false;
        }
    }
    chunks.remainder().iter().all(|&b| b == val)
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn is_all_byte_avx2(buf: &[u8], val: u8) -> bool {
    use std::arch::x86_64::*;
    let len = buf.len();
    let ptr = buf.as_ptr();
    let v = _mm256_set1_epi8(val as i8);
    let mut i = 0usize;
    while i + 32 <= len {
        let chunk = _mm256_loadu_si256(ptr.add(i) as *const __m256i);
        let cmp = _mm256_cmpeq_epi8(chunk, v);
        if _mm256_movemask_epi8(cmp) != -1i32 {
            return false;
        }
        i += 32;
    }
    is_all_byte_scalar(&buf[i..], val)
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "sse2")]
unsafe fn is_all_byte_sse2(buf: &[u8], val: u8) -> bool {
    use std::arch::x86_64::*;
    let len = buf.len();
    let ptr = buf.as_ptr();
    let v = _mm_set1_epi8(val as i8);
    let mut i = 0usize;
    while i + 16 <= len {
        let chunk = _mm_loadu_si128(ptr.add(i) as *const __m128i);
        let cmp = _mm_cmpeq_epi8(chunk, v);
        if _mm_movemask_epi8(cmp) != 0xFFFF {
            return false;
        }
        i += 16;
    }
    is_all_byte_scalar(&buf[i..], val)
}

/// Fast SIMD first-difference index between two equal-length byte slices.
#[inline]
pub fn first_diff_index(a: &[u8], b: &[u8]) -> usize {
    let len = a.len().min(b.len());
    #[cfg(target_arch = "x86_64")]
    {
        if std::is_x86_feature_detected!("avx2") {
            // SAFETY: runtime AVX2 check passed.
            return unsafe { first_diff_index_avx2(a, b, len) };
        }
        if std::is_x86_feature_detected!("sse2") {
            // SAFETY: runtime SSE2 check passed.
            return unsafe { first_diff_index_sse2(a, b, len) };
        }
    }
    first_diff_index_scalar(a, b, len)
}

#[inline]
fn first_diff_index_scalar(a: &[u8], b: &[u8], len: usize) -> usize {
    let mut i = 0;
    while i + 8 <= len {
        let va = u64::from_ne_bytes(a[i..i + 8].try_into().unwrap());
        let vb = u64::from_ne_bytes(b[i..i + 8].try_into().unwrap());
        let x = va ^ vb;
        if x != 0 {
            return i + (x.trailing_zeros() as usize >> 3);
        }
        i += 8;
    }
    while i < len {
        if a[i] != b[i] {
            return i;
        }
        i += 1;
    }
    len
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn first_diff_index_avx2(a: &[u8], b: &[u8], len: usize) -> usize {
    use std::arch::x86_64::*;
    let pa = a.as_ptr();
    let pb = b.as_ptr();
    let mut i = 0usize;
    while i + 32 <= len {
        let va = _mm256_loadu_si256(pa.add(i) as *const __m256i);
        let vb = _mm256_loadu_si256(pb.add(i) as *const __m256i);
        let eq = _mm256_cmpeq_epi8(va, vb);
        let mask = _mm256_movemask_epi8(eq) as u32;
        if mask != 0xFFFF_FFFF {
            return i + (!mask).trailing_zeros() as usize;
        }
        i += 32;
    }
    i + first_diff_index_scalar(&a[i..len], &b[i..len], len - i)
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "sse2")]
unsafe fn first_diff_index_sse2(a: &[u8], b: &[u8], len: usize) -> usize {
    use std::arch::x86_64::*;
    let pa = a.as_ptr();
    let pb = b.as_ptr();
    let mut i = 0usize;
    while i + 16 <= len {
        let va = _mm_loadu_si128(pa.add(i) as *const __m128i);
        let vb = _mm_loadu_si128(pb.add(i) as *const __m128i);
        let eq = _mm_cmpeq_epi8(va, vb);
        let mask = _mm_movemask_epi8(eq) as u32;
        if mask != 0xFFFF {
            return i + ((!mask) & 0xFFFF).trailing_zeros() as usize;
        }
        i += 16;
    }
    i + first_diff_index_scalar(&a[i..len], &b[i..len], len - i)
}

/// Fast SIMD scan to find the length of a repeated byte run starting at `buf[0]`.
#[inline]
pub fn count_byte_run(buf: &[u8], val: u8) -> usize {
    let len = buf.len();
    #[cfg(target_arch = "x86_64")]
    {
        if std::is_x86_feature_detected!("avx2") {
            // SAFETY: runtime AVX2 check passed.
            return unsafe { count_byte_run_avx2(buf, val, len) };
        }
        if std::is_x86_feature_detected!("sse2") {
            // SAFETY: runtime SSE2 check passed.
            return unsafe { count_byte_run_sse2(buf, val, len) };
        }
    }
    count_byte_run_scalar(buf, val, len)
}

#[inline]
fn count_byte_run_scalar(buf: &[u8], val: u8, len: usize) -> usize {
    let word = u64::from_ne_bytes([val; 8]);
    let mut i = 0;
    while i + 8 <= len {
        let v = u64::from_ne_bytes(buf[i..i + 8].try_into().unwrap());
        let x = v ^ word;
        if x != 0 {
            return i + (x.trailing_zeros() as usize >> 3);
        }
        i += 8;
    }
    while i < len && buf[i] == val {
        i += 1;
    }
    i
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn count_byte_run_avx2(buf: &[u8], val: u8, len: usize) -> usize {
    use std::arch::x86_64::*;
    let p = buf.as_ptr();
    let v = _mm256_set1_epi8(val as i8);
    let mut i = 0usize;
    while i + 32 <= len {
        let chunk = _mm256_loadu_si256(p.add(i) as *const __m256i);
        let eq = _mm256_cmpeq_epi8(chunk, v);
        let mask = _mm256_movemask_epi8(eq) as u32;
        if mask != 0xFFFF_FFFF {
            return i + (!mask).trailing_zeros() as usize;
        }
        i += 32;
    }
    i + count_byte_run_scalar(&buf[i..len], val, len - i)
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "sse2")]
unsafe fn count_byte_run_sse2(buf: &[u8], val: u8, len: usize) -> usize {
    use std::arch::x86_64::*;
    let p = buf.as_ptr();
    let v = _mm_set1_epi8(val as i8);
    let mut i = 0usize;
    while i + 16 <= len {
        let chunk = _mm_loadu_si128(p.add(i) as *const __m128i);
        let eq = _mm_cmpeq_epi8(chunk, v);
        let mask = _mm_movemask_epi8(eq) as u32;
        if mask != 0xFFFF {
            return i + ((!mask) & 0xFFFF).trailing_zeros() as usize;
        }
        i += 16;
    }
    i + count_byte_run_scalar(&buf[i..len], val, len - i)
}
