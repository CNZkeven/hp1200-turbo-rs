//! Standalone Pure-Rust HP DeskJet 1200 V4 OCM (`hpygiddrv31_rs.dll` / `hpygiddrv31.dll`).
//!
//! Exports all 6 entry points required by `hpbxpsv431.dll` / `printfilterpipelinesvc.exe`:
//! - `DllMain`
//! - `DllCanUnloadNow`
//! - `DrvPopulateFilterServices`
//! - `ImoInitialize`
//! - `ImoInitializeEx`
//! - `ImoDeinitialize`
//!
//! Implements the complete `imoProvider_impl` 7-slot COM vtable and all 17 sparse IMO callbacks
//! (`+0x00..+0x140`), routing raster bands directly through `hp1200-core`'s AVX2/SSE2 ERNIE,
//! CM9, CM10, and PCL3GUI engines with zero dependency on HP's `/Od` `hpygiddrv31.dll`.

mod abi;
mod engine;

use std::ffi::c_void;
use std::ptr;
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::Mutex;

use abi::*;
use engine::OcmEngine;

const DLL_PROCESS_ATTACH: u32 = 1;

#[cfg(feature = "trace")]
pub(crate) fn trace_log_write(msg: &str) {
    use std::io::Write;
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open("C:\\ProgramData\\HP1200CrashDumps\\ocm_trace.log")
    {
        let _ = writeln!(f, "{}", msg);
    }
}

// `trace_log!` takes a single expr (a string literal or `&format!(...)`). Without the
// `trace` feature it expands to NOTHING, so the argument is never evaluated: no dead
// heap allocations on the hot per-band/per-chunk path, and no eager reads of host
// fields (e.g. HostServices+0x110) before their capacity checks. With `trace`, it
// forwards the already-built message to the file writer.
#[cfg(feature = "trace")]
macro_rules! trace_log {
    ($msg:expr) => { $crate::trace_log_write($msg) };
}
#[cfg(not(feature = "trace"))]
macro_rules! trace_log {
    ($msg:expr) => {};
}
pub(crate) use trace_log;

static HOST_WRITE_FN: Mutex<Option<ImxJobDataWriteFn>> = Mutex::new(None);

// ============================================================================
// 1. imoProvider_impl COM Singleton (7-slot vtable matching RVA 0x7da88)
// ============================================================================

static IMO_PROVIDER_VTABLE: ImoProviderVtable = ImoProviderVtable {
    query_interface: provider_query_interface,
    add_ref: provider_add_ref,
    release: provider_release,
    scalar_dtor: provider_scalar_dtor,
    initialize: provider_initialize,
    initialize_ex: provider_initialize_ex,
    deinitialize: provider_deinitialize,
};

static IMO_PROVIDER: ImoProvider = ImoProvider {
    vtable: &IMO_PROVIDER_VTABLE,
    refcount: AtomicI32::new(0),
    _pad: 0,
};

unsafe extern "system" fn provider_query_interface(
    this: *mut ImoProvider,
    riid: *const [u8; 16],
    ppv: *mut *mut c_void,
) -> i32 {
    if ppv.is_null() {
        return E_POINTER;
    }
    *ppv = ptr::null_mut();
    if riid.is_null() {
        return E_NOINTERFACE;
    }
    let iid = &*riid;
    if iid == &IID_IMO_PROVIDER || iid == &IID_IUNKNOWN {
        *ppv = this as *mut c_void;
        let rc = provider_add_ref(this);
        return if rc >= 1 { S_OK } else { S_FALSE };
    }
    E_NOINTERFACE
}

unsafe extern "system" fn provider_add_ref(this: *mut ImoProvider) -> u32 {
    ((*this).refcount.fetch_add(1, Ordering::AcqRel) + 1).max(0) as u32
}

unsafe extern "system" fn provider_release(this: *mut ImoProvider) -> u32 {
    let prev = (*this).refcount.fetch_sub(1, Ordering::AcqRel);
    if prev <= 1 {
        (*this).refcount.store(0, Ordering::Release);
        0
    } else {
        (prev - 1) as u32
    }
}

unsafe extern "system" fn provider_scalar_dtor(this: *mut ImoProvider, _flags: u32) -> *mut c_void {
    this as *mut c_void
}

unsafe extern "system" fn provider_initialize(_this: *mut ImoProvider) -> i32 {
    IMO_ERR_NOT_IMPL
}

unsafe extern "system" fn provider_initialize_ex(
    _this: *mut ImoProvider,
    a1: *mut c_void,
    a2: *mut c_void,
    a3: *mut c_void,
    a4: *mut c_void,
    a5: *mut *mut c_void,
    a6: u8,
) -> i32 {
    trace_log!(&format!(
        "provider_initialize_ex a1={:p} a2={:p} a3={:p} a4={:p} a5={:p} a6={}",
        a1, a2, a3, a4, a5, a6
    ));
    ImoInitializeEx(a1, a2, a3, a4, a5, a6)
}

unsafe extern "system" fn provider_deinitialize(_this: *mut ImoProvider, ctx: *mut c_void) -> i32 {
    ImoDeinitialize(ctx)
}

// ============================================================================
// 2. Helper to borrow OcmEngine from ImoCtx (+0x4D0)
// ============================================================================

#[inline]
unsafe fn engine_from_ctx<'a>(ctx: *mut c_void) -> Option<&'a mut OcmEngine> {
    if ctx.is_null() {
        return None;
    }
    let imo_ctx = &*(ctx as *const ImoCtx);
    let eng_ptr = imo_ctx.read_ptr(0x4D0) as *mut OcmEngine;
    if eng_ptr.is_null() {
        None
    } else {
        Some(&mut *eng_ptr)
    }
}

// ============================================================================
// 3. All 17 Sparse IMO Callbacks (+0x00 .. +0x140)
// ============================================================================

unsafe extern "system" fn cb_abort(ctx: *mut c_void) -> i32 {
    trace_log!(&format!("cb_abort ctx={:p}", ctx));
    let rc = match engine_from_ctx(ctx) {
        Some(eng) => eng.end_job(),
        None => IMO_ERR_GENERIC,
    };
    trace_log!(&format!("cb_abort rc={}", rc));
    rc
}

unsafe extern "system" fn cb_send_band(ctx: *mut c_void, band: *const ImoBand) -> i32 {
    trace_log!(&format!("cb_send_band ctx={:p} band={:p}", ctx, band));
    if band.is_null() {
        trace_log!("cb_send_band null band -> -4");
        return IMO_ERR_INVALID_ARG;
    }
    let b = &*band;
    trace_log!(&format!(
        "cb_send_band id={} x={} y={} w={} h={} p0(act={},ty={},bpp={},fl={},w={},h={},st={},px={:p}) p1(act={},ty={},bpp={},fl={},w={},h={},st={},px={:p})",
        b.id, b.x, b.y, b.width, b.height,
        b.planes[0].active, b.planes[0].plane_type, b.planes[0].bpp, b.planes[0].flags, b.planes[0].width, b.planes[0].height, b.planes[0].stride, b.planes[0].pixels,
        b.planes[1].active, b.planes[1].plane_type, b.planes[1].bpp, b.planes[1].flags, b.planes[1].width, b.planes[1].height, b.planes[1].stride, b.planes[1].pixels
    ));
    let rc = match engine_from_ctx(ctx) {
        Some(eng) => eng.send_band(b),
        None => IMO_ERR_GENERIC,
    };
    trace_log!(&format!("cb_send_band rc={}", rc));
    rc
}

unsafe extern "system" fn cb_end_job_cleanup(ctx: *mut c_void) -> i32 {
    trace_log!(&format!("cb_end_job_cleanup ctx={:p}", ctx));
    let rc = match engine_from_ctx(ctx) {
        Some(eng) => eng.end_job(),
        None => IMO_ERR_GENERIC,
    };
    trace_log!(&format!("cb_end_job_cleanup rc={}", rc));
    rc
}

unsafe extern "system" fn cb_end_page(ctx: *mut c_void) -> i32 {
    trace_log!(&format!("cb_end_page ctx={:p}", ctx));
    let rc = match engine_from_ctx(ctx) {
        Some(eng) => eng.end_page(),
        None => IMO_ERR_GENERIC,
    };
    trace_log!(&format!("cb_end_page rc={}", rc));
    rc
}

unsafe extern "system" fn cb_query(
    ctx: *mut c_void,
    _query_id: u32,
    _in_size: u32,
    _in_buf: *const c_void,
    out_size: *mut u32,
    out_buf: *mut c_void,
) -> i32 {
    trace_log!(&format!(
        "cb_query ctx={:p} id={} in_size={} in_buf={:p} out_size={:p} out_buf={:p}",
        ctx, _query_id, _in_size, _in_buf, out_size, out_buf
    ));
    if engine_from_ctx(ctx).is_none() {
        trace_log!("cb_query no engine -> -1");
        return IMO_ERR_GENERIC;
    }
    // Query id=5 (id=15 shares the case) is the band-processing capability gate.
    // Original 0x3c370 case5 (0x18003cd0b) writes a DIRECT 0x170-byte descriptor
    // to out_buf and sets *out_size=0x170; the host aborts the job on an empty
    // result. Layout: +0 kind(1=mono,2=color), +1 dual flag, +4 code bitmask,
    // +8/+c dims, +0x10..+0xc0 = 176-byte plane template, +0xc0 checked !=0.
    if (_query_id == 5 || _query_id == 15)
        && !_in_buf.is_null()
        && !out_buf.is_null()
        && !out_size.is_null()
        && _in_size >= 0x68
    {
        let cap = *out_size;
        trace_log!(&format!("cb_query id5 capacity=0x{:x}", cap));
        if cap < 0x170 {
            trace_log!("cb_query id5 capacity<0x170 -> -5");
            return -5;
        }
        let req = _in_buf as *const u8;
        // Request +0x08 = dpi_x. Capture the real job DPI here: ctx+0x004/+0x008 are
        // Rust-self-set 600 and the host never overwrites them.
        let r08 = unsafe { (req.add(0x08) as *const u32).read_unaligned() };
        let r10 = unsafe { (req.add(0x10) as *const u32).read_unaligned() };
        let r14 = unsafe { (req.add(0x14) as *const u32).read_unaligned() };
        let _ = r10; // referenced only inside trace_log! (compiled out without `trace`)
        let _ = r14; // referenced only inside trace_log! (compiled out without `trace`)
        // P2/P3 evidence: dump the raw id=5 request layout + the ticket pointer at
        // +0x50 (original 0x3fbf0 parses MediaSize from *(in_buf+0x50)). Trace-only.
        #[cfg(feature = "trace")]
        {
            let rb = unsafe { std::slice::from_raw_parts(req, 0x68) };
            trace_log!(&format!("cb_query id5 in_buf[0..0x68]={:02x?}", rb));
            let tq = unsafe { (req.add(0x50) as *const u64).read_unaligned() };
            trace_log!(&format!("cb_query id5 in_buf+0x50=0x{:x}", tq));
            // §4.9C decision experiment: dump the host's PREFILL of out_buf before we
            // write, to see the real code base bits (+0x04) and the +0xc0 region the
            // host validates !=0. Decides "preserve prefill + OR 0x10" vs synthesize.
            let ob = out_buf as *const u8;
            let pre = unsafe { std::slice::from_raw_parts(ob, 0x20) };
            trace_log!(&format!("cb_query id5 out_buf PREFILL[0..0x20]={:02x?}", pre));
            let pre_c0 = unsafe { std::slice::from_raw_parts(ob.add(0xc0), 0x20) };
            trace_log!(&format!("cb_query id5 out_buf PREFILL[0xc0..0xe0]={:02x?}", pre_c0));
        }
        if let Some(eng) = engine_from_ctx(ctx) {
            eng.request_dpi = r08.clamp(150, 1200) as u16;
            match eng.host_geometry() {
                Some((g0, g1)) => {
                    let _ = (g0, g1); // referenced only inside trace_log!
                    trace_log!(&format!(
                        "cb_query id5 GEOM devOCM+670 [0]={} [4]={}  (req+08={} +10={} +14={})", g0, g1, r08, r10, r14
                    ));
                }
                None => {
                    trace_log!(&format!(
                        "cb_query id5 GEOM NULL (req+08={} +10={} +14={})", r08, r10, r14
                    ));
                }
            }
        }
        // UNIVERSAL single 24bpp contone descriptor (original mono .rdata 0x9bef0 layout:
        // count=1, entry0 type0 bpp24). The host then delivers ACTIVE contone raster for
        // EVERY dpi/mode and defers halftoning to the OCM, which splits K+RGB (color) or
        // halftones (mono). A dual K1bpp+RGB24 descriptor only works at 600dpi color;
        // mono and 1200dpi get inactive/blank bands -> 0 output -> pipeline crash.
        // The host interprets descriptor +0x08 as DPI (band_width = +0x08 * page_inches),
        // so write the request DPI there (band.width == req+0x0C == dpi_y).
        // Descriptor dims: host computes band_width = +0x08 * +0x0c / 1000. The
        // original reads geometry[0]/[1] from devOCM+0x670 (DPI, printable width mils),
        // yielding the PORTRAIT printable width (4821 @600 A4). Writing the request's
        // page-master long edge (11693) here made the host render 7016-wide (landscape)
        // raster -> printer cannot image it -> BLANK page. Use the host geometry; fall
        // back to DPI + full short-edge width (req+0x14) if unavailable.
        // Host computes band_width = desc+0x08 * desc+0x0c / 1000. The original OCM
        // feeds the PRINTABLE width (A4: 8035 mils -> 4821 px @600), NOT the full page
        // short edge (8268 -> 4961). devOCM+0x670 is NULL for Rust, so derive printable
        // from the request page width minus the fixed device side-margin (233 mils =
        // 0.233"; confirmed by ground truth 8268 - 8035 = 233). Without this the raster
        // is ~140px too wide (full-bleed) vs the printer's printable area.
        let r0c = unsafe { (req.add(0x0c) as *const u32).read_unaligned() };
        // Descriptor +0x08 = X-DPI (controls band width), +0x0c = Y-DPI (controls row
        // count): BOTH are the job DPI (600/600), NOT printable mils (待修事项.md §4.5).
        // The host renders band_width = page_width_mils*dpiX/1000 and rows =
        // page_height_mils*dpiY/1000. Writing 8035 (printable mils) into +0x0c made the
        // host emit 11693*8035/1000 = 93953 rows — a 13.4x vertical stretch (confirmed
        // by runtime trace). Use the request's DPI pair so rows = 11693*600/1000 = 7016.
        let (dim8, dimc) = match engine_from_ctx(ctx).and_then(|e| e.host_geometry()) {
            Some((g0, g1)) if g0 > 0 && g1 > 0 => (g0, g1),
            _ => (r08, r0c),
        };
        let o = out_buf as *mut u8;
        unsafe {
            ptr::write_bytes(o, 0, 0x170);
            *o = 1; // kind: portrait (MediaSizeWidth<=Height); single-contone wire path
            *o.add(1) = 0; // dual flag
            (o.add(8) as *mut u32).write_unaligned(dim8);
            (o.add(0xc) as *mut u32).write_unaligned(dimc);
            // P2: select COLOR vs MONO from the job color mode captured in cb_begin_doc
            // (doc+0x18: color=1, gray=0). Runtime evidence: the host renders COLOR
            // content when code bit 0x4 is set AND a second template copy exists at
            // +0xc0; with code 0x12 (bit2 only) + a single template it renders MONO.
            let mono = engine_from_ctx(ctx).map(|e| e.mono_requested).unwrap_or(false);
            let mut tmpl = [0u32; 44];
            if mono {
                // MONO/grayscale job: single contone template (first u32=2), code 0x12
                // (0x2|0x10). bit2 passes the host &6 check; bit4 clear skips the
                // second-template memcmp and keeps the host in grayscale rendering.
                tmpl[..8].copy_from_slice(&[2, 1, 24, 1, 0, 1, 24, 0]);
                (o.add(4) as *mut u32).write_unaligned(0x12);
                ptr::copy_nonoverlapping(tmpl.as_ptr(), o.add(0x10) as *mut u32, 44);
            } else {
                // COLOR job: dual-plane capability template (first u32=6) written TWICE
                // (+0x10 and +0xc0 — the 0x170 descriptor is 0x10 header + 2 x 0xB0),
                // code 0x16 (0x2|0x4|0x10). With bits 0x2|0x4 the host memcmp's the two
                // copies (rdi+0xb58 vs +0xc08); they must match or it is FATAL (46-byte
                // PJL-only abort). Host renders color; QueryColor kind==6 returns
                // dual-plane; send_band_contone composites K over RGB into single contone.
                tmpl[..13].copy_from_slice(&[6, 1, 24, 2, 3, 2, 1, 0, 0, 0, 1, 24, 0]);
                (o.add(4) as *mut u32).write_unaligned(0x16);
                ptr::copy_nonoverlapping(tmpl.as_ptr(), o.add(0x10) as *mut u32, 44);
                ptr::copy_nonoverlapping(tmpl.as_ptr(), o.add(0xc0) as *mut u32, 44);
            }
            *out_size = 0x170;
        }
        trace_log!(&format!(
            "cb_query id5 single-contone dpi={} desc+08={} desc+0c={} rc=0",
            r08, dim8, dimc
        ));
        return IMO_OK;
    }
    // PCL-mode (psk:JobDeviceLanguage=PCL => ctx+904==0) capability reply matching
    // the original OCM id=1 handler (0x3d224 mode==0 path): return req+0x14 (page
    // width). Empty caps make the host default to mono + full-page geometry; the
    // correct value may restore color + printable width. id=4 left empty for now
    // (returning req+0x24==0x7e0a5 previously aborted; isolate id=1 first).
    if _query_id == 1
        && !_in_buf.is_null()
        && !out_buf.is_null()
        && !out_size.is_null()
        && _in_size >= 4
        && *out_size >= 4
    {
        let req = _in_buf as *const u8;
        let val = unsafe { (req.add(0x14) as *const u32).read_unaligned() };
        unsafe { (out_buf as *mut u32).write_unaligned(val) };
        *out_size = 4;
        trace_log!(&format!("cb_query id1 PCL-mode val={} (req+0x14)", val));
        return IMO_OK;
    }
    // P3 query protocol fidelity (待修事项.md §4.2): precise PCL-mode replies for
    // id=4/6/8/11/18/19/20; every other id returns -2 (unsupported) WITHOUT touching
    // out_size or out_buf — exactly the original dispatch 0x3c370 default 0x3d790.
    if !_in_buf.is_null() && !out_buf.is_null() && !out_size.is_null() {
        let req = _in_buf as *const u8;
        let o = out_buf as *mut u8;
        let cap = *out_size;
        let mode = unsafe { (*(ctx as *const ImoCtx)).read_u32(0x904) }; // 0 = PCL mode
        match _query_id {
            4 if cap >= 4 && _in_size >= 0x28 => {
                let v = unsafe { (req.add(0x24) as *const u32).read_unaligned() };
                unsafe { (o as *mut u32).write_unaligned(v) };
                *out_size = 4;
                trace_log!(&format!("cb_query id4 val={}", v));
                return IMO_OK;
            }
            6 if cap >= 8 => {
                unsafe {
                    ptr::write_bytes(o, 0, 8);
                    if mode != 0 { *o = 1; } // mode1 -> out[0]=1; mode0 feed-match(4) omitted
                    (o.add(4) as *mut u16).write_unaligned(2);
                }
                *out_size = 8;
                return IMO_OK;
            }
            8 if cap >= 0x10 => {
                unsafe {
                    (o as *mut u32).write_unaligned(8);
                    (o.add(4) as *mut u32).write_unaligned(1);
                    (o.add(8) as *mut u32).write_unaligned(8);
                    (o.add(0xc) as *mut u32).write_unaligned(1);
                }
                *out_size = 0x10;
                return IMO_OK;
            }
            11 if cap >= 8 => {
                unsafe {
                    (o as *mut u32).write_unaligned(0);
                    (o.add(4) as *mut u32).write_unaligned(0x100);
                }
                *out_size = 4;
                return IMO_OK;
            }
            18 if cap >= 8 && _in_size >= 0x1c => {
                unsafe {
                    let a = (req.add(0x14) as *const u32).read_unaligned();
                    let b = (req.add(0x18) as *const u32).read_unaligned();
                    (o as *mut u32).write_unaligned(a);
                    (o.add(4) as *mut u32).write_unaligned(b);
                }
                *out_size = 8;
                return IMO_OK;
            }
            19 if cap >= 8 => {
                // compression mode at ctx+0x7bc: 2->{2,2}, -2->{0,0}, else->{1,1}
                let cm = unsafe { (*(ctx as *const ImoCtx)).read_u32(0x7bc) as i32 };
                let v = match cm { 2 => 2u32, -2 => 0, _ => 1 };
                unsafe {
                    (o as *mut u32).write_unaligned(v);
                    (o.add(4) as *mut u32).write_unaligned(v);
                }
                *out_size = 8;
                return IMO_OK;
            }
            20 if cap >= 4 => {
                unsafe { (o as *mut u32).write_unaligned(3) };
                *out_size = 4;
                return IMO_OK;
            }
            _ => {}
        }
    }
    // Default: unsupported id -> -2, leave out_size/out_buf untouched (original 0x3d790).
    trace_log!(&format!("cb_query id={} -> -2 (unsupported)", _query_id));
    -2
}

unsafe extern "system" fn cb_start_page_cmd(ctx: *mut c_void) -> i32 {
    trace_log!(&format!("cb_start_page_cmd ctx={:p}", ctx));
    match engine_from_ctx(ctx) {
        Some(_) => IMO_OK,
        None => IMO_ERR_GENERIC,
    }
}

unsafe extern "system" fn cb_duplex_dialog(
    ctx: *mut c_void,
    _a2: u32,
    _a3: u32,
    _a4: *mut c_void,
) -> i32 {
    trace_log!(&format!("cb_duplex_dialog ctx={:p} a2={} a3={}", ctx, _a2, _a3));
    match engine_from_ctx(ctx) {
        Some(_) => IMO_OK,
        None => IMO_ERR_GENERIC,
    }
}

unsafe extern "system" fn cb_begin_doc(ctx: *mut c_void, _doc_desc: *const c_void) -> i32 {
    trace_log!(&format!("cb_begin_doc ctx={:p} desc={:p}", ctx, _doc_desc));
    #[cfg(feature = "trace")]
    if !_doc_desc.is_null() {
        let b = unsafe { std::slice::from_raw_parts(_doc_desc as *const u8, 0x80) };
        trace_log!(&format!("cb_begin_doc desc[0..0x80]={:02x?}", b));
    }
    match engine_from_ctx(ctx) {
        Some(eng) => {
            // P2 color/mono selection: the host passes no PrintTicket to BeginPage/id=5,
            // but the doc descriptor +0x18 carries the job color mode (runtime trace:
            // color job=1, grayscale job=0). Select the MONO template for mono jobs so
            // the host renders grayscale; COLOR template otherwise. The wire stays
            // single-contone either way.
            if !_doc_desc.is_null() {
                let mode = unsafe { ((_doc_desc as *const u8).add(0x18) as *const u32).read_unaligned() };
                eng.mono_requested = mode == 0;
                trace_log!(&format!("cb_begin_doc doc+0x18={} mono_requested={}", mode, eng.mono_requested));
            }
            eng.begin_job()
        }
        None => IMO_ERR_GENERIC,
    }
}

unsafe extern "system" fn cb_end_doc(ctx: *mut c_void, _unused: *const c_void) -> i32 {
    trace_log!(&format!("cb_end_doc ctx={:p}", ctx));
    match engine_from_ctx(ctx) {
        Some(eng) => eng.end_job(),
        None => IMO_ERR_GENERIC,
    }
}

unsafe extern "system" fn cb_begin_job(ctx: *mut c_void, _job_desc: *const c_void) -> i32 {
    trace_log!(&format!("cb_begin_job ctx={:p} desc={:p}", ctx, _job_desc));
    // P2 color-source probe: the host passes no PrintTicket to BeginPage/id=5, so the
    // color/mono mode may live in the job descriptor. Dump it (trace-only).
    #[cfg(feature = "trace")]
    if !_job_desc.is_null() {
        let b = unsafe { std::slice::from_raw_parts(_job_desc as *const u8, 0x80) };
        trace_log!(&format!("cb_begin_job desc[0..0x80]={:02x?}", b));
    }
    let rc = match engine_from_ctx(ctx) {
        Some(eng) => eng.begin_job(),
        None => IMO_ERR_GENERIC,
    };
    trace_log!(&format!("cb_begin_job rc={}", rc));
    rc
}

unsafe extern "system" fn cb_begin_page(ctx: *mut c_void, page_desc: *const PageDesc) -> i32 {
    trace_log!(&format!("cb_begin_page ctx={:p} pd={:p}", ctx, page_desc));
    let eng = match engine_from_ctx(ctx) {
        Some(e) => e,
        None => {
            trace_log!("cb_begin_page no engine -> -1");
            return IMO_ERR_GENERIC;
        }
    };
    let (w, h) = if !page_desc.is_null() {
        let pd = &*page_desc;
        (pd.width_x as usize, pd.height_y as usize)
    } else {
        (0, 0)
    };
    // P2 color-source evidence: dump the PrintTicket the host passes (if any) so we
    // can read psk:PageOutputColor / ColorMode and decide COLOR vs MONO template.
    // Guarded (non-null + sane length) and trace-only: zero production side effects.
    #[cfg(feature = "trace")]
    if !page_desc.is_null() {
        let pd = &*page_desc;
        trace_log!(&format!("cb_begin_page ticket_len={} ticket_ptr={:p}", pd.ticket_len, pd.ticket_ptr));
        if !pd.ticket_ptr.is_null() && pd.ticket_len > 0 && pd.ticket_len <= 4096 {
            let t = unsafe { std::slice::from_raw_parts(pd.ticket_ptr, pd.ticket_len as usize) };
            trace_log!(&format!("cb_begin_page TICKET_UTF8={}", String::from_utf8_lossy(t)));
            let u16s: Vec<u16> = t.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
            trace_log!(&format!("cb_begin_page TICKET_UTF16={}", String::from_utf16_lossy(&u16s)));
        }
    }
    let imo_ctx = &*(ctx as *const ImoCtx);
    // Real DPI comes from the Query id=5 request (eng.request_dpi); ctx+0x004/+0x008
    // are Rust-self-set 600 and the host does not overwrite them.
    let dpi_x = if eng.request_dpi > 0 {
        eng.request_dpi
    } else {
        imo_ctx.read_u32(0x004).clamp(150, 1200) as u16
    };
    let dpi_y = dpi_x;
    let mono = eng.mono_requested;
    trace_log!(&format!("cb_begin_page w={} h={} dpi={}x{} mono={}", w, h, dpi_x, dpi_y, mono));
    let rc = eng.begin_page(w, h, dpi_x, dpi_y, mono);
    trace_log!(&format!("cb_begin_page rc={}", rc));
    rc
}

unsafe extern "system" fn cb_end_page2(ctx: *mut c_void, _page_desc: *const PageDesc) -> i32 {
    trace_log!(&format!("cb_end_page2 ctx={:p}", ctx));
    match engine_from_ctx(ctx) {
        Some(eng) => eng.end_page(),
        None => IMO_ERR_GENERIC,
    }
}

unsafe extern "system" fn cb_start_block(ctx: *mut c_void, block_desc: *const c_void) -> i32 {
    trace_log!(&format!("cb_start_block ctx={:p} desc={:p}", ctx, block_desc));
    // P1 unit adjudication (待修事项.md §4.7): the StartBlock desc carries the printable
    // rect at +0x08 (x0,y0,x1,y1 as u32). Two prior RE analyses disagree on units
    // (device pixels @job DPI vs twips 1/1200"). Trace the RAW values so the runtime
    // capture decides: 70,70,4891,6715 => pixels; 140,140,9781,13431 => twips.
    // Trace-only reads (compiled out without the `trace` feature); behavior unchanged.
    if !block_desc.is_null() {
        let d = block_desc as *const u8;
        let _ = d;
        trace_log!(&format!(
            "cb_start_block RECT id={} f04={} x0={} y0={} x1={} y1={} w={} h={}",
            (d as *const u32).read_unaligned(),
            (d.add(0x04) as *const u32).read_unaligned(),
            (d.add(0x08) as *const u32).read_unaligned(),
            (d.add(0x0c) as *const u32).read_unaligned(),
            (d.add(0x10) as *const u32).read_unaligned(),
            (d.add(0x14) as *const u32).read_unaligned(),
            (d.add(0x10) as *const u32).read_unaligned().wrapping_sub((d.add(0x08) as *const u32).read_unaligned()),
            (d.add(0x14) as *const u32).read_unaligned().wrapping_sub((d.add(0x0c) as *const u32).read_unaligned())
        ));
    }
    match engine_from_ctx(ctx) {
        Some(_) => IMO_OK,
        None => IMO_ERR_GENERIC,
    }
}

unsafe extern "system" fn cb_end_block(ctx: *mut c_void, _unused: *const c_void) -> i32 {
    trace_log!(&format!("cb_end_block ctx={:p}", ctx));
    match engine_from_ctx(ctx) {
        Some(_) => IMO_OK,
        None => IMO_ERR_GENERIC,
    }
}

unsafe extern "system" fn cb_query_color(
    ctx: *mut c_void,
    kind: u32,
    color_in: *mut u8,
    out_desc: *mut OutputDesc150,
    _rect_info: *const c_void,
) -> i32 {
    trace_log!(&format!("cb_query_color ctx={:p} kind={} color_in={:p} out_desc={:p}", ctx, kind, color_in, out_desc));
    if engine_from_ctx(ctx).is_none() || out_desc.is_null() {
        return IMO_ERR_GENERIC;
    }
    // Faithful replica of the original QueryColor handler (hpygiddrv31!0x38ff0):
    // memset(out,0,0x150) then branch on the format kind. kind==6 (the COLOR template's
    // first u32) MUST return a DUAL-plane descriptor (plane_count=2: K + RGB24); the
    // previous Rust ignored kind and always returned plane_count=1, which HUNG the host
    // pipeline (待修事项.md §4.9B). kind==2 returns a single 24bpp contone plane.
    ptr::write_bytes(out_desc, 0, 1);
    let out = &mut *out_desc;
    let (r, g, b) = if !color_in.is_null() {
        unsafe { (*color_in, *color_in.add(1), *color_in.add(2)) }
    } else {
        (0, 0, 0)
    };
    let is_white = r == 0xFF && g == 0xFF && b == 0xFF;
    let is_black = r == 0 && g == 0 && b == 0;
    // In QueryColor the plane descriptor's +0x10 slot is a u64 COLOR value (not
    // width/height); the original copies the 8 bytes at color_in there (0x39204/0x393f5).
    let color_q = if !color_in.is_null() {
        Some(unsafe { (color_in as *const u64).read_unaligned() })
    } else {
        None
    };
    if kind == 6 {
        out.kind_or_id = 6;
        out.plane_count = 2;
        out.planes[0].plane_type = 3; // K-mask plane
        out.planes[0].bpp = 1;
        out.planes[1].plane_type = 0; // RGB plane
        out.planes[1].bpp = 24;
        if is_black {
            // 0x39327: pure black -> K plane active (flags 0x8), RGB empty (0x4).
            out.planes[0].flags = 0x8;
            out.planes[0].active = 1;
            out.planes[1].flags = 0x4;
        } else if is_white {
            // 0x3944c: white -> both planes empty.
            out.planes[0].flags = 0x4;
            out.planes[1].flags = 0x4;
        } else {
            // 0x393c7: colored -> K empty (0x4), RGB solid (0x1) active, color copied.
            out.planes[0].flags = 0x4;
            out.planes[1].flags = 0x1;
            out.planes[1].active = 1;
            if let Some(c) = color_q {
                unsafe {
                    ((&mut out.planes[1] as *mut PlaneDesc as *mut u8).add(0x10) as *mut u64)
                        .write_unaligned(c);
                }
            }
        }
    } else if kind == 2 {
        // 0x39190: single 24bpp contone plane describing the input color.
        out.kind_or_id = 2;
        out.plane_count = 1;
        out.planes[0].plane_type = 0;
        out.planes[0].bpp = 24;
        if is_white {
            out.planes[0].flags = 0x4;
        } else {
            out.planes[0].flags = 0x1;
            out.planes[0].active = 1;
            if let Some(c) = color_q {
                unsafe {
                    ((&mut out.planes[0] as *mut PlaneDesc as *mut u8).add(0x10) as *mut u64)
                        .write_unaligned(c);
                }
            }
        }
    }
    // Other kinds: the original returns the zeroed buffer (kind_or_id=0, plane_count=0).
    trace_log!(&format!(
        "cb_query_color kind={} rgb=({},{},{}) -> plane_count={} p0(ty={},bpp={},fl={},act={}) p1(ty={},bpp={},fl={},act={})",
        kind, r, g, b, out.plane_count,
        out.planes[0].plane_type, out.planes[0].bpp, out.planes[0].flags, out.planes[0].active,
        out.planes[1].plane_type, out.planes[1].bpp, out.planes[1].flags, out.planes[1].active
    ));
    IMO_OK
}

unsafe extern "system" fn cb_band_proc(
    ctx: *mut c_void,
    in_band: *const InputBandDesc,
    out_desc: *mut OutputDesc150,
    _flags_desc: *const c_void,
) -> i32 {
    trace_log!(&format!("cb_band_proc ctx={:p} in_band={:p} out_desc={:p}", ctx, in_band, out_desc));
    if engine_from_ctx(ctx).is_none() || in_band.is_null() || out_desc.is_null() {
        return IMO_ERR_GENERIC;
    }
    ptr::write_bytes(out_desc, 0, 1);
    let ib = &*in_band;
    let out = &mut *out_desc;
    out.kind_or_id = ib.id;
    out.x = ib.x;
    out.y = ib.y;
    out.plane_count = 1;
    let mut p = ib.plane;
    p.flags |= 0x2; // raster data
    p.active = 1;
    out.planes[0] = p;
    IMO_OK
}

unsafe extern "system" fn cb_band_proc_ex(
    _ctx: *mut c_void,
    a1: *const c_void,
    a2: *const u32,
    a3: *const c_void,
    a4: *const c_void,
    a5: *const c_void,
    _a6: *const u32,
) -> i32 {
    let _kind = if !a2.is_null() { unsafe { *a2 } } else { 0 };
    trace_log!(&format!(
        "cb_band_proc_ex ctx={:p} a1={:p} a2={:p} kind={} a3={:p} a4={:p} a5={:p} a6={:p}",
        _ctx, a1, a2, _kind, a3, a4, a5, _a6
    ));
    if a1.is_null() || a2.is_null() || a3.is_null() || a4.is_null() || a5.is_null() {
        trace_log!("cb_band_proc_ex null arg -> -4");
        return IMO_ERR_INVALID_ARG;
    }
    trace_log!("cb_band_proc_ex rc=-10");
    IMO_ERR_NOT_IMPL
}

// ============================================================================
// 4. Official 6 DLL Exports
// ============================================================================

#[no_mangle]
pub unsafe extern "system" fn DllMain(
    _hinst_dll: *mut c_void,
    fdw_reason: u32,
    _lpv_reserved: *mut c_void,
) -> i32 {
    let _ = fdw_reason == DLL_PROCESS_ATTACH;
    1
}

#[no_mangle]
pub unsafe extern "system" fn DllCanUnloadNow() -> i32 {
    if IMO_PROVIDER.refcount.load(Ordering::Acquire) > 0 {
        S_FALSE
    } else {
        S_OK
    }
}

#[no_mangle]
pub unsafe extern "system" fn DrvPopulateFilterServices(p_property_bag: *mut c_void) -> i32 {
    trace_log!(&format!("DrvPopulateFilterServices bag={:p}", p_property_bag));
    if p_property_bag.is_null() {
        return E_POINTER;
    }
    let mut var = VariantRaw {
        vt: 0, // Matches original hpygiddrv31.dll!0x3a60 exact behavior
        reserved1: 0,
        reserved2: 0,
        reserved3: 0,
        data1: &IMO_PROVIDER as *const ImoProvider as *mut c_void,
        data2: ptr::null_mut(),
    };

    // Call pPropertyBag->vtable[3] (+0x18 = AddProperty)
    let vtable_ptr = *(p_property_bag as *const *const usize);
    if vtable_ptr.is_null() {
        trace_log!("DrvPopulateFilterServices null vtable -> E_FAIL");
        return E_FAIL;
    }
    let add_prop_addr = *vtable_ptr.add(3);
    let add_prop: unsafe extern "system" fn(*mut c_void, *const u16, *const VariantRaw) -> i32 =
        std::mem::transmute(add_prop_addr);
    let rc = add_prop(p_property_bag, PROVIDER_KEY_W.as_ptr(), &mut var);
    trace_log!(&format!("DrvPopulateFilterServices add_prop rc=0x{:x}", rc));
    rc
}

#[inline]
unsafe fn write_cb(table: *mut c_void, offset: usize, func_ptr: usize) {
    let slot = (table as *mut u8).add(offset) as *mut usize;
    *slot = func_ptr;
}

#[no_mangle]
pub unsafe extern "system" fn ImoInitialize(
    arg1: *mut c_void,
    arg2: *mut c_void,
    p_out_vtable: *mut c_void,
    pp_out_ctx: *mut *mut c_void,
    flag: u8,
) -> i32 {
    if arg1.is_null() || arg2.is_null() || p_out_vtable.is_null() || pp_out_ctx.is_null() {
        return IMO_ERR_INVALID_ARG;
    }

    let write_fn = HOST_WRITE_FN.lock().ok().and_then(|g| *g);
    trace_log!(&format!(
        "ImoInitialize arg1={:p} dev={:p} vt={:p} ppctx={:p} flag={} write_fn_some={}",
        arg1, arg2, p_out_vtable, pp_out_ctx, flag, write_fn.is_some()
    ));
    let eng = Box::new(OcmEngine::new(write_fn, arg2));
    let eng_ptr = Box::into_raw(eng) as *mut c_void;
    let ctx = ImoCtx::new(eng_ptr, flag);

    // Populate all 17 sparse callback slots
    write_cb(p_out_vtable, CB_OFF_ABORT, cb_abort as *const () as usize);
    write_cb(p_out_vtable, CB_OFF_SEND_BAND, cb_send_band as *const () as usize);
    write_cb(p_out_vtable, CB_OFF_END_JOB_CLEANUP, cb_end_job_cleanup as *const () as usize);
    write_cb(p_out_vtable, CB_OFF_END_PAGE, cb_end_page as *const () as usize);
    write_cb(p_out_vtable, CB_OFF_QUERY, cb_query as *const () as usize);
    write_cb(p_out_vtable, CB_OFF_START_PAGE_CMD, cb_start_page_cmd as *const () as usize);
    write_cb(p_out_vtable, CB_OFF_DUPLEX_DIALOG, cb_duplex_dialog as *const () as usize);
    write_cb(p_out_vtable, CB_OFF_BEGIN_DOC, cb_begin_doc as *const () as usize);
    write_cb(p_out_vtable, CB_OFF_END_DOC, cb_end_doc as *const () as usize);
    write_cb(p_out_vtable, CB_OFF_BEGIN_JOB, cb_begin_job as *const () as usize);
    write_cb(p_out_vtable, CB_OFF_BEGIN_PAGE, cb_begin_page as *const () as usize);
    write_cb(p_out_vtable, CB_OFF_END_PAGE2, cb_end_page2 as *const () as usize);
    write_cb(p_out_vtable, CB_OFF_START_BLOCK, cb_start_block as *const () as usize);
    write_cb(p_out_vtable, CB_OFF_END_BLOCK, cb_end_block as *const () as usize);
    write_cb(p_out_vtable, CB_OFF_QUERY_COLOR, cb_query_color as *const () as usize);
    write_cb(p_out_vtable, CB_OFF_BAND_PROC, cb_band_proc as *const () as usize);
    write_cb(p_out_vtable, CB_OFF_BAND_PROC_EX, cb_band_proc_ex as *const () as usize);

    let ctx_ptr = Box::into_raw(ctx) as *mut c_void;
    *pp_out_ctx = ctx_ptr;
    trace_log!(&format!("ImoInitialize OK eng={:p} ctx={:p}", eng_ptr, ctx_ptr));
    IMO_OK
}

#[no_mangle]
pub unsafe extern "system" fn ImoInitializeEx(
    arg1: *mut c_void,
    p_host_services: *mut c_void,
    dev_ocm: *mut c_void,
    p_out_vtable: *mut c_void,
    pp_out_ctx: *mut *mut c_void,
    flag: u8,
) -> i32 {
    trace_log!(&format!(
        "ImoInitializeEx arg1={:p} hs={:p} dev={:p} vt={:p} ppctx={:p} flag={}",
        arg1, p_host_services, dev_ocm, p_out_vtable, pp_out_ctx, flag
    ));
    if p_host_services.is_null() {
        trace_log!("ImoInitializeEx null hs -> -4");
        return IMO_ERR_INVALID_ARG;
    }
    let hs = &*(p_host_services as *const HostServices);
    // The output writer ImxJobDataWrite lives at +0x110; require the block to be
    // large enough to contain it (host supplies cb_size = 0x150) BEFORE reading
    // +0x110, so a short host block can never be read out of bounds.
    if hs.cb_size < 0x118 {
        trace_log!("ImoInitializeEx cb_size too small -> -4");
        return IMO_ERR_INVALID_ARG;
    }
    trace_log!(&format!(
        "ImoInitializeEx cb_size=0x{:x} write_fn={:?}",
        hs.cb_size,
        hs.job_data_write.map(|f| f as usize)
    ));
    if let Ok(mut g) = HOST_WRITE_FN.lock() {
        *g = hs.job_data_write;
    }
    let rc = ImoInitialize(arg1, dev_ocm, p_out_vtable, pp_out_ctx, flag);
    trace_log!(&format!("ImoInitializeEx rc={}", rc));
    rc
}

#[no_mangle]
pub unsafe extern "system" fn ImoDeinitialize(ctx: *mut c_void) -> i32 {
    if ctx.is_null() {
        return IMO_OK;
    }
    let mut imo_ctx = Box::from_raw(ctx as *mut ImoCtx);
    let eng_ptr = imo_ctx.read_ptr(0x4D0) as *mut OcmEngine;
    if !eng_ptr.is_null() {
        let mut eng = Box::from_raw(eng_ptr);
        let _ = eng.end_job();
        imo_ctx.write_ptr(0x4D0, ptr::null_mut());
    }
    IMO_OK
}

// ============================================================================
// 5. Unit & End-to-End OCM Pipeline Tests
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use hp1200_core::pcl3gui::verify_and_decode_pcl3gui;
    use hp1200_core::workloads;

    static CAPTURED_STREAM: Mutex<Vec<u8>> = Mutex::new(Vec::new());
    // Serialize tests that capture into the shared CAPTURED_STREAM buffer: cargo
    // runs tests in parallel threads, so two stream-capturing tests would otherwise
    // interleave their mock_imx_write appends and corrupt each other's stream.
    static STREAM_TEST_LOCK: Mutex<()> = Mutex::new(());

    unsafe extern "system" fn mock_imx_write(_dev_ocm: *mut c_void, buf: *const u8, len: u32) -> i32 {
        let slice = std::slice::from_raw_parts(buf, len as usize);
        CAPTURED_STREAM.lock().unwrap().extend_from_slice(slice);
        len as i32
    }

    #[test]
    fn test_com_provider_qi_addref_release_and_unload() {
        unsafe {
            let mut ppv: *mut c_void = ptr::null_mut();
            let hr = provider_query_interface(
                &IMO_PROVIDER as *const ImoProvider as *mut ImoProvider,
                &IID_IMO_PROVIDER,
                &mut ppv,
            );
            assert_eq!(hr, S_OK);
            assert!(!ppv.is_null());
            assert_eq!(DllCanUnloadNow(), S_FALSE);

            let rc = provider_release(ppv as *mut ImoProvider);
            assert_eq!(rc, 0);
            assert_eq!(DllCanUnloadNow(), S_OK);

            // Unknown IID returns E_NOINTERFACE
            let bad_iid = [0xAAu8; 16];
            let hr_bad = provider_query_interface(
                &IMO_PROVIDER as *const ImoProvider as *mut ImoProvider,
                &bad_iid,
                &mut ppv,
            );
            assert_eq!(hr_bad, E_NOINTERFACE);
        }
    }

    #[test]
    fn test_full_ocm_print_lifecycle_emits_valid_pcl3gui() {
        let _guard = STREAM_TEST_LOCK.lock().unwrap();
        CAPTURED_STREAM.lock().unwrap().clear();

        let mut host_services = HostServices {
            cb_size: std::mem::size_of::<HostServices>() as u64,
            reserved08: [0u8; 0x108],
            job_data_write: Some(mock_imx_write),
            reserved118: [0u8; 0x38],
        };
        let mut cb_table = [0usize; 0x150 / 8];
        let mut ctx: *mut c_void = ptr::null_mut();
        let mut dummy_arg1 = 1u64;
        let mut dummy_dev_ocm = 2u64;

        unsafe {
            let rc = ImoInitializeEx(
                &mut dummy_arg1 as *mut u64 as *mut c_void,
                &mut host_services as *mut HostServices as *mut c_void,
                &mut dummy_dev_ocm as *mut u64 as *mut c_void,
                cb_table.as_mut_ptr() as *mut c_void,
                &mut ctx,
                1,
            );
            assert_eq!(rc, IMO_OK);
            assert!(!ctx.is_null());

            // Verify all 17 sparse callback slots were populated
            for off in [
                CB_OFF_ABORT, CB_OFF_SEND_BAND, CB_OFF_END_JOB_CLEANUP, CB_OFF_END_PAGE,
                CB_OFF_QUERY, CB_OFF_START_PAGE_CMD, CB_OFF_DUPLEX_DIALOG, CB_OFF_BEGIN_DOC,
                CB_OFF_END_DOC, CB_OFF_BEGIN_JOB, CB_OFF_BEGIN_PAGE, CB_OFF_END_PAGE2,
                CB_OFF_START_BLOCK, CB_OFF_END_BLOCK, CB_OFF_QUERY_COLOR, CB_OFF_BAND_PROC,
                CB_OFF_BAND_PROC_EX,
            ] {
                assert_ne!(cb_table[off / 8], 0, "Callback slot +0x{:X} was not populated", off);
            }

            // Invoke lifecycle callbacks through the populated table
            let f_begin_job: unsafe extern "system" fn(*mut c_void, *const c_void) -> i32 =
                std::mem::transmute(cb_table[CB_OFF_BEGIN_JOB / 8]);
            let f_begin_page: unsafe extern "system" fn(*mut c_void, *const PageDesc) -> i32 =
                std::mem::transmute(cb_table[CB_OFF_BEGIN_PAGE / 8]);
            let f_send_band: unsafe extern "system" fn(*mut c_void, *const ImoBand) -> i32 =
                std::mem::transmute(cb_table[CB_OFF_SEND_BAND / 8]);
            let f_end_page: unsafe extern "system" fn(*mut c_void) -> i32 =
                std::mem::transmute(cb_table[CB_OFF_END_PAGE / 8]);
            let f_end_job: unsafe extern "system" fn(*mut c_void) -> i32 =
                std::mem::transmute(cb_table[CB_OFF_END_JOB_CLEANUP / 8]);

            assert_eq!(f_begin_job(ctx, ptr::null()), IMO_OK);

            let w = 256usize;
            let h = 64usize;
            let pd = PageDesc {
                _pad00: [0; 3],
                width_x: w as u32,
                height_y: h as u32,
                _pad14: [0; 5],
                ticket_len: 0,
                _pad2c: 0,
                ticket_ptr: ptr::null(),
            };
            assert_eq!(f_begin_page(ctx, &pd), IMO_OK);

            let page = workloads::generate_mixed_report_page(w, h);
            let band = ImoBand {
                id: 1,
                x: 0,
                y: 0,
                width: w as i32,
                height: h as i32,
                _pad14: 0,
                planes: [
                    PlaneDesc {
                        plane_type: 0,
                        bpp: 24,
                        _pad5: 0,
                        flags: 0x2,
                        active: 1,
                        _pad0c: 0,
                        width: w as i32,
                        height: h as i32,
                        stride: (w * 3) as u32,
                        _pad1c: 0,
                        pixels: page.as_ptr(),
                    },
                    PlaneDesc::default(),
                ],
            };
            assert_eq!(f_send_band(ctx, &band), IMO_OK);
            assert_eq!(f_end_page(ctx), IMO_OK);
            assert_eq!(f_end_job(ctx), IMO_OK);
            assert_eq!(ImoDeinitialize(ctx), IMO_OK);
        }

        let stream = CAPTURED_STREAM.lock().unwrap();
        assert!(stream.len() > 64, "OCM emitted too few bytes: {}", stream.len());
        let decoded = verify_and_decode_pcl3gui(&stream)
            .expect("OCM-emitted PCL3GUI stream must pass strict round-trip decoder verification");
        // P1 crop: the 256px full-width band is cropped by 140*dpi/1200=70px per side
        // (GPD PrintableOrigin 140 twips) -> 256-140=116 printable px @600dpi.
        assert_eq!(decoded.width, 116);
        // Original HP DeskJet 1200 OCM emits a SINGLE CM10 contone plane (planes==1)
        // for both color and grayscale; the printer halftones/separates. Match that.
        assert_eq!(decoded.planes, 1);
        assert!(decoded.rows_decoded > 0);

        // Ground-truth page-setup/eject fidelity: the original HP OCM byte sequence
        // (captured orig_color.pcl3 / diag_orig_600c.pcl3). Lock these so the blank-
        // print fix cannot silently regress.
        let s: &[u8] = &stream;
        assert!(
            s.windows(10).any(|w| w == b"\x1b*o5W\x0d\x03\x00\x03\xec"),
            "missing HP config payload 1 (ESC*o5W[0D 03 00 03 EC])"
        );
        assert!(
            s.windows(10).any(|w| w == b"\x1b*o5W\x0b\x01\x00\x00\x00"),
            "missing HP config payload 2 (ESC*o5W[0B 01 00 00 00])"
        );
        assert!(s.windows(5).any(|w| w == b"\x1b*p0Y"), "vertical cursor must be *p0Y");
        assert!(
            s.windows(5).any(|w| w == b"\x1b*rC\x0c"),
            "page must eject with FF (0x0C) after End Raster"
        );
    }

    /// P1: A4 @600dpi full-width 4961px band must be cropped to the GPD printable
    /// width 4821 (140 twips = 70px off each side), rows 1:1, pixel-exact.
    #[test]
    fn test_p1_printable_width_crop_a4_600() {
        let _guard = STREAM_TEST_LOCK.lock().unwrap();
        CAPTURED_STREAM.lock().unwrap().clear();
        let mut host_services = HostServices {
            cb_size: std::mem::size_of::<HostServices>() as u64,
            reserved08: [0u8; 0x108],
            job_data_write: Some(mock_imx_write),
            reserved118: [0u8; 0x38],
        };
        let mut cb_table = [0usize; 0x150 / 8];
        let mut ctx: *mut c_void = ptr::null_mut();
        let mut dummy_arg1 = 1u64;
        let mut dummy_dev_ocm = 2u64;
        let w = 4961usize;
        let h = 4usize;
        unsafe {
            assert_eq!(
                ImoInitializeEx(
                    &mut dummy_arg1 as *mut u64 as *mut c_void,
                    &mut host_services as *mut HostServices as *mut c_void,
                    &mut dummy_dev_ocm as *mut u64 as *mut c_void,
                    cb_table.as_mut_ptr() as *mut c_void,
                    &mut ctx,
                    1
                ),
                IMO_OK
            );
            let f_begin_job: unsafe extern "system" fn(*mut c_void, *const c_void) -> i32 =
                std::mem::transmute(cb_table[CB_OFF_BEGIN_JOB / 8]);
            let f_begin_page: unsafe extern "system" fn(*mut c_void, *const PageDesc) -> i32 =
                std::mem::transmute(cb_table[CB_OFF_BEGIN_PAGE / 8]);
            let f_send_band: unsafe extern "system" fn(*mut c_void, *const ImoBand) -> i32 =
                std::mem::transmute(cb_table[CB_OFF_SEND_BAND / 8]);
            let f_end_page: unsafe extern "system" fn(*mut c_void) -> i32 =
                std::mem::transmute(cb_table[CB_OFF_END_PAGE / 8]);
            let f_end_job: unsafe extern "system" fn(*mut c_void) -> i32 =
                std::mem::transmute(cb_table[CB_OFF_END_JOB_CLEANUP / 8]);
            assert_eq!(f_begin_job(ctx, ptr::null()), IMO_OK);
            // A4 portrait page master in mils (short edge 8268, long edge 11693).
            let pd = PageDesc {
                _pad00: [0; 3],
                width_x: 8268,
                height_y: 11693,
                _pad14: [0; 5],
                ticket_len: 0,
                _pad2c: 0,
                ticket_ptr: ptr::null(),
            };
            assert_eq!(f_begin_page(ctx, &pd), IMO_OK);
            // Encode the source column index into R/G so the crop offset is
            // verifiable pixel-exactly; B is a constant marker.
            let mut page = vec![0u8; w * h * 3];
            for row in 0..h {
                for c in 0..w {
                    let o = (row * w + c) * 3;
                    page[o] = (c & 0xFF) as u8;
                    page[o + 1] = ((c >> 8) & 0xFF) as u8;
                    page[o + 2] = 0xAA;
                }
            }
            let band = ImoBand {
                id: 1,
                x: 0,
                y: 0,
                width: w as i32,
                height: h as i32,
                _pad14: 0,
                planes: [
                    PlaneDesc {
                        plane_type: 0,
                        bpp: 24,
                        _pad5: 0,
                        flags: 0x2,
                        active: 1,
                        _pad0c: 0,
                        width: w as i32,
                        height: h as i32,
                        stride: (w * 3) as u32,
                        _pad1c: 0,
                        pixels: page.as_ptr(),
                    },
                    PlaneDesc::default(),
                ],
            };
            assert_eq!(f_send_band(ctx, &band), IMO_OK);
            assert_eq!(f_end_page(ctx), IMO_OK);
            assert_eq!(f_end_job(ctx), IMO_OK);
            assert_eq!(ImoDeinitialize(ctx), IMO_OK);
        }
        let stream = CAPTURED_STREAM.lock().unwrap();
        let decoded = verify_and_decode_pcl3gui(&stream).expect("cropped stream must decode");
        assert_eq!(decoded.width, 4821, "A4@600 printable width must be 4821");
        assert_eq!(decoded.planes, 1);
        // 4 content rows + the page-end zero-length *b0V/*b0W flush rows.
        assert!(decoded.rgb_planes.len() >= h);
        for row in 0..h {
            let dr = &decoded.rgb_planes[row];
            for i in 0..4821usize {
                let c = i + 70; // left crop = 140 twips * 600/1200 = 70px
                assert_eq!(dr[i * 3], (c & 0xFF) as u8, "R crop mismatch row{} col{}", row, i);
                assert_eq!(dr[i * 3 + 1], ((c >> 8) & 0xFF) as u8, "G crop mismatch row{} col{}", row, i);
                assert_eq!(dr[i * 3 + 2], 0xAA, "B crop mismatch row{} col{}", row, i);
            }
        }
        assert!(
            stream.windows(8).any(|x| x == b"\x1b*r4821S"),
            "raster width command must announce printable 4821"
        );
    }
}
