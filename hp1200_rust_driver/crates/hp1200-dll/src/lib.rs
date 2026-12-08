//! Native Windows x64 DLL (`hp1200_driver_rs.dll` / `hpfime53_rs.dll`)
//!
//! Exports:
//! 1. **Exact ABI-compatible Matterhorn (`hpfime53.dll`) C exports**:
//!    - `HPMatterhornCreate` / `MHApiCreate`
//!    - `HPMatterhornInit`
//!    - `HPMatterhornGetDestBitmapInfo`
//!    - `HPMatterhornGetEnhancedRect`
//!    - `HPMatterhornDeInit` / `MHApiDestroy`
//!    - `MHApi2_Create` / `MHApi2_Destroy`
//!    - `MHVersion_Get` / `MHVersion_Print`
//! 2. **Optimized HP DeskJet 1200 OCM / IMX C ABI exports**:
//!    - `ImxCpuCapsGet` (FIXED! Returns real AVX2/SSE4.1/SSE2 flags instead of hardcoded `0`!)
//!    - `Hp1200Cm10EncodeRow` / `Hp1200Cm10DecodeRow`
//!    - `Hp1200Cm9EncodeRow` / `Hp1200Cm9DecodeRow`
//!    - `Hp1200ErnieSmoothBand`
//!    - `Hp1200EncodePagePcl3Gui`

use std::ffi::c_void;
use std::ptr;
use std::slice;

use hp1200_core::cm10::{decode_cm10_row, encode_cm10_slice};
use hp1200_core::cm9::{decode_cm9_row, encode_cm9_slice};
use hp1200_core::cpu::CpuCaps;
use hp1200_core::ernie::ernie_smooth_image;
use hp1200_core::matterhorn::{EnhanceConfig, MatterhornEnhancer};
use hp1200_core::pcl3gui::{encode_page_pcl3gui, ColorMode, Pcl3JobConfig, PrintQuality};

// ============================================================================
// 1. Matterhorn (`hpfime53.dll`) ABI-Compatible Exports
// ============================================================================

/// Bitmap descriptor matching `hpfime53.dll!CMHImpl::Init` (`bpp == 24` at offset `+0x10`).
#[repr(C)]
pub struct MhBitmapInfo {
    pub width: i32,
    pub height: i32,
    pub stride: i32,
    pub format: i32,
    pub bpp: u32, // verified at offset +0x10 == 0x18 (24)
}

/// Rectangle descriptor matching `hpfime53.dll!CMHImpl::GetDestBitmapInfo` (`0x64002c99`).
#[repr(C)]
pub struct MhRect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

/// Parameter block header matching `hpfime53.dll!CMHImpl::Init` (`size == 0x38` = 56 bytes at `+0x00`).
#[repr(C)]
pub struct MhParams {
    pub struct_size: usize, // must be 0x38 (56) on x64
    pub flags: u32,
    pub src_dpi: u32,
    pub dst_dpi: u32,
    pub sharpen_level: i32,
    pub reserved: [u8; 32],
}

/// Version struct matching `hpfime53.dll!MHVersion_Get` (`0x64032050`: `[0x00050700, 3]`).
#[repr(C)]
pub struct MhVersion {
    pub packed_ver: u32, // 0x00050700 -> A.07.05
    pub build_rev: u32,  // 3
}

pub struct MhHandle {
    src_ptr: *const u8,
    width: usize,
    height: usize,
    stride: usize,
    initialized: bool,
    enhancer: MatterhornEnhancer,
}

#[no_mangle]
pub extern "C" fn HPMatterhornCreate() -> *mut MhHandle {
    let h = Box::new(MhHandle {
        src_ptr: ptr::null(),
        width: 0,
        height: 0,
        stride: 0,
        initialized: false,
        enhancer: MatterhornEnhancer::new(EnhanceConfig::default()),
    });
    Box::into_raw(h)
}

#[no_mangle]
pub extern "C" fn MHApiCreate() -> *mut MhHandle {
    HPMatterhornCreate()
}

#[no_mangle]
pub extern "C" fn MHApi2_Create() -> *mut MhHandle {
    HPMatterhornCreate()
}

#[no_mangle]
pub unsafe extern "C" fn HPMatterhornInit(
    handle: *mut MhHandle,
    src_data: *const u8,
    bmp_info: *const MhBitmapInfo,
    params: *const MhParams,
) -> i32 {
    if handle.is_null() || src_data.is_null() || bmp_info.is_null() || params.is_null() {
        return -1;
    }
    let p = &*params;
    if p.struct_size != 0x38 {
        return -1;
    }
    let bi = &*bmp_info;
    if bi.bpp != 24 || bi.width <= 0 || bi.height <= 0 {
        return -1;
    }
    let h = &mut *handle;
    h.src_ptr = src_data;
    h.width = bi.width as usize;
    h.height = bi.height as usize;
    h.stride = if bi.stride > 0 {
        bi.stride as usize
    } else {
        h.width * 3
    };
    h.initialized = true;
    0
}

#[no_mangle]
pub unsafe extern "C" fn HPMatterhornGetDestBitmapInfo(
    handle: *mut MhHandle,
    src_rect: *const MhRect,
    out_width: *mut i32,
    out_height: *mut i32,
    out_stride: *mut i32,
) -> i32 {
    if handle.is_null() || src_rect.is_null() {
        return -1;
    }
    let h = &*handle;
    if !h.initialized {
        return -1;
    }
    let r = &*src_rect;
    if r.left < 0 || r.top < 0 || r.right <= r.left || r.bottom <= r.top {
        return -1;
    }
    let w = (r.right - r.left).min(h.width as i32);
    let ht = (r.bottom - r.top).min(h.height as i32);
    if !out_width.is_null() {
        *out_width = w;
    }
    if !out_height.is_null() {
        *out_height = ht;
    }
    if !out_stride.is_null() {
        *out_stride = w * 3;
    }
    0
}

#[no_mangle]
pub unsafe extern "C" fn HPMatterhornGetEnhancedRect(
    handle: *mut MhHandle,
    src_rect: *const MhRect,
    dst_buf: *mut u8,
    dst_buf_size: usize,
) -> i32 {
    if handle.is_null() || src_rect.is_null() || dst_buf.is_null() {
        return -1;
    }
    let h = &mut *handle;
    if !h.initialized || h.src_ptr.is_null() {
        return -1;
    }
    let r = &*src_rect;
    if r.left < 0
        || r.top < 0
        || r.right <= r.left
        || r.bottom <= r.top
        || (r.right as usize) > h.width
        || (r.bottom as usize) > h.height
    {
        return -1;
    }
    let rw = (r.right - r.left) as usize;
    let rh = (r.bottom - r.top) as usize;
    let needed = rw * rh * 3;
    if dst_buf_size < needed {
        return -1;
    }

    let dst = slice::from_raw_parts_mut(dst_buf, needed);
    if r.left == 0 && rw == h.width && h.stride == h.width * 3 {
        let src = slice::from_raw_parts(h.src_ptr.add(r.top as usize * h.stride), needed);
        h.enhancer.enhance_rgb24(src, dst, rw, rh);
    } else {
        // Pack cropped rectangle into contiguous buffer and enhance
        let mut tmp = vec![0u8; needed];
        for row in 0..rh {
            let src_row = slice::from_raw_parts(
                h.src_ptr.add((r.top as usize + row) * h.stride + r.left as usize * 3),
                rw * 3,
            );
            tmp[row * rw * 3..(row + 1) * rw * 3].copy_from_slice(src_row);
        }
        h.enhancer.enhance_rgb24(&tmp, dst, rw, rh);
    }
    0
}

#[no_mangle]
pub unsafe extern "C" fn HPMatterhornDeInit(handle: *mut MhHandle) -> i32 {
    if handle.is_null() {
        return -1;
    }
    let h = &mut *handle;
    h.initialized = false;
    h.src_ptr = ptr::null();
    0
}

#[no_mangle]
pub unsafe extern "C" fn MHApiDestroy(handle: *mut MhHandle) {
    if !handle.is_null() {
        drop(Box::from_raw(handle));
    }
}

#[no_mangle]
pub unsafe extern "C" fn MHApi2_Destroy(handle: *mut MhHandle) {
    MHApiDestroy(handle);
}

#[no_mangle]
pub unsafe extern "C" fn MHVersion_Get(out_ver: *mut MhVersion) {
    if !out_ver.is_null() {
        (*out_ver).packed_ver = 0x0005_0700;
        (*out_ver).build_rev = 3;
    }
}

#[no_mangle]
pub unsafe extern "C" fn MHVersion_Print(buf: *mut u8, buf_len: usize) -> i32 {
    if buf.is_null() || buf_len == 0 {
        return -1;
    }
    let msg = b"A.07.05.03-RustSIMD\0";
    let copy_n = msg.len().min(buf_len);
    ptr::copy_nonoverlapping(msg.as_ptr(), buf, copy_n);
    if copy_n == buf_len {
        *buf.add(buf_len - 1) = 0;
    }
    0
}

// ============================================================================
// 2. Optimized HP DeskJet 1200 OCM & IMX C ABI Exports
// ============================================================================

/// Fixed `ImxCpuCapsGet` — detects actual host AVX2 / SSE4.1 / SSE2 capabilities!
#[no_mangle]
pub extern "C" fn ImxCpuCapsGet() -> u32 {
    CpuCaps::detect().flags
}

/// Compress one 24-bit RGB scanline with bit-exact SIMD CM10.
/// Returns compressed byte length, or `-1` on error.
#[no_mangle]
pub unsafe extern "C" fn Hp1200Cm10EncodeRow(
    cur_rgb: *const u8,
    seed_rgb: *const u8,
    width_pixels: usize,
    out_buf: *mut u8,
    out_cap: usize,
) -> isize {
    if cur_rgb.is_null() || seed_rgb.is_null() || out_buf.is_null() {
        return -1;
    }
    let len = width_pixels * 3;
    let cur = slice::from_raw_parts(cur_rgb, len);
    let seed = slice::from_raw_parts(seed_rgb, len);
    let mut tmp = Vec::with_capacity(len + len / 2 + 16);
    encode_cm10_slice(cur, seed, &mut tmp);
    if tmp.len() > out_cap {
        return -1;
    }
    ptr::copy_nonoverlapping(tmp.as_ptr(), out_buf, tmp.len());
    tmp.len() as isize
}

#[no_mangle]
pub unsafe extern "C" fn Hp1200Cm10DecodeRow(
    compressed: *const u8,
    comp_len: usize,
    seed_rgb: *const u8,
    width_pixels: usize,
    out_rgb: *mut u8,
) -> i32 {
    if seed_rgb.is_null() || out_rgb.is_null() || (comp_len > 0 && compressed.is_null()) {
        return -1;
    }
    let comp = if comp_len == 0 {
        &[]
    } else {
        slice::from_raw_parts(compressed, comp_len)
    };
    let seed = slice::from_raw_parts(seed_rgb, width_pixels * 3);
    let out = slice::from_raw_parts_mut(out_rgb, width_pixels * 3);
    if decode_cm10_row(comp, seed, out).is_ok() {
        0
    } else {
        -1
    }
}

/// Compress one 1-bit K plane scanline with bit-exact SIMD CM9.
#[no_mangle]
pub unsafe extern "C" fn Hp1200Cm9EncodeRow(
    cur_k: *const u8,
    seed_k: *const u8,
    row_bytes: usize,
    use_seed_skip: u8,
    out_buf: *mut u8,
    out_cap: usize,
) -> isize {
    if cur_k.is_null() || seed_k.is_null() || out_buf.is_null() {
        return -1;
    }
    let cur = slice::from_raw_parts(cur_k, row_bytes);
    let seed = slice::from_raw_parts(seed_k, row_bytes);
    let mut tmp = Vec::with_capacity(row_bytes * 2 + 16);
    encode_cm9_slice(cur, seed, use_seed_skip != 0, &mut tmp);
    if tmp.len() > out_cap {
        return -1;
    }
    ptr::copy_nonoverlapping(tmp.as_ptr(), out_buf, tmp.len());
    tmp.len() as isize
}

#[no_mangle]
pub unsafe extern "C" fn Hp1200Cm9DecodeRow(
    compressed: *const u8,
    comp_len: usize,
    seed_k: *const u8,
    row_bytes: usize,
    out_k: *mut u8,
) -> i32 {
    if seed_k.is_null() || out_k.is_null() || (comp_len > 0 && compressed.is_null()) {
        return -1;
    }
    let comp = if comp_len == 0 {
        &[]
    } else {
        slice::from_raw_parts(compressed, comp_len)
    };
    let seed = slice::from_raw_parts(seed_k, row_bytes);
    let out = slice::from_raw_parts_mut(out_k, row_bytes);
    if decode_cm9_row(comp, seed, out).is_ok() {
        0
    } else {
        -1
    }
}

/// Apply optimized ERNIE 4×4 pre-compression smoothing in-place on an RGB24 buffer.
#[no_mangle]
pub unsafe extern "C" fn Hp1200ErnieSmooth(
    rgb: *mut u8,
    width: usize,
    height: usize,
    threshold: i32,
) -> usize {
    if rgb.is_null() || width < 4 || height < 4 {
        return 0;
    }
    let buf = slice::from_raw_parts_mut(rgb, width * height * 3);
    let stats = ernie_smooth_image(buf, width, height, threshold);
    stats.blocks_4x4_merged
}

/// Encode a full RGB24 page to HP DeskJet 1200 PCL3GUI into a caller-allocated buffer.
/// Returns compressed byte size, or `-1` on error / insufficient capacity.
#[no_mangle]
pub unsafe extern "C" fn Hp1200EncodePagePcl3Gui(
    rgb: *const u8,
    width: usize,
    height: usize,
    dpi: u16,
    mono: u8,
    ernie_threshold: i32,
    out_buf: *mut u8,
    out_cap: usize,
) -> isize {
    if rgb.is_null() || out_buf.is_null() || width == 0 || height == 0 {
        return -1;
    }
    let page = slice::from_raw_parts(rgb, width * height * 3);
    let cfg = Pcl3JobConfig {
        dpi_x: dpi,
        dpi_y: dpi,
        color_mode: if mono != 0 {
            ColorMode::MonoBlackOnly
        } else {
            ColorMode::ColorDualPlane
        },
        quality: if dpi <= 300 {
            PrintQuality::Draft
        } else if dpi >= 1200 {
            PrintQuality::Best
        } else {
            PrintQuality::Normal
        },
        ernie_threshold,
        ..Default::default()
    };
    let mut vec = Vec::with_capacity(out_cap.min(page.len() / 2 + 4096));
    if encode_page_pcl3gui(page, width, height, &cfg, &mut vec).is_err() {
        return -1;
    }
    if vec.len() > out_cap {
        return -1;
    }
    ptr::copy_nonoverlapping(vec.as_ptr(), out_buf, vec.len());
    vec.len() as isize
}

#[allow(dead_code)]
fn _keep_c_void(_: *mut c_void) {}
