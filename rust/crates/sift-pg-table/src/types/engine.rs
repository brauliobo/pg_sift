//! Types the table code shares with the engine layer of `sift-ffi`.

#[cfg(feature = "host-pg")]
use core::ffi::c_int;
use core::ffi::c_void;
#[cfg(feature = "host-pg")]
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

#[cfg(feature = "host-pg")]
unsafe extern "C" {
    pub fn sift_host_mcxt_register_cb(
        cx: *mut HostMemCtx,
        func: unsafe extern "C" fn(*mut c_void),
        arg: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}

#[cfg(feature = "host-pg")]
#[inline]
pub fn p_u64<T>(v: u64) -> *mut T {
    v as usize as *mut T
}

#[cfg(feature = "host-pg")]
/// Owns a heap-allocated Rust `Box<T>` inside a PG `MemoryContext` via `sift_rs_own`
/// (through `SIFT_HOST_TRY`-guarded `sift_jpg_op`), ensuring zero leaks even on ERROR.
pub fn pg_own_box<T>(cx: u64, val: T) -> Result<(*mut T, *mut c_void), sift_host::SiftError> {
    unsafe extern "C" fn drop_t<T>(p: *mut c_void) {
        if !p.is_null() {
            // SAFETY: `p` was created by `Box::into_raw` in `pg_own_box::<T>`.
            drop(unsafe { Box::from_raw(p.cast::<T>()) });
        }
    }
    let raw = Box::into_raw(Box::new(val));
    let drop_fn: unsafe extern "C" fn(*mut c_void) = drop_t::<T>;
    match crate::host::jpg_in(
        155,
        cx,
        crate::types::u64_pm(raw),
        0,
        &[drop_fn as usize as u64],
    ) {
        Ok(slot) => Ok((raw, crate::types::p_u64(slot))),
        Err(e) => {
            // SAFETY: `sift_rs_own` failed (e.g. OOM); reclaim `raw` before propagating error.
            drop(unsafe { Box::from_raw(raw) });
            Err(e)
        }
    }
}

#[cfg(feature = "host-pg")]
#[inline]
pub fn u64_pm<T>(p: *mut T) -> u64 {
    p as usize as u64
}

#[cfg(feature = "host-pg")]
unsafe extern "C" {
    pub static mut sift_quar_local: [sift_pg_core::sys::runtime::quarantine::CQuarEntry; 8];
}

pub use sift_pg_bm25::consts::SIFT_BLKS_PER_SB;
pub use sift_pg_core::sys::root::{SIFT_BLK_PAGES, SIFT_BLK_SHIFT};

pub use sift_pg_bm25::eval_abi::CSiftTidBridge;

pub use sift_pg_bm25::eval_abi::CSiftTidBridgeMap;

pub use sift_pg_bm25::eval_abi::CSiftTidBridgeSB;

pub const MAX_GENERIC_XLOG_PAGES: usize = 4;

#[cfg(feature = "host-pg")]
pub const OP_F1_PG_BUF: u32 = 300;

#[cfg(feature = "host-pg")]
pub const OP_F1_PG_TUP: u32 = 302;

#[cfg(feature = "host-pg")]
pub const OP_F1_PG_XACT: u32 = 301;

#[cfg(feature = "host-pg")]
#[inline]
pub unsafe fn rd_at<T: Copy>(base: *const c_void, off: usize) -> T {
    // SAFETY: caller guarantees `base` is valid and `off` matches the C struct layout.
    unsafe { core::ptr::read(base.cast::<u8>().add(off).cast::<T>()) }
}

#[cfg(feature = "host-pg")]
#[inline]
pub unsafe fn wr_at<T>(base: *mut c_void, off: usize, v: T) {
    // SAFETY: caller guarantees `base` is valid writable memory and `off` matches C layout.
    unsafe { core::ptr::write(base.cast::<u8>().add(off).cast::<T>(), v) }
}

#[cfg(feature = "host-pg")]
pub const META_NEXT_VB: usize = 40;

#[cfg(feature = "host-pg")]
pub const NSEGS: usize = 708;

#[cfg(feature = "host-pg")]
pub const VERSION: usize = 704;

#[cfg(feature = "host-pg")]
pub const CXT: usize = 8;

#[cfg(feature = "host-pg")]
pub const OPTS: usize = 536;

#[cfg(feature = "host-pg")]
pub const RELID: usize = 0;

#[cfg(feature = "host-pg")]
pub const RELNUMBER: usize = 4;

#[cfg(feature = "host-pg")]
pub const TOMB: usize = 56;

#[cfg(feature = "host-pg")]
pub const HTUP_SELF: usize = 4;

#[cfg(feature = "host-pg")]
pub const HTUP_TABLE_OID: usize = 12;

#[cfg(feature = "host-pg")]
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CF1IndexDelItem {
    pub key: u64,
    pub id: c_int,
    pub freespace: c_int,
    pub knowndeletable: bool,
    pub _pad: [u8; 7],
}

#[cfg(feature = "host-pg")]
/// C-ABI `SiftXlog` (80 bytes, `src/core/xlog.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftF1Xlog {
    pub index: *mut c_void,
    pub state: *mut c_void,
    pub n: c_int,
    pub buf: [i32; crate::types::MAX_GENERIC_XLOG_PAGES],
    pub _pad: u32,
    pub page: [*mut u8; crate::types::MAX_GENERIC_XLOG_PAGES],
    pub full: [bool; crate::types::MAX_GENERIC_XLOG_PAGES],
    pub _pad2: [u8; 4],
}

#[cfg(feature = "host-pg")]
impl Default for crate::types::CSiftF1Xlog {
    fn default() -> Self {
        Self {
            index: core::ptr::null_mut(),
            state: core::ptr::null_mut(),
            n: 0,
            buf: [sift_abi::pg::INVALID_BUFFER; crate::types::MAX_GENERIC_XLOG_PAGES],
            _pad: 0,
            page: [core::ptr::null_mut(); crate::types::MAX_GENERIC_XLOG_PAGES],
            full: [false; crate::types::MAX_GENERIC_XLOG_PAGES],
            _pad2: [0; 4],
        }
    }
}

#[cfg(feature = "host-pg")]
const _: () = assert!(core::mem::size_of::<crate::types::CSiftF1Xlog>() == 80);
