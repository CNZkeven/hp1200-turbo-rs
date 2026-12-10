//! Complete HP DeskJet 1200 Series PCL3GUI Stream Generator & Verifying Decoder.
//!
//! Wire commands verified directly from `hpygiddrv31.dll!PCL3Receiver`:
//! - UEL & PJL entry: `\x1b%-12345X@PJL ENTER LANGUAGE=PCL3GUI\n` (stripped of 1.2 KB `JobAcct1..9` & telemetry bloat!)
//! - Page setup: `\x1b&l{size}A`, `\x1b&l{bin}H`, `\x1b&l{media}M`, `\x1b&l{duplex}S`, `\x1b*o{qual}M`
//! - Units & Resolution: `\x1b&u{dpi}D`, `\x1b*t{dpi}R`
//! - Configure Raster Data (CRD Format 6, verbatim from `0x18002fa5f` / `0x18002fc8f`):
//!   - Dual-plane K (CM9) + RGB (CM10): `\x1b*g20W` + `[06 1F 00 02 <dpiX> <dpiY> 09 00 01 01 <dpiX> <dpiY> 0A 01 20 01]`
//!   - Mono K-only (CM9): `\x1b*g12W` + `[06 07 00 01 <dpiX> <dpiY> 09 00 01 01]`
//! - Raster width & start: `\x1b*r{width}S\x1b*r1A`
//! - Blank-row skip coalescing: `\x1b*b{n}Y`
//! - Plane transfer: `\x1b*b{n}V` (K plane in dual mode) and `\x1b*b{n}W` (final plane: RGB in dual mode, K in mono mode)
//! - End raster & eject: `\x1b*rC\x1b&l-2H\x1b%-12345X`

use std::io::{self, Write};

use crate::cm10::{decode_cm10_row, Cm10Encoder, Cm10RowResult};
use crate::cm9::{decode_cm9_row, Cm9Encoder, Cm9RowResult};
use crate::cpu::is_all_byte;
use crate::ernie::ernie_smooth_band_4rows;
use crate::imx::{
    halftone_bayer_row, rgb24_to_gray_row, split_k_and_rgb_row, ColorLut3D,
    ErrorDiffusionHalftoner,
};
use crate::matterhorn::{EnhanceConfig, MatterhornEnhancer};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColorMode {
    /// Dual-plane HP DeskJet 1200 mode: 1-bit pigment K (CM9) + 24-bit sRGB (CM10).
    ColorDualPlane,
    /// Monochrome 1-bit K-only mode (CM9) with Floyd-Steinberg error diffusion or Bayer dither.
    MonoBlackOnly,
    /// Single 24bpp contone plane (CM10), printer does halftoning/color separation.
    /// This is what the original HP DeskJet 1200 OCM actually emits (CRD `g12W`,
    /// plane descriptor `0A 01 20 01` = CM10 32bpp) for BOTH color and grayscale pages.
    SingleContone,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrintQuality {
    Draft,  // 300 DPI, aggressive ERNIE + Bayer halftone
    Normal, // 600 DPI, moderate ERNIE + smart K split
    Best,   // 600/1200 DPI, fine ERNIE + Matterhorn + Floyd-Steinberg
}

impl PrintQuality {
    pub fn pcl_code(self) -> i32 {
        match self {
            PrintQuality::Draft => -1,
            PrintQuality::Normal => 0,
            PrintQuality::Best => 1,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Pcl3JobConfig {
    pub dpi_x: u16,
    pub dpi_y: u16,
    pub paper_size_code: u16, // 26 = A4, 2 = Letter
    pub media_type_code: u16, // 0 = Plain paper
    pub input_bin_code: u16,  // 1 = Main tray
    pub color_mode: ColorMode,
    pub quality: PrintQuality,
    /// ERNIE 4×4 pre-compression smoothing threshold (0 = disabled; 8..16 recommended for old USB printers).
    pub ernie_threshold: i32,
    /// Enable optimized Rust Matterhorn sharpening/PhotoPop.
    pub enable_matterhorn: bool,
    /// Enable calibrated DeskJet 1200 3D LUT ink limiting & color correction.
    pub enable_color_lut: bool,
    /// Use fast SIMD Bayer halftone (true) or serpentine Floyd-Steinberg (false) in mono mode.
    pub mono_fast_bayer: bool,
    /// Emit slim PJL header (true = strips 1.2 KB HP JobAcct/telemetry bloat for faster old-printer startup).
    pub slim_pjl: bool,
}

impl Default for Pcl3JobConfig {
    fn default() -> Self {
        Self {
            dpi_x: 600,
            dpi_y: 600,
            paper_size_code: 26, // A4
            media_type_code: 0,  // Plain
            input_bin_code: 1,
            color_mode: ColorMode::ColorDualPlane,
            quality: PrintQuality::Normal,
            ernie_threshold: 10,
            enable_matterhorn: false,
            enable_color_lut: false,
            mono_fast_bayer: false,
            slim_pjl: true,
        }
    }
}

/// Detailed encoding metrics for benchmarking and ancient-printer tuning.
#[derive(Debug, Default, Clone, Copy)]
pub struct Pcl3EncodeStats {
    pub width: usize,
    pub height: usize,
    pub raw_input_bytes: usize,
    pub wire_output_bytes: usize,
    pub header_bytes: usize,
    pub blank_rows_skipped: usize,
    pub k_cm9_bytes: usize,
    pub rgb_cm10_bytes: usize,
    pub ernie_4x4_merged: usize,
    pub ernie_2x2_merged: usize,
}

impl Pcl3EncodeStats {
    pub fn compression_ratio(&self) -> f64 {
        if self.wire_output_bytes == 0 {
            0.0
        } else {
            self.raw_input_bytes as f64 / self.wire_output_bytes as f64
        }
    }

    /// Estimated USB transfer time on an ancient HP DeskJet 1200 USB channel
    /// (practical sustained throughput ~1.5 MB/s on USB 2.0 Full/Budget controller or 0.8 MB/s when printer RAM throttles).
    pub fn est_usb_transfer_ms(&self, mb_per_sec: f64) -> f64 {
        (self.wire_output_bytes as f64 / (mb_per_sec * 1_048_576.0)) * 1000.0
    }
}

/// Build the exact HP DeskJet 1200 CRD Format 6 binary payload (`\x1b*g20W` or `\x1b*g12W`).
pub fn build_crd_format6(dpi_x: u16, dpi_y: u16, color_mode: ColorMode) -> Vec<u8> {
    let dx = dpi_x.to_be_bytes();
    let dy = dpi_y.to_be_bytes();
    match color_mode {
        ColorMode::ColorDualPlane => vec![
            0x06, 0x1F, 0x00, 0x02, // Format 6, sRGB+K flags, 2 planes
            dx[0], dx[1], dy[0], dy[1], 0x09, 0x00, 0x01, 0x01, // Plane 0: K, CM9, 1bpp
            dx[0], dx[1], dy[0], dy[1], 0x0A, 0x01, 0x20, 0x01, // Plane 1: RGB, CM10, 24/32bpp
        ],
        ColorMode::MonoBlackOnly => vec![
            0x06, 0x07, 0x00, 0x01, // Format 6, Mono flags, 1 plane
            dx[0], dx[1], dy[0], dy[1], 0x09, 0x00, 0x01, 0x01, // Plane 0: K, CM9, 1bpp
        ],
        ColorMode::SingleContone => vec![
            0x06, 0x07, 0x00, 0x01, // Format 6, single-plane flags, 1 plane
            dx[0], dx[1], dy[0], dy[1], 0x0A, 0x01, 0x20, 0x01, // Plane 0: CM10, 32bpp contone
        ],
    }
}

/// Encode an RGB24 page into a complete, wire-valid HP DeskJet 1200 PCL3GUI stream.
///
/// Uses bounded band buffers (4 rows at a time) + reusable CM9/CM10 arenas so peak extra RAM
/// is tiny (~256 KB even for a 1200 DPI A4 page) and per-scanline heap allocations are ZERO.
pub fn encode_page_pcl3gui<W: Write>(
    rgb_page: &[u8],
    width: usize,
    height: usize,
    cfg: &Pcl3JobConfig,
    writer: &mut W,
) -> io::Result<Pcl3EncodeStats> {
    let stride = width * 3;
    assert_eq!(rgb_page.len(), stride * height, "RGB24 page size mismatch");

    let mut stats = Pcl3EncodeStats {
        width,
        height,
        raw_input_bytes: rgb_page.len(),
        ..Default::default()
    };

    // 1. Write Job + Page header
    let mut hdr = Vec::with_capacity(256);
    hdr.extend_from_slice(b"\x1b%-12345X");
    if cfg.slim_pjl {
        hdr.extend_from_slice(b"@PJL ENTER LANGUAGE=PCL3GUI\n");
    } else {
        // Verbose compatibility header (still zero telemetry!)
        hdr.extend_from_slice(b"@PJL SET STRINGCODESET=UTF8\n");
        hdr.extend_from_slice(b"@PJL JOB NAME=\"HP1200_RustOpt\"\n");
        hdr.extend_from_slice(b"@PJL ENTER LANGUAGE=PCL3GUI\n");
    }
    // Page setup reproducing the ORIGINAL HP OCM ground-truth order (see engine.rs):
    //   E | &l0S | &l#H | *o5W[0D 03 00 03 EC] | *o#M | &l#A | &l#M |
    //   *o5W[0B 01 00 00 00] | &u#D | *t#R | CRD | *r#S | &l-2H | *r1A | *p0Y
    hdr.extend_from_slice(b"\x1bE\x1b&l0S");
    write!(hdr, "\x1b&l{}H", cfg.input_bin_code)?;
    hdr.extend_from_slice(b"\x1b*o5W\x0d\x03\x00\x03\xec"); // HP config payload 1
    write!(hdr, "\x1b*o{}M", cfg.quality.pcl_code())?;
    write!(hdr, "\x1b&l{}A", cfg.paper_size_code)?;
    write!(hdr, "\x1b&l{}M", cfg.media_type_code)?;
    hdr.extend_from_slice(b"\x1b*o5W\x0b\x01\x00\x00\x00"); // HP config payload 2
    write!(hdr, "\x1b&u{}D\x1b*t{}R", cfg.dpi_x, cfg.dpi_x)?;

    let crd = build_crd_format6(cfg.dpi_x, cfg.dpi_y, cfg.color_mode);
    write!(hdr, "\x1b*g{}W", crd.len())?;
    hdr.extend_from_slice(&crd);
    write!(hdr, "\x1b*r{}S", width)?;
    hdr.extend_from_slice(b"\x1b&l-2H\x1b*r1A\x1b*p0Y");

    writer.write_all(&hdr)?;
    stats.header_bytes = hdr.len();
    stats.wire_output_bytes += hdr.len();

    // 2. Pre-allocate ALL working buffers ONCE per page (ZERO allocations inside scanline loop!)
    let k_row_bytes = width.div_ceil(8);
    let mut cm9 = Cm9Encoder::new(k_row_bytes);
    let mut cm10 = Cm10Encoder::new(width);
    let mut k_buf = vec![0u8; k_row_bytes];
    let mut gray_buf = vec![0xFFu8; width];
    let mut band_rgb = vec![0xFFu8; stride * 4];
    let mut enhanced_band = vec![0xFFu8; stride * 4];
    let mut split_rgb = vec![0xFFu8; stride];
    let mut err_diff = ErrorDiffusionHalftoner::new(width);
    let lut = if cfg.enable_color_lut {
        Some(ColorLut3D::build_deskjet1200(0.95, 1.06, 0.88))
    } else {
        None
    };
    let mut mh = if cfg.enable_matterhorn {
        Some(MatterhornEnhancer::new(EnhanceConfig::default()))
    } else {
        None
    };

    // Reusable command prefix buffer (no format! heap allocs per row!)
    let mut cmd_buf = Vec::with_capacity(32);
    let mut pending_blank_y = 0usize;

    let flush_blank_y = |pending: &mut usize,
                         cmd_buf: &mut Vec<u8>,
                         writer: &mut W,
                         stats: &mut Pcl3EncodeStats,
                         cm9: &mut Cm9Encoder,
                         cm10: &mut Cm10Encoder|
     -> io::Result<()> {
        if *pending > 0 {
            cmd_buf.clear();
            write!(cmd_buf, "\x1b*b{}Y", *pending)?;
            writer.write_all(cmd_buf)?;
            stats.wire_output_bytes += cmd_buf.len();
            stats.blank_rows_skipped += *pending;
            // PCL3GUI `\x1b*b{n}Y` resets seed rows on the printer!
            cm9.reset_seed();
            cm10.reset_seed();
            *pending = 0;
        }
        Ok(())
    };

    // 3. Process page in cache-friendly 4-row bands
    let mut y = 0usize;
    while y < height {
        let rows_in_band = (height - y).min(4);
        let band_bytes = rows_in_band * stride;
        let src_band = &rgb_page[y * stride..y * stride + band_bytes];

        // Fast AVX2 check: if entire 4-row band is pure white (`0xFF`), skip ALL processing immediately!
        if is_all_byte(src_band, 0xFF) {
            pending_blank_y += rows_in_band;
            y += rows_in_band;
            continue;
        }

        // Optional Matterhorn enhancement + 3D LUT + ERNIE 4×4 pre-smoothing
        let active_band: &[u8] = if mh.is_some() || lut.is_some() || (cfg.color_mode == ColorMode::ColorDualPlane && cfg.ernie_threshold >= 3 && rows_in_band == 4) {
            if let Some(ref mut enhancer) = mh {
                enhancer.enhance_rgb24(src_band, &mut enhanced_band[..band_bytes], width, rows_in_band);
                band_rgb[..band_bytes].copy_from_slice(&enhanced_band[..band_bytes]);
            } else {
                band_rgb[..band_bytes].copy_from_slice(src_band);
            }
            if let Some(ref c_lut) = lut {
                for r in 0..rows_in_band {
                    let s = &band_rgb[r * stride..(r + 1) * stride];
                    let d = &mut enhanced_band[r * stride..(r + 1) * stride];
                    c_lut.apply_row(s, d);
                }
                band_rgb[..band_bytes].copy_from_slice(&enhanced_band[..band_bytes]);
            }
            if cfg.color_mode == ColorMode::ColorDualPlane && cfg.ernie_threshold >= 3 && rows_in_band == 4 {
                let (r01, r23) = band_rgb.split_at_mut(2 * stride);
                let (r0, r1) = r01.split_at_mut(stride);
                let (r2, r3) = r23.split_at_mut(stride);
                let es = ernie_smooth_band_4rows(r0, r1, r2, r3, cfg.ernie_threshold);
                stats.ernie_4x4_merged += es.blocks_4x4_merged;
                stats.ernie_2x2_merged += es.blocks_2x2_merged;
            }
            &band_rgb[..band_bytes]
        } else {
            src_band
        };

        for r in 0..rows_in_band {
            let row_rgb = &active_band[r * stride..(r + 1) * stride];

            // Fast single-row blank white check
            if is_all_byte(row_rgb, 0xFF) {
                pending_blank_y += 1;
                continue;
            }

            match cfg.color_mode {
                ColorMode::MonoBlackOnly => {
                    rgb24_to_gray_row(row_rgb, &mut gray_buf);
                    if cfg.mono_fast_bayer {
                        halftone_bayer_row(&gray_buf, y + r, &mut k_buf);
                    } else {
                        err_diff.halftone_row(&gray_buf, &mut k_buf);
                    }

                    if is_all_byte(&k_buf, 0) {
                        pending_blank_y += 1;
                        continue;
                    }

                    flush_blank_y(&mut pending_blank_y, &mut cmd_buf, writer, &mut stats, &mut cm9, &mut cm10)?;

                    match cm9.encode_row(&k_buf) {
                        Cm9RowResult::AllZeroUnchanged | Cm9RowResult::IdenticalToSeed => {
                            writer.write_all(b"\x1b*b0W")?;
                            stats.wire_output_bytes += 5;
                        }
                        Cm9RowResult::Compressed(n) => {
                            cmd_buf.clear();
                            write!(cmd_buf, "\x1b*b{}W", n)?;
                            writer.write_all(&cmd_buf)?;
                            writer.write_all(cm9.output())?;
                            stats.k_cm9_bytes += n;
                            stats.wire_output_bytes += cmd_buf.len() + n;
                        }
                    }
                }
                ColorMode::ColorDualPlane => {
                    let (rgb_is_white, k_is_zero) = split_k_and_rgb_row(
                        row_rgb,
                        &mut split_rgb,
                        &mut k_buf,
                        36, // dark neutral pixels -> pure pigment K
                        10, // neutral tolerance
                    );

                    if rgb_is_white && k_is_zero {
                        pending_blank_y += 1;
                        continue;
                    }

                    flush_blank_y(&mut pending_blank_y, &mut cmd_buf, writer, &mut stats, &mut cm9, &mut cm10)?;

                    // Plane 0: K (CM9, terminated with 'V')
                    match cm9.encode_row(&k_buf) {
                        Cm9RowResult::AllZeroUnchanged | Cm9RowResult::IdenticalToSeed => {
                            writer.write_all(b"\x1b*b0V")?;
                            stats.wire_output_bytes += 5;
                        }
                        Cm9RowResult::Compressed(n) => {
                            cmd_buf.clear();
                            write!(cmd_buf, "\x1b*b{}V", n)?;
                            writer.write_all(&cmd_buf)?;
                            writer.write_all(cm9.output())?;
                            stats.k_cm9_bytes += n;
                            stats.wire_output_bytes += cmd_buf.len() + n;
                        }
                    }

                    // Plane 1: RGB (CM10, final plane terminated with 'W')
                    match cm10.encode_row(&split_rgb) {
                        Cm10RowResult::AllWhiteUnchanged | Cm10RowResult::IdenticalToSeed => {
                            writer.write_all(b"\x1b*b0W")?;
                            stats.wire_output_bytes += 5;
                        }
                        Cm10RowResult::Compressed(n) => {
                            cmd_buf.clear();
                            write!(cmd_buf, "\x1b*b{}W", n)?;
                            writer.write_all(&cmd_buf)?;
                            writer.write_all(cm10.output())?;
                            stats.rgb_cm10_bytes += n;
                            stats.wire_output_bytes += cmd_buf.len() + n;
                        }
                    }
                }
                ColorMode::SingleContone => {
                    flush_blank_y(&mut pending_blank_y, &mut cmd_buf, writer, &mut stats, &mut cm9, &mut cm10)?;
                    match cm10.encode_row(row_rgb) {
                        Cm10RowResult::AllWhiteUnchanged | Cm10RowResult::IdenticalToSeed => {
                            writer.write_all(b"\x1b*b0W")?;
                            stats.wire_output_bytes += 5;
                        }
                        Cm10RowResult::Compressed(n) => {
                            cmd_buf.clear();
                            write!(cmd_buf, "\x1b*b{}W", n)?;
                            writer.write_all(&cmd_buf)?;
                            writer.write_all(cm10.output())?;
                            stats.rgb_cm10_bytes += n;
                            stats.wire_output_bytes += cmd_buf.len() + n;
                        }
                    }
                }
            }
        }

        y += rows_in_band;
    }

    // Trailing white rows at bottom of page do NOT even need to be sent — End Raster + Eject finishes the page!
    stats.blank_rows_skipped += pending_blank_y;

    // 4. End Raster Graphics + Form Feed (eject) + ESC E (reset) + UEL.
    // Ground truth: the original HP OCM ejects with FF (0x0C), NOT &l-2H (which is
    // a page-setup command). Without FF the page is never imaged/ejected -> blank.
    let trailer = b"\x1b*rC\x0c\x1bE\x1b%-12345X";
    writer.write_all(trailer)?;
    stats.wire_output_bytes += trailer.len();

    Ok(stats)
}

/// Decoded PCL3GUI page summary for strict end-to-end wire verification.
#[derive(Debug)]
pub struct DecodedPcl3Page {
    pub width: usize,
    pub dpi_x: u16,
    pub dpi_y: u16,
    pub planes: u8,
    pub rows_decoded: usize,
    pub y_skips: usize,
    pub k_planes: Vec<Vec<u8>>,
    pub rgb_planes: Vec<Vec<u8>>,
}

/// Strict PCL3GUI wire parser & decoder: validates escape sequences, CRD Format 6,
/// CM9 K-planes, CM10 RGB-planes, and `\x1b*b{n}Y` skips end-to-end!
pub fn verify_and_decode_pcl3gui(stream: &[u8]) -> Result<DecodedPcl3Page, String> {
    // Expect UEL + PJL ENTER LANGUAGE=PCL3GUI
    if !stream.starts_with(b"\x1b%-12345X") {
        return Err("missing leading UEL".into());
    }
    let marker = b"@PJL ENTER LANGUAGE=PCL3GUI\n";
    let pjl_pos = stream
        .windows(marker.len())
        .position(|w| w == marker)
        .ok_or("missing @PJL ENTER LANGUAGE=PCL3GUI")?;
    let mut pos = pjl_pos + marker.len();

    let mut width = 0usize;
    let mut dpi_x = 0u16;
    let mut dpi_y = 0u16;
    let mut planes = 0u8;
    // planes==1 is ambiguous: MonoBlackOnly (CM9 1-bit K) vs SingleContone (CM10
    // 24bpp contone). Distinguish by the CRD plane-0 compression-method byte:
    // 0x0A = CM10 contone, 0x09 = CM9 mono K.
    let mut single_contone = false;
    let mut in_raster = false;

    let mut seed_k: Vec<u8> = Vec::new();
    let mut seed_rgb: Vec<u8> = Vec::new();
    let mut k_planes: Vec<Vec<u8>> = Vec::new();
    let mut rgb_planes: Vec<Vec<u8>> = Vec::new();
    let mut y_skips = 0usize;
    let mut cur_plane_idx = 0u8;

    while pos < stream.len() {
        let b0 = stream[pos];
        if b0 != 0x1B {
            // Skip non-ESC control bytes that legitimately appear between commands:
            // FF (0x0C, page eject), CR/LF, and NUL spooler padding. Anything else
            // where an ESC command is expected is genuine corruption.
            if b0 == 0x0C || b0 == 0x0D || b0 == 0x0A || b0 == 0x00 {
                pos += 1;
                continue;
            }
            return Err(format!("expected ESC at byte {}, got 0x{:02X}", pos, b0));
        }
        pos += 1;
        if pos >= stream.len() {
            return Err("truncated ESC sequence".into());
        }
        // Check UEL trailer `\x1b%-12345X`
        if stream[pos..].starts_with(b"%-12345X") {
            break;
        }
        // `ESC E` is the two-byte PCL reset (no group/sub/parameter). The original
        // HP OCM emits it at page start and page end; consume it and continue.
        if stream[pos] == b'E' {
            pos += 1;
            continue;
        }
        let grp = stream[pos];
        pos += 1;
        let sub = stream[pos];
        pos += 1;

        // Parse optional signed integer parameter
        let num_start = pos;
        if pos < stream.len() && (stream[pos] == b'-' || stream[pos] == b'+') {
            pos += 1;
        }
        while pos < stream.len() && stream[pos].is_ascii_digit() {
            pos += 1;
        }
        let param: i32 = if pos > num_start {
            std::str::from_utf8(&stream[num_start..pos])
                .map_err(|e| e.to_string())?
                .parse()
                .map_err(|e: std::num::ParseIntError| e.to_string())?
        } else {
            0
        };
        if pos >= stream.len() {
            return Err("truncated PCL command terminator".into());
        }
        let cmd = stream[pos];
        pos += 1;

        match (grp, sub, cmd) {
            (b'*', b'g', b'W') => {
                let n = param as usize;
                if pos + n > stream.len() || n < 12 {
                    return Err("invalid CRD Format 6 length".into());
                }
                let crd = &stream[pos..pos + n];
                pos += n;
                if crd[0] != 0x06 {
                    return Err(format!("unexpected CRD format {}", crd[0]));
                }
                planes = crd[3];
                single_contone = planes == 1 && crd[8] == 0x0A;
                dpi_x = u16::from_be_bytes([crd[4], crd[5]]);
                dpi_y = u16::from_be_bytes([crd[6], crd[7]]);
            }
            (b'*', b'r', b'S') => {
                width = param as usize;
                seed_k = vec![0u8; width.div_ceil(8)];
                seed_rgb = vec![0xFFu8; width * 3];
                for x in 0..width {
                    seed_rgb[x * 3 + 2] = 0xFE;
                }
            }
            (b'*', b'r', b'A') => {
                in_raster = true;
            }
            (b'*', b'r', b'C') => {
                in_raster = false;
            }
            (b'*', b'b', b'Y') if in_raster => {
                let skip = param as usize;
                y_skips += skip;
                seed_k.fill(0);
                seed_rgb.fill(0xFF);
                for x in 0..width {
                    seed_rgb[x * 3 + 2] = 0xFE;
                }
                for _ in 0..skip {
                    if single_contone {
                        // Single contone: one CM10 24bpp plane per row (no K plane).
                        rgb_planes.push(seed_rgb.clone());
                    } else {
                        k_planes.push(vec![0u8; width.div_ceil(8)]);
                        if planes == 2 {
                            rgb_planes.push(seed_rgb.clone());
                        }
                    }
                }
            }
            (b'*', b'b', b'V') | (b'*', b'b', b'W') if in_raster => {
                let n = param as usize;
                if pos + n > stream.len() {
                    return Err("truncated raster plane payload".into());
                }
                let payload = &stream[pos..pos + n];
                pos += n;

                if single_contone {
                    // Single contone (original HP format): every W row is one CM10
                    // 24bpp contone plane; the printer halftones/separates. No K plane.
                    let mut out_rgb = vec![0xFFu8; seed_rgb.len()];
                    if n == 0 {
                        out_rgb.copy_from_slice(&seed_rgb);
                    } else {
                        decode_cm10_row(payload, &seed_rgb, &mut out_rgb)
                            .map_err(|e| format!("CM10 decode error: {}", e))?;
                        seed_rgb.copy_from_slice(&out_rgb);
                    }
                    rgb_planes.push(out_rgb);
                    cur_plane_idx = 0;
                } else if cur_plane_idx == 0 {
                    let mut out_k = vec![0u8; seed_k.len()];
                    if n == 0 {
                        out_k.copy_from_slice(&seed_k);
                    } else {
                        decode_cm9_row(payload, &seed_k, &mut out_k)
                            .map_err(|e| format!("CM9 decode error: {}", e))?;
                        seed_k.copy_from_slice(&out_k);
                    }
                    k_planes.push(out_k);
                    if cmd == b'V' {
                        cur_plane_idx = 1;
                    } else {
                        cur_plane_idx = 0;
                    }
                } else {
                    let mut out_rgb = vec![0xFFu8; seed_rgb.len()];
                    if n == 0 {
                        out_rgb.copy_from_slice(&seed_rgb);
                    } else {
                        decode_cm10_row(payload, &seed_rgb, &mut out_rgb)
                            .map_err(|e| format!("CM10 decode error: {}", e))?;
                        seed_rgb.copy_from_slice(&out_rgb);
                    }
                    rgb_planes.push(out_rgb);
                    cur_plane_idx = 0;
                }
            }
            (b'*', b'o', b'W') => {
                // HP "configure raster/output" command carries an inline payload
                // (e.g. ESC*o5W[0D 03 00 03 EC]). Skip the payload to stay aligned.
                let n = param as usize;
                if pos + n > stream.len() {
                    return Err("truncated *oW payload".into());
                }
                pos += n;
            }
            _ => {}
        }
    }

    Ok(DecodedPcl3Page {
        width,
        dpi_x,
        dpi_y,
        planes,
        rows_decoded: k_planes.len().max(rgb_planes.len()),
        y_skips,
        k_planes,
        rgb_planes,
    })
}
