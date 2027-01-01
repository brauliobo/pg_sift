use core::ffi::c_void;
use core::sync::atomic::AtomicI32;
pub use sift_pg_col::host::types::CCacheKind;
pub type CSubXactCb = Option<unsafe extern "C" fn(i32, u32, u32, *mut c_void)>;
pub use sift_pg_base::abi::shared_types::{CXactCb, MutateFn, PgOnExitCb};
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct SnapshotXidCache {
    pub snap: *mut sift_abi::HostSnap,
    pub is_mvcc: bool,
    pub has_own_xid: bool,
    pub last_xid: u32,
    pub last_status: u8,
    pub slots: [crate::types::CXidSlot; crate::types::SIFT_XID_CACHE_SIZE],
}
sift_pg_base::from_zeros!(SnapshotXidCache);
pub use SnapshotXidCache as CXidCache;
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct CXidHorizonCache {
    pub next: sift_pg_core::sys::common::CFullTransactionId,
    pub horizon: sift_pg_core::sys::common::CFullTransactionId,
    pub slots: [crate::types::CXidSlot; crate::types::SIFT_XID_CACHE_SIZE],
}
sift_pg_base::from_zeros!(CXidHorizonCache);
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct CXidSlot {
    pub xid: u32,
    pub status: u8,
}
pub const SIFT_XID_CACHE_SIZE: usize = 64;
pub use sift_pg_base::pg::shmem::SiftDsmInitFn;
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

pub type VisitFn = Option<unsafe extern "C" fn(*mut c_void, *mut c_void)>;
pub type InvalidateDbFn = unsafe extern "C" fn(u32);
pub type InvalidateRelFn = unsafe extern "C" fn(*const sift_shm::RelFileLocator);
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CEscModes {
    pub row: i32,
    pub key: i32,
}
pub static SIFT_TBL_VM_IDLE_LEASES: AtomicI32 = core::sync::atomic::AtomicI32::new(0);
