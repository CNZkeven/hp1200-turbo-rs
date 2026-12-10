//! Pure-Rust AVX2/SSE2 OCM Raster Engine for HP DeskJet 1200 PCL3GUI.
//!
//! Replaces HP's `/Od` `hpygiddrv31.dll` raster pipeline (`ERNIE` + `CM9` + `CM10` + `PCL3Receiver`)
//! with zero-allocation SIMD encoding, blank-row Y-skip coalescing, lean PJL headers (no telemetry/FDU),
//! and 16 KB USB-paced output chunks via the host's `ImxWriteFn`.

use std::ffi::c_void;
use std::io::Write;
use std::slice;

use hp1200_core::cm10::{Cm10Encoder, Cm10RowResult};
use hp1200_core::cm9::{Cm9Encoder, Cm9RowResult};
use hp1200_core::cpu::{is_all_byte, CpuCaps};
use hp1200_core::ernie::ernie_smooth_image;
use hp1200_core::imx::{halftone_bayer_row, rgb24_to_gray_row, split_k_and_rgb_row};
use hp1200_core::pcl3gui::{build_crd_format6, ColorMode, PrintQuality};

use crate::abi::{ImoBand, ImxJobDataWriteFn, PlaneDesc, IMO_ERR_GENERIC, IMO_OK};

const USB_CHUNK_SIZE: usize = 16 * 1024;

pub struct OcmEngine {
    write_fn: Option<ImxJobDataWriteFn>,
    dev_ocm: *mut c_void,
    out_buf: Vec<u8>,
    job_started: bool,
    page_started: bool,
    raster_started: bool,
    page_width: usize,
    page_height: usize,
    /// Page master dims in 1/1000 inch from PageDesc (width_x/height_y), captured at
    /// begin_page before page_width is overwritten with the pixel band width. Used to
    /// emit the correct PCL paper-size command (ESC&l#A) instead of a hardcoded A4.
    page_size_x: u32,
    page_size_y: u32,
    dpi_x: u16,
    dpi_y: u16,
    color_mode: ColorMode,
    quality: PrintQuality,
    ernie_threshold: u8,
    current_y: i32,
    pending_y_skip: usize,
    cm9: Option<Cm9Encoder>,
    cm10: Option<Cm10Encoder>,
    scratch_k: Vec<u8>,
    scratch_rgb: Vec<u8>,
    ernie_buf: Vec<u8>,
    gray_buf: Vec<u8>,
    /// Mono/grayscale requested by the host at Query id=5 time (drives descriptor + render format).
    pub mono_requested: bool,
    /// Real job DPI captured from the Query id=5 request (+0x08); ctx+0x004 is Rust-self-set 600.
    pub request_dpi: u16,
    pub bands_processed: u64,
    pub rows_emitted: u64,
    pub bytes_written: u64,
}

/// Map page master dims (1/1000 inch) to a PCL paper-size code (`ESC&l#A`).
/// Matches the long/short edge pair with a small tolerance; defaults to A4 (26) so
/// unrecognized sizes keep the previously-verified behavior. The host RIP already
/// renders the raster at the correct pixel geometry for the actual paper; this command
/// tells the printer the matching logical page size so non-A4 pages (e.g. Legal 14")
/// are not clipped to the A4 page length.
fn pcl_paper_code(x: u32, y: u32) -> u32 {
    let long = x.max(y);
    let short = x.min(y);
    const TOL: u32 = 60;
    // (long edge, short edge, PCL code) in 1/1000 inch.
    const SIZES: [(u32, u32, u32); 5] = [
        (11693, 8268, 26), // A4      210 x 297 mm
        (11000, 8500, 2),  // Letter  8.5 x 11 in
        (14000, 8500, 3),  // Legal   8.5 x 14 in
        (8268, 5827, 25),  // A5      148 x 210 mm
        (10500, 7250, 1),  // Executive 7.25 x 10.5 in
    ];
    for &(l, s, code) in &SIZES {
        if long.abs_diff(l) <= TOL && short.abs_diff(s) <= TOL {
            return code;
        }
    }
    26
}

impl OcmEngine {
    pub fn new(write_fn: Option<ImxJobDataWriteFn>, dev_ocm: *mut c_void) -> Self {
        let _ = CpuCaps::detect();
        Self {
            write_fn,
            dev_ocm,
            out_buf: Vec::with_capacity(USB_CHUNK_SIZE * 2),
            job_started: false,
            page_started: false,
            raster_started: false,
            page_width: 0,
            page_height: 0,
            page_size_x: 0,
            page_size_y: 0,
            dpi_x: 600,
            dpi_y: 600,
            color_mode: ColorMode::ColorDualPlane,
            quality: PrintQuality::Normal,
            ernie_threshold: 10,
            current_y: 0,
            pending_y_skip: 0,
            cm9: None,
            cm10: None,
            scratch_k: Vec::new(),
            scratch_rgb: Vec::new(),
            ernie_buf: Vec::new(),
            gray_buf: Vec::new(),
            mono_requested: false,
            request_dpi: 600,
            bands_processed: 0,
            rows_emitted: 0,
            bytes_written: 0,
        }
    }

    /// Read the host-populated receiver geometry at devOCM+0x670 (original OCM
    /// geometry getter 0x2c6a0 returns [devOCM+0x670]; handler writes geometry[0]
    /// to descriptor +0x08 and geometry[1] to +0x0c). geometry[0]=DPI,
    /// geometry[1]=printable page width in 1/1000 inch. The host computes
    /// band_width = desc+0x08 * desc+0x0c / 1000, so this yields the correct
    /// PORTRAIT printable width (e.g. 4821 @600 A4) instead of the long edge.
    pub(crate) fn host_geometry(&self) -> Option<(u32, u32)> {
        if self.dev_ocm.is_null() {
            return None;
        }
        unsafe {
            let gptr = *((self.dev_ocm as *const u8).add(0x670) as *const *const u8);
            if gptr.is_null() {
                return None;
            }
            Some((
                (gptr as *const u32).read_unaligned(),
                (gptr.add(4) as *const u32).read_unaligned(),
            ))
        }
    }

    fn emit(&mut self, data: &[u8]) -> i32 {
        self.out_buf.extend_from_slice(data);
        while self.out_buf.len() >= USB_CHUNK_SIZE {
            let rc = self.flush_chunk(USB_CHUNK_SIZE);
            if rc != IMO_OK {
                return rc;
            }
        }
        IMO_OK
    }

    fn flush_chunk(&mut self, n: usize) -> i32 {
        let count = n.min(self.out_buf.len());
        if count == 0 {
            return IMO_OK;
        }
        let wfn = match self.write_fn {
            Some(f) if !self.dev_ocm.is_null() => f,
            _ => {
                crate::trace_log!(&format!("flush_chunk NO WRITE FN dev={:p} count={}", self.dev_ocm, count));
                return IMO_ERR_GENERIC;
            }
        };
        let rc = unsafe { wfn(self.dev_ocm, self.out_buf.as_ptr(), count as u32) };
        crate::trace_log!(&format!("flush_chunk dev={:p} count={} rc={}", self.dev_ocm, count, rc));
        if rc < 0 {
            return IMO_ERR_GENERIC;
        }
        self.bytes_written += count as u64;
        self.out_buf.drain(..count);
        IMO_OK
    }

    pub fn flush_all(&mut self) -> i32 {
        while !self.out_buf.is_empty() {
            let n = self.out_buf.len().min(USB_CHUNK_SIZE);
            let rc = self.flush_chunk(n);
            if rc != IMO_OK {
                return rc;
            }
        }
        IMO_OK
    }

    pub fn begin_job(&mut self) -> i32 {
        if self.job_started {
            return IMO_OK;
        }
        self.job_started = true;
        // Lean PJL header: strips 1.2 KB JobAcct telemetry bloat
        let hdr = b"\x1b%-12345X@PJL ENTER LANGUAGE=PCL3GUI\n";
        self.emit(hdr)
    }

    pub fn begin_page(&mut self, width: usize, height: usize, dpi_x: u16, dpi_y: u16, mono: bool) -> i32 {
        if !self.job_started {
            let rc = self.begin_job();
            if rc != IMO_OK {
                return rc;
            }
        }
        self.page_started = true;
        self.raster_started = false;
        self.page_width = width;
        self.page_height = height;
        // PageDesc width_x/height_y are 1/1000 inch (A4 = 11693 x 8268). Keep them for
        // the paper-size command; page_width is later replaced by the pixel band width.
        self.page_size_x = width.min(u32::MAX as usize) as u32;
        self.page_size_y = height.min(u32::MAX as usize) as u32;
        self.dpi_x = if dpi_x > 0 { dpi_x } else { 600 };
        self.dpi_y = if dpi_y > 0 { dpi_y } else { 600 };
        // The original HP DeskJet 1200 OCM emits a SINGLE 24bpp contone plane (CM10)
        // for both color and grayscale pages and lets the printer halftone/separate.
        // Match that exactly: dual-plane K+RGB (CRD g20W) is not what this firmware uses.
        let _ = mono;
        self.color_mode = ColorMode::SingleContone;
        self.current_y = 0;
        self.pending_y_skip = 0;
        self.cm9 = None;
        self.cm10 = None;
        IMO_OK
    }

    fn ensure_raster_started(&mut self, width: usize) -> i32 {
        let w = if width > 0 { width } else { self.page_width.max(1) };
        if self.raster_started {
            // Band width changed mid-page: rebuild encoders/scratch at the new width
            // so row slicing never reads out of bounds (panic="abort" would kill host).
            if w != self.page_width {
                self.page_width = w;
                let k_bytes = (w + 7) / 8;
                self.cm9 = Some(Cm9Encoder::new(k_bytes));
                self.scratch_k.resize(k_bytes, 0);
                if matches!(self.color_mode, ColorMode::ColorDualPlane | ColorMode::SingleContone) {
                    self.cm10 = Some(Cm10Encoder::new(w));
                    self.scratch_rgb.resize(w * 3, 0xFF);
                } else {
                    self.gray_buf.resize(w, 0xFF);
                }
            }
            return IMO_OK;
        }
        self.page_width = w;
        self.raster_started = true;

        let k_bytes = (w + 7) / 8;
        self.cm9 = Some(Cm9Encoder::new(k_bytes));
        if matches!(self.color_mode, ColorMode::ColorDualPlane | ColorMode::SingleContone) {
            self.cm10 = Some(Cm10Encoder::new(w));
            self.scratch_rgb.resize(w * 3, 0xFF);
        } else {
            self.cm10 = None;
            self.gray_buf.resize(w, 0xFF);
        }
        self.scratch_k.resize(k_bytes, 0);

        // Page setup reproducing the ORIGINAL HP OCM ground-truth byte sequence
        // (captured from orig_color.pcl3 / diag_orig_600c.pcl3, identical for color
        // and grayscale):
        //   E | &l0S | &l1H | *o5W[0D 03 00 03 EC] | *o#M | &l#A | &l0M |
        //   *o5W[0B 01 00 00 00] | &u#D | *t#R | CRD | *r#S | &l-2H | *r1A | *p0Y
        // The two *o5W config payloads are device-fixed (same for mono/color) and
        // were previously OMITTED by Rust; the printer needs them to accept raster.
        let mut hdr = Vec::with_capacity(192);
        hdr.extend_from_slice(b"\x1bE");      // PCL reset
        hdr.extend_from_slice(b"\x1b&l0S");   // duplex: simplex
        hdr.extend_from_slice(b"\x1b&l1H");   // paper source: tray 1
        hdr.extend_from_slice(b"\x1b*o5W\x0d\x03\x00\x03\xec"); // HP config payload 1
        let _ = write!(hdr, "\x1b*o{}M", self.quality.pcl_code()); // print quality
        let paper = pcl_paper_code(self.page_size_x, self.page_size_y);
        let _ = write!(hdr, "\x1b&l{}A", paper); // paper size (default A4=26)
        hdr.extend_from_slice(b"\x1b&l0M");   // media: plain
        hdr.extend_from_slice(b"\x1b*o5W\x0b\x01\x00\x00\x00"); // HP config payload 2
        let _ = write!(hdr, "\x1b&u{}D", self.dpi_x);
        let _ = write!(hdr, "\x1b*t{}R", self.dpi_x);
        let crd = build_crd_format6(self.dpi_x, self.dpi_y, self.color_mode);
        let _ = write!(hdr, "\x1b*g{}W", crd.len());
        hdr.extend_from_slice(&crd);
        let _ = write!(hdr, "\x1b*r{}S", w);
        hdr.extend_from_slice(b"\x1b&l-2H");  // page setup (before start raster)
        hdr.extend_from_slice(b"\x1b*r1A");   // start raster graphics
        // Cursor at page top (Y=0). Vertical positioning (top margin + band gaps) is
        // carried entirely by the raster *b#Y skips. The original splits this as
        // *p0Y+*b220Y (color) or *p242Y+*b30Y (gray) -- the TOTAL is what matters; a
        // fixed *p242Y here double-counted the first band's Y offset. Use *p0Y.
        hdr.extend_from_slice(b"\x1b*p0Y");
        self.emit(&hdr)
    }

    pub fn send_band(&mut self, band: &ImoBand) -> i32 {
        crate::trace_log!(&format!("engine.send_band w={} h={} y={} raster_started={} page_started={}", band.width, band.height, band.y, self.raster_started, self.page_started));
        if band.width <= 0 || band.height <= 0 {
            return IMO_OK;
        }
        if !self.page_started {
            let rc = self.begin_page(band.width as usize, band.height as usize, self.dpi_x, self.dpi_y, self.mono_requested);
            if rc != IMO_OK {
                return rc;
            }
        }
        let w = band.width as usize;
        let h = band.height as usize;
        // P1 printable-width crop (待修事项.md §2/P1 + GPD hpdj_1200_v4.gpd): every
        // paper has *PrintableOrigin PAIR(140,140) and *PrintableArea width =
        // PageDimensions width - 280 (twips = 1/1200"). The host delivers FULL-page
        // bands (4961 px @600 A4; runtime StartBlock rect confirmed x0=0,x1=4961),
        // so crop 140*dpi/1200 px off EACH side -> printable 4821 @600 A4. Rows map
        // 1:1 (kind=1 portrait, no transpose). Guard: only crop when the band is the
        // full page width, so a host that already delivers printable-width bands
        // (after correct capability replies) is never double-cropped.
        let full_w = ((self.page_size_x as u64 * self.dpi_x as u64 + 500) / 1000) as usize;
        let margin = (140 * self.dpi_x as usize) / 1200;
        let (crop_x0, crop_w) = if self.color_mode == ColorMode::SingleContone
            && w + 2 >= full_w
            && w > 2 * margin
        {
            (margin, w - 2 * margin)
        } else {
            (0, w)
        };
        let rc = self.ensure_raster_started(crop_w);
        if rc != IMO_OK {
            return rc;
        }

        // Mono/grayscale: host delivers ONE 24bpp contone plane; grayscale-convert +
        // halftone to 1-bit K ourselves, single-plane CM9 'W' (no RGB/CM10/ERNIE).
        if self.color_mode == ColorMode::SingleContone {
            return self.send_band_contone(band, crop_w, h, crop_x0);
        }
        if self.color_mode == ColorMode::MonoBlackOnly {
            return self.send_band_mono(band, w, h);
        }

        // Identify RGB and K planes from ImoBand
        let (rgb_plane, k_plane) = if band.planes[1].active != 0 && !band.planes[1].pixels.is_null() {
            (Some(band.planes[1]), if band.planes[0].active != 0 && !band.planes[0].pixels.is_null() { Some(band.planes[0]) } else { None })
        } else if band.planes[0].active != 0 && !band.planes[0].pixels.is_null() {
            if band.planes[0].bpp == 1 || band.planes[0].plane_type == 3 {
                (None, Some(band.planes[0]))
            } else {
                (Some(band.planes[0]), None)
            }
        } else {
            // No active plane: mono / 1200dpi jobs where the host defers halftoning and
            // delivers a contone plane with active=0 but valid pixels. Fall back to a
            // valid 24bpp contone plane (prefer plane1 RGB), else a 1-bit K plane.
            if !band.planes[1].pixels.is_null() && band.planes[1].bpp == 24 {
                (Some(band.planes[1]), None)
            } else if !band.planes[0].pixels.is_null() && band.planes[0].bpp == 24 {
                (Some(band.planes[0]), None)
            } else if !band.planes[0].pixels.is_null()
                && (band.planes[0].bpp == 1 || band.planes[0].plane_type == 3)
            {
                (None, Some(band.planes[0]))
            } else {
                return IMO_OK;
            }
        };

        // Handle vertical Y gap before this band
        if band.y > self.current_y {
            self.pending_y_skip += (band.y - self.current_y) as usize;
            self.current_y = band.y;
        }

        // Optional ERNIE 4x4 pre-smoothing on full RGB24 band (huge wire-size win for photos)
        let use_ernie = self.ernie_threshold > 0
            && matches!(self.color_mode, ColorMode::ColorDualPlane | ColorMode::SingleContone)
            && rgb_plane.is_some()
            && h >= 4;

        if use_ernie {
            let rp = rgb_plane.unwrap();
            let stride = (rp.stride as usize).max(w * 3);
            self.ernie_buf.resize(w * h * 3, 0xFF);
            for row in 0..h {
                let src = unsafe { slice::from_raw_parts(rp.pixels.add(row * stride), w * 3) };
                self.ernie_buf[row * w * 3..(row + 1) * w * 3].copy_from_slice(src);
            }
            ernie_smooth_image(&mut self.ernie_buf, w, h, self.ernie_threshold as i32);
        }

        let k_bytes = (w + 7) / 8;
        let mut cmd_hdr = Vec::with_capacity(32);

        for row in 0..h {
            let has_rgb_src = rgb_plane.is_some();
            let has_k_src = k_plane.is_some();

            // Prepare K and RGB rows
            if has_k_src && has_rgb_src {
                let kp = k_plane.unwrap();
                let k_stride = (kp.stride as usize).max(k_bytes);
                let k_src = unsafe { slice::from_raw_parts(kp.pixels.add(row * k_stride), k_bytes) };
                self.scratch_k[..k_bytes].copy_from_slice(k_src);

                if use_ernie {
                    self.scratch_rgb[..w * 3].copy_from_slice(&self.ernie_buf[row * w * 3..(row + 1) * w * 3]);
                } else {
                    let rp = rgb_plane.unwrap();
                    let r_stride = (rp.stride as usize).max(w * 3);
                    let r_src = unsafe { slice::from_raw_parts(rp.pixels.add(row * r_stride), w * 3) };
                    self.scratch_rgb[..w * 3].copy_from_slice(r_src);
                }
            } else if has_rgb_src {
                let rgb_src: &[u8] = if use_ernie {
                    &self.ernie_buf[row * w * 3..(row + 1) * w * 3]
                } else {
                    let rp = rgb_plane.unwrap();
                    let r_stride = (rp.stride as usize).max(w * 3);
                    unsafe { slice::from_raw_parts(rp.pixels.add(row * r_stride), w * 3) }
                };
                // Fast AVX2/SSE2 pure-white row skip
                if is_all_byte(rgb_src, 0xFF) {
                    self.pending_y_skip += 1;
                    self.current_y += 1;
                    continue;
                }
                split_k_and_rgb_row(
                    rgb_src,
                    &mut self.scratch_rgb[..w * 3],
                    &mut self.scratch_k[..k_bytes],
                    48,
                    24,
                );
            } else if has_k_src {
                let kp = k_plane.unwrap();
                let k_stride = (kp.stride as usize).max(k_bytes);
                let k_src = unsafe { slice::from_raw_parts(kp.pixels.add(row * k_stride), k_bytes) };
                if is_all_byte(k_src, 0x00) {
                    self.pending_y_skip += 1;
                    self.current_y += 1;
                    continue;
                }
                self.scratch_k[..k_bytes].copy_from_slice(k_src);
                self.scratch_rgb[..w * 3].fill(0xFF);
            }

            // Check if both planes are blank
            let k_blank = is_all_byte(&self.scratch_k[..k_bytes], 0x00);
            let rgb_blank = self.color_mode == ColorMode::MonoBlackOnly
                || is_all_byte(&self.scratch_rgb[..w * 3], 0xFF);
            if k_blank && rgb_blank {
                self.pending_y_skip += 1;
                self.current_y += 1;
                continue;
            }

            // Flush accumulated Y-skip as single ESC*b{n}Y
            if self.pending_y_skip > 0 {
                cmd_hdr.clear();
                let _ = write!(cmd_hdr, "\x1b*b{}Y", self.pending_y_skip);
                let rc = self.emit(&cmd_hdr);
                if rc != IMO_OK {
                    return rc;
                }
                if let Some(cm9) = self.cm9.as_mut() {
                    cm9.reset_seed();
                }
                if let Some(cm10) = self.cm10.as_mut() {
                    cm10.reset_seed();
                }
                self.pending_y_skip = 0;
            }

            // Emit Plane 0 (K via CM9): ESC*b{n}V (dual-plane) or ESC*b{n}W (mono)
            let k_suffix = if matches!(self.color_mode, ColorMode::ColorDualPlane | ColorMode::SingleContone) { b'V' } else { b'W' };
            let k_len = match self.cm9.as_mut().unwrap().encode_row(&self.scratch_k[..k_bytes]) {
                Cm9RowResult::AllZeroUnchanged | Cm9RowResult::IdenticalToSeed => 0,
                Cm9RowResult::Compressed(n) => n,
            };
            cmd_hdr.clear();
            let _ = write!(cmd_hdr, "\x1b*b{}{}", k_len, k_suffix as char);
            let rc = self.emit(&cmd_hdr);
            if rc != IMO_OK {
                return rc;
            }
            if k_len > 0 {
                let data = self.cm9.as_ref().unwrap().output().to_vec();
                let rc = self.emit(&data);
                if rc != IMO_OK {
                    return rc;
                }
            }

            // Emit Plane 1 (RGB via CM10): ESC*b{n}W
            if matches!(self.color_mode, ColorMode::ColorDualPlane | ColorMode::SingleContone) {
                let rgb_len = match self.cm10.as_mut().unwrap().encode_row(&self.scratch_rgb[..w * 3]) {
                    Cm10RowResult::AllWhiteUnchanged | Cm10RowResult::IdenticalToSeed => 0,
                    Cm10RowResult::Compressed(n) => n,
                };
                cmd_hdr.clear();
                let _ = write!(cmd_hdr, "\x1b*b{}W", rgb_len);
                let rc = self.emit(&cmd_hdr);
                if rc != IMO_OK {
                    return rc;
                }
                if rgb_len > 0 {
                    let data = self.cm10.as_ref().unwrap().output().to_vec();
                    let rc = self.emit(&data);
                    if rc != IMO_OK {
                        return rc;
                    }
                }
            }

            self.rows_emitted += 1;
            self.current_y += 1;
        }

        self.bands_processed += 1;
        IMO_OK
    }

    /// Single 24bpp contone plane (CM10) — the original HP DeskJet 1200 wire format.
    /// The host delivers ONE active contone plane; CM10-encode each row and send
    /// `ESC*b#W` (zero-length for white rows). The printer halftones/separates color.
    fn send_band_contone(&mut self, band: &ImoBand, w: usize, h: usize, x0: usize) -> i32 {
        // With the COLOR template the host delivers DUAL planes: a 1-bit K plane
        // (plane_type 3) carrying black text/ink and a 24bpp RGB contone plane carrying
        // color. The original wire is SINGLE contone, so composite K over RGB: a pixel
        // whose K bit is set becomes black, otherwise keep the RGB value. Ground truth
        // orig_color.pcl3 carries BOTH colored pixels and neutral gray/black text. With
        // the MONO template the host delivers a single 24bpp (or 8bpp gray) plane.
        let mut rgb_plane: Option<PlaneDesc> = None;
        let mut k_plane: Option<PlaneDesc> = None;
        for p in band.planes.iter() {
            if p.pixels.is_null() {
                continue;
            }
            if p.bpp == 1 || p.plane_type == 3 {
                if k_plane.is_none() {
                    k_plane = Some(*p);
                }
            } else if rgb_plane.is_none() {
                rgb_plane = Some(*p);
            }
        }
        let plane = match rgb_plane.or(k_plane) {
            Some(p) => p,
            None => return IMO_OK,
        };
        // P1: `w` is the cropped printable width and `x0` the left crop column.
        // Source rows carry the full band width; read columns [x0, x0+w).
        let stride24 = (plane.stride as usize).max((x0 + w) * 3);
        let stride8 = (plane.stride as usize).max(x0 + w);
        let k_row_bytes = (x0 + w + 7) / 8;
        let k_stride = k_plane.map(|kp| (kp.stride as usize).max(k_row_bytes));
        if band.y > self.current_y {
            self.pending_y_skip += (band.y - self.current_y) as usize;
            self.current_y = band.y;
        }
        let mut cmd_hdr = Vec::with_capacity(32);
        for row in 0..h {
            if plane.bpp == 8 {
                let gsrc = unsafe { slice::from_raw_parts(plane.pixels.add(row * stride8 + x0), w) };
                for x in 0..w {
                    let v = gsrc[x];
                    self.scratch_rgb[x * 3] = v;
                    self.scratch_rgb[x * 3 + 1] = v;
                    self.scratch_rgb[x * 3 + 2] = v;
                }
            } else if plane.bpp == 24 {
                let src = unsafe { slice::from_raw_parts(plane.pixels.add(row * stride24 + x0 * 3), w * 3) };
                self.scratch_rgb[..w * 3].copy_from_slice(src);
            } else {
                // Only a K plane is present: start from white, then overlay K below.
                self.scratch_rgb[..w * 3].fill(0xFF);
            }
            // Composite the 1-bit K plane over the contone: set K-inked pixels to black.
            if let Some(kp) = k_plane {
                let ks = k_stride.unwrap();
                let ksrc = unsafe { slice::from_raw_parts(kp.pixels.add(row * ks), k_row_bytes) };
                for x in 0..w {
                    let sx = x0 + x;
                    if ksrc[sx >> 3] & (0x80 >> (sx & 7)) != 0 {
                        self.scratch_rgb[x * 3] = 0;
                        self.scratch_rgb[x * 3 + 1] = 0;
                        self.scratch_rgb[x * 3 + 2] = 0;
                    }
                }
            }
            // MONO/grayscale job: the host may still deliver color contone content (the
            // PCL3GUI RIP renders per the page content, not the job color mode), so a
            // mono job must be grayscale-converted here to print gray. Luminance weights
            // approx ITU-R BT.601 (0.3R + 0.6G + 0.1B). K-inked pixels stay black (0).
            if self.mono_requested {
                for x in 0..w {
                    let o = x * 3;
                    let r = self.scratch_rgb[o] as u32;
                    let g = self.scratch_rgb[o + 1] as u32;
                    let b = self.scratch_rgb[o + 2] as u32;
                    let y = ((r * 3 + g * 6 + b) / 10) as u8;
                    self.scratch_rgb[o] = y;
                    self.scratch_rgb[o + 1] = y;
                    self.scratch_rgb[o + 2] = y;
                }
            }
            if self.pending_y_skip > 0 {
                cmd_hdr.clear();
                let _ = write!(cmd_hdr, "\x1b*b{}Y", self.pending_y_skip);
                let rc = self.emit(&cmd_hdr);
                if rc != IMO_OK {
                    return rc;
                }
                if let Some(cm10) = self.cm10.as_mut() {
                    cm10.reset_seed();
                }
                self.pending_y_skip = 0;
            }
            let rgb_len = match self.cm10.as_mut().unwrap().encode_row(&self.scratch_rgb[..w * 3]) {
                Cm10RowResult::AllWhiteUnchanged | Cm10RowResult::IdenticalToSeed => 0,
                Cm10RowResult::Compressed(n) => n,
            };
            cmd_hdr.clear();
            let _ = write!(cmd_hdr, "\x1b*b{}W", rgb_len);
            let rc = self.emit(&cmd_hdr);
            if rc != IMO_OK {
                return rc;
            }
            if rgb_len > 0 {
                let data = self.cm10.as_ref().unwrap().output().to_vec();
                let rc = self.emit(&data);
                if rc != IMO_OK {
                    return rc;
                }
            }
            self.rows_emitted += 1;
            self.current_y += 1;
        }
        self.bands_processed += 1;
        IMO_OK
    }

    /// Mono/grayscale band: the host delivers ONE contone plane (24bpp RGB-carrying-
    /// gray, or 8bpp gray) and does NOT halftone. We grayscale-convert + SIMD Bayer
    /// halftone to 1-bit K, then CM9 single-plane 'W'. The host leaves plane.active=0
    /// for mono contone bands, so select by valid pixels + bpp/type, not active.
    fn send_band_mono(&mut self, band: &ImoBand, w: usize, h: usize) -> i32 {
        let plane = if !band.planes[0].pixels.is_null()
            && (band.planes[0].bpp == 24 || band.planes[0].bpp == 8 || band.planes[0].plane_type == 0)
        {
            band.planes[0]
        } else if !band.planes[1].pixels.is_null()
            && (band.planes[1].bpp == 24 || band.planes[1].bpp == 8 || band.planes[1].plane_type == 0)
        {
            band.planes[1]
        } else if !band.planes[0].pixels.is_null() {
            band.planes[0]
        } else if !band.planes[1].pixels.is_null() {
            band.planes[1]
        } else {
            crate::trace_log!("send_band_mono no valid plane -> skip");
            return IMO_OK;
        };
        crate::trace_log!(&format!(
            "send_band_mono w={} h={} y={} plane(ty={},bpp={},st={},act={})",
            w, h, band.y, plane.plane_type, plane.bpp, plane.stride, plane.active
        ));

        let k_bytes = (w + 7) / 8;
        let stride24 = (plane.stride as usize).max(w * 3);
        let stride8 = (plane.stride as usize).max(w);
        let mut cmd_hdr = Vec::with_capacity(32);

        if band.y > self.current_y {
            self.pending_y_skip += (band.y - self.current_y) as usize;
            self.current_y = band.y;
        }

        for row in 0..h {
            if plane.bpp == 8 {
                let src = unsafe { slice::from_raw_parts(plane.pixels.add(row * stride8), w) };
                self.gray_buf[..w].copy_from_slice(src);
            } else {
                let src = unsafe { slice::from_raw_parts(plane.pixels.add(row * stride24), w * 3) };
                rgb24_to_gray_row(src, &mut self.gray_buf[..w]);
            }

            if is_all_byte(&self.gray_buf[..w], 0xFF) {
                self.pending_y_skip += 1;
                self.current_y += 1;
                continue;
            }
            halftone_bayer_row(
                &self.gray_buf[..w],
                self.current_y as usize,
                &mut self.scratch_k[..k_bytes],
            );
            if is_all_byte(&self.scratch_k[..k_bytes], 0x00) {
                self.pending_y_skip += 1;
                self.current_y += 1;
                continue;
            }

            if self.pending_y_skip > 0 {
                cmd_hdr.clear();
                let _ = write!(cmd_hdr, "\x1b*b{}Y", self.pending_y_skip);
                let rc = self.emit(&cmd_hdr);
                if rc != IMO_OK {
                    return rc;
                }
                if let Some(cm9) = self.cm9.as_mut() {
                    cm9.reset_seed();
                }
                self.pending_y_skip = 0;
            }

            let k_len = match self.cm9.as_mut().unwrap().encode_row(&self.scratch_k[..k_bytes]) {
                Cm9RowResult::AllZeroUnchanged | Cm9RowResult::IdenticalToSeed => 0,
                Cm9RowResult::Compressed(n) => n,
            };
            cmd_hdr.clear();
            let _ = write!(cmd_hdr, "\x1b*b{}W", k_len);
            let rc = self.emit(&cmd_hdr);
            if rc != IMO_OK {
                return rc;
            }
            if k_len > 0 {
                let data = self.cm9.as_ref().unwrap().output().to_vec();
                let rc = self.emit(&data);
                if rc != IMO_OK {
                    return rc;
                }
            }
            self.rows_emitted += 1;
            self.current_y += 1;
        }

        self.bands_processed += 1;
        IMO_OK
    }

    pub fn end_page(&mut self) -> i32 {
        if !self.page_started {
            return IMO_OK;
        }
        self.page_started = false;
        if self.raster_started {
            self.raster_started = false;
            // Original page end (ground truth): zero-length ESC*b0V + ESC*b0W flush
            // rows terminate the raster plane sequence, then End Raster (ESC*rC) +
            // Form Feed (0x0C eject) + ESC E (reset). The previous ESC&l-2H here was
            // WRONG (&l-2H is page-setup, not eject); without FF the page never imaged.
            let rc = self.emit(b"\x1b*b0V\x1b*b0W\x1b*rC\x0c\x1bE");
            if rc != IMO_OK {
                return rc;
            }
        }
        self.flush_all()
    }

    pub fn end_job(&mut self) -> i32 {
        let rc = self.end_page();
        if rc != IMO_OK {
            return rc;
        }
        if self.job_started {
            self.job_started = false;
            let rc = self.emit(b"\x1b%-12345X");
            if rc != IMO_OK {
                return rc;
            }
        }
        self.flush_all()
    }
}
