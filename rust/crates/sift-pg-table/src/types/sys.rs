//! Types the table code shares with the sys layer of `sift-ffi`.

use core::ffi::{c_int, c_void};
use core::sync::atomic::{AtomicI32, AtomicU32, AtomicU64};

pub use sift_pg_col::host::types::CCacheKind;

pub type CSubXactCb = Option<unsafe extern "C" fn(i32, u32, u32, *mut c_void)>;

pub type CXactCb = Option<unsafe extern "C" fn(i32, *mut c_void)>;

pub type PgOnExitCb = unsafe extern "C" fn(c_int, usize);

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct CXidCache {
    pub snap: *mut sift_abi::HostSnap,
    pub is_mvcc: bool,
    pub has_own_xid: bool,
    pub last_xid: u32,
    pub last_status: u8,
    pub slots: [crate::types::CXidSlot; crate::types::SIFT_XID_CACHE_SIZE],
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct CXidHorizonCache {
    pub next: sift_pg_core::sys::common::CFullTransactionId,
    pub horizon: sift_pg_core::sys::common::CFullTransactionId,
    pub slots: [crate::types::CXidSlot; crate::types::SIFT_XID_CACHE_SIZE],
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct CXidSlot {
    pub xid: u32,
    pub status: u8,
}

pub const SIFT_XID_CACHE_SIZE: usize = 64;

pub type SiftDsmInitFn = unsafe extern "C" fn(*mut c_void, *mut c_void);

pub const RELPERSISTENCE_TEMP: u8 = b't';

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CDHashLocal {
    pub ctrl: *mut c_void,
    pub area: *mut c_void,
    pub area_cx: *mut sift_abi::HostMemCtx,
    pub exit_registered: bool,
}

pub type MatchFn = unsafe extern "C" fn(*const c_void, *const c_void, *mut c_void) -> bool;

pub type MutateFn = Option<unsafe extern "C" fn(*mut c_void, bool, *mut c_void)>;

pub type VisitFn = Option<unsafe extern "C" fn(*mut c_void, *mut c_void)>;

pub type InvalidateDbFn = unsafe extern "C" fn(u32);

pub type InvalidateRelFn = unsafe extern "C" fn(*const sift_shm::RelFileLocator);

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CEscModes {
    pub row: i32,
    pub key: i32,
}

#[repr(C, align(128))]
#[derive(Debug)]
pub struct CFastBitmap {
    pub bits: AtomicU64,
}

#[repr(C)]
#[derive(Debug)]
pub struct CFastIntent {
    pub locator: sift_shm::RelFileLocator,
    pub xid: AtomicU32,
    pub part_id: AtomicU64,
    pub mode: AtomicU32,
    pub seq: AtomicU32,
}

const _: () = assert!(core::mem::size_of::<crate::types::CFastIntent>() == 32);

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CFastLayoutView {
    pub procs: *mut crate::types::CFastProc,
    pub active: *mut crate::types::CFastBitmap,
    pub nprocs: i32,
    pub active_words: i32,
    pub my_procno: i32,
    pub esc_buckets: u32,
    pub prepared_epoch: *mut AtomicU32,
    pub fast_active: [*mut AtomicU32; sift_pg_base::abi::consts_shared::SIFT_FAST_SHARDS],
    pub esc_lock: [*mut c_void; sift_pg_base::abi::consts_shared::SIFT_ESC_STRIPES],
    pub esc_coarse_active: [*mut AtomicU32; sift_pg_base::abi::consts_shared::SIFT_ESC_STRIPES],
    pub esc_n: [*mut u32; sift_pg_base::abi::consts_shared::SIFT_ESC_STRIPES],
    pub esc_entries:
        [*mut crate::types::CPartEscEntry; sift_pg_base::abi::consts_shared::SIFT_ESC_STRIPES],
}

#[repr(C, align(128))]
#[derive(Debug)]
pub struct CFastProc {
    pub slot: [crate::types::CFastIntent; crate::types::FAST_PER_PROC],
    pub used: [AtomicU64; crate::types::FAST_WORDS],
}

#[repr(C, align(64))]
#[derive(Copy, Clone, Debug)]
pub struct CPartEscEntry {
    pub locator: sift_shm::RelFileLocator,
    pub pad0: u32,
    pub part_id: u64,
    pub top_xid: u32,
    pub sub_eff_xid: u32,
    pub subxid: u32,
    pub mode: u8,
    pub flags: u8,
    pub pad1: u16,
    pub reserved: [u8; 24],
}

const _: () = assert!(core::mem::size_of::<crate::types::CPartEscEntry>() == 64);

pub const FAST_PER_PROC: usize = 128;

pub const FAST_WORDS: usize = crate::types::FAST_PER_PROC / 64;

#[unsafe(no_mangle)]
pub static sift_tbl_vm_idle_leases: AtomicI32 = core::sync::atomic::AtomicI32::new(0);
