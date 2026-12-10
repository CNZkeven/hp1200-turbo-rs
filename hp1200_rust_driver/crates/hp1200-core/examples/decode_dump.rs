//! Decode a captured PCL3GUI stream and report actual raster ink statistics.
//!
//! Usage: decode_dump <file.pcl3> [--ppm <out.ppm>] [--scale N]
//!
//! Uses the library's strict verifier/decoder (`verify_and_decode_pcl3gui`), which
//! reconstructs K (1-bit) and RGB (24-bit) planes row by row exactly as the printer
//! would from CM9/CM10 payloads and ESC*b{n}Y skips.

use std::env;
use std::fs;
use std::io::Write;

use hp1200_core::cm10::decode_cm10_row;
use hp1200_core::cm9::decode_cm9_row;
use hp1200_core::pcl3gui::{verify_and_decode_pcl3gui, DecodedPcl3Page};

/// Tolerant PCL3GUI wire walker: sequentially parses `ESC` commands, skipping non-ESC PJL
/// bytes and PCL two-byte commands, and decodes only the raster plane commands. Used for
/// original-HP streams that the strict verifier rejects on preamble commands.
fn loose_decode(data: &[u8]) -> DecodedPcl3Page {
    let mut pos = 0usize;
    let mut width = 0usize;
    let mut dpi_x = 0u16;
    let mut dpi_y = 0u16;
    let mut planes = 0u8;
    let mut single_contone = false;
    let mut in_raster = false;
    let mut seed_k: Vec<u8> = Vec::new();
    let mut seed_rgb: Vec<u8> = Vec::new();
    let mut k_planes: Vec<Vec<u8>> = Vec::new();
    let mut rgb_planes: Vec<Vec<u8>> = Vec::new();
    let mut y_skips = 0usize;
    let mut cur_plane = 0u8;

    let reset_seeds = |sk: &mut Vec<u8>, sr: &mut Vec<u8>, w: usize| {
        sk.clear();
        sk.resize(w.div_ceil(8), 0);
        sr.clear();
        sr.resize(w * 3, 0xFF);
        for x in 0..w {
            sr[x * 3 + 2] = 0xFE;
        }
    };

    while pos < data.len() {
        if data[pos] != 0x1B {
            pos += 1;
            continue;
        }
        if pos + 1 >= data.len() {
            break;
        }
        // UEL: ESC%-12345X
        if data[pos + 1..].starts_with(b"%-12345X") {
            pos += 9;
            continue;
        }
        let nxt = data[pos + 1];
        // PCL two-byte commands (ESC E reset, ESC @, ESC 9, ESC =, ...) or a group char.
        if !matches!(nxt, b'&' | b'*' | b'(' | b')' | b'.' | b'/' | b'%' | b'\\' | b'^' | b'_') {
            pos += 2;
            continue;
        }
        if pos + 2 >= data.len() {
            break;
        }
        let grp = data[pos + 1];
        let sub = data[pos + 2];
        pos += 3;
        let num_start = pos;
        if pos < data.len() && (data[pos] == b'-' || data[pos] == b'+') {
            pos += 1;
        }
        while pos < data.len() && data[pos].is_ascii_digit() {
            pos += 1;
        }
        let param: i64 = std::str::from_utf8(&data[num_start..pos])
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        if pos >= data.len() {
            break;
        }
        let cmd = data[pos];
        pos += 1;

        match (grp, sub, cmd) {
            (b'*', b'g', b'W') => {
                let n = param.max(0) as usize;
                if pos + n > data.len() || n < 8 {
                    break;
                }
                let crd = &data[pos..pos + n];
                pos += n;
                if crd[0] == 6 {
                    planes = crd[3];
                    dpi_x = u16::from_be_bytes([crd[4], crd[5]]);
                    dpi_y = u16::from_be_bytes([crd[6], crd[7]]);
                    // planes==1 is ambiguous: CM9 mono K (crd[8]==0x09) vs single
                    // CM10 24bpp contone (crd[8]==0x0A). The original HP color AND
                    // grayscale wire format is single contone.
                    single_contone = planes == 1 && crd.len() > 8 && crd[8] == 0x0A;
                }
            }
            (b'*', b'r', b'S') => {
                width = param.max(0) as usize;
                reset_seeds(&mut seed_k, &mut seed_rgb, width);
            }
            (b'*', b'r', b'A') => in_raster = true,
            (b'*', b'r', b'C') => in_raster = false,
            (b'*', b'b', b'Y') if in_raster => {
                let skip = param.max(0) as usize;
                y_skips += skip;
                reset_seeds(&mut seed_k, &mut seed_rgb, width);
                for _ in 0..skip {
                    if single_contone {
                        let mut w = vec![0xFFu8; width * 3];
                        for x in 0..width {
                            w[x * 3 + 2] = 0xFE;
                        }
                        rgb_planes.push(w);
                    } else {
                        k_planes.push(vec![0u8; width.div_ceil(8)]);
                        if planes == 2 {
                            let mut w = vec![0xFFu8; width * 3];
                            for x in 0..width {
                                w[x * 3 + 2] = 0xFE;
                            }
                            rgb_planes.push(w);
                        }
                    }
                }
            }
            (b'*', b'b', b'V') | (b'*', b'b', b'W') if in_raster => {
                let n = param.max(0) as usize;
                if pos + n > data.len() {
                    break;
                }
                let payload = &data[pos..pos + n];
                pos += n;
                let is_k = !single_contone && (planes == 1 || cur_plane == 0);
                if is_k {
                    let mut out = vec![0u8; seed_k.len()];
                    if n == 0 {
                        out.copy_from_slice(&seed_k);
                    } else {
                        decode_cm9_row(payload, &seed_k, &mut out).expect("CM9 decode failed");
                        seed_k.copy_from_slice(&out);
                    }
                    k_planes.push(out);
                    cur_plane = if planes == 2 && cmd == b'V' { 1 } else { 0 };
                } else {
                    let mut out = vec![0xFFu8; seed_rgb.len()];
                    if n == 0 {
                        out.copy_from_slice(&seed_rgb);
                    } else {
                        decode_cm10_row(payload, &seed_rgb, &mut out).expect("CM10 decode failed");
                        seed_rgb.copy_from_slice(&out);
                    }
                    rgb_planes.push(out);
                    cur_plane = 0;
                }
            }
            (b'*', b'o', b'W') | (b'*', b'p', b'W') => {
                // Binary parameter blocks on non-raster commands: skip payload.
                let n = param.max(0) as usize;
                if pos + n <= data.len() {
                    pos += n;
                }
            }
            _ => {}
        }
    }

    DecodedPcl3Page {
        width,
        dpi_x,
        dpi_y,
        planes,
        rows_decoded: k_planes.len().max(rgb_planes.len()),
        y_skips,
        k_planes,
        rgb_planes,
    }
}

#[inline]
fn white_px(r: u8, g: u8, b: u8) -> bool {
    // CM10 works in 23-bit RGB; B LSB is always 0, so pure white decodes as FF FF FE.
    r == 255 && g == 255 && b >= 254
}

fn k_bit_count(row: &[u8]) -> usize {
    row.iter().map(|b| b.count_ones() as usize).sum()
}

fn main() {
    let args: Vec<String> = env::args().collect();
    if args.len() < 2 {
        eprintln!("usage: decode_dump <file.pcl3> [--ppm <out.ppm>] [--scale N]");
        std::process::exit(2);
    }
    let path = &args[1];
    let mut ppm_path: Option<String> = None;
    let mut scale = 8usize;
    let mut avg_pool = true;
    let mut crop: Option<(usize, usize, usize, usize)> = None; // y0,y1,x0,x1
    let mut crop_path: Option<String> = None;
    let mut unwrap_spec: Option<(f64, usize, usize, String)> = None;
    let mut i = 2;
    while i < args.len() {
        match args[i].as_str() {
            "--ppm" => {
                ppm_path = args.get(i + 1).cloned();
                i += 2;
            }
            "--scale" => {
                scale = args.get(i + 1).and_then(|s| s.parse().ok()).unwrap_or(8).max(1);
                i += 2;
            }
            "--min-pool" => {
                avg_pool = false;
                i += 1;
            }
            "--crop" => {
                let y0 = args.get(i + 1).and_then(|s| s.parse().ok()).unwrap_or(0);
                let y1 = args.get(i + 2).and_then(|s| s.parse().ok()).unwrap_or(0);
                let x0 = args.get(i + 3).and_then(|s| s.parse().ok()).unwrap_or(0);
                let x1 = args.get(i + 4).and_then(|s| s.parse().ok()).unwrap_or(0);
                crop = Some((y0, y1, x0, x1));
                i += 5;
            }
            "--crop-out" => {
                crop_path = args.get(i + 1).cloned();
                i += 2;
            }
            "--unwrap" => {
                let f = args.get(i + 1).and_then(|s| s.parse().ok()).unwrap_or(1.0);
                let y0 = args.get(i + 2).and_then(|s| s.parse().ok()).unwrap_or(0);
                let y1 = args.get(i + 3).and_then(|s| s.parse().ok()).unwrap_or(0);
                let out = args.get(i + 4).cloned().unwrap_or_default();
                unwrap_spec = Some((f, y0, y1, out));
                i += 5;
            }
            _ => i += 1,
        }
    }

    let data = fs::read(path).expect("failed to read .pcl3 file");
    // Streams from the original HP OCM start with a bare PJL preamble (no leading UEL) and
    // contain PCL two-byte commands (`ESC E`) plus `ESC*o` payloads. Try the strict library
    // verifier first; fall back to a tolerant sequential walker that only interprets the
    // raster commands (`ESC*rS/A/C`, `ESC*bY/V/W`, CRD `ESC*gW`).
    let mut dec = match verify_and_decode_pcl3gui(&data) {
        Ok(d) => d,
        Err(e) => {
            eprintln!("[warn] strict verifier: {}; using tolerant walker", e);
            loose_decode(&data)
        }
    };
    let width = dec.width;
    let rows = dec.rows_decoded;
    // Single-contone streams (the original HP DeskJet 1200 wire format) carry only an
    // RGB CM10 plane and NO K plane. Pad k_planes with empty rows so the per-row K
    // accesses below (ink stats, repetition, PPM) are safe and report zero K ink.
    while dec.k_planes.len() < rows {
        dec.k_planes.push(vec![0u8; width.div_ceil(8)]);
    }

    println!("=== STREAM ===");
    println!(
        "file={} bytes  width={} px  dpi={}x{}  planes={}  rows_decoded={}  y_skips={}  total_rows={}",
        data.len(),
        width,
        dec.dpi_x,
        dec.dpi_y,
        dec.planes,
        rows,
        dec.y_skips,
        rows + dec.y_skips
    );
    println!(
        "k_planes={} rows  rgb_planes={} rows  (k_bytes/row={})",
        dec.k_planes.len(),
        dec.rgb_planes.len(),
        width.div_ceil(8)
    );

    let mut k_total_bits: u64 = 0;
    let mut k_rows_with_ink: u64 = 0;
    let mut k_min_y: Option<usize> = None;
    let mut k_max_y: Option<usize> = None;
    let mut k_min_x: usize = usize::MAX;
    let mut k_max_x: usize = 0;

    let mut rgb_total_nonwhite: u64 = 0;
    let mut rgb_total_strong: u64 = 0; // any channel < 250 (excludes LSB-only noise)
    let mut rgb_total_colored: u64 = 0; // max-min > 10
    let mut rgb_total_gray: u64 = 0; // neutral but non-white
    let mut rgb_rows_with_ink: u64 = 0;
    let mut rgb_min_y: Option<usize> = None;
    let mut rgb_max_y: Option<usize> = None;
    let mut rgb_min_x: usize = usize::MAX;
    let mut rgb_max_x: usize = 0;
    let mut rgb_lum_sum: u64 = 0;
    let mut rgb_ink_px_for_lum: u64 = 0;

    // Contiguous inked-row segments for K and RGB.
    #[derive(Default, Clone, Copy)]
    struct Seg {
        start: usize,
        end: usize,
        kbits: u64,
        rgbpx: u64,
    }
    let mut k_segs: Vec<Seg> = Vec::new();
    let mut rgb_segs: Vec<Seg> = Vec::new();
    let mut cur_k: Option<Seg> = None;
    let mut cur_rgb: Option<Seg> = None;

    // 100-row bins
    let nbins = rows.div_ceil(100);
    let mut bin_k = vec![0u64; nbins];
    let mut bin_rgb = vec![0u64; nbins];

    // top rows
    let mut top_k: Vec<(usize, u64, usize, usize)> = Vec::new(); // (row, bits, xmin, xmax)
    let mut top_rgb: Vec<(usize, u64, usize, usize)> = Vec::new();

    for y in 0..rows {
        let krow = &dec.k_planes[y];
        let kbits = k_bit_count(krow) as u64;

        // K bbox for this row
        let mut xmin = usize::MAX;
        let mut xmax = 0usize;
        if kbits > 0 {
            for (bi, &byte) in krow.iter().enumerate() {
                if byte != 0 {
                    for bit in 0..8 {
                        if byte & (0x80 >> bit) != 0 {
                            let x = bi * 8 + bit;
                            if x < xmin {
                                xmin = x;
                            }
                            if x > xmax {
                                xmax = x;
                            }
                        }
                    }
                }
            }
        }

        let rgbrow = dec.rgb_planes.get(y);
        let mut nonwhite = 0u64;
        let mut strong = 0u64;
        let mut colored = 0u64;
        let mut gray = 0u64;
        let mut rxmin = usize::MAX;
        let mut rxmax = 0usize;
        let mut lum_sum = 0u64;
        if let Some(rgb) = rgbrow {
            for x in 0..width {
                let base = x * 3;
                let r = rgb[base];
                let g = rgb[base + 1];
                let b = rgb[base + 2];
                if white_px(r, g, b) {
                    continue;
                }
                nonwhite += 1;
                if r < 250 || g < 250 || b < 250 {
                    strong += 1;
                }
                let mx = r.max(g).max(b);
                let mn = r.min(g).min(b);
                if mx - mn > 10 {
                    colored += 1;
                } else {
                    gray += 1;
                }
                if x < rxmin {
                    rxmin = x;
                }
                if x > rxmax {
                    rxmax = x;
                }
                lum_sum += (r as u64 * 3 + g as u64 * 6 + b as u64) / 10;
            }
        }

        k_total_bits += kbits;
        if kbits > 0 {
            k_rows_with_ink += 1;
            k_min_y.get_or_insert(y);
            k_max_y = Some(y);
            k_min_x = k_min_x.min(xmin);
            k_max_x = k_max_x.max(xmax);
            match &mut cur_k {
                Some(s) if s.end + 1 == y => {
                    s.end = y;
                    s.kbits += kbits;
                }
                _ => {
                    if let Some(s) = cur_k.take() {
                        k_segs.push(s);
                    }
                    cur_k = Some(Seg { start: y, end: y, kbits, rgbpx: 0 });
                }
            }
            if kbits > 0 {
                bin_k[y / 100] += kbits;
            }
            top_k.push((y, kbits, xmin, xmax));
        } else if let Some(s) = cur_k.take() {
            k_segs.push(s);
        }

        rgb_total_nonwhite += nonwhite;
        rgb_total_strong += strong;
        rgb_total_colored += colored;
        rgb_total_gray += gray;
        rgb_lum_sum += lum_sum;
        rgb_ink_px_for_lum += nonwhite;
        if nonwhite > 0 {
            rgb_rows_with_ink += 1;
            rgb_min_y.get_or_insert(y);
            rgb_max_y = Some(y);
            rgb_min_x = rgb_min_x.min(rxmin);
            rgb_max_x = rgb_max_x.max(rxmax);
            bin_rgb[y / 100] += nonwhite;
            match &mut cur_rgb {
                Some(s) if s.end + 1 == y => {
                    s.end = y;
                    s.rgbpx += nonwhite;
                }
                _ => {
                    if let Some(s) = cur_rgb.take() {
                        rgb_segs.push(s);
                    }
                    cur_rgb = Some(Seg { start: y, end: y, kbits: 0, rgbpx: nonwhite });
                }
            }
            top_rgb.push((y, nonwhite, rxmin, rxmax));
        } else if let Some(s) = cur_rgb.take() {
            rgb_segs.push(s);
        }
    }
    if let Some(s) = cur_k.take() {
        k_segs.push(s);
    }
    if let Some(s) = cur_rgb.take() {
        rgb_segs.push(s);
    }

    println!();
    println!("=== K PLANE (1-bit pigment black, CM9) ===");
    println!(
        "set_bits_total={} ({} px)  rows_with_ink={} / {} ({:.2}%)",
        k_total_bits,
        k_total_bits,
        k_rows_with_ink,
        rows,
        if rows > 0 { k_rows_with_ink as f64 * 100.0 / rows as f64 } else { 0.0 }
    );
    match (k_min_y, k_max_y) {
        (Some(a), Some(b)) => println!(
            "ink_bbox=y[{}, {}] (height {} rows = {:.1} in @600dpi)  x[{}, {}]",
            a,
            b,
            b - a + 1,
            (b - a + 1) as f64 / 600.0,
            k_min_x,
            k_max_x
        ),
        _ => println!("NO K INK AT ALL"),
    }

    println!();
    println!("=== RGB PLANE (24-bit color, CM10) ===");
    println!(
        "nonwhite_total={}  strong_nonwhite={}  colored={}  neutral_gray={}",
        rgb_total_nonwhite, rgb_total_strong, rgb_total_colored, rgb_total_gray
    );
    println!(
        "rows_with_ink={} / {} ({:.2}%)  avg_lum_of_ink={:.1}",
        rgb_rows_with_ink,
        rows,
        if rows > 0 { rgb_rows_with_ink as f64 * 100.0 / rows as f64 } else { 0.0 },
        if rgb_ink_px_for_lum > 0 {
            rgb_lum_sum as f64 / rgb_ink_px_for_lum as f64
        } else {
            f64::NAN
        }
    );
    match (rgb_min_y, rgb_max_y) {
        (Some(a), Some(b)) => println!(
            "ink_bbox=y[{}, {}] (height {} rows = {:.1} in @600dpi)  x[{}, {}]",
            a,
            b,
            b - a + 1,
            (b - a + 1) as f64 / 600.0,
            rgb_min_x,
            rgb_max_x
        ),
        _ => println!("NO RGB INK AT ALL"),
    }

    println!();
    println!("=== INKED-ROW SEGMENTS (runs of consecutive rows with ink) ===");
    println!("K segments: {}  RGB segments: {}", k_segs.len(), rgb_segs.len());
    let show = 30usize;
    for (n, s) in k_segs.iter().take(show).enumerate() {
        println!(
            "  K seg{:02}: rows [{}, {}] ({} rows) set_bits={}",
            n + 1,
            s.start,
            s.end,
            s.end - s.start + 1,
            s.kbits
        );
    }
    if k_segs.len() > show {
        println!("  ... {} more K segments", k_segs.len() - show);
    }
    for (n, s) in rgb_segs.iter().take(show).enumerate() {
        println!(
            "  RGB seg{:02}: rows [{}, {}] ({} rows) nonwhite_px={}",
            n + 1,
            s.start,
            s.end,
            s.end - s.start + 1,
            s.rgbpx
        );
    }
    if rgb_segs.len() > show {
        println!("  ... {} more RGB segments", rgb_segs.len() - show);
    }

    println!();
    println!("=== TOP ROWS BY INK ===");
    top_k.sort_by_key(|r| std::cmp::Reverse(r.1));
    for (y, bits, x0, x1) in top_k.iter().take(10) {
        println!("  K row {:6}: set_bits={:6}  x=[{}, {}]", y, bits, x0, x1);
    }
    top_rgb.sort_by_key(|r| std::cmp::Reverse(r.1));
    for (y, px, x0, x1) in top_rgb.iter().take(10) {
        println!("  RGB row {:6}: nonwhite_px={:6}  x=[{}, {}]", y, px, x0, x1);
    }

    println!();
    println!("=== 100-ROW BINS WITH INK (row_start..row_end: k_bits / rgb_px) ===");
    let mut printed = 0;
    for b in 0..nbins {
        if bin_k[b] > 0 || bin_rgb[b] > 0 {
            if printed < 200 {
                println!(
                    "  {:6}..{:6}: K {:8}  RGB {:8}",
                    b * 100,
                    (b + 1) * 100 - 1,
                    bin_k[b],
                    bin_rgb[b]
                );
            }
            printed += 1;
        }
    }
    if printed > 200 {
        println!("  ... {} more inked bins", printed - 200);
    }

    // Row periodicity / repetition analysis: exposes whether the raster repeats a band.
    {
        use std::collections::HashMap;
        println!();
        println!("=== K ROW REPETITION ANALYSIS ===");
        let mut seen: HashMap<&[u8], u64> = HashMap::new();
        for row in &dec.k_planes {
            *seen.entry(&row[..]).or_insert(0) += 1;
        }
        println!("distinct_k_rows={} of {}", seen.len(), rows);
        let mut top: Vec<(&[u8], u64)> = seen.iter().map(|(k, v)| (*k, *v)).collect();
        top.sort_by_key(|(_, v)| std::cmp::Reverse(*v));
        for (i, (_, n)) in top.iter().take(8).enumerate() {
            println!("  most-common K row #{}: repeated {} times", i + 1, n);
        }
        // Exact row equality at candidate lags (band height 24, page height 4961/7016, ...)
        let lags = [1usize, 2, 4, 8, 12, 24, 48, 96, 192, 384, 768, 1536, 3072, 4961, 7016, 8475];
        for &lag in &lags {
            if lag >= rows {
                continue;
            }
            let mut eq = 0u64;
            let mut eq_ink = 0u64;
            for y in 0..rows - lag {
                if dec.k_planes[y] == dec.k_planes[y + lag] {
                    eq += 1;
                    if k_bit_count(&dec.k_planes[y]) > 0 {
                        eq_ink += 1;
                    }
                }
            }
            println!(
                "  lag {:5}: identical rows {}/{} ({:.2}%), of inked {}",
                lag,
                eq,
                rows - lag,
                eq as f64 * 100.0 / (rows - lag) as f64,
                eq_ink
            );
        }
        // First-set-bit drift between consecutive inked rows (shear detector).
        let mut deltas: HashMap<i64, u64> = HashMap::new();
        let mut prev_first: Option<usize> = None;
        for row in &dec.k_planes {
            let bits = k_bit_count(row);
            if bits == 0 {
                prev_first = None;
                continue;
            }
            let mut first = 0usize;
            'find: for (bi, &byte) in row.iter().enumerate() {
                if byte != 0 {
                    for bit in 0..8 {
                        if byte & (0x80 >> bit) != 0 {
                            first = bi * 8 + bit;
                            break 'find;
                        }
                    }
                }
            }
            if let Some(p) = prev_first {
                *deltas.entry(first as i64 - p as i64).or_insert(0) += 1;
            }
            prev_first = Some(first);
        }
        let mut d: Vec<(i64, u64)> = deltas.into_iter().collect();
        d.sort_by_key(|(_, v)| std::cmp::Reverse(*v));
        println!("  first-set-bit delta (consecutive inked rows): {:?}", &d[..d.len().min(8)]);
    }

    // Optional downsampled PPM of composite (K over RGB). Avg-pooling renders text and
    // halftone as gray levels; --min-pool preserves any single dot as black.
    let white_row = vec![0xFFu8; width * 3];
    let rgb_row = |y: usize| -> &[u8] {
        dec.rgb_planes
            .get(y)
            .map(|v| &v[..])
            .unwrap_or(&white_row[..])
    };
    if let Some(out) = ppm_path {
        let s = scale;
        let ow = width.div_ceil(s);
        let oh = rows.div_ceil(s);
        println!();
        println!("=== PPM DUMP === {} ({}x{}, scale 1/{}, {})", out, ow, oh, s, if avg_pool { "avg" } else { "min" });
        let mut f = fs::File::create(&out).expect("cannot create ppm");
        write!(f, "P6\n{} {}\n255\n", ow, oh).unwrap();
        let mut line = vec![0u8; ow * 3];
        for oy in 0..oh {
            for ox in 0..ow {
                let mut acc_r = 0u32;
                let mut acc_g = 0u32;
                let mut acc_b = 0u32;
                let mut n = 0u32;
                let mut min_lum = u32::MAX;
                let mut min_px = (0u8, 0u8, 0u8);
                for dy in 0..s {
                    let y = oy * s + dy;
                    if y >= rows {
                        break;
                    }
                    let rgb = rgb_row(y);
                    let krow = &dec.k_planes[y];
                    for dx in 0..s {
                        let x = ox * s + dx;
                        if x >= width {
                            break;
                        }
                        let base = x * 3;
                        let mut r = rgb[base];
                        let mut g = rgb[base + 1];
                        let mut b = rgb[base + 2];
                        if !white_px(r, g, b) {
                            // keep RGB ink
                        } else {
                            r = 255;
                            g = 255;
                            b = 255;
                        }
                        if krow[x >> 3] & (0x80 >> (x & 7)) != 0 {
                            r = 0;
                            g = 0;
                            b = 0;
                        }
                        acc_r += r as u32;
                        acc_g += g as u32;
                        acc_b += b as u32;
                        n += 1;
                        let lum = r as u32 + g as u32 + b as u32;
                        if lum < min_lum {
                            min_lum = lum;
                            min_px = (r, g, b);
                        }
                    }
                }
                let (pr, pg, pb) = if n == 0 {
                    (255, 255, 255)
                } else if avg_pool {
                    ((acc_r / n) as u8, (acc_g / n) as u8, (acc_b / n) as u8)
                } else {
                    min_px
                };
                line[ox * 3] = pr;
                line[ox * 3 + 1] = pg;
                line[ox * 3 + 2] = pb;
            }
            f.write_all(&line).unwrap();
        }
        println!("wrote {}", out);
    }

    // Optional 1:1 crop of the composite for glyph inspection.
    if let (Some(out), Some((y0, y1, x0, x1))) = (crop_path, crop) {
        let y1 = y1.min(rows);
        let x1 = x1.min(width);
        let cw = x1.saturating_sub(x0);
        let ch = y1.saturating_sub(y0);
        println!();
        println!("=== CROP DUMP === {} (y {}..{}, x {}..{} = {}x{})", out, y0, y1, x0, x1, cw, ch);
        let mut f = fs::File::create(&out).expect("cannot create crop ppm");
        write!(f, "P6\n{} {}\n255\n", cw, ch).unwrap();
        let mut line = vec![0u8; cw * 3];
        for y in y0..y1 {
            let rgb = rgb_row(y);
            let krow = &dec.k_planes[y];
            for x in x0..x1 {
                let base = x * 3;
                let (mut r, mut g, mut b) = (rgb[base], rgb[base + 1], rgb[base + 2]);
                if white_px(r, g, b) {
                    r = 255;
                    g = 255;
                    b = 255;
                }
                if krow[x >> 3] & (0x80 >> (x & 7)) != 0 {
                    r = 0;
                    g = 0;
                    b = 0;
                }
                let o = (x - x0) * 3;
                line[o] = r;
                line[o + 1] = g;
                line[o + 2] = b;
            }
            f.write_all(&line).unwrap();
        }
        println!("wrote {}", out);
    }

    // Optional "unwarp": box-average vertically by a known stretch factor (e.g. 19.4883
    // for the 11693-DPI vertical bug) to recover the underlying page layout.
    if let Some((factor, y0, y1_in, out)) = unwrap_spec {
        let y1 = if y1_in == 0 { rows } else { y1_in.min(rows) };
        let factor = if factor > 1.0 { factor } else { 1.0 };
        let span = y1.saturating_sub(y0);
        let oh = ((span as f64) / factor).ceil() as usize;
        println!();
        println!(
            "=== UNWRAP DUMP === {} (rows {}..{}, factor {:.4} -> {}x{})",
            out, y0, y1, factor, width, oh
        );
        let mut f = fs::File::create(&out).expect("cannot create unwrap ppm");
        write!(f, "P6\n{} {}\n255\n", width, oh).unwrap();
        let mut line = vec![0u8; width * 3];
        for oy in 0..oh {
            let ya = y0 + (oy as f64 * factor) as usize;
            let yb = (y0 + ((oy + 1) as f64 * factor) as usize).min(y1);
            let yb = yb.max(ya + 1).min(y1);
            for x in 0..width {
                let mut dark = 0u64;
                let mut n = 0u64;
                for y in ya..yb {
                    let krow = &dec.k_planes[y];
                    if krow[x >> 3] & (0x80 >> (x & 7)) != 0 {
                        dark += 255;
                    } else if !dec.rgb_planes.is_empty() {
                        let rgb = &dec.rgb_planes[y];
                        let base = x * 3;
                        let lum = (rgb[base] as u64 * 3
                            + rgb[base + 1] as u64 * 6
                            + rgb[base + 2] as u64) / 10;
                        dark += 255 - lum;
                    }
                    n += 1;
                }
                let v = if n > 0 {
                    255u8.saturating_sub((dark / n) as u8)
                } else {
                    255
                };
                let o = x * 3;
                line[o] = v;
                line[o + 1] = v;
                line[o + 2] = v;
            }
            f.write_all(&line).unwrap();
        }
        println!("wrote {}", out);
    }

    // Verdict
    println!();
    println!("=== VERDICT ===");
    let k_ink = k_total_bits > 0;
    let rgb_ink = rgb_total_nonwhite > 0;
    if k_ink || rgb_ink {
        println!(
            "RASTER CONTAINS INK: K set_bits={} across {} rows; RGB nonwhite_px={} across {} rows",
            k_total_bits, k_rows_with_ink, rgb_total_nonwhite, rgb_rows_with_ink
        );
        if !rgb_ink {
            println!("RGB plane is completely white on every decoded row (CM10 emits only zero-length W commands).");
        }
        if !k_ink {
            println!("K plane is completely empty on every decoded row.");
        }
    } else {
        println!("RASTER IS COMPLETELY BLANK (no K bits, no RGB nonwhite pixels).");
    }
}