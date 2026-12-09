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

use crate::abi::{ImoBand, ImxJobDataWriteFn, IMO_ERR_GENERIC, IMO_OK};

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
        self.color_mode = if mono {
            ColorMode::MonoBlackOnly
        } else {
            ColorMode::ColorDualPlane
        };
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
                if self.color_mode == ColorMode::ColorDualPlane {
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
        if self.color_mode == ColorMode::ColorDualPlane {
            self.cm10 = Some(Cm10Encoder::new(w));
            self.scratch_rgb.resize(w * 3, 0xFF);
        } else {
            self.cm10 = None;
            self.gray_buf.resize(w, 0xFF);
        }
        self.scratch_k.resize(k_bytes, 0);

        // Emit page setup + CRD Format 6 + Start Raster Graphics
        let mut hdr = Vec::with_capacity(128);
        let paper = pcl_paper_code(self.page_size_x, self.page_size_y);
        let _ = write!(hdr, "\x1b&l{}A", paper); // dynamic paper size (default A4)
        let _ = write!(hdr, "\x1b&l0M");  // Plain paper
        let _ = write!(hdr, "\x1b&u{}D", self.dpi_x);
        let _ = write!(hdr, "\x1b*t{}R", self.dpi_x);
        let _ = write!(hdr, "\x1b*o{}M", self.quality.pcl_code());
        let crd = build_crd_format6(self.dpi_x, self.dpi_y, self.color_mode);
        let _ = write!(hdr, "\x1b*g{}W", crd.len());
        hdr.extend_from_slice(&crd);
        let _ = write!(hdr, "\x1b*r{}S", w);
        hdr.extend_from_slice(b"\x1b*r1A");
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
        let rc = self.ensure_raster_started(w);
        if rc != IMO_OK {
            return rc;
        }

        // Mono/grayscale: host delivers ONE 24bpp contone plane; grayscale-convert +
        // halftone to 1-bit K ourselves, single-plane CM9 'W' (no RGB/CM10/ERNIE).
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
            && self.color_mode == ColorMode::ColorDualPlane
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
            let k_suffix = if self.color_mode == ColorMode::ColorDualPlane { b'V' } else { b'W' };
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
            if self.color_mode == ColorMode::ColorDualPlane {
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
            let rc = self.emit(b"\x1b*rC\x1b&l-2H");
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
