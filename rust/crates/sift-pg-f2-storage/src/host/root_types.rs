use super::*;
#[cfg(feature = "host-pg")]
pub use sift_pg_col::host::types::{LeafKind, ShredAttr, ShredLeaf, SiftColShredAdapter};

/// Intrusive doubly-linked list head matching PostgreSQL `dlist_head`.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct DListHead {
    pub head: DListNode,
}

/// Intrusive doubly-linked list node matching PostgreSQL `dlist_node`.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct DListNode {
    pub prev: *mut DListNode,
    pub next: *mut DListNode,
}

/// Keyed LRU backend cache (`src/core/cache_lru.h` `SiftCacheLru`).
#[repr(C)]
#[derive(Debug)]
pub struct SiftCacheLru {
    pub name: *const c_char,
    pub htab_name: *const c_char,
    pub keysize: usize,
    pub entrysize: usize,
    pub node_off: usize,
    pub drop_fn: core::option::Option<unsafe extern "C" fn(*mut c_void)>,
    pub hold_in_xact: bool,
    pub kind: *const c_void,
    pub cx: *mut HostMemCtx,
    pub htab: *mut c_void,
    pub lru: DListHead,
}

/// Intrusive LRU node embedded inside cached entries (`SiftCacheLruNode`).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct SiftCacheLruNode {
    pub lru: DListNode,
    pub used: u64,
}
