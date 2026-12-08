//! Bounded-Memory USB Swath Pacer & Windows RAW Spooler for Ancient HP DeskJet 1200 Printers.
//!
//! Ancient USB thermal inkjet printers like the HP DeskJet 1200 series have small onboard
//! input buffers and slow USB 2.0 bulk endpoints. Flooding them with multi-megabyte unchunked
//! writes causes USB stalls, spooler timeouts, or carriage pauses mid-swath.
//!
//! `PacedSwathWriter` buffers output into fixed USB-optimal bulk packets (default 16 KB,
//! aligned to 512-byte USB 2.0 HS / 64-byte FS bulk packet boundaries) with optional inter-chunk
//! pacing and zero unbounded memory growth.

use std::io::{self, Write};
use std::time::Duration;

/// USB swath-paced chunked writer tailored for low-RAM legacy printers.
pub struct PacedSwathWriter<W: Write> {
    inner: W,
    buf: Vec<u8>,
    chunk_size: usize,
    inter_chunk_delay: Duration,
    total_bytes: usize,
    total_flushes: usize,
}

impl<W: Write> PacedSwathWriter<W> {
    /// Create a paced writer with `chunk_size` (recommended: `4096` or `16384` bytes).
    pub fn new(inner: W, chunk_size: usize, inter_chunk_delay: Duration) -> Self {
        let cs = chunk_size.max(512);
        Self {
            inner,
            buf: Vec::with_capacity(cs),
            chunk_size: cs,
            inter_chunk_delay,
            total_bytes: 0,
            total_flushes: 0,
        }
    }

    /// Optimal defaults for HP DeskJet 1200 over USB001 (16 KB USB bulk chunks, no artificial delay for file/spool).
    pub fn for_deskjet1200(inner: W) -> Self {
        Self::new(inner, 16 * 1024, Duration::ZERO)
    }

    pub fn total_bytes(&self) -> usize {
        self.total_bytes
    }

    pub fn total_flushes(&self) -> usize {
        self.total_flushes
    }

    fn flush_chunk(&mut self) -> io::Result<()> {
        if !self.buf.is_empty() {
            self.inner.write_all(&self.buf)?;
            self.total_bytes += self.buf.len();
            self.total_flushes += 1;
            self.buf.clear();
            if !self.inter_chunk_delay.is_zero() {
                std::thread::sleep(self.inter_chunk_delay);
            }
        }
        Ok(())
    }

    pub fn finish(mut self) -> io::Result<(W, usize, usize)> {
        self.flush_chunk()?;
        self.inner.flush()?;
        Ok((self.inner, self.total_bytes, self.total_flushes))
    }
}

impl<W: Write> Write for PacedSwathWriter<W> {
    fn write(&mut self, mut data: &[u8]) -> io::Result<usize> {
        let orig_len = data.len();
        while !data.is_empty() {
            let space = self.chunk_size - self.buf.len();
            let take = data.len().min(space);
            self.buf.extend_from_slice(&data[..take]);
            data = &data[take..];
            if self.buf.len() >= self.chunk_size {
                self.flush_chunk()?;
            }
        }
        Ok(orig_len)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.flush_chunk()?;
        self.inner.flush()
    }
}

/// Optional direct Win32 `winspool.drv` RAW PCL3GUI job sender (bypasses the entire legacy V4
/// `hpbxpsv431.dll` + `/Od` `hpygiddrv31.dll` + JScript + telemetry pipeline!).
#[cfg(windows)]
pub mod winspool_raw {
    use std::ffi::c_void;
    use std::io;
    use std::ptr;

    #[repr(C)]
    struct DocInfo1W {
        doc_name: *const u16,
        output_file: *const u16,
        datatype: *const u16,
    }

    #[link(name = "winspool")]
    extern "system" {
        fn OpenPrinterW(
            p_printer_name: *const u16,
            ph_printer: *mut *mut c_void,
            p_default: *mut c_void,
        ) -> i32;
        fn StartDocPrinterW(h_printer: *mut c_void, level: u32, p_doc_info: *const u8) -> u32;
        fn StartPagePrinter(h_printer: *mut c_void) -> i32;
        fn WritePrinter(
            h_printer: *mut c_void,
            p_buf: *const u8,
            cb_buf: u32,
            pc_written: *mut u32,
        ) -> i32;
        fn EndPagePrinter(h_printer: *mut c_void) -> i32;
        fn EndDocPrinter(h_printer: *mut c_void) -> i32;
        fn ClosePrinter(h_printer: *mut c_void) -> i32;
    }

    fn to_wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// Spool raw PCL3GUI bytes directly to an installed Windows printer queue (e.g. `"HP DeskJet 1200 series"`)
    /// in bounded 16 KB chunks.
    pub fn send_raw_pcl3gui(printer_name: &str, doc_name: &str, data: &[u8]) -> io::Result<usize> {
        let w_printer = to_wide(printer_name);
        let w_doc = to_wide(doc_name);
        let w_raw = to_wide("RAW");

        let mut h_printer: *mut c_void = ptr::null_mut();
        // SAFETY: Win32 OpenPrinterW with valid NUL-terminated UTF-16 string.
        let ok = unsafe { OpenPrinterW(w_printer.as_ptr(), &mut h_printer, ptr::null_mut()) };
        if ok == 0 || h_printer.is_null() {
            return Err(io::Error::last_os_error());
        }

        let doc_info = DocInfo1W {
            doc_name: w_doc.as_ptr(),
            output_file: ptr::null(),
            datatype: w_raw.as_ptr(),
        };

        let job_id = unsafe {
            StartDocPrinterW(
                h_printer,
                1,
                &doc_info as *const DocInfo1W as *const u8,
            )
        };
        if job_id == 0 {
            let err = io::Error::last_os_error();
            unsafe { ClosePrinter(h_printer) };
            return Err(err);
        }

        if unsafe { StartPagePrinter(h_printer) } == 0 {
            let err = io::Error::last_os_error();
            unsafe {
                EndDocPrinter(h_printer);
                ClosePrinter(h_printer);
            }
            return Err(err);
        }

        let mut total_written = 0usize;
        for chunk in data.chunks(16 * 1024) {
            let mut written = 0u32;
            let wok = unsafe {
                WritePrinter(h_printer, chunk.as_ptr(), chunk.len() as u32, &mut written)
            };
            if wok == 0 {
                let err = io::Error::last_os_error();
                unsafe {
                    EndPagePrinter(h_printer);
                    EndDocPrinter(h_printer);
                    ClosePrinter(h_printer);
                }
                return Err(err);
            }
            total_written += written as usize;
        }

        unsafe {
            EndPagePrinter(h_printer);
            EndDocPrinter(h_printer);
            ClosePrinter(h_printer);
        }
        Ok(total_written)
    }
}
