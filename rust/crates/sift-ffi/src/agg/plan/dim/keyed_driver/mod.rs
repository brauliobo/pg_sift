//! Thin C-ABI shim and state-machine driver for `src/agg/dim_cache_keyed.c`,
//! backed by `#![forbid(unsafe_code)]` `sift_agg_vexpr::dim_cache_keyed`.

#[cfg(feature = "host-pg")]
pub(crate) mod run;

use core::ffi::{c_char, c_void};

use sift_agg_vexpr::dim_cache_keyed::{
    ConnStamp, KEYED_INLINE_CAP, KeyedLocalCache, RelLoc, ScopeKey, ScopeSlot,
};

pub use crate::r3_core_ffi::CRelFileLocator;
pub use crate::r3_tbl2_ffi::col_am_conn::CSiftConnStamp;

#[inline]
fn rel_loc_from_c(v: CRelFileLocator) -> RelLoc {
    RelLoc {
        spc_oid: v.spc_oid,
        db_oid: v.db_oid,
        rel_number: v.rel_number,
    }
}

#[inline]
fn rel_loc_to_c(v: RelLoc) -> CRelFileLocator {
    CRelFileLocator {
        spc_oid: v.spc_oid,
        db_oid: v.db_oid,
        rel_number: v.rel_number,
    }
}

#[inline]
fn conn_stamp_from_c(v: CSiftConnStamp) -> ConnStamp {
    ConnStamp {
        lineage: v.lineage,
        xmin: v.xmin,
        reserved: v.reserved,
    }
}

#[inline]
fn conn_stamp_to_c(v: ConnStamp) -> CSiftConnStamp {
    CSiftConnStamp {
        lineage: v.lineage,
        xmin: v.xmin,
        reserved: v.reserved,
    }
}

/// C-ABI layout matching `ShmKeyedScopeKey` in `src/agg/dim_cache_keyed.c`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CShmKeyedScopeKey {
    pub sig_h1: u64,
    pub sig_h2: u64,
    pub heap_loc: CRelFileLocator,
    pub btree_loc: CRelFileLocator,
    pub index_loc: CRelFileLocator,
    pub pad: u32,
}

impl From<CShmKeyedScopeKey> for ScopeKey {
    #[inline]
    fn from(v: CShmKeyedScopeKey) -> Self {
        Self {
            sig_h1: v.sig_h1,
            sig_h2: v.sig_h2,
            heap_loc: rel_loc_from_c(v.heap_loc),
            btree_loc: rel_loc_from_c(v.btree_loc),
            index_loc: rel_loc_from_c(v.index_loc),
        }
    }
}

impl From<ScopeKey> for CShmKeyedScopeKey {
    #[inline]
    fn from(v: ScopeKey) -> Self {
        Self {
            sig_h1: v.sig_h1,
            sig_h2: v.sig_h2,
            heap_loc: rel_loc_to_c(v.heap_loc),
            btree_loc: rel_loc_to_c(v.btree_loc),
            index_loc: rel_loc_to_c(v.index_loc),
            pad: 0,
        }
    }
}

/// C-ABI layout matching `ShmKeyedScope` in `src/agg/dim_cache_keyed.c`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CShmKeyedScope {
    pub used: bool,
    pub key: CShmKeyedScopeKey,
    pub generation: u64,
    pub expr_epoch: u64,
    pub type_epoch: u64,
    pub stamp: CSiftConnStamp,
    pub last_used: u64,
}

impl From<CShmKeyedScope> for ScopeSlot {
    #[inline]
    fn from(v: CShmKeyedScope) -> Self {
        Self {
            used: v.used,
            key: v.key.into(),
            generation: v.generation,
            expr_epoch: v.expr_epoch,
            type_epoch: v.type_epoch,
            stamp: conn_stamp_from_c(v.stamp),
            last_used: v.last_used,
        }
    }
}

impl From<ScopeSlot> for CShmKeyedScope {
    #[inline]
    fn from(v: ScopeSlot) -> Self {
        Self {
            used: v.used,
            key: v.key.into(),
            generation: v.generation,
            expr_epoch: v.expr_epoch,
            type_epoch: v.type_epoch,
            stamp: conn_stamp_to_c(v.stamp),
            last_used: v.last_used,
        }
    }
}

/// C-ABI layout matching `ShmKeyedProbeKey` in `src/agg/dim_cache_keyed.c`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CShmKeyedProbeKey {
    pub generation: u64,
    pub key_h1: u64,
    pub key_h2: u64,
    pub key_len: u32,
    pub pad: u32,
}

// The shm dhash compares keys as raw bytes, so every byte must belong to a field.
const _: () =
    assert!(size_of::<CShmKeyedProbeKey>() == 3 * size_of::<u64>() + 2 * size_of::<u32>());

/// C-ABI layout matching `ShmKeyedProbeVal` in `src/agg/dim_cache_keyed.c`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CShmKeyedProbeVal {
    pub key_len: u16,
    pub row_len: u16,
    pub has_row: u8,
    pub pad: [u8; 3],
    pub data: [c_char; KEYED_INLINE_CAP],
}

impl Default for CShmKeyedProbeVal {
    fn default() -> Self {
        Self {
            key_len: 0,
            row_len: 0,
            has_row: 0,
            pad: [0; 3],
            data: [0; KEYED_INLINE_CAP],
        }
    }
}

/// C-ABI transfer struct for per-attribute descriptor fields.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CScopeAttrDesc {
    pub atttypid: u32,
    pub atttypmod: i32,
    pub attcollation: u32,
    pub attnotnull: bool,
    pub attisdropped: bool,
    pub atthasdef: bool,
    pub atthasmissing: bool,
    pub attgenerated: u8,
    pub attidentity: u8,
}

/// C-ABI argument/result block exchanged between Rust and the C host switch (`SIFT_HOST_TRY`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CDkArgs {
    pub k: *mut c_void,
    pub ptr_a: *mut c_void,
    pub ptr_b: *mut c_void,
    pub bytes_a: *const u8,
    pub bytes_b: *const u8,
    pub u64_a: u64,
    pub u64_b: u64,
    pub u64_c: u64,
    pub u32_a: u32,
    pub u32_b: u32,
    pub flag_a: bool,
    pub flag_b: bool,
    pub flag_c: bool,
    pub skey: CShmKeyedScopeKey,
    pub stamp: CSiftConnStamp,
    pub pkey: CShmKeyedProbeKey,
    pub pval: CShmKeyedProbeVal,
}

pub(crate) const DK_OP_SHM_FIND: u32 = 1;
pub(crate) const DK_OP_READABLE: u32 = 2;
pub(crate) const DK_OP_STAMP: u32 = 3;
pub(crate) const DK_OP_SHM_UPSERT: u32 = 4;
pub(crate) const DK_OP_SHM_LOOKUP: u32 = 5;
pub(crate) const DK_OP_SHM_INSERT: u32 = 6;
pub(crate) const DK_OP_SHM_NOTE_BYTES: u32 = 7;
pub(crate) const DK_OP_LOCAL_PROBE_FIND: u32 = 8;
pub(crate) const DK_OP_LOCAL_PROBE_KEEP: u32 = 9;
pub(crate) const DK_OP_EXTRACT_KEY: u32 = 10;
pub(crate) const DK_OP_STORE_HIT: u32 = 11;
pub(crate) const DK_OP_RUN_INNER: u32 = 12;
pub(crate) const DK_OP_PUBLISH_GUARDS: u32 = 13;
pub(crate) const DK_OP_CLOSE_FALLBACK: u32 = 14;
pub(crate) const DK_OP_HASH_KEY: u32 = 15;
pub(crate) const DK_OP_SETUP_SHM_LOCAL: u32 = 16;
pub(crate) const DK_OP_NEXT_START: u32 = 17;
pub(crate) const DK_OP_NEXT_OUTER: u32 = 18;
pub(crate) const DK_OP_NEXT_FINISH: u32 = 19;
pub(crate) const DK_OP_FALLBACK_OPEN: u32 = 20;

/// Drops a [`KeyedLocalCache`] handle (registered as PG `MemoryContextCallback`).
///
/// # Safety
/// `p` must be null or a live pointer created by `keyed_shm_open_run`, freed once.
pub(crate) unsafe fn keyed_local_drop(p: *mut c_void) {
    if !p.is_null() {
        // SAFETY: `p` was allocated via `Box::into_raw`.
        drop(unsafe { Box::from_raw(p.cast::<KeyedLocalCache>()) });
    }
}
