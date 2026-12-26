use super::*;

pub use sift_pg_f2_storage::host::DListNode;

pub use sift_pg_f2_storage::host::DListHead;

/// Two-queue pinned/eligible LRU (`src/core/cache_lru.h` `SiftPinLru`).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct SiftPinLru {
    pub eligible: DListHead,
    pub held: DListHead,
}

/// Header embedded at offset 0 of every pinned cache slot (`SiftCacheSlot`).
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

/// Fixed-array pinned backend cache (`SiftPinCache`).
#[repr(C)]
#[derive(Debug)]
pub struct SiftPinCache {
    pub slots: *mut c_void,
    pub stride: usize,
    pub n: c_int,
    pub release: Option<unsafe extern "C" fn(*mut SiftCacheSlot)>,
    pub lru: SiftPinLru,
}

pub use sift_pg_agg_abi::sys_root_cache_slot::PgMemCtxCallback;

/// Pin handle registered on a reader's `MemoryContext` (`SiftCachePin`).
#[repr(C)]
#[derive(Debug)]
pub struct SiftCachePin {
    pub cb: PgMemCtxCallback,
    pub release: Option<unsafe extern "C" fn(*mut c_void)>,
    pub arg: *mut c_void,
}
