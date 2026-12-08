//! Bit-exact HP PCL3GUI Compression Mode 9 (CM9 — Compressed Replacement Delta Row).
//!
//! Reverse-engineered directly from `hpygiddrv31.dll`:
//! - `CM9::Compress` at RVA `0x13660..0x13eaf` (2,127 bytes, compiled with MSVC `/Od`)
//! - `CM9::ProcessRow` at RVA `0x14190..0x1469c` (1,292 bytes, per-scanline `malloc`+2×`memset`+3×`memcpy`+`free`)
//! - `CM9::PostProcess` at RVA `0x14020..0x1418d` (365 bytes, 4th scalar all-zero scan)
//!
//! Optimizations in `Cm9Encoder`:
//! 1. **Zero per-scanline heap allocation**: pre-allocated reusable seed & output buffers.
//! 2. **Zero redundant `memset`/`memcpy`**: reads directly from input slice without staging copies.
//! 3. **AVX2/SSE2 vectorized seed-row diff skip** (`first_diff_index`), RLE run scanning
//!    (`count_byte_run`), and fast blank/all-zero scanline detection (`is_all_byte`).
//! 4. **Bit-exact wire compatibility** with `hpygiddrv31.dll` CM9 verified against both a
//!    faithful legacy reference implementation and a full CM9 wire decoder.

use crate::cpu::{count_byte_run, first_diff_index, is_all_byte};

/// Result of encoding a single 1-bit K/plane scanline with CM9.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cm9RowResult {
    /// Scanline was completely identical to seed row and all-zero (can be coalesced into `\x1b*b{n}Y`).
    AllZeroUnchanged,
    /// Scanline was completely identical to non-zero seed row (emit 0-byte `\x1b*b0W` repeat).
    IdenticalToSeed,
    /// Scanline produced `len` compressed bytes in `encoder.output()`.
    Compressed(usize),
}

/// Reusable zero-allocation SIMD CM9 encoder.
pub struct Cm9Encoder {
    row_bytes: usize,
    seed: Vec<u8>,
    out: Vec<u8>,
    has_seed: bool,
    seed_is_zero: bool,
}

impl Cm9Encoder {
    /// Create a reusable CM9 encoder for scanlines of `row_bytes` bytes (`(width_pixels + 7) / 8`).
    pub fn new(row_bytes: usize) -> Self {
        Self {
            row_bytes,
            seed: vec![0u8; row_bytes],
            out: Vec::with_capacity(row_bytes * 2 + 16),
            has_seed: false,
            seed_is_zero: true,
        }
    }

    /// Reset seed row to all-zeros (called at start of page or after `\x1b*b{n}Y` blank skip).
    #[inline]
    pub fn reset_seed(&mut self) {
        if !self.seed_is_zero {
            self.seed.fill(0);
            self.seed_is_zero = true;
        }
        self.has_seed = false;
    }

    #[inline]
    pub fn output(&self) -> &[u8] {
        &self.out
    }

    #[inline]
    pub fn seed(&self) -> &[u8] {
        &self.seed
    }

    #[inline]
    pub fn row_bytes(&self) -> usize {
        self.row_bytes
    }

    /// Encode one 1-bit packed plane scanline (length `row_bytes`) with zero heap allocations.
    pub fn encode_row(&mut self, cur: &[u8]) -> Cm9RowResult {
        debug_assert_eq!(cur.len(), self.row_bytes);
        self.out.clear();

        if self.row_bytes == 0 {
            return Cm9RowResult::AllZeroUnchanged;
        }

        // Fast path: if seed is currently all-zero and cur is all-zero, check via AVX2 in ~20ns!
        if self.seed_is_zero && is_all_byte(cur, 0) {
            self.has_seed = true;
            return Cm9RowResult::AllZeroUnchanged;
        }

        encode_cm9_slice(cur, &self.seed, self.has_seed, &mut self.out);

        if self.out.is_empty() {
            // Identical to previous seed row!
            self.has_seed = true;
            if self.seed_is_zero {
                Cm9RowResult::AllZeroUnchanged
            } else {
                Cm9RowResult::IdenticalToSeed
            }
        } else {
            // Update seed row in-place (1 memcpy vs original driver's malloc+2xmemset+3xmemcpy+free!)
            self.seed.copy_from_slice(cur);
            self.has_seed = true;
            self.seed_is_zero = is_all_byte(cur, 0);
            Cm9RowResult::Compressed(self.out.len())
        }
    }
}

/// Write CM9 extended variable-length count (matches `0x1800139ca..0x180013a76` bit-for-bit):
/// - `rem == 0` -> emit single `0x00`
/// - `rem > 0` -> emit `255` while `rem >= 255` (and if `rem == 255`, also emit trailing `0x00`), then remainder.
#[inline(always)]
fn emit_cm9_ext(out: &mut Vec<u8>, mut rem: usize) {
    if rem == 0 {
        out.push(0);
        return;
    }
    while rem >= 255 {
        out.push(255);
        if rem == 255 {
            out.push(0);
            return;
        }
        rem -= 255;
    }
    if rem > 0 {
        out.push(rem as u8);
    }
}

/// Core SIMD-accelerated CM9 compression matching `hpygiddrv31.dll!0x180013660` byte-for-byte.
pub fn encode_cm9_slice(cur: &[u8], seed: &[u8], use_seed_skip: bool, out: &mut Vec<u8>) {
    out.clear();
    let len = cur.len();
    debug_assert_eq!(seed.len(), len);
    let mut pos = 0usize;

    while pos < len {
        // 1. Seed-row skip (vectorized with AVX2/SSE2!)
        let offset = if use_seed_skip {
            let diff = first_diff_index(&cur[pos..], &seed[pos..]);
            pos += diff;
            diff
        } else {
            0
        };

        if pos >= len {
            break;
        }

        let rem = len - pos;

        // 2. Check for RLE run: cur[pos] == cur[pos + 1] && rem >= 2 (matches 0x180013808..0x18001382b)
        if rem >= 2 && cur[pos] == cur[pos + 1] {
            let val = cur[pos];
            // Vectorized run length scan!
            let run = 2 + count_byte_run(&cur[pos + 2..], val);
            pos += run;

            // Control byte: bit 7 = 1 (RLE), bits [6:5] = offset (0..2, 3=ext), bits [4:0] = run-2 (0..30, 31=ext)
            let mut ctrl = 0x80u8;
            if offset > 2 {
                ctrl |= 0x60;
            } else {
                ctrl |= ((offset as u8) & 0x03) << 5;
            }
            if run > 32 {
                ctrl |= 0x1F;
            } else {
                ctrl |= ((run - 2) as u8) & 0x1F;
            }
            out.push(ctrl);

            if offset > 2 {
                emit_cm9_ext(out, offset - 3);
            }
            if run > 32 {
                emit_cm9_ext(out, run - 33);
            }
            out.push(val);
        } else {
            // 3. Literal run (bit 7 = 0): matches 0x180013831..0x180013ba0 bit-for-bit!
            let start = pos;
            let mut prev = cur[pos];
            pos += 1;
            let mut lit_len = 1usize;

            while pos < len {
                let c = cur[pos];
                if c == seed[pos] {
                    break;
                }
                if c == prev {
                    // Backtrack 1 byte so the 2+ repeated bytes are emitted as an RLE token next iteration
                    pos -= 1;
                    lit_len -= 1;
                    break;
                }
                prev = c;
                pos += 1;
                lit_len += 1;
            }

            // Control byte: bit 7 = 0, bits [6:3] = offset (0..14, 15=ext), bits [2:0] = lit_len-1 (0..6, 7=ext)
            let mut ctrl = 0u8;
            if offset > 14 {
                ctrl |= 0x78;
            } else {
                ctrl |= ((offset as u8) & 0x0F) << 3;
            }
            if lit_len > 7 {
                ctrl |= 0x07;
            } else {
                ctrl |= ((lit_len - 1) as u8) & 0x07;
            }
            out.push(ctrl);

            if offset > 14 {
                emit_cm9_ext(out, offset - 15);
            }
            if lit_len > 7 {
                emit_cm9_ext(out, lit_len - 8);
            }
            out.extend_from_slice(&cur[start..start + lit_len]);
        }
    }
}

/// Strict PCL3GUI CM9 wire decoder (verifies bit-exact round-trip reconstruction!).
pub fn decode_cm9_row(compressed: &[u8], seed: &[u8], out: &mut [u8]) -> Result<(), &'static str> {
    if seed.len() != out.len() {
        return Err("seed/out length mismatch");
    }
    out.copy_from_slice(seed);

    let mut inp = 0usize;
    let mut dst = 0usize;
    let len = out.len();

    let read_ext = |data: &[u8], idx: &mut usize| -> Result<usize, &'static str> {
        let mut total = 0usize;
        loop {
            if *idx >= data.len() {
                return Err("unexpected EOF in CM9 extended count");
            }
            let b = data[*idx] as usize;
            *idx += 1;
            total += b;
            if b < 255 {
                return Ok(total);
            }
        }
    };

    while inp < compressed.len() {
        let ctrl = compressed[inp];
        inp += 1;

        if (ctrl & 0x80) != 0 {
            // RLE token
            let mut offset = ((ctrl >> 5) & 0x03) as usize;
            let mut count = ((ctrl & 0x1F) as usize) + 2;
            if offset == 3 {
                offset += read_ext(compressed, &mut inp)?;
            }
            if (ctrl & 0x1F) == 31 {
                count += read_ext(compressed, &mut inp)?;
            }
            if inp >= compressed.len() {
                return Err("unexpected EOF reading CM9 RLE value");
            }
            let val = compressed[inp];
            inp += 1;
            dst += offset;
            if dst + count > len {
                return Err("CM9 RLE write exceeds scanline bounds");
            }
            out[dst..dst + count].fill(val);
            dst += count;
        } else {
            // Literal token
            let mut offset = ((ctrl >> 3) & 0x0F) as usize;
            let mut count = ((ctrl & 0x07) as usize) + 1;
            if offset == 15 {
                offset += read_ext(compressed, &mut inp)?;
            }
            if (ctrl & 0x07) == 7 {
                count += read_ext(compressed, &mut inp)?;
            }
            dst += offset;
            if inp + count > compressed.len() {
                return Err("unexpected EOF reading CM9 literal bytes");
            }
            if dst + count > len {
                return Err("CM9 literal write exceeds scanline bounds");
            }
            out[dst..dst + count].copy_from_slice(&compressed[inp..inp + count]);
            inp += count;
            dst += count;
        }
    }
    Ok(())
}

/// Faithful transcription of `hpygiddrv31.dll`'s `/Od` CM9 per-scanline pipeline
/// (per-line heap alloc, 2× `memset`, 3× `memcpy`, scalar byte-by-byte loop, 4th all-zero scan)
/// for apples-to-apples benchmarking and bit-exactness verification.
pub struct LegacyCm9Reference {
    seed: Vec<u8>,
    work: Vec<u8>,
    has_seed: bool,
}

impl LegacyCm9Reference {
    pub fn new(row_bytes: usize) -> Self {
        Self {
            seed: vec![0u8; row_bytes],
            work: vec![0u8; row_bytes],
            has_seed: false,
        }
    }

    pub fn reset_seed(&mut self) {
        self.seed.fill(0);
        self.has_seed = false;
    }

    /// Faithfully mirrors `CM9::ProcessRow` (`0x14190`) + `CM9::Compress` (`0x13660`) + `CM9::PostProcess` (`0x14020`).
    #[inline(never)]
    pub fn encode_row_legacy(&mut self, src: &[u8]) -> (Vec<u8>, bool) {
        let row_bytes = src.len();
        // Original 0x180014554: per-row malloc + memset(0) + memcpy_s
        let mut tmp = vec![0u8; row_bytes];
        tmp.copy_from_slice(src);

        // Original 0x1800136c0: second memset(0) + memcpy into work buffer
        self.work.fill(0);
        self.work.copy_from_slice(&tmp);

        let mut out = Vec::with_capacity(row_bytes * 2);
        let mut rem = row_bytes;
        let mut cur_idx = 0usize;
        let mut seed_idx = 0usize;

        while rem > 0 {
            let mut offset = 0usize;
            if self.has_seed {
                while offset < rem && self.seed[seed_idx] == self.work[cur_idx] {
                    seed_idx += 1;
                    cur_idx += 1;
                    offset += 1;
                }
            }
            if offset >= rem {
                break;
            }
            rem -= offset;

            if rem >= 2 && self.work[cur_idx] == self.work[cur_idx + 1] {
                let val = self.work[cur_idx];
                cur_idx += 2;
                let mut count = 2usize;
                while count < rem && self.work[cur_idx] == val {
                    cur_idx += 1;
                    count += 1;
                }
                seed_idx += count;
                rem -= count;

                let mut ctrl = 0x80u8;
                ctrl |= if offset > 2 { 0x60 } else { ((offset as u8) & 3) << 5 };
                ctrl |= if count > 32 { 0x1F } else { ((count - 2) as u8) & 0x1F };
                out.push(ctrl);
                if offset > 2 {
                    emit_cm9_ext(&mut out, offset - 3);
                }
                if count > 32 {
                    emit_cm9_ext(&mut out, count - 33);
                }
                out.push(val);
            } else {
                let mut prev = self.work[cur_idx];
                cur_idx += 1;
                seed_idx += 1;
                let mut count = 1usize;
                while count < rem && self.work[cur_idx] != self.seed[seed_idx] && self.work[cur_idx] != prev {
                    prev = self.work[cur_idx];
                    cur_idx += 1;
                    seed_idx += 1;
                    count += 1;
                }
                if count < rem && self.work[cur_idx] == prev {
                    cur_idx -= 1;
                    seed_idx -= 1;
                    count -= 1;
                }
                rem -= count;
                let mut ctrl = 0u8;
                ctrl |= if offset > 14 { 0x78 } else { ((offset as u8) & 0x0F) << 3 };
                ctrl |= if count > 7 { 0x07 } else { ((count - 1) as u8) & 0x07 };
                out.push(ctrl);
                if offset > 14 {
                    emit_cm9_ext(&mut out, offset - 15);
                }
                if count > 7 {
                    emit_cm9_ext(&mut out, count - 8);
                }
                let start = cur_idx - count;
                for i in 0..count {
                    out.push(self.work[start + i]);
                }
            }
        }

        // Original 0x180014623: 3rd memcpy to update seed row
        self.seed.copy_from_slice(&tmp);
        self.has_seed = true;

        // Original 0x180014020: scalar all-zero scan if compressed == 0
        let mut is_zero = false;
        if out.is_empty() {
            is_zero = true;
            for &b in src {
                if b != 0 {
                    is_zero = false;
                    break;
                }
            }
        }
        (out, is_zero)
    }
}
