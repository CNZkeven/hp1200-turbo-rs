//! Exact Win64 x64 ABI definitions for HP DeskJet 1200 V4 OCM (`hpygiddrv31.dll`).

use std::ffi::c_void;
use std::sync::atomic::AtomicI32;

// Standard COM / IMO return codes
pub const S_OK: i32 = 0;
pub const S_FALSE: i32 = 1;
pub const E_NOINTERFACE: i32 = 0x80004002u32 as i32;
pub const E_POINTER: i32 = 0x80004003u32 as i32;
pub const E_FAIL: i32 = 0x80004005u32 as i32;

pub const IMO_OK: i32 = 0;
pub const IMO_ERR_GENERIC: i32 = -1;
#[allow(dead_code)]
pub const IMO_ERR_OOM: i32 = -3;
pub const IMO_ERR_INVALID_ARG: i32 = -4;
pub const IMO_ERR_NOT_IMPL: i32 = -10;
#[allow(dead_code)]
pub const IMO_ERR_ABORT: i32 = -12;

/// `{8da7534c-bdba-4e5f-96b6-e3ac1c57c1ae}` — MonotypeImaging_Provider IID
pub const IID_IMO_PROVIDER: [u8; 16] = [
    0x4c, 0x53, 0xa7, 0x8d, 0xba, 0xbd, 0x5f, 0x4e,
    0x96, 0xb6, 0xe3, 0xac, 0x1c, 0x57, 0xc1, 0xae,
];

/// `{00000000-0000-0000-c000-000000000046}` — IID_IUnknown
pub const IID_IUNKNOWN: [u8; 16] = [
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0xc0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46,
];

/// Wide string `L"MonotypeImaging_Provider\0"`
pub const PROVIDER_KEY_W: &[u16] = &[
    b'M' as u16, b'o' as u16, b'n' as u16, b'o' as u16, b't' as u16, b'y' as u16,
    b'p' as u16, b'e' as u16, b'I' as u16, b'm' as u16, b'a' as u16, b'g' as u16,
    b'i' as u16, b'n' as u16, b'g' as u16, b'_' as u16, b'P' as u16, b'r' as u16,
    b'o' as u16, b'v' as u16, b'i' as u16, b'd' as u16, b'e' as u16, b'r' as u16,
    0,
];

/// Host output-stream write callback (`pHostServices + 0x110`, ImxJobDataWrite).
/// arg1 is the devOCM host object (ImoInitialize arg2 / InitializeEx a3).
/// Returns 0 on success, -6 on failure.
pub type ImxJobDataWriteFn =
    unsafe extern "system" fn(dev_ocm: *mut c_void, buf: *const u8, len: u32) -> i32;

/// Host-service block (`0x150` bytes) passed to `ImoInitializeEx`.
/// +0x08 = ImxAlloc, +0x10 = ImxFree, +0x110 = ImxJobDataWrite (output writer).
#[repr(C)]
pub struct HostServices {
    pub cb_size: u64,                              // +0x00
    pub reserved08: [u8; 0x108],                   // +0x08..0x110
    pub job_data_write: Option<ImxJobDataWriteFn>, // +0x110
    pub reserved118: [u8; 0x38],                   // +0x118..0x150
}

/// 24-byte Win64 VARIANT layout (matches `DrvPopulateFilterServices` stack frame).
#[repr(C)]
pub struct VariantRaw {
    pub vt: u16,
    pub reserved1: u16,
    pub reserved2: u16,
    pub reserved3: u16,
    pub data1: *mut c_void, // +0x08 (punkVal / byref)
    pub data2: *mut c_void, // +0x10
}

/// 7-slot `imoProvider_impl` vtable (RVA `0x7da88`).
#[repr(C)]
pub struct ImoProviderVtable {
    pub query_interface: unsafe extern "system" fn(*mut ImoProvider, *const [u8; 16], *mut *mut c_void) -> i32,
    pub add_ref: unsafe extern "system" fn(*mut ImoProvider) -> u32,
    pub release: unsafe extern "system" fn(*mut ImoProvider) -> u32,
    pub scalar_dtor: unsafe extern "system" fn(*mut ImoProvider, u32) -> *mut c_void,
    pub initialize: unsafe extern "system" fn(*mut ImoProvider) -> i32,
    pub initialize_ex: unsafe extern "system" fn(
        *mut ImoProvider,
        *mut c_void,
        *mut c_void,
        *mut c_void,
        *mut c_void,
        *mut *mut c_void,
        u8,
    ) -> i32,
    pub deinitialize: unsafe extern "system" fn(*mut ImoProvider, *mut c_void) -> i32,
}

/// `0x10`-byte COM singleton (`imoProvider_impl`).
#[repr(C)]
pub struct ImoProvider {
    pub vtable: *const ImoProviderVtable,
    pub refcount: AtomicI32,
    pub _pad: u32,
}

unsafe impl Sync for ImoProvider {}
unsafe impl Send for ImoProvider {}

/// `0x28`-byte plane descriptor used in `ImoBand` and `OutputDesc150`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct PlaneDesc {
    pub plane_type: u32,     // +0x00: 0 = RGB, 3 = K-mask
    pub bpp: u8,             // +0x04: 24 (0x18) or 1
    pub _pad5: u8,           // +0x05
    pub flags: u16,          // +0x06: 0x1=solid, 0x2=raster, 0x4=white/empty, 0x8=pure_black
    pub active: u32,         // +0x08: non-zero when plane active
    pub _pad0c: u32,         // +0x0C
    pub width: i32,          // +0x10 (also u64 color in QueryColor)
    pub height: i32,         // +0x14
    pub stride: u32,         // +0x18
    pub _pad1c: u32,         // +0x1C
    pub pixels: *const u8,   // +0x20
}

impl Default for PlaneDesc {
    fn default() -> Self {
        Self {
            plane_type: 0,
            bpp: 0,
            _pad5: 0,
            flags: 0,
            active: 0,
            _pad0c: 0,
            width: 0,
            height: 0,
            stride: 0,
            _pad1c: 0,
            pixels: std::ptr::null(),
        }
    }
}

/// Input band descriptor passed to `IMO_CB[+0x08]` (`SendBand`).
#[repr(C)]
pub struct ImoBand {
    pub id: u32,              // +0x00
    pub x: i32,               // +0x04
    pub y: i32,               // +0x08
    pub width: i32,           // +0x0C
    pub height: i32,          // +0x10
    pub _pad14: u32,          // +0x14
    pub planes: [PlaneDesc; 2], // +0x18..+0x68
}

/// `0x150`-byte output descriptor populated by `+0xF8` (`QueryColor`) and `+0x100` (`BandProc`).
#[repr(C)]
pub struct OutputDesc150 {
    pub kind_or_id: u32,        // +0x00
    pub x: i32,                 // +0x04
    pub y: i32,                 // +0x08
    pub plane_count: u32,       // +0x0C
    pub planes: [PlaneDesc; 8], // +0x10..+0x150
}

/// Input band descriptor passed to `+0x100` (`BandProc`).
#[repr(C)]
pub struct InputBandDesc {
    pub id: u32,           // +0x00
    pub x: i32,            // +0x04
    pub y: i32,            // +0x08
    pub _pad0c: [u32; 3],  // +0x0C..+0x18
    pub plane: PlaneDesc,  // +0x18..+0x40
}

/// Page descriptor passed to `+0xD8` (`BeginPage`) and `+0xE0` (`EndPage`).
#[repr(C)]
pub struct PageDesc {
    pub _pad00: [u32; 3],       // +0x00..+0x0C
    pub width_x: u32,           // +0x0C
    pub height_y: u32,          // +0x10
    pub _pad14: [u32; 5],       // +0x14..+0x28
    pub ticket_len: u32,        // +0x28
    pub _pad2c: u32,            // +0x2C
    pub ticket_ptr: *const u8,  // +0x30
}

/// `0xC88`-byte IMO context struct returned by `ImoInitialize`.
/// Exact field offsets match `hpygiddrv31.dll!ImoInitialize` (`0x471d0`).
#[repr(C)]
pub struct ImoCtx {
    pub raw: [u8; 0xC88],
}

impl ImoCtx {
    pub fn new(engine_ptr: *mut c_void, flag: u8) -> Box<Self> {
        let mut ctx = Box::new(Self { raw: [0u8; 0xC88] });
        ctx.write_u32(0x004, 600);
        ctx.write_u32(0x008, 600);
        ctx.write_u32(0x010, 0x1006);
        ctx.write_u32(0x014, 0x128120);
        ctx.write_u32(0x018, 1);
        ctx.raw[0x01C] = 1;
        ctx.write_u32(0x024, 0x7e0a5);
        ctx.write_u32(0x040, 300);
        ctx.write_u32(0x044, 300);
        // +0x50 = [2, 1, 1, 2]
        ctx.write_u32(0x050, 2);
        ctx.write_u32(0x054, 1);
        ctx.write_u32(0x058, 1);
        ctx.write_u32(0x05C, 2);
        // +0x60 = [0, 1, 0, 1]
        ctx.write_u32(0x060, 0);
        ctx.write_u32(0x064, 1);
        ctx.write_u32(0x068, 0);
        ctx.write_u32(0x06C, 1);
        ctx.write_u32(0x288, 1);
        ctx.write_u32(0x3B0, 1);
        ctx.write_ptr(0x4D0, engine_ptr);
        ctx.raw[0xC80] = flag;
        ctx
    }

    #[inline]
    pub fn write_u32(&mut self, offset: usize, val: u32) {
        self.raw[offset..offset + 4].copy_from_slice(&val.to_le_bytes());
    }

    #[inline]
    pub fn read_u32(&self, offset: usize) -> u32 {
        u32::from_le_bytes(self.raw[offset..offset + 4].try_into().unwrap())
    }

    #[inline]
    pub fn write_ptr(&mut self, offset: usize, ptr: *mut c_void) {
        self.raw[offset..offset + 8].copy_from_slice(&(ptr as usize).to_le_bytes());
    }

    #[inline]
    pub fn read_ptr(&self, offset: usize) -> *mut c_void {
        let mut bytes = [0u8; 8];
        bytes.copy_from_slice(&self.raw[offset..offset + 8]);
        usize::from_le_bytes(bytes) as *mut c_void
    }
}

/// Callback table offsets (17 sparse entries, minimum span `0x148` bytes).
pub const CB_OFF_ABORT: usize = 0x00;
pub const CB_OFF_SEND_BAND: usize = 0x08;
pub const CB_OFF_END_JOB_CLEANUP: usize = 0x40;
pub const CB_OFF_END_PAGE: usize = 0x58;
pub const CB_OFF_QUERY: usize = 0x60;
pub const CB_OFF_START_PAGE_CMD: usize = 0x78;
pub const CB_OFF_DUPLEX_DIALOG: usize = 0x98;
pub const CB_OFF_BEGIN_DOC: usize = 0xC0;
pub const CB_OFF_END_DOC: usize = 0xC8;
pub const CB_OFF_BEGIN_JOB: usize = 0xD0;
pub const CB_OFF_BEGIN_PAGE: usize = 0xD8;
pub const CB_OFF_END_PAGE2: usize = 0xE0;
pub const CB_OFF_START_BLOCK: usize = 0xE8;
pub const CB_OFF_END_BLOCK: usize = 0xF0;
pub const CB_OFF_QUERY_COLOR: usize = 0xF8;
pub const CB_OFF_BAND_PROC: usize = 0x100;
pub const CB_OFF_BAND_PROC_EX: usize = 0x140;
