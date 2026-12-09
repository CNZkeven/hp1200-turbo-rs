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
        if let Some(eng) = engine_from_ctx(ctx) {
            eng.request_dpi = r08.clamp(150, 1200) as u16;
        }
        let band = &*(_in_buf as *const ImoBand);
        // UNIVERSAL single 24bpp contone descriptor (original mono .rdata 0x9bef0 layout:
        // count=1, entry0 type0 bpp24). The host then delivers ACTIVE contone raster for
        // EVERY dpi/mode and defers halftoning to the OCM, which splits K+RGB (color) or
        // halftones (mono). A dual K1bpp+RGB24 descriptor only works at 600dpi color;
        // mono and 1200dpi get inactive/blank bands -> 0 output -> pipeline crash.
        // The host interprets descriptor +0x08 as DPI (band_width = +0x08 * page_inches),
        // so write the request DPI there (band.width == req+0x0C == dpi_y).
        let o = out_buf as *mut u8;
        unsafe {
            ptr::write_bytes(o, 0, 0x170);
            *o = 2; // kind: color output flag
            *o.add(1) = 0; // single plane
            (o.add(4) as *mut u32).write_unaligned(0x2 | 0x10);
            (o.add(8) as *mut u32).write_unaligned(band.width as u32);
            (o.add(0xc) as *mut u32).write_unaligned(band.height as u32);
            let contone_t: [u32; 44] = [
                2, 1, 24, 1, 0, 1, 24, 0,
                0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
                0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
                0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
            ];
            ptr::copy_nonoverlapping(contone_t.as_ptr(), o.add(0x10) as *mut u32, 44);
            *out_size = 0x170;
        }
        trace_log!(&format!(
            "cb_query id5 single-contone dpi={} desc w={} h={} rc=0",
            r08, band.width, band.height
        ));
        return IMO_OK;
    }
    if !out_size.is_null() {
        *out_size = 0;
    }
    // Other ids (1,2,3,4,12,23): host tolerates an empty success result.
    if !out_buf.is_null() {
        ptr::write_bytes(out_buf as *mut u8, 0, 16);
    }
    trace_log!("cb_query rc=0 (empty)");
    IMO_OK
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
    trace_log!(&format!("cb_begin_doc ctx={:p}", ctx));
    match engine_from_ctx(ctx) {
        Some(eng) => eng.begin_job(),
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

unsafe extern "system" fn cb_start_block(ctx: *mut c_void, _block_desc: *const c_void) -> i32 {
    trace_log!(&format!("cb_start_block ctx={:p}", ctx));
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
    ptr::write_bytes(out_desc, 0, 1);
    let out = &mut *out_desc;
    out.kind_or_id = kind;
    out.plane_count = 1;
    let mut p = PlaneDesc::default();
    p.plane_type = 0; // RGB
    p.bpp = 24;
    p.flags = 0x1; // solid color
    p.active = 1;
    if !color_in.is_null() {
        let r = *color_in;
        let g = *color_in.add(1);
        let b = *color_in.add(2);
        if r == 0 && g == 0 && b == 0 {
            p.plane_type = 3; // K plane
            p.bpp = 1;
            p.flags = 0x1 | 0x8;
        } else if r == 255 && g == 255 && b == 255 {
            p.flags = 0x4; // white/empty
            p.active = 0;
        }
    }
    out.planes[0] = p;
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
        assert_eq!(decoded.width, 256);
        assert_eq!(decoded.planes, 2);
        assert!(decoded.rows_decoded > 0);
    }
}
