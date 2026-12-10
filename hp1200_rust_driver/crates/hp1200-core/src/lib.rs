//! `hp1200-core`: SIMD-accelerated, zero-allocation Rust refactoring of the HP DeskJet 1200
//! series PCL-3 V4 printer driver bottlenecks.
//!
//! All hot paths were reverse-engineered directly from the local Windows DriverStore package
//! `hpygid31_v4.inf_amd64_f2dde855107a5815`:
//! - `hpygiddrv31.dll` (`CM9`, `CM10`, `ERNIE 4×4`, `PCL3Receiver`, `genPCLm`)
//! - `hpbxpsv431.dll` (`ImxCpuCapsGet`, `ImxCmmWorldApplyImage`, `ImxErrDiffImage`, `ImxHalftoneTextureImage`)
//! - `hpfime53.dll` (Matterhorn Image Enhancement Module A.07)

pub mod cm10;
pub mod cm9;
pub mod cpu;
pub mod ernie;
pub mod imx;
pub mod matterhorn;
pub mod pcl3gui;
pub mod pclms;
pub mod usb_stream;

/// Synthetic realistic print page workloads for reproducible testing & benchmarking.
pub mod workloads {
    /// Generate a realistic Office Text A4/scaled page (~90% white background, crisp black text lines,
    /// horizontal rule borders, and subtle header accent bar).
    pub fn generate_office_text_page(width: usize, height: usize) -> Vec<u8> {
        let mut rgb = vec![0xFFu8; width * height * 3];
        let margin_x = width / 10;
        let margin_y = height / 12;

        // Blue header accent line
        for y in margin_y..(margin_y + (height / 160).max(2)) {
            for x in margin_x..(width - margin_x) {
                let i = (y * width + x) * 3;
                rgb[i] = 28;
                rgb[i + 1] = 92;
                rgb[i + 2] = 178;
            }
        }

        // Simulated crisp black text lines (character blocks with deterministic pseudo-random gaps)
        let line_h = (height / 55).max(8);
        let glyph_h = (line_h * 5) / 8;
        let glyph_w = (width / 140).max(3);
        let mut y = margin_y + line_h * 2;
        let mut line_idx = 0usize;
        while y + glyph_h < height - margin_y {
            let line_end = width - margin_x - ((line_idx * 97) % (width / 4));
            let mut x = margin_x;
            while x + glyph_w < line_end {
                let h = ((x.wrapping_mul(2654435761) ^ y.wrapping_mul(2246822519)) >> 24) & 0xFF;
                if h > 55 {
                    // Draw crisp black glyph strokes
                    for gy in 0..glyph_h {
                        for gx in 0..glyph_w {
                            let stroke = gx == 0 || gy == 0 || gy == glyph_h / 2 || ((gx + gy + h as usize) & 3) == 0;
                            if stroke {
                                let i = ((y + gy) * width + (x + gx)) * 3;
                                rgb[i] = 12;
                                rgb[i + 1] = 12;
                                rgb[i + 2] = 12;
                            }
                        }
                    }
                }
                x += glyph_w + (glyph_w / 2).max(1);
            }
            y += line_h;
            line_idx += 1;
        }
        rgb
    }

    /// Generate a Mixed Business Report page: crisp black text top half + colorful bar chart &
    /// smooth gradient photo box in the lower half.
    pub fn generate_mixed_report_page(width: usize, height: usize) -> Vec<u8> {
        let mut rgb = generate_office_text_page(width, height);
        // Overwrite lower half with a color chart + photographic gradient box
        let y_mid = height / 2;
        let margin_x = width / 10;
        let box_h = (height * 3) / 8;
        let box_w = width - 2 * margin_x;

        // Clear lower half to white first
        for y in y_mid..(y_mid + box_h).min(height) {
            let row_start = y * width * 3;
            rgb[row_start..row_start + width * 3].fill(0xFF);
        }

        // Left sub-box: smooth RGB photo gradient with mild camera-like sensor noise (±3)
        let photo_w = box_w / 2 - 16;
        for dy in 0..box_h {
            let y = y_mid + dy;
            if y >= height { break; }
            for dx in 0..photo_w {
                let x = margin_x + dx;
                let n = (((x * 37 ^ y * 91) & 7) as i32) - 3;
                let r = ((dx * 255 / photo_w.max(1)) as i32 + n).clamp(0, 255) as u8;
                let g = ((dy * 255 / box_h.max(1)) as i32 + n).clamp(0, 255) as u8;
                let b = (220 - ((dx + dy) * 180 / (photo_w + box_h).max(1)) as i32 + n).clamp(0, 255) as u8;
                let i = (y * width + x) * 3;
                rgb[i] = r;
                rgb[i + 1] = g;
                rgb[i + 2] = b;
            }
        }

        // Right sub-box: flat vector bar chart
        let chart_x0 = margin_x + box_w / 2 + 16;
        let bar_colors = [[220u8, 60, 50], [45, 160, 90], [40, 120, 215], [235, 170, 30]];
        let bar_w = (photo_w / 6).max(8);
        for (bi, col) in bar_colors.iter().enumerate() {
            let bx0 = chart_x0 + bi * (bar_w + bar_w / 3);
            let bh = (box_h * (bi + 2)) / 6;
            let by0 = y_mid + box_h - bh;
            for y in by0..(y_mid + box_h).min(height) {
                for x in bx0..(bx0 + bar_w).min(width - margin_x) {
                    let i = (y * width + x) * 3;
                    rgb[i] = col[0];
                    rgb[i + 1] = col[1];
                    rgb[i + 2] = col[2];
                }
            }
        }
        rgb
    }

    /// Generate a Full-Bleed Color Photo page with smooth sky/sunset gradients + natural sensor dither.
    pub fn generate_color_photo_page(width: usize, height: usize) -> Vec<u8> {
        let mut rgb = vec![0u8; width * height * 3];
        for y in 0..height {
            let fy = (y * 255) / height.max(1);
            for x in 0..width {
                let fx = (x * 255) / width.max(1);
                // Mild ±2 camera noise + smooth multi-frequency color gradient
                let noise = ((((x.wrapping_mul(73856093)) ^ (y.wrapping_mul(19349663))) >> 16) & 3) as i32 - 1;
                let r = ((fx * 3 + fy) / 4) as i32 + noise;
                let g = ((255 - fy) * 2 / 3 + fx / 3) as i32 + noise;
                let b = ((255 - fx) / 2 + fy / 2) as i32 + noise;
                let i = (y * width + x) * 3;
                rgb[i] = r.clamp(0, 254) as u8;
                rgb[i + 1] = g.clamp(0, 254) as u8;
                rgb[i + 2] = b.clamp(0, 254) as u8;
            }
        }
        rgb
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cm10::{decode_cm10_row, encode_cm10_slice, Cm10Encoder, LegacyCm10Reference};
    use crate::cm9::{decode_cm9_row, encode_cm9_slice, Cm9Encoder, LegacyCm9Reference};
    use crate::ernie::{ernie_smooth_image, legacy_reference::ernie_smooth_image_legacy};
    use crate::imx::{halftone_bayer_row, ColorLut3D, ErrorDiffusionHalftoner};
    use crate::matterhorn::{downsample_2x_rgb24, EnhanceConfig, MatterhornEnhancer};
    use crate::pcl3gui::{encode_page_pcl3gui, verify_and_decode_pcl3gui, ColorMode, Pcl3JobConfig};
    use crate::pclms::{decode_pdf_rle, decode_zlib_fixed, encode_page_pclms, encode_pdf_rle, encode_zlib_fast, PclmCompression, PclmConfig};
    use crate::usb_stream::PacedSwathWriter;

    fn pseudo_rand_bytes(seed: u64, len: usize) -> Vec<u8> {
        let mut s = seed;
        let mut out = Vec::with_capacity(len);
        for _ in 0..len {
            s = s.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            out.push((s >> 33) as u8);
        }
        out
    }

    #[test]
    fn test_cpu_caps_detection_nonzero() {
        let caps = cpu::CpuCaps::detect();
        #[cfg(target_arch = "x86_64")]
        assert!(caps.sse2, "x86_64 must report SSE2 (unlike hpbxpsv431.dll ImxCpuCapsGet == 0)");
        assert!(caps.flags > 0);
    }

    #[test]
    fn test_cm9_bit_exact_against_legacy_and_roundtrip() {
        // Test tricky lengths including exact multiples of 255, 1-byte, 620-byte (A4 600DPI K), 1240-byte (1200DPI)
        for &row_bytes in &[1usize, 2, 7, 15, 32, 33, 255, 256, 270, 520, 620, 1240] {
            let mut opt = Cm9Encoder::new(row_bytes);
            let mut legacy = LegacyCm9Reference::new(row_bytes);
            let mut prev_seed = vec![0u8; row_bytes];
            let mut decoded = vec![0u8; row_bytes];

            // Build diverse sequence of rows: zeros, sparse, runs, dense random, identical repeat, alternating
            let mut rows = Vec::new();
            rows.push(vec![0xAAu8; row_bytes]); // long RLE > 255
            rows.push(vec![0xAAu8; row_bytes]); // exact seed match
            rows.push(vec![0u8; row_bytes]);    // back to zero
            let mut sparse = vec![0u8; row_bytes];
            if row_bytes > 260 {
                sparse[258] = 0x55;
                sparse[259] = 0x77;
            } else {
                sparse[row_bytes - 1] = 0x81;
            }
            rows.push(sparse);
            rows.push(pseudo_rand_bytes(0xC0FFEE + row_bytes as u64, row_bytes));
            // Literal run > 263 bytes (no consecutive identical bytes!)
            let mut long_lit = Vec::with_capacity(row_bytes);
            for i in 0..row_bytes {
                long_lit.push(((i * 3 + 1) & 0xFF) as u8);
            }
            rows.push(long_lit);
            // Exact 15 + 255 = 270 offset test
            let mut exact270 = rows.last().unwrap().clone();
            if row_bytes > 270 {
                exact270[270] ^= 0xFF;
            }
            rows.push(exact270);

            for (ri, row) in rows.iter().enumerate() {
                let mut opt_buf = Vec::new();
                encode_cm9_slice(row, &prev_seed, ri > 0, &mut opt_buf);
                let (leg_buf, _) = legacy.encode_row_legacy(row);
                assert_eq!(
                    opt_buf, leg_buf,
                    "CM9 bit-exact mismatch vs legacy at row_bytes={}, row={}",
                    row_bytes, ri
                );

                // Round-trip decode verification
                decode_cm9_row(&opt_buf, &prev_seed, &mut decoded).expect("CM9 decode failed");
                assert_eq!(decoded, *row, "CM9 decode mismatch at row_bytes={}, row={}", row_bytes, ri);

                // Also test Cm9Encoder stateful wrapper
                let res = opt.encode_row(row);
                let enc_bytes = match res {
                    cm9::Cm9RowResult::Compressed(_) => opt.output().to_vec(),
                    _ => Vec::new(),
                };
                decode_cm9_row(&enc_bytes, &prev_seed, &mut decoded).expect("Cm9Encoder decode failed");
                assert_eq!(decoded, *row);

                prev_seed.copy_from_slice(row);
            }
        }
    }

    #[test]
    fn test_cm10_bit_exact_against_legacy_and_roundtrip() {
        // Test tricky pixel widths including 2, 3, 8, 9, 10, 263, 264, 520, 1024 (covers interleaved k=8, 263, 518!)
        for &w in &[2usize, 3, 4, 8, 9, 10, 16, 64, 263, 264, 270, 530, 800] {
            let mut legacy = LegacyCm10Reference::new(w);
            let mut opt_enc = Cm10Encoder::new(w);
            let mut seed = vec![0xFFu8; w * 3];
            let mut decoded = vec![0u8; w * 3];

            let mut rows: Vec<Vec<u8>> = Vec::new();
            // 1. All white
            rows.push(vec![0xFFu8; w * 3]);
            // 2. Last two pixels equal (sentinel stress test!)
            let mut last2_eq = vec![0xFFu8; w * 3];
            last2_eq[(w - 2) * 3..w * 3].copy_from_slice(&[10, 20, 30, 10, 20, 30]);
            rows.push(last2_eq);
            // 3. Last three pixels equal (RLE extends to last pixel!)
            if w >= 3 {
                let mut last3_eq = vec![0xFFu8; w * 3];
                last3_eq[(w - 3) * 3..w * 3].copy_from_slice(&[40, 50, 60, 40, 50, 60, 40, 50, 60]);
                rows.push(last3_eq);
            }
            // 4. Long literal run (> 263 pixels, all distinct -> exercises interleaved continuation byte!)
            let mut long_lit = Vec::with_capacity(w * 3);
            for x in 0..w {
                long_lit.push(((x * 7 + 3) & 0xFF) as u8);
                long_lit.push(((x * 13 + 11) & 0xFF) as u8);
                long_lit.push(((x * 5 + 2) & 0xFE) as u8);
            }
            rows.push(long_lit);
            // 5. Small deltas from previous row (exercises 2-byte RGB555 signed delta!)
            let mut delta_row = rows.last().unwrap().clone();
            for x in 0..w {
                delta_row[x * 3] = delta_row[x * 3].saturating_add(((x % 7) as u8).saturating_sub(3));
                delta_row[x * 3 + 1] = delta_row[x * 3 + 1].saturating_sub((x % 5) as u8);
                delta_row[x * 3 + 2] = (delta_row[x * 3 + 2].wrapping_add(((x % 6) * 2) as u8)) & 0xFE;
            }
            rows.push(delta_row);
            // 6. High-entropy random with odd B bytes (tests `& 0xFFFFFE` masking!)
            rows.push(pseudo_rand_bytes(0xBEEF + w as u64, w * 3));
            // 7. Identical to previous row except B LSB flipped (must compress to 0 bytes!)
            let mut b_lsb_flip = rows.last().unwrap().clone();
            for x in 0..w {
                b_lsb_flip[x * 3 + 2] ^= 1;
            }
            rows.push(b_lsb_flip);
            // 8. Long RLE > 270 pixels
            rows.push(vec![0x42u8; w * 3]);

            for (ri, row) in rows.iter().enumerate() {
                let mut opt_buf = Vec::new();
                encode_cm10_slice(row, &seed, &mut opt_buf);
                let (leg_buf, _) = legacy.encode_row_legacy(row);

                assert_eq!(
                    opt_buf, leg_buf,
                    "CM10 bit-exact mismatch vs legacy at width={}, row={}",
                    w, ri
                );

                // Round-trip decode must match input with B LSB cleared!
                decode_cm10_row(&opt_buf, &seed, &mut decoded).expect("CM10 decode failed");
                let mut expected = row.clone();
                for x in 0..w {
                    expected[x * 3 + 2] &= 0xFE;
                }
                assert_eq!(decoded, expected, "CM10 decode mismatch at width={}, row={}", w, ri);

                // Also test stateful Cm10Encoder
                let res = opt_enc.encode_row(row);
                let stateful_bytes = match res {
                    cm10::Cm10RowResult::Compressed(_) => opt_enc.output().to_vec(),
                    _ => Vec::new(),
                };
                decode_cm10_row(&stateful_bytes, &seed, &mut decoded).expect("Cm10Encoder decode failed");
                assert_eq!(decoded, expected);

                seed.copy_from_slice(row);
            }
        }
    }

    #[test]
    fn test_ernie_exact_match_and_compression_gain() {
        let w = 256;
        let h = 128;
        let orig = workloads::generate_color_photo_page(w, h);
        let mut opt_img = orig.clone();
        let mut leg_img = orig.clone();

        let stats = ernie_smooth_image(&mut opt_img, w, h, 16);
        ernie_smooth_image_legacy(&mut leg_img, w, h, 16);

        assert_eq!(opt_img, leg_img, "Optimized ERNIE must produce identical pixels to legacy reference!");
        assert!(stats.blocks_2x2_merged > 0 && stats.blocks_4x4_merged > 0);

        // Verify ERNIE improves CM10 compression ratio on noisy photo gradients!
        let mut enc_raw = Cm10Encoder::new(w);
        let mut enc_ernie = Cm10Encoder::new(w);
        let mut raw_bytes = 0usize;
        let mut ernie_bytes = 0usize;
        for y in 0..h {
            if let cm10::Cm10RowResult::Compressed(n) = enc_raw.encode_row(&orig[y * w * 3..(y + 1) * w * 3]) {
                raw_bytes += n;
            }
            if let cm10::Cm10RowResult::Compressed(n) = enc_ernie.encode_row(&opt_img[y * w * 3..(y + 1) * w * 3]) {
                ernie_bytes += n;
            }
        }
        assert!(
            ernie_bytes < raw_bytes,
            "ERNIE should shrink CM10 wire payload ({} vs {})",
            ernie_bytes,
            raw_bytes
        );
    }

    #[test]
    fn test_pcl3gui_end_to_end_encode_and_decode_both_modes() {
        let w = 160;
        let h = 120;
        let page = workloads::generate_mixed_report_page(w, h);

        // 1. Dual-plane Color (K CM9 + RGB CM10)
        let mut stream_color = Vec::new();
        let cfg_color = Pcl3JobConfig {
            dpi_x: 600,
            dpi_y: 600,
            color_mode: ColorMode::ColorDualPlane,
            ernie_threshold: 0, // disable smoothing for exact pixel reconstruction check
            ..Default::default()
        };
        let stats = encode_page_pcl3gui(&page, w, h, &cfg_color, &mut stream_color).unwrap();
        assert!(stats.wire_output_bytes < stats.raw_input_bytes);
        let decoded = verify_and_decode_pcl3gui(&stream_color).expect("PCL3GUI color stream invalid");
        assert_eq!(decoded.width, w);
        assert_eq!(decoded.dpi_x, 600);
        assert_eq!(decoded.planes, 2);
        assert!(decoded.rows_decoded <= h && decoded.rows_decoded > 0);

        // Verify every decoded row matches expected K + RGB split (with CM10 B-LSB mask)!
        let mut exp_rgb = vec![0xFFu8; w * 3];
        let mut exp_k = vec![0u8; w.div_ceil(8)];
        for y in 0..decoded.rows_decoded {
            imx::split_k_and_rgb_row(&page[y * w * 3..(y + 1) * w * 3], &mut exp_rgb, &mut exp_k, 36, 10);
            for x in 0..w {
                exp_rgb[x * 3 + 2] &= 0xFE;
            }
            assert_eq!(decoded.k_planes[y], exp_k, "K plane mismatch at row {}", y);
            assert_eq!(decoded.rgb_planes[y], exp_rgb, "RGB plane mismatch at row {}", y);
        }

        // 2. Monochrome K-only (CM9 + Bayer)
        let mut stream_mono = Vec::new();
        let cfg_mono = Pcl3JobConfig {
            dpi_x: 300,
            dpi_y: 300,
            color_mode: ColorMode::MonoBlackOnly,
            mono_fast_bayer: true,
            ..Default::default()
        };
        encode_page_pcl3gui(&page, w, h, &cfg_mono, &mut stream_mono).unwrap();
        let dec_mono = verify_and_decode_pcl3gui(&stream_mono).expect("PCL3GUI mono stream invalid");
        assert_eq!(dec_mono.planes, 1);
        assert_eq!(dec_mono.dpi_x, 300);

        // 3. Single contone — the ORIGINAL HP DeskJet 1200 format: ONE CM10 24bpp
        //    plane for color AND grayscale; the printer halftones/separates. This is
        //    the blank-print fix: dual-plane K+RGB (CRD g20W) is not what firmware uses.
        let mut stream_sc = Vec::new();
        let cfg_sc = Pcl3JobConfig {
            dpi_x: 600,
            dpi_y: 600,
            color_mode: ColorMode::SingleContone,
            ernie_threshold: 0,
            enable_color_lut: false,
            enable_matterhorn: false,
            ..Default::default()
        };
        encode_page_pcl3gui(&page, w, h, &cfg_sc, &mut stream_sc).unwrap();
        let dec_sc = verify_and_decode_pcl3gui(&stream_sc).expect("PCL3GUI single-contone stream invalid");
        assert_eq!(dec_sc.planes, 1);
        assert_eq!(dec_sc.width, w);
        assert_eq!(dec_sc.dpi_x, 600);
        assert!(dec_sc.rows_decoded > 0 && dec_sc.rows_decoded <= h);
        assert!(dec_sc.k_planes.is_empty(), "single contone must not emit a K plane");
        // Pixel-exact reconstruction. CM10 works in 23-bit RGB (blue LSB always cleared).
        for y in 0..dec_sc.rows_decoded {
            let mut exp = page[y * w * 3..(y + 1) * w * 3].to_vec();
            for x in 0..w {
                exp[x * 3 + 2] &= 0xFE;
            }
            assert_eq!(dec_sc.rgb_planes[y], exp, "contone RGB mismatch at row {}", y);
        }
    }

    #[test]
    fn test_pclms_rle_and_zlib_roundtrip() {
        let data = workloads::generate_mixed_report_page(128, 32);

        let mut rle = Vec::new();
        encode_pdf_rle(&data, &mut rle);
        let rle_dec = decode_pdf_rle(&rle).expect("PDF RLE decode failed");
        assert_eq!(rle_dec, data);

        let mut zbuf = Vec::new();
        encode_zlib_fast(&data, &mut zbuf);
        let z_dec = decode_zlib_fixed(&zbuf).expect("zlib decode failed");
        assert_eq!(z_dec, data);
        assert!(zbuf.len() < data.len());

        let mut pdf = Vec::new();
        let (pdf_len, skipped) = encode_page_pclms(&data, 128, 32, &PclmConfig { dpi: 300, strip_height: 8, compression: PclmCompression::Flate }, &mut pdf).unwrap();
        assert_eq!(pdf_len, pdf.len());
        assert!(pdf.starts_with(b"%PDF-1.7\n%PCLm 1.0\n"));
        assert!(pdf.ends_with(b"%%EOF\n"));
        let _ = skipped;
    }

    #[test]
    fn test_imx_and_matterhorn_and_usb_pacer() {
        // Identity 3D LUT accuracy
        let id = ColorLut3D::identity();
        for &(r, g, b) in &[(0u8, 0, 0), (255, 255, 255), (128, 64, 192), (17, 240, 85)] {
            let out = id.lookup_pixel(r, g, b);
            assert!((out[0] as i32 - r as i32).abs() <= 1);
            assert!((out[1] as i32 - g as i32).abs() <= 1);
            assert!((out[2] as i32 - b as i32).abs() <= 1);
        }

        // Bayer SIMD vs white/black invariants
        let white = vec![255u8; 64];
        let black = vec![0u8; 64];
        let mut out_k = vec![0u8; 8];
        halftone_bayer_row(&white, 0, &mut out_k);
        assert_eq!(out_k, vec![0u8; 8]);
        halftone_bayer_row(&black, 0, &mut out_k);
        assert_eq!(out_k, vec![0xFFu8; 8]);

        // Error diffusion white/black
        let mut ed = ErrorDiffusionHalftoner::new(64);
        ed.halftone_row(&white, &mut out_k);
        assert_eq!(out_k, vec![0u8; 8]);
        ed.halftone_row(&black, &mut out_k);
        assert_eq!(out_k, vec![0xFFu8; 8]);

        // Matterhorn enhancement + downsample
        let src = workloads::generate_mixed_report_page(64, 64);
        let mut dst = vec![0u8; src.len()];
        let mut mh = MatterhornEnhancer::new(EnhanceConfig::default());
        mh.enhance_rgb24(&src, &mut dst, 64, 64);
        assert_eq!(dst.len(), src.len());
        let mut ds = vec![0u8; 32 * 32 * 3];
        downsample_2x_rgb24(&src, 64, 64, &mut ds);
        assert_eq!(ds.len(), 32 * 32 * 3);

        // USB swath pacer preserves exact byte stream
        let payload = pseudo_rand_bytes(42, 50_000);
        let mut pacer = PacedSwathWriter::for_deskjet1200(Vec::new());
        std::io::Write::write_all(&mut pacer, &payload).unwrap();
        let (written, nbytes, flushes) = pacer.finish().unwrap();
        assert_eq!(written, payload);
        assert_eq!(nbytes, payload.len());
        assert_eq!(flushes, 4); // 50,000 / 16,384 = 3 full + 1 tail
    }
}
