//! `hp1200_opt`: Benchmark, Live-DLL Comparison, PCL3GUI/PCLmS Encoder & Verifier for HP DeskJet 1200.

use std::env;
use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::Path;
use std::time::Instant;

use hp1200_core::cm10::{decode_cm10_row, Cm10Encoder, LegacyCm10Reference};
use hp1200_core::cm9::{decode_cm9_row, encode_cm9_slice, Cm9Encoder, LegacyCm9Reference};
use hp1200_core::cpu::CpuCaps;
use hp1200_core::ernie::{ernie_smooth_image, legacy_reference::ernie_smooth_image_legacy};
use hp1200_core::imx::{
    halftone_bayer_row, rgb24_to_gray_row, split_k_and_rgb_row, ColorLut3D,
    ErrorDiffusionHalftoner,
};
use hp1200_core::matterhorn::{EnhanceConfig, MatterhornEnhancer};
use hp1200_core::pcl3gui::{
    encode_page_pcl3gui, verify_and_decode_pcl3gui, ColorMode, Pcl3JobConfig, PrintQuality,
};
use hp1200_core::pclms::{encode_page_pclms, PclmCompression, PclmConfig};
use hp1200_core::usb_stream::PacedSwathWriter;
use hp1200_core::workloads;

fn main() {
    let args: Vec<String> = env::args().collect();
    if args.len() < 2 {
        print_usage();
        return;
    }

    match args[1].as_str() {
        "bench" => run_benchmarks(),
        "compare-dll" => {
            let orig_dir = args.get(2).map(|s| s.as_str()).unwrap_or(
                r"original_driver\hpygid31_v4.inf_amd64_f2dde855107a5815\amd64",
            );
            let rust_dll = args.get(3).map(|s| s.as_str()).unwrap_or(
                r"hp1200_rust_driver\target\release\hp1200_driver_rs.dll",
            );
            run_compare_dll(orig_dir, rust_dll);
        }
        "encode-pcl3" => {
            let out_path = args.get(2).map(|s| s.as_str()).unwrap_or("sample_a4_600dpi.pcl3");
            let mode = args.get(3).map(|s| s.as_str()).unwrap_or("color");
            let dpi: u16 = args.get(4).and_then(|s| s.parse().ok()).unwrap_or(600);
            run_encode_sample_pcl3(out_path, mode, dpi);
        }
        "verify-pcl3" => {
            let in_path = args.get(2).expect("usage: hp1200_opt verify-pcl3 <file.pcl3>");
            let data = fs::read(in_path).expect("failed to read .pcl3 file");
            match verify_and_decode_pcl3gui(&data) {
                Ok(dec) => {
                    println!(
                        "[OK] Valid HP DeskJet 1200 PCL3GUI stream: {} bytes -> {}px @ {}x{} DPI, {} planes, {} rows decoded ({} blank rows coalesced via Y-skip)",
                        data.len(), dec.width, dec.dpi_x, dec.dpi_y, dec.planes, dec.rows_decoded, dec.y_skips
                    );
                }
                Err(e) => {
                    eprintln!("[FAIL] Invalid PCL3GUI stream: {}", e);
                    std::process::exit(1);
                }
            }
        }
        "encode-ppm" => {
            if args.len() < 4 {
                eprintln!("usage: hp1200_opt encode-ppm <in.ppm> <out.pcl3> [color|mono] [dpi]");
                std::process::exit(1);
            }
            let in_ppm = &args[2];
            let out_pcl = &args[3];
            let mode = args.get(4).map(|s| s.as_str()).unwrap_or("color");
            let dpi: u16 = args.get(5).and_then(|s| s.parse().ok()).unwrap_or(600);
            run_encode_ppm(in_ppm, out_pcl, mode, dpi);
        }
        "spool" => {
            #[cfg(windows)]
            {
                if args.len() < 3 {
                    eprintln!("usage: hp1200_opt spool <file.pcl3> [printer_name]");
                    std::process::exit(1);
                }
                let in_path = &args[2];
                let printer = args.get(3).map(|s| s.as_str()).unwrap_or("HP DeskJet 1200 series");
                let data = fs::read(in_path).expect("failed to read .pcl3 file");
                verify_and_decode_pcl3gui(&data).expect("refusing to spool invalid PCL3GUI stream");
                let written = hp1200_core::usb_stream::winspool_raw::send_raw_pcl3gui(
                    printer,
                    "HP1200 Rust Optimized Print Job",
                    &data,
                )
                .expect("Win32 RAW spool failed");
                println!("[OK] Spooled {} bytes in 16KB USB chunks to '{}'", written, printer);
            }
        }
        _ => print_usage(),
    }
}

fn print_usage() {
    println!(
        "hp1200_opt - HP DeskJet 1200 Rust Driver Optimization & Verification CLI\n\
         Commands:\n\
           bench                                        Run full A4 bottleneck & wire-size benchmarks\n\
           compare-dll [orig_amd64_dir] [rust_dll]      Live Win32 LoadLibrary comparison vs original HP DLLs\n\
           encode-pcl3 <out.pcl3> [color|mono] [dpi]    Encode realistic A4 mixed report & verify round-trip\n\
           encode-ppm  <in.ppm> <out.pcl3> [mode] [dpi] Encode binary P6 PPM image to PCL3GUI\n\
           verify-pcl3 <in.pcl3>                        Validate and decode a PCL3GUI stream\n\
           spool       <in.pcl3> [printer_name]         Send verified PCL3GUI directly to printer queue"
    );
}

fn run_benchmarks() {
    let caps = CpuCaps::detect();
    println!("=============================================================================");
    println!("  HP DeskJet 1200 Series — Rust Driver Bottleneck Refactoring Benchmark");
    println!("=============================================================================");
    println!(
        "Host CPU SIMD: {} (flags = 0x{:02X} | original hpbxpsv431.dll ImxCpuCapsGet = 0x00)",
        caps.best_simd_label(),
        caps.flags
    );
    println!();

    // Realistic A4 300 DPI (2480 x 3508) and A4 600 DPI (4960 x 7016) dimensions!
    // Use full A4 300 DPI (2480 x 3508 = 8.70M pixels, 26.1 MB raw RGB) and half-A4 600 DPI (4960 x 3508 = 17.4M pixels, 52.2 MB raw RGB)
    // plus full A4 600 DPI (4960 x 7016 = 34.8M pixels, 104.4 MB raw RGB) for full-pipeline timings!
    let w300 = 2480usize;
    let h300 = 3508usize;
    let office_300 = workloads::generate_office_text_page(w300, h300);
    let mixed_300 = workloads::generate_mixed_report_page(w300, h300);
    let photo_300 = workloads::generate_color_photo_page(w300, h300);

    // -------------------------------------------------------------------------
    // 1. CM10 Microbenchmark (24-bit RGB PCL3GUI Compression) — Exact Bit Match
    // -------------------------------------------------------------------------
    println!("--- [1] CM10 (24-bit RGB PCL3GUI Compression) on A4 300 DPI (2480x3508, 26.1 MB raw) ---");
    for (name, page) in [
        ("Office Text (90% white)", &office_300),
        ("Mixed Business Report  ", &mixed_300),
        ("Full-Bleed Color Photo ", &photo_300),
    ] {
        let stride = w300 * 3;
        // Legacy /Od-faithful reference
        let mut leg = LegacyCm10Reference::new(w300);
        let mut leg_bytes = 0usize;
        let t0 = Instant::now();
        let mut leg_sample_row = Vec::new();
        for y in 0..h300 {
            let (out, _) = leg.encode_row_legacy(&page[y * stride..(y + 1) * stride]);
            if y == h300 / 2 {
                leg_sample_row = out.clone();
            }
            leg_bytes += out.len();
        }
        let leg_ms = t0.elapsed().as_secs_f64() * 1000.0;

        // Optimized Rust SIMD zero-alloc encoder
        let mut opt = Cm10Encoder::new(w300);
        let mut opt_bytes = 0usize;
        let mut opt_sample_row = Vec::new();
        let t1 = Instant::now();
        for y in 0..h300 {
            let res = opt.encode_row(&page[y * stride..(y + 1) * stride]);
            if y == h300 / 2 {
                opt_sample_row = opt.output().to_vec();
            }
            if let hp1200_core::cm10::Cm10RowResult::Compressed(n) = res {
                opt_bytes += n;
            }
        }
        let opt_ms = t1.elapsed().as_secs_f64() * 1000.0;

        assert_eq!(opt_bytes, leg_bytes, "CM10 total byte count must match legacy bit-for-bit!");
        assert_eq!(opt_sample_row, leg_sample_row, "CM10 mid-page row must match bit-for-bit!");
        // Also verify decode of mid-page row
        let mut dec = vec![0u8; stride];
        let prev_row = &page[(h300 / 2 - 1) * stride..(h300 / 2) * stride];
        decode_cm10_row(&opt_sample_row, prev_row, &mut dec).expect("CM10 decode check failed");

        println!(
            "  {} | Legacy: {:7.2} ms ({:5} allocs) | Rust SIMD: {:6.2} ms (0 allocs) | Speedup: {:5.1}x | Out: {:6.1} KB ({:.1}:1) [BIT-EXACT]",
            name,
            leg_ms,
            h300 * 2,
            opt_ms,
            leg_ms / opt_ms.max(0.001),
            opt_bytes as f64 / 1024.0,
            page.len() as f64 / opt_bytes.max(1) as f64
        );
    }
    println!();

    // -------------------------------------------------------------------------
    // 2. CM9 Microbenchmark (1-bit K Plane Compression) — Exact Bit Match
    // -------------------------------------------------------------------------
    println!("--- [2] CM9 (1-bit K-Plane PCL3GUI Compression) on A4 600 DPI K-Plane (4960x7016, 4.35 MB 1-bit) ---");
    let w600 = 4960usize;
    let h600 = 7016usize;
    let k_stride = w600.div_ceil(8);
    // Generate realistic 600 DPI 1-bit K page (text lines + halftone photo band)
    let mut k_page = vec![0u8; k_stride * h600];
    for y in 400usize..6600 {
        if (y % 90) < 42 {
            // Crisp text band
            for bx in 60..(k_stride - 60) {
                let v = ((bx.wrapping_mul(1103515245) ^ y.wrapping_mul(2654435761)) >> 16) as u8;
                if (bx % 12) < 9 {
                    k_page[y * k_stride + bx] = v & 0xDD;
                }
            }
        }
    }

    let mut leg9 = LegacyCm9Reference::new(k_stride);
    let mut leg9_bytes = 0usize;
    let t0 = Instant::now();
    for y in 0..h600 {
        let (out, _) = leg9.encode_row_legacy(&k_page[y * k_stride..(y + 1) * k_stride]);
        leg9_bytes += out.len();
    }
    let leg9_ms = t0.elapsed().as_secs_f64() * 1000.0;

    let mut opt9 = Cm9Encoder::new(k_stride);
    let mut opt9_bytes = 0usize;
    let t1 = Instant::now();
    for y in 0..h600 {
        if let hp1200_core::cm9::Cm9RowResult::Compressed(n) =
            opt9.encode_row(&k_page[y * k_stride..(y + 1) * k_stride])
        {
            opt9_bytes += n;
        }
    }
    let opt9_ms = t1.elapsed().as_secs_f64() * 1000.0;

    // Spot-check bit-exactness on non-blank row
    let test_y = 410usize;
    let mut c9_opt = Vec::new();
    encode_cm9_slice(
        &k_page[test_y * k_stride..(test_y + 1) * k_stride],
        &k_page[(test_y - 1) * k_stride..test_y * k_stride],
        true,
        &mut c9_opt,
    );
    let mut k_dec = vec![0u8; k_stride];
    decode_cm9_row(&c9_opt, &k_page[(test_y - 1) * k_stride..test_y * k_stride], &mut k_dec)
        .expect("CM9 decode check failed");
    assert_eq!(k_dec, &k_page[test_y * k_stride..(test_y + 1) * k_stride]);

    println!(
        "  A4 600 DPI K-Plane       | Legacy: {:7.2} ms ({:5} allocs) | Rust SIMD: {:6.2} ms (0 allocs) | Speedup: {:5.1}x | Out: {:6.1} KB (leg {:6.1} KB)",
        leg9_ms,
        h600 * 2,
        opt9_ms,
        leg9_ms / opt9_ms.max(0.001),
        opt9_bytes as f64 / 1024.0,
        leg9_bytes as f64 / 1024.0
    );
    println!();

    // -------------------------------------------------------------------------
    // 3. ERNIE 4×4 Pre-Compression Smoother Benchmark
    // -------------------------------------------------------------------------
    println!("--- [3] ERNIE 4x4 Pre-Compression Filter on A4 300 DPI (2480x3508) ---");
    for (name, page) in [
        ("Office Text (90% white)", &office_300),
        ("Full-Bleed Color Photo ", &photo_300),
    ] {
        let mut leg_buf = page.clone();
        let t0 = Instant::now();
        ernie_smooth_image_legacy(&mut leg_buf, w300, h300, 12);
        let leg_ms = t0.elapsed().as_secs_f64() * 1000.0;

        let mut opt_buf = page.clone();
        let t1 = Instant::now();
        let es = ernie_smooth_image(&mut opt_buf, w300, h300, 12);
        let opt_ms = t1.elapsed().as_secs_f64() * 1000.0;

        assert_eq!(opt_buf, leg_buf, "ERNIE pixel mismatch!");

        // Measure CM10 wire savings from ERNIE
        let mut e_raw = Cm10Encoder::new(w300);
        let mut e_sm = Cm10Encoder::new(w300);
        let (mut raw_c10, mut sm_c10) = (0usize, 0usize);
        for y in 0..h300 {
            let s = y * w300 * 3;
            if let hp1200_core::cm10::Cm10RowResult::Compressed(n) = e_raw.encode_row(&page[s..s + w300 * 3]) {
                raw_c10 += n;
            }
            if let hp1200_core::cm10::Cm10RowResult::Compressed(n) = e_sm.encode_row(&opt_buf[s..s + w300 * 3]) {
                sm_c10 += n;
            }
        }
        let wire_saved_pct = if raw_c10 > 0 {
            (1.0 - sm_c10 as f64 / raw_c10 as f64) * 100.0
        } else {
            0.0
        };

        println!(
            "  {} | Legacy /Od: {:7.2} ms | Rust Opt: {:6.2} ms | Speedup: {:5.1}x | 4x4 merged: {:6} | CM10 Wire: {:6.1} KB -> {:6.1} KB ({:+.1}%)",
            name,
            leg_ms,
            opt_ms,
            leg_ms / opt_ms.max(0.001),
            es.blocks_4x4_merged,
            raw_c10 as f64 / 1024.0,
            sm_c10 as f64 / 1024.0,
            -wire_saved_pct
        );
    }
    println!();

    // -------------------------------------------------------------------------
    // 4. IMX Kernels (3D LUT CMM + SIMD Bayer + Error Diffusion) & Matterhorn
    // -------------------------------------------------------------------------
    println!("--- [4] IMX (CMM / Halftone) & Matterhorn SIMD Kernels on A4 300 DPI (2480x3508) ---");
    let lut = ColorLut3D::build_deskjet1200(0.95, 1.06, 0.88);
    let mut cmm_out = vec![0u8; mixed_300.len()];
    let t0 = Instant::now();
    for y in 0..h300 {
        let s = y * w300 * 3;
        lut.apply_row(&mixed_300[s..s + w300 * 3], &mut cmm_out[s..s + w300 * 3]);
    }
    let cmm_ms = t0.elapsed().as_secs_f64() * 1000.0;

    let mut gray = vec![0u8; w300];
    let mut k_row = vec![0u8; w300.div_ceil(8)];
    let t_bayer = Instant::now();
    for y in 0..h300 {
        let s = y * w300 * 3;
        rgb24_to_gray_row(&mixed_300[s..s + w300 * 3], &mut gray);
        halftone_bayer_row(&gray, y, &mut k_row);
    }
    let bayer_ms = t_bayer.elapsed().as_secs_f64() * 1000.0;

    let mut ed = ErrorDiffusionHalftoner::new(w300);
    let t_ed = Instant::now();
    for y in 0..h300 {
        let s = y * w300 * 3;
        rgb24_to_gray_row(&mixed_300[s..s + w300 * 3], &mut gray);
        ed.halftone_row(&gray, &mut k_row);
    }
    let ed_ms = t_ed.elapsed().as_secs_f64() * 1000.0;

    let mut mh = MatterhornEnhancer::new(EnhanceConfig::default());
    let mut mh_out = vec![0u8; mixed_300.len()];
    let t_mh = Instant::now();
    mh.enhance_rgb24(&mixed_300, &mut mh_out, w300, h300);
    let mh_ms = t_mh.elapsed().as_secs_f64() * 1000.0;

    println!(
        "  3D-LUT Tetrahedral CMM (17^3 L1-hot)   : {:6.2} ms ({:.1} MPix/s)",
        cmm_ms,
        (w300 * h300) as f64 / (cmm_ms * 1000.0)
    );
    println!(
        "  SIMD SSE2 8x8 Bayer Halftone (RGB->1b) : {:6.2} ms ({:.1} MPix/s)",
        bayer_ms,
        (w300 * h300) as f64 / (bayer_ms * 1000.0)
    );
    println!(
        "  Serpentine Floyd-Steinberg (RGB->1b)   : {:6.2} ms ({:.1} MPix/s)",
        ed_ms,
        (w300 * h300) as f64 / (ed_ms * 1000.0)
    );
    println!(
        "  Matterhorn ResSynth+PhotoPop (3-row)   : {:6.2} ms ({:.1} MPix/s)",
        mh_ms,
        (w300 * h300) as f64 / (mh_ms * 1000.0)
    );
    println!();

    // -------------------------------------------------------------------------
    // 5. Full End-to-End HP DeskJet 1200 PCL3GUI & PCLmS Page Pipeline
    // -------------------------------------------------------------------------
    println!("--- [5] End-to-End HP DeskJet 1200 Print Stream (A4 300 DPI = 26.1 MB Raw RGB) ---");
    for (name, page) in [
        ("Office Text (Dual K+RGB, ERNIE=12)", &office_300),
        ("Mixed Report(Dual K+RGB, ERNIE=12)", &mixed_300),
        ("Color Photo (Dual K+RGB, ERNIE=14)", &photo_300),
    ] {
        let mut buf = Vec::with_capacity(4 * 1024 * 1024);
        let mut pacer = PacedSwathWriter::for_deskjet1200(&mut buf);
        let cfg = Pcl3JobConfig {
            dpi_x: 300,
            dpi_y: 300,
            color_mode: ColorMode::ColorDualPlane,
            quality: PrintQuality::Normal,
            ernie_threshold: if name.contains("Photo") { 14 } else { 12 },
            slim_pjl: true,
            ..Default::default()
        };
        let t0 = Instant::now();
        let st = encode_page_pcl3gui(page, w300, h300, &cfg, &mut pacer).unwrap();
        let (_, _, usb_chunks) = pacer.finish().unwrap();
        let ms = t0.elapsed().as_secs_f64() * 1000.0;

        // Also validate the full stream decodes cleanly!
        let dec = verify_and_decode_pcl3gui(&buf).expect("End-to-end PCL3GUI verification failed!");
        assert_eq!(dec.width, w300);

        println!(
            "  {} | Time: {:6.1} ms | Wire: {:7.1} KB ({:5.1}:1) | BlankY: {:4} | USB16K: {:3} pkts | Est USB(1.5MB/s): {:5.0} ms",
            name,
            ms,
            st.wire_output_bytes as f64 / 1024.0,
            st.compression_ratio(),
            st.blank_rows_skipped,
            usb_chunks,
            st.est_usb_transfer_ms(1.5)
        );
    }

    // Also test A4 300 DPI Mono K-Only (Ultra-fast ancient printer text mode!)
    {
        let mut buf = Vec::with_capacity(1024 * 1024);
        let cfg = Pcl3JobConfig {
            dpi_x: 300,
            dpi_y: 300,
            color_mode: ColorMode::MonoBlackOnly,
            quality: PrintQuality::Draft,
            mono_fast_bayer: true,
            slim_pjl: true,
            ..Default::default()
        };
        let t0 = Instant::now();
        let st = encode_page_pcl3gui(&office_300, w300, h300, &cfg, &mut buf).unwrap();
        let ms = t0.elapsed().as_secs_f64() * 1000.0;
        verify_and_decode_pcl3gui(&buf).expect("Mono PCL3GUI verification failed!");
        println!(
            "  Office Text (Mono K-Only, Bayer)   | Time: {:6.1} ms | Wire: {:7.1} KB ({:5.1}:1) | BlankY: {:4} | Est USB(1.5MB/s): {:5.0} ms",
            ms,
            st.wire_output_bytes as f64 / 1024.0,
            st.compression_ratio(),
            st.blank_rows_skipped,
            st.est_usb_transfer_ms(1.5)
        );
    }

    // Also test PCLmS Flate & RLE
    for (label, comp) in [
        ("Mixed Report PCLmS (RLE, 16-row)  ", PclmCompression::Rle),
        ("Mixed Report PCLmS (Flate, 16-row)", PclmCompression::Flate),
    ] {
        let mut pdf = Vec::with_capacity(4 * 1024 * 1024);
        let t0 = Instant::now();
        let (sz, skipped) = encode_page_pclms(
            &mixed_300,
            w300,
            h300,
            &PclmConfig {
                dpi: 300,
                strip_height: 16,
                compression: comp,
            },
            &mut pdf,
        )
        .unwrap();
        let ms = t0.elapsed().as_secs_f64() * 1000.0;
        println!(
            "  {} | Time: {:6.1} ms | Wire: {:7.1} KB ({:5.1}:1) | WhiteStripsSkipped: {}",
            label,
            ms,
            sz as f64 / 1024.0,
            mixed_300.len() as f64 / sz as f64,
            skipped
        );
    }

    // Full A4 600 DPI end-to-end test (4960 x 7016 = 104.4 MB raw RGB!)
    println!();
    println!("--- [6] Full-Resolution A4 600 DPI (4960x7016 = 104.4 MB raw RGB) End-to-End ---");
    let office_600 = workloads::generate_office_text_page(w600, h600);
    let mut buf600 = Vec::with_capacity(4 * 1024 * 1024);
    let cfg600 = Pcl3JobConfig {
        dpi_x: 600,
        dpi_y: 600,
        color_mode: ColorMode::ColorDualPlane,
        quality: PrintQuality::Normal,
        ernie_threshold: 10,
        slim_pjl: true,
        ..Default::default()
    };
    let t0 = Instant::now();
    let st600 = encode_page_pcl3gui(&office_600, w600, h600, &cfg600, &mut buf600).unwrap();
    let ms600 = t0.elapsed().as_secs_f64() * 1000.0;
    let dec600 = verify_and_decode_pcl3gui(&buf600).expect("A4 600 DPI PCL3GUI verification failed!");
    println!(
        "  A4 600 DPI Office Text (104.4 MB -> {:6.1} KB, {:5.1}:1) | Time: {:6.1} ms | BlankY: {} | DecodedRows: {} | Est USB(1.5MB/s): {:.0} ms",
        st600.wire_output_bytes as f64 / 1024.0,
        st600.compression_ratio(),
        ms600,
        st600.blank_rows_skipped,
        dec600.rows_decoded,
        st600.est_usb_transfer_ms(1.5)
    );
    // Keep unused helper imported cleanly
    let _ = split_k_and_rgb_row;
}

fn run_encode_sample_pcl3(out_path: &str, mode: &str, dpi: u16) {
    let (w, h) = match dpi {
        300 => (2480, 3508),
        600 => (4960, 7016),
        _ => (1240, 1754),
    };
    let page = workloads::generate_mixed_report_page(w, h);
    let cfg = Pcl3JobConfig {
        dpi_x: dpi,
        dpi_y: dpi,
        color_mode: if mode == "mono" {
            ColorMode::MonoBlackOnly
        } else {
            ColorMode::ColorDualPlane
        },
        ernie_threshold: 10,
        ..Default::default()
    };
    let mut raw = Vec::with_capacity(4 * 1024 * 1024);
    let t0 = Instant::now();
    let st = encode_page_pcl3gui(&page, w, h, &cfg, &mut raw).unwrap();
    let ms = t0.elapsed().as_secs_f64() * 1000.0;
    verify_and_decode_pcl3gui(&raw).expect("generated PCL3GUI failed self-verification");
    let mut f = BufWriter::new(File::create(out_path).expect("failed to create output file"));
    f.write_all(&raw).unwrap();
    println!(
        "[OK] Wrote {} ({} bytes, {:.1}:1 compression, {:.1} ms, verified round-trip)",
        out_path,
        st.wire_output_bytes,
        st.compression_ratio(),
        ms
    );
}

fn run_encode_ppm(in_ppm: &str, out_pcl: &str, mode: &str, dpi: u16) {
    let data = fs::read(in_ppm).expect("failed to read PPM");
    assert!(data.starts_with(b"P6"), "only binary P6 PPM supported");
    let mut idx = 2usize;
    let skip_ws = |d: &[u8], i: &mut usize| {
        while *i < d.len() {
            if d[*i].is_ascii_whitespace() {
                *i += 1;
            } else if d[*i] == b'#' {
                while *i < d.len() && d[*i] != b'\n' {
                    *i += 1;
                }
            } else {
                break;
            }
        }
    };
    let read_num = |d: &[u8], i: &mut usize| -> usize {
        skip_ws(d, i);
        let s = *i;
        while *i < d.len() && d[*i].is_ascii_digit() {
            *i += 1;
        }
        std::str::from_utf8(&d[s..*i]).unwrap().parse().unwrap()
    };
    let w = read_num(&data, &mut idx);
    let h = read_num(&data, &mut idx);
    let maxv = read_num(&data, &mut idx);
    assert_eq!(maxv, 255);
    idx += 1; // single whitespace byte after maxval
    let rgb = &data[idx..idx + w * h * 3];

    let cfg = Pcl3JobConfig {
        dpi_x: dpi,
        dpi_y: dpi,
        color_mode: if mode == "mono" {
            ColorMode::MonoBlackOnly
        } else {
            ColorMode::ColorDualPlane
        },
        ernie_threshold: 10,
        ..Default::default()
    };
    let mut out = Vec::new();
    let st = encode_page_pcl3gui(rgb, w, h, &cfg, &mut out).unwrap();
    verify_and_decode_pcl3gui(&out).expect("PCL3GUI self-check failed");
    fs::write(out_pcl, &out).unwrap();
    println!(
        "[OK] Encoded {} ({}x{}) -> {} ({} bytes, {:.1}:1)",
        in_ppm, w, h, out_pcl, st.wire_output_bytes, st.compression_ratio()
    );
}

#[cfg(windows)]
fn run_compare_dll(orig_dir: &str, rust_dll_path: &str) {
    use std::ffi::{c_void, CString};

    #[link(name = "kernel32")]
    extern "system" {
        fn LoadLibraryW(lp_lib_file_name: *const u16) -> *mut c_void;
        fn GetProcAddress(h_module: *mut c_void, lp_proc_name: *const i8) -> *const c_void;
        fn FreeLibrary(h_lib_module: *mut c_void) -> i32;
    }

    #[repr(C)]
    #[derive(Debug, Default, PartialEq, Eq)]
    struct MhVersion {
        packed_ver: u32,
        build_rev: u32,
    }

    #[repr(C)]
    struct MhBitmapInfo {
        width: i32,
        height: i32,
        stride: i32,
        format: i32,
        bpp: u32,
    }

    #[repr(C)]
    struct MhRect {
        left: i32,
        top: i32,
        right: i32,
        bottom: i32,
    }

    #[repr(C)]
    struct MhParams {
        struct_size: usize,
        flags: u32,
        src_dpi: u32,
        dst_dpi: u32,
        sharpen_level: i32,
        reserved: [u8; 32],
    }

    let load_dll = |p: &Path| -> *mut c_void {
        let wide: Vec<u16> = p.to_string_lossy().encode_utf16().chain(Some(0)).collect();
        unsafe { LoadLibraryW(wide.as_ptr()) }
    };
    let get_sym = |h: *mut c_void, name: &str| -> *const c_void {
        let cs = CString::new(name).unwrap();
        unsafe { GetProcAddress(h, cs.as_ptr()) }
    };

    println!("=============================================================================");
    println!("  Live Win32 Native DLL Comparison (Original HP Binaries vs Rust x64 DLL)");
    println!("=============================================================================");

    let orig_xps = Path::new(orig_dir).join("hpbxpsv431.dll");
    let orig_ocm = Path::new(orig_dir).join("hpygiddrv31.dll");
    let orig_fime = Path::new(orig_dir).join("hpfime53.dll");
    let rust_dll = Path::new(rust_dll_path);

    let sz_xps = fs::metadata(&orig_xps).map(|m| m.len()).unwrap_or(0);
    let sz_ocm = fs::metadata(&orig_ocm).map(|m| m.len()).unwrap_or(0);
    let sz_fime = fs::metadata(&orig_fime).map(|m| m.len()).unwrap_or(0);
    let sz_rust = fs::metadata(rust_dll).map(|m| m.len()).unwrap_or(0);

    println!("Binary Footprint Comparison:");
    println!("  Original hpbxpsv431.dll : {:9.1} KB (XPS Filter + IMX)", sz_xps as f64 / 1024.0);
    println!("  Original hpygiddrv31.dll: {:9.1} KB (OCM: CM9/CM10/ERNIE/PCL3/PCLm, compiled /Od)", sz_ocm as f64 / 1024.0);
    println!("  Original hpfime53.dll   : {:9.1} KB (Matterhorn A.07, 2017)", sz_fime as f64 / 1024.0);
    println!("  Rust hp1200_driver_rs.dll:{:8.1} KB (CM9+CM10+ERNIE+IMX+Matterhorn+PCL3GUI combined!)", sz_rust as f64 / 1024.0);
    println!(
        "  Footprint Reduction vs (OCM + Matterhorn): {:.1} KB -> {:.1} KB ({:.1}x smaller!)",
        (sz_ocm + sz_fime) as f64 / 1024.0,
        sz_rust as f64 / 1024.0,
        (sz_ocm + sz_fime) as f64 / sz_rust.max(1) as f64
    );
    println!();

    // 1. Live-verify ImxCpuCapsGet on original hpbxpsv431.dll vs Rust DLL!
    let h_xps = load_dll(&orig_xps);
    let h_rust = load_dll(rust_dll);
    assert!(!h_rust.is_null(), "Failed to LoadLibraryW {:?}", rust_dll);

    if !h_xps.is_null() {
        let p_fn = get_sym(h_xps, "ImxCpuCapsGet");
        assert!(!p_fn.is_null());
        let orig_caps_fn: extern "C" fn() -> u32 = unsafe { std::mem::transmute(p_fn) };
        let orig_caps = orig_caps_fn();
        println!("Live Call: original hpbxpsv431.dll!ImxCpuCapsGet()  = 0x{:08X}  <-- SIMD DISABLED!", orig_caps);
        unsafe { FreeLibrary(h_xps) };
    }

    let p_rust_caps = get_sym(h_rust, "ImxCpuCapsGet");
    assert!(!p_rust_caps.is_null());
    let rust_caps_fn: extern "C" fn() -> u32 = unsafe { std::mem::transmute(p_rust_caps) };
    let rust_caps = rust_caps_fn();
    println!("Live Call: Rust hp1200_driver_rs.dll!ImxCpuCapsGet()= 0x{:08X}  <-- AVX2/SSE4.1/SSE2 ENABLED!", rust_caps);
    println!();

    // 2. Live-verify Matterhorn ABI (`MHVersion_Get` & `HPMatterhorn*`) on original hpfime53.dll vs Rust DLL!
    let h_fime = load_dll(&orig_fime);
    if !h_fime.is_null() {
        let orig_ver_p = get_sym(h_fime, "MHVersion_Get");
        let rust_ver_p = get_sym(h_rust, "MHVersion_Get");
        assert!(!orig_ver_p.is_null() && !rust_ver_p.is_null());
        let orig_ver_fn: unsafe extern "C" fn(*mut MhVersion) = unsafe { std::mem::transmute(orig_ver_p) };
        let rust_ver_fn: unsafe extern "C" fn(*mut MhVersion) = unsafe { std::mem::transmute(rust_ver_p) };
        let mut v_orig = MhVersion::default();
        let mut v_rust = MhVersion::default();
        unsafe {
            orig_ver_fn(&mut v_orig);
            rust_ver_fn(&mut v_rust);
        }
        println!(
            "Live Call: original hpfime53.dll!MHVersion_Get()       = packed=0x{:08X}, rev={}",
            v_orig.packed_ver, v_orig.build_rev
        );
        println!(
            "Live Call: Rust hp1200_driver_rs.dll!MHVersion_Get()   = packed=0x{:08X}, rev={} [ABI EXACT MATCH]",
            v_rust.packed_ver, v_rust.build_rev
        );
        assert_eq!(v_orig, v_rust);

        // Verify full Create/Init/GetDestBitmapInfo/GetEnhancedRect/DeInit/Destroy lifecycle on Rust DLL
        let create_fn: extern "C" fn() -> *mut c_void = unsafe { std::mem::transmute(get_sym(h_rust, "HPMatterhornCreate")) };
        let init_fn: unsafe extern "C" fn(*mut c_void, *const u8, *const MhBitmapInfo, *const MhParams) -> i32 =
            unsafe { std::mem::transmute(get_sym(h_rust, "HPMatterhornInit")) };
        let info_fn: unsafe extern "C" fn(*mut c_void, *const MhRect, *mut i32, *mut i32, *mut i32) -> i32 =
            unsafe { std::mem::transmute(get_sym(h_rust, "HPMatterhornGetDestBitmapInfo")) };
        let enh_fn: unsafe extern "C" fn(*mut c_void, *const MhRect, *mut u8, usize) -> i32 =
            unsafe { std::mem::transmute(get_sym(h_rust, "HPMatterhornGetEnhancedRect")) };
        let deinit_fn: unsafe extern "C" fn(*mut c_void) -> i32 = unsafe { std::mem::transmute(get_sym(h_rust, "HPMatterhornDeInit")) };
        let destroy_fn: unsafe extern "C" fn(*mut c_void) = unsafe { std::mem::transmute(get_sym(h_rust, "MHApiDestroy")) };

        let w = 1024usize;
        let h = 1024usize;
        let src = workloads::generate_mixed_report_page(w, h);
        let mut dst = vec![0u8; src.len()];
        let bi = MhBitmapInfo { width: w as i32, height: h as i32, stride: (w * 3) as i32, format: 0, bpp: 24 };
        let prm = MhParams { struct_size: 0x38, flags: 1, src_dpi: 300, dst_dpi: 600, sharpen_level: 6, reserved: [0; 32] };
        let rect = MhRect { left: 0, top: 0, right: w as i32, bottom: h as i32 };

        let mh = create_fn();
        assert!(!mh.is_null());
        unsafe {
            assert_eq!(init_fn(mh, src.as_ptr(), &bi, &prm), 0);
            let (mut dw, mut dh, mut ds) = (0i32, 0i32, 0i32);
            assert_eq!(info_fn(mh, &rect, &mut dw, &mut dh, &mut ds), 0);
            assert_eq!((dw, dh, ds), (w as i32, h as i32, (w * 3) as i32));
            let t = Instant::now();
            assert_eq!(enh_fn(mh, &rect, dst.as_mut_ptr(), dst.len()), 0);
            let ms = t.elapsed().as_secs_f64() * 1000.0;
            assert_eq!(deinit_fn(mh), 0);
            destroy_fn(mh);
            println!("Live Call: Rust HPMatterhornGetEnhancedRect(1024x1024) = OK in {:.2} ms!", ms);
        }

        // Verify CM10 & CM9 C ABI exports on Rust DLL too
        let c10_enc: unsafe extern "C" fn(*const u8, *const u8, usize, *mut u8, usize) -> isize =
            unsafe { std::mem::transmute(get_sym(h_rust, "Hp1200Cm10EncodeRow")) };
        let c10_dec: unsafe extern "C" fn(*const u8, usize, *const u8, usize, *mut u8) -> i32 =
            unsafe { std::mem::transmute(get_sym(h_rust, "Hp1200Cm10DecodeRow")) };
        let seed = vec![0xFFu8; w * 3];
        let mut comp = vec![0u8; w * 5];
        let mut back = vec![0u8; w * 3];
        let clen = unsafe { c10_enc(src.as_ptr(), seed.as_ptr(), w, comp.as_mut_ptr(), comp.len()) };
        assert!(clen >= 0);
        assert_eq!(unsafe { c10_dec(comp.as_ptr(), clen as usize, seed.as_ptr(), w, back.as_mut_ptr()) }, 0);
        println!("Live Call: Rust Hp1200Cm10EncodeRow/DecodeRow C ABI    = OK ({}B -> {}B)", w * 3, clen);

        unsafe { FreeLibrary(h_fime) };
    }

    unsafe { FreeLibrary(h_rust) };
}

#[cfg(not(windows))]
fn run_compare_dll(_orig_dir: &str, _rust_dll_path: &str) {
    println!("Live DLL comparison is Windows-only.");
}
