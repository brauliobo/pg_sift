//! Types the table code shares with the engine layer of `sift-ffi`.

#[cfg(feature = "host-pg")]
use crate::types;
#[cfg(feature = "host-pg")]
use core::ffi::{c_int, c_void};
#[cfg(feature = "host-pg")]
use core::mem;
#[cfg(feature = "host-pg")]
use core::ptr;
#[cfg(feature = "host-pg")]
use sift_pg_core::sys::runtime::quarantine;

#[cfg(feature = "host-pg")]
pub use sift_pg_base::pg::server::sift_host_mcxt_register_cb;

#[cfg(feature = "host-pg")]
unsafe extern "C" {
    pub static mut sift_quar_local: [quarantine::CQuarEntry; 8];
}

pub use sift_pg_base::abi::consts_shared::SIFT_BLKS_PER_SB;
pub use sift_pg_core::sys::root::{SIFT_BLK_PAGES, SIFT_BLK_SHIFT};

pub use sift_pg_base::abi::shared_types::CSiftTidBridge;

pub use sift_pg_base::abi::shared_types::CSiftTidBridgeMap;

pub use sift_pg_base::abi::shared_types::CSiftTidBridgeSB;

pub const MAX_GENERIC_XLOG_PAGES: usize = 4;

#[cfg(feature = "host-pg")]
#[inline]
pub unsafe fn rd_at<T: Copy>(base: *const impl Sized, off: usize) -> T {
    // SAFETY: caller guarantees `base` is valid and `off` matches the C struct layout.
    unsafe { ptr::read(base.byte_add(off).cast::<T>()) }
}

#[cfg(feature = "host-pg")]
#[inline]
pub unsafe fn wr_at<T>(base: *mut impl Sized, off: usize, v: T) {
    // SAFETY: caller guarantees `base` is valid writable memory and `off` matches C layout.
    unsafe { ptr::write(base.byte_add(off).cast::<T>(), v) }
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
/// C-ABI `SiftXlog` (80 bytes, `src/core/span.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftF1Xlog {
    pub index: *mut sift_abi::HostRel,
    pub state: *mut c_void,
    pub n: c_int,
    pub buf: [i32; types::MAX_GENERIC_XLOG_PAGES],
    pub _pad: u32,
    pub page: [*mut u8; types::MAX_GENERIC_XLOG_PAGES],
    pub full: [bool; types::MAX_GENERIC_XLOG_PAGES],
    pub _pad2: [u8; 4],
}

#[cfg(feature = "host-pg")]
impl Default for types::CSiftF1Xlog {
    fn default() -> Self {
        Self {
            index: ptr::null_mut(),
            state: ptr::null_mut(),
            n: 0,
            buf: [sift_abi::pg::INVALID_BUFFER; types::MAX_GENERIC_XLOG_PAGES],
            _pad: 0,
            page: [ptr::null_mut(); types::MAX_GENERIC_XLOG_PAGES],
            full: [false; types::MAX_GENERIC_XLOG_PAGES],
            _pad2: [0; 4],
        }
    }
}

#[cfg(feature = "host-pg")]
const _: () = assert!(mem::size_of::<types::CSiftF1Xlog>() == 80);
