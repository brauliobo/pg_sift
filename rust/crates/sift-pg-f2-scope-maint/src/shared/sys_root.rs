use super::*;
pub use sift_pg_f2_storage::host::{DListHead, DListNode};
/// Two-queue pinned/eligible LRU (`src/core/runtime.h` `SiftPinLru`).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct SiftPinLru {
    pub eligible: DListHead,
    pub held: DListHead,
}
#[repr(C)]
#[derive(Debug)]
pub struct SiftCacheSlot {
    pub node: DListNode,
    pub cx: *mut HostMemCtx,
    pub used: u64,
    pub pins: u32,
    pub in_use: bool,
    pub stale: bool,
}
#[repr(C)]
#[derive(Debug)]
pub struct SiftPinCache {
    pub slots: *mut c_void,
    pub stride: usize,
    pub n: c_int,
    pub release: Option<unsafe extern "C" fn(*mut SiftCacheSlot)>,
    pub lru: SiftPinLru,
}
sift_pg_base::from_zeros!(SiftPinCache);
pub use sift_pg_agg_abi::sys::root_cache_slot::PgMemCtxCallback;
#[repr(C)]
#[derive(Debug)]
pub struct SiftCachePin {
    pub cb: PgMemCtxCallback,
    pub release: Option<unsafe extern "C" fn(*mut c_void)>,
    pub arg: *mut c_void,
}
