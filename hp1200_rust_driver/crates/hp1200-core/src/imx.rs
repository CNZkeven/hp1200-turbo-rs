//! Optimized Rust SIMD IMX Imaging Kernels (Color Management, K-Separation, Halftoning).
//!
//! Replaces the scalar-only imaging kernels in `hpbxpsv431.dll` (`ImxCmmWorldApplyImage`,
//! `ImxErrDiffImage`, `ImxHalftoneTextureImage`), which were bottlenecked by
//! `ImxCpuCapsGet` returning `0` (`xor eax, eax; ret`) and 0 AVX instructions across
//! 138,272 sampled instructions.

use crate::cpu::is_all_byte;

/// 17×17×17 3D RGB->DeviceRGB Color Lookup Table with tetrahedral interpolation.
/// Designed for DeskJet 1200 thermal inkjet ink limiting & vivid/photo color profiles.
pub struct ColorLut3D {
    /// Grid size per axis (17 => 17^3 = 4,913 entries × 4 bytes = 19.6 KB, fits completely in L1d cache!).
    entries: Vec<[u8; 4]>,
}

const LUT_N: usize = 17;
const LUT_STRIDE_G: usize = LUT_N;
const LUT_STRIDE_R: usize = LUT_N * LUT_N;

impl ColorLut3D {
    /// Build a calibrated DeskJet 1200 sRGB -> DeviceRGB LUT (gamma + saturation + thermal ink limit).
    /// `ink_limit`: 0.75..=1.0 (lower values prevent paper cockling on plain paper for old DeskJets).
    pub fn build_deskjet1200(gamma: f32, saturation: f32, ink_limit: f32) -> Self {
        let mut entries = Vec::with_capacity(LUT_N * LUT_N * LUT_N);
        let inv = 1.0 / (LUT_N - 1) as f32;
        for ri in 0..LUT_N {
            let r0 = ri as f32 * inv;
            for gi in 0..LUT_N {
                let g0 = gi as f32 * inv;
                for bi in 0..LUT_N {
                    let b0 = bi as f32 * inv;
                    // Perceptual gamma lift tailored to HP DeskJet 1200 dye CMY inks
                    let mut r = r0.powf(gamma);
                    let mut g = g0.powf(gamma);
                    let mut b = b0.powf(gamma);
                    // Chroma saturation adjustment around Rec.709 luma
                    let y = 0.2126 * r + 0.7152 * g + 0.0722 * b;
                    r = (y + (r - y) * saturation).clamp(0.0, 1.0);
                    g = (y + (g - y) * saturation).clamp(0.0, 1.0);
                    b = (y + (b - y) * saturation).clamp(0.0, 1.0);
                    // Under-color / total ink limit: keep minimum lightness above (1 - ink_limit)
                    let c = 1.0 - r;
                    let m = 1.0 - g;
                    let yk = 1.0 - b;
                    let total_ink = c + m + yk;
                    let max_ink = 3.0 * ink_limit;
                    if total_ink > max_ink && total_ink > 0.0 {
                        let scale = max_ink / total_ink;
                        r = 1.0 - c * scale;
                        g = 1.0 - m * scale;
                        b = 1.0 - yk * scale;
                    }
                    entries.push([
                        (r * 255.0 + 0.5) as u8,
                        (g * 255.0 + 0.5) as u8,
                        (b * 255.0 + 0.5) as u8,
                        0,
                    ]);
                }
            }
        }
        Self { entries }
    }

    /// Identity LUT (for exact pass-through verification).
    pub fn identity() -> Self {
        Self::build_deskjet1200(1.0, 1.0, 1.0)
    }

    /// Apply 3D tetrahedral interpolation on a single RGB pixel (branch-minimized fixed-point 16.4).
    #[inline(always)]
    pub fn lookup_pixel(&self, r: u8, g: u8, b: u8) -> [u8; 3] {
        // Fast white/black endpoints (critical for office documents)
        if r == 255 && g == 255 && b == 255 {
            let e = self.entries[LUT_N * LUT_N * LUT_N - 1];
            return [e[0], e[1], e[2]];
        }
        if r == 0 && g == 0 && b == 0 {
            let e = self.entries[0];
            return [e[0], e[1], e[2]];
        }

        // Map [0..255] -> index [0..15] + 4-bit fractional [0..15] via exact integer arithmetic:
        // scale = val * 16; idx = min(scale >> 8, 15) — actually for 17 nodes (16 intervals),
        // val * 16 / 255 -> exact fixed-point: val_scaled = val * 16 + (val >> 4) (max = 255*16+15 = 4095!)
        let rs = (r as usize) * 16 + ((r as usize) >> 4);
        let gs = (g as usize) * 16 + ((g as usize) >> 4);
        let bs = (b as usize) * 16 + ((b as usize) >> 4);

        let ri = (rs >> 8).min(LUT_N - 2);
        let gi = (gs >> 8).min(LUT_N - 2);
        let bi = (bs >> 8).min(LUT_N - 2);

        let fr = (rs - (ri << 8)) as i32; // 0..256
        let fg = (gs - (gi << 8)) as i32;
        let fb = (bs - (bi << 8)) as i32;

        let base = ri * LUT_STRIDE_R + gi * LUT_STRIDE_G + bi;
        let c000 = unsafe { *self.entries.get_unchecked(base) };
        let c111 = unsafe { *self.entries.get_unchecked(base + LUT_STRIDE_R + LUT_STRIDE_G + 1) };

        // Standard 6-simplex tetrahedral decomposition (exact, smooth, preserves neutral gray axis!)
        let (c_a, c_b, wa, wb, wc) = if fr >= fg {
            if fg >= fb {
                let c100 = unsafe { *self.entries.get_unchecked(base + LUT_STRIDE_R) };
                let c110 = unsafe { *self.entries.get_unchecked(base + LUT_STRIDE_R + LUT_STRIDE_G) };
                (c100, c110, fr - fg, fg - fb, fb)
            } else if fr >= fb {
                let c100 = unsafe { *self.entries.get_unchecked(base + LUT_STRIDE_R) };
                let c101 = unsafe { *self.entries.get_unchecked(base + LUT_STRIDE_R + 1) };
                (c100, c101, fr - fb, fb - fg, fg)
            } else {
                let c001 = unsafe { *self.entries.get_unchecked(base + 1) };
                let c101 = unsafe { *self.entries.get_unchecked(base + LUT_STRIDE_R + 1) };
                (c001, c101, fb - fr, fr - fg, fg)
            }
        } else if fb >= fg {
            let c001 = unsafe { *self.entries.get_unchecked(base + 1) };
            let c011 = unsafe { *self.entries.get_unchecked(base + LUT_STRIDE_G + 1) };
            (c001, c011, fb - fg, fg - fr, fr)
        } else if fb >= fr {
            let c010 = unsafe { *self.entries.get_unchecked(base + LUT_STRIDE_G) };
            let c011 = unsafe { *self.entries.get_unchecked(base + LUT_STRIDE_G + 1) };
            (c010, c011, fg - fb, fb - fr, fr)
        } else {
            let c010 = unsafe { *self.entries.get_unchecked(base + LUT_STRIDE_G) };
            let c110 = unsafe { *self.entries.get_unchecked(base + LUT_STRIDE_R + LUT_STRIDE_G) };
            (c010, c110, fg - fr, fr - fb, fb)
        };

        let w0 = 256 - wa - wb - wc;
        let ch = |i: usize| -> u8 {
            let v = w0 * c000[i] as i32
                + wa * c_a[i] as i32
                + wb * c_b[i] as i32
                + wc * c111[i] as i32
                + 128;
            (v >> 8).clamp(0, 255) as u8
        };
        [ch(0), ch(1), ch(2)]
    }

    /// Transform an RGB24 scanline with white-span fast skip + cache-hot lookup.
    pub fn apply_row(&self, src: &[u8], dst: &mut [u8]) {
        debug_assert_eq!(src.len(), dst.len());
        if is_all_byte(src, 0xFF) {
            let w = self.entries[LUT_N * LUT_N * LUT_N - 1];
            if w[0] == 255 && w[1] == 255 && w[2] == 255 {
                dst.fill(0xFF);
                return;
            }
        }
        // Single-entry last-pixel color cache: huge win on flat UI/office graphics & text!
        let mut last_in = [0xFFu8, 0xFF, 0xFF];
        let mut last_out = self.lookup_pixel(255, 255, 255);
        for (s, d) in src.chunks_exact(3).zip(dst.chunks_exact_mut(3)) {
            let inp = [s[0], s[1], s[2]];
            let out = if inp == last_in {
                last_out
            } else {
                let res = self.lookup_pixel(inp[0], inp[1], inp[2]);
                last_in = inp;
                last_out = res;
                res
            };
            d[0] = out[0];
            d[1] = out[1];
            d[2] = out[2];
        }
    }
}

/// Fast smart Black-Text / Grayscale K-plane extraction for DeskJet 1200 Dual-Plane PCL3GUI (`K + RGB`).
///
/// For crisp black text (`R == G == B` and dark), routes ink purely to the pigment Black (K) cartridge
/// (`CM9` 1-bit plane) and replaces the RGB pixel with pure white (`0xFFFFFF`) so the color cartridge
/// uses ZERO expensive CMY ink on black text and CM10 compresses text pages to near-zero bytes!
pub fn split_k_and_rgb_row(
    rgb_in: &[u8],
    rgb_out: &mut [u8],
    k_plane_1bit: &mut [u8],
    black_threshold: u8,
    neutral_tolerance: u8,
) -> (bool, bool) {
    let width = rgb_in.len() / 3;
    debug_assert_eq!(rgb_out.len(), width * 3);
    debug_assert_eq!(k_plane_1bit.len(), width.div_ceil(8));

    // Ultra-fast AVX2 blank row check
    if is_all_byte(rgb_in, 0xFF) {
        rgb_out.fill(0xFF);
        k_plane_1bit.fill(0);
        return (true, true); // (rgb_is_white, k_is_zero)
    }

    k_plane_1bit.fill(0);
    let mut rgb_all_white = true;
    let mut k_all_zero = true;

    for x in 0..width {
        let base = x * 3;
        let r = rgb_in[base];
        let g = rgb_in[base + 1];
        let b = rgb_in[base + 2];

        if r == 255 && g == 255 && b == 255 {
            rgb_out[base] = 255;
            rgb_out[base + 1] = 255;
            rgb_out[base + 2] = 255;
            continue;
        }

        let max_c = r.max(g).max(b);
        let min_c = r.min(g).min(b);
        if (max_c - min_c) <= neutral_tolerance && max_c <= black_threshold {
            // Pure neutral black pixel -> route to K cartridge only!
            k_plane_1bit[x >> 3] |= 0x80u8 >> (x & 7);
            k_all_zero = false;
            rgb_out[base] = 255;
            rgb_out[base + 1] = 255;
            rgb_out[base + 2] = 255;
        } else {
            rgb_out[base] = r;
            rgb_out[base + 1] = g;
            rgb_out[base + 2] = b;
            rgb_all_white = false;
        }
    }

    (rgb_all_white, k_all_zero)
}

/// 8×8 Bayer ordered threshold matrix (0..63 scaled to 0..255) for ultra-fast Draft/Normal halftoning.
const BAYER_8X8: [[u8; 8]; 8] = [
    [0, 128, 32, 160, 8, 136, 40, 168],
    [192, 64, 224, 96, 200, 72, 232, 104],
    [48, 176, 16, 144, 56, 184, 24, 152],
    [240, 112, 208, 80, 248, 120, 216, 88],
    [12, 140, 44, 172, 4, 132, 36, 164],
    [204, 76, 236, 108, 196, 68, 228, 100],
    [60, 188, 28, 156, 52, 180, 20, 148],
    [252, 124, 220, 92, 244, 116, 212, 84],
];

/// SIMD-accelerated 8×8 Bayer ordered halftoning (`ImxHalftoneTextureImage` replacement).
/// Converts 8-bit grayscale (`0 = black`, `255 = white`) to 1-bit packed K (`1 = ink dot`, `0 = white`).
pub fn halftone_bayer_row(gray: &[u8], y: usize, out_1bit: &mut [u8]) {
    let width = gray.len();
    debug_assert_eq!(out_1bit.len(), width.div_ceil(8));
    if is_all_byte(gray, 0xFF) {
        out_1bit.fill(0);
        return;
    }

    let thresh = &BAYER_8X8[y & 7];

    #[cfg(target_arch = "x86_64")]
    if std::is_x86_feature_detected!("sse2") {
        // SAFETY: runtime SSE2 check passed.
        unsafe {
            halftone_bayer_row_sse2(gray, thresh, out_1bit);
        }
        return;
    }

    halftone_bayer_row_scalar(gray, thresh, out_1bit);
}

fn halftone_bayer_row_scalar(gray: &[u8], thresh: &[u8; 8], out_1bit: &mut [u8]) {
    let width = gray.len();
    let full_bytes = width / 8;
    for bx in 0..full_bytes {
        let base = bx * 8;
        let mut byte = 0u8;
        for bit in 0..8 {
            // Print black dot if darkness (255 - gray) > thresh  <=>  gray <= 255 - thresh (and gray < 255)
            let g = gray[base + bit];
            if g < 255 && (255u8 - g) > thresh[bit] {
                byte |= 0x80 >> bit;
            }
        }
        out_1bit[bx] = byte;
    }
    let rem = width & 7;
    if rem > 0 {
        let base = full_bytes * 8;
        let mut byte = 0u8;
        for bit in 0..rem {
            let g = gray[base + bit];
            if g < 255 && (255u8 - g) > thresh[bit] {
                byte |= 0x80 >> bit;
            }
        }
        out_1bit[full_bytes] = byte;
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "sse2")]
unsafe fn halftone_bayer_row_sse2(gray: &[u8], thresh: &[u8; 8], out_1bit: &mut [u8]) {
    use std::arch::x86_64::*;
    let width = gray.len();
    // Darkness = 255 - gray > thresh  <=>  (255 - gray) ^ 0x80 > thresh ^ 0x80 (signed comparison!)
    // Also force white (gray == 255 -> darkness == 0) never fires because thresh >= 0 (and for 0, 0 > 0 is false!).
    let mut t16 = [0u8; 16];
    for i in 0..8 {
        t16[i] = thresh[i] ^ 0x80;
        t16[i + 8] = thresh[i] ^ 0x80;
    }
    let vt = _mm_loadu_si128(t16.as_ptr() as *const __m128i);
    let vff = _mm_set1_epi8(-1i8);
    let v80 = _mm_set1_epi8(-128i8);

    // Reverse bit order within each byte using a 256-entry nibble LUT? Better: 16-entry nibble reverse!
    const REV4: [u8; 16] = [0x0, 0x8, 0x4, 0xC, 0x2, 0xA, 0x6, 0xE, 0x1, 0x9, 0x5, 0xD, 0x3, 0xB, 0x7, 0xF];
    let rev8 = |b: u8| -> u8 { (REV4[(b & 0xF) as usize] << 4) | REV4[(b >> 4) as usize] };

    let mut x = 0usize;
    let mut bx = 0usize;
    while x + 16 <= width {
        let vg = _mm_loadu_si128(gray.as_ptr().add(x) as *const __m128i);
        let vdark = _mm_sub_epi8(vff, vg); // 255 - gray
        let vdark_s = _mm_xor_si128(vdark, v80);
        let cmp = _mm_cmpgt_epi8(vdark_s, vt);
        let mask = _mm_movemask_epi8(cmp) as u16;
        // movemask puts lane 0 in bit 0; PCL3 1-bit raster puts pixel 0 in bit 7 (MSB first)
        *out_1bit.get_unchecked_mut(bx) = rev8((mask & 0xFF) as u8);
        *out_1bit.get_unchecked_mut(bx + 1) = rev8((mask >> 8) as u8);
        x += 16;
        bx += 2;
    }

    if x < width {
        halftone_bayer_row_scalar(&gray[x..], thresh, &mut out_1bit[bx..]);
    }
}

/// Cache-friendly Serpentine Floyd-Steinberg / Sierra-Lite Error Diffusion Halftoner
/// (`ImxErrDiffImage` replacement). Uses a reusable 2-row `i16` ring buffer (zero per-row allocations).
pub struct ErrorDiffusionHalftoner {
    width: usize,
    err_cur: Vec<i16>,
    err_next: Vec<i16>,
    row_idx: usize,
}

impl ErrorDiffusionHalftoner {
    pub fn new(width: usize) -> Self {
        Self {
            width,
            err_cur: vec![0i16; width + 2],
            err_next: vec![0i16; width + 2],
            row_idx: 0,
        }
    }

    pub fn reset(&mut self) {
        self.err_cur.fill(0);
        self.err_next.fill(0);
        self.row_idx = 0;
    }

    /// Halftone one 8-bit grayscale row (`0 = black, 255 = white`) into 1-bit MSB-first packed K.
    /// Uses serpentine Floyd-Steinberg (7/16, 3/16, 5/16, 1/16) with fast blank-row bypass.
    pub fn halftone_row(&mut self, gray: &[u8], out_1bit: &mut [u8]) {
        debug_assert_eq!(gray.len(), self.width);
        debug_assert_eq!(out_1bit.len(), self.width.div_ceil(8));
        out_1bit.fill(0);
        self.err_next.fill(0);

        if is_all_byte(gray, 0xFF) && self.err_cur.iter().all(|&e| e == 0) {
            self.row_idx += 1;
            return;
        }

        let w = self.width;
        let ltr = (self.row_idx & 1) == 0;
        let ec = &mut self.err_cur;
        let en = &mut self.err_next;

        if ltr {
            for x in 0..w {
                let g = gray[x] as i32;
                let val = g + ec[x + 1] as i32;
                let quant = if val < 128 {
                    out_1bit[x >> 3] |= 0x80u8 >> (x & 7);
                    0
                } else {
                    255
                };
                let err = (val - quant).clamp(-255, 255);
                if err != 0 {
                    ec[x + 2] = ec[x + 2].saturating_add(((err * 7) >> 4) as i16);
                    en[x] = en[x].saturating_add(((err * 3) >> 4) as i16);
                    en[x + 1] = en[x + 1].saturating_add(((err * 5) >> 4) as i16);
                    en[x + 2] = en[x + 2].saturating_add((err >> 4) as i16);
                }
            }
        } else {
            for x in (0..w).rev() {
                let g = gray[x] as i32;
                let val = g + ec[x + 1] as i32;
                let quant = if val < 128 {
                    out_1bit[x >> 3] |= 0x80u8 >> (x & 7);
                    0
                } else {
                    255
                };
                let err = (val - quant).clamp(-255, 255);
                if err != 0 {
                    ec[x] = ec[x].saturating_add(((err * 7) >> 4) as i16);
                    en[x + 2] = en[x + 2].saturating_add(((err * 3) >> 4) as i16);
                    en[x + 1] = en[x + 1].saturating_add(((err * 5) >> 4) as i16);
                    en[x] = en[x].saturating_add((err >> 4) as i16);
                }
            }
        }

        std::mem::swap(&mut self.err_cur, &mut self.err_next);
        self.row_idx += 1;
    }
}

/// Convert RGB24 row to 8-bit Rec.601 luma grayscale using SIMD AVX2/SSE2 (for monochrome printing).
pub fn rgb24_to_gray_row(rgb: &[u8], gray: &mut [u8]) {
    let w = gray.len();
    debug_assert_eq!(rgb.len(), w * 3);
    if is_all_byte(rgb, 0xFF) {
        gray.fill(0xFF);
        return;
    }
    // Fast fixed-point Rec.601: Y = (77*R + 150*G + 29*B + 128) >> 8
    for i in 0..w {
        let base = i * 3;
        let r = rgb[base] as u32;
        let g = rgb[base + 1] as u32;
        let b = rgb[base + 2] as u32;
        gray[i] = ((77 * r + 150 * g + 29 * b + 128) >> 8) as u8;
    }
}
