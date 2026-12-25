//! Shared C-ABI mirrors, PG leaf externs, RAII guards, and pure-Rust internal state
//! (`MfCreated`, `MfChange`, `MfTree`) for Format 2 Manifest runtime (`mf_rt_*`).

#![allow(dead_code)]

use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_f2_manifest::bounds::BoundBytes;
use sift_f2_manifest::partlist_stream::SourceDeltaInfo;
use sift_f2_manifest::wire::{
    SIFT_PARTLIST_DELTA_MAX_DEPTH, SiftColDeltaAnchor, SiftColMetaPageData, SiftL0Bounds,
    SiftManifestScopeRef, SiftPartDesc, SiftPartitionEntry, SiftTierPartRef,
};
use sift_f2_wire::page::SiftPageType;

use super::{CSiftExtent, CSiftPartTailView};
use crate::r3_f2_fm_ffi::manifest_tail_xlog::CSiftXlPartTailSet;

pub const SIFT_PARTDIR_MAGIC: u32 = 0x5044_4952;
pub const SIFT_PARTLIST_MAGIC: u32 = 0x504C_5354;
pub const SIFT_SCOPEDIR_MAGIC: u32 = 0x5343_5044;
pub const SIFT_PT_PARTDIR: u16 = SiftPageType::PartDir as u16;
pub const SIFT_PT_PARTLIST: u16 = SiftPageType::PartList as u16;
pub const SIFT_PT_PART_TAIL: u16 = SiftPageType::PartTail as u16;
pub const SIFT_PARTENTRY_TAIL_BACKED: u32 = 1 << 8;
pub const SIFT_PARTENTRY_HAS_COL_DELTA: u32 = 1 << 5;
pub const SIFT_PARTENTRY_PACK_SHIFT: u32 = 6;
pub const SIFT_PARTENTRY_PACK_MASK: u32 = 3 << SIFT_PARTENTRY_PACK_SHIFT;
pub const SIFT_PACKED_MIN_BATCH: u32 = 2;
pub const SIFT_COMPAT_PACK_OWNERS: u64 = 1 << 23;
pub const SIFT_ROCOMPAT_PACK_COUNTS: u64 = 1 << 7;
pub const SIFT_META_INLINE_MAX_PARTS: usize = 16;
pub const SIFT_PART_ID_ANY: u64 = u32::MAX as u64;
pub const SIFT_MC_MAX_BATCH: usize = 32;
pub const SIFT_MC_MAX_RELEASE: usize = 16;
pub const SIFT_MC_ENTRY_BYTES: usize = 192;
pub const SIFT_RETRY_TRIES: usize = 64;
pub const SIFT_OWNER_HEIGHT: u32 = 4;
pub const OWNER_LEAVES: u32 = 32;
pub const OWNER_RUN: i64 = 256;
pub const SIFT_SCOPE_ORD_MAX: u16 = 65534;
pub const SIFT_PART_TAIL_VER: u16 = 2;
pub use sift_abi::format::{SIFT_F2_FMT_2_1, SIFT_F2_FMT_2_3, SIFT_PART_FLAG_PACKED_SLOT};
pub const SIFT_WALK_EAGER: u64 = 1024;
pub const ZERO_BOUND: BoundBytes = [0u8; 40];

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CBlkVec {
    pub v: *mut u32,
    pub n: c_int,
    pub max: c_int,
    pub staged: *mut c_void,
    pub pending: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftManifestRead {
    pub entries: *mut SiftPartitionEntry,
    pub n: c_int,
    pub pages: c_int,
    pub version: u64,
    pub path_hi: u32,
    pub _pad: u32,
}
impl Default for CSiftManifestRead {
    fn default() -> Self {
        Self {
            entries: ptr::null_mut(),
            n: 0,
            pages: 0,
            version: 0,
            path_hi: 0,
            _pad: 0,
        }
    }
}
const _: () = assert!(size_of::<CSiftManifestRead>() == 32);

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftManifestRoute {
    pub entry: SiftPartitionEntry,
    pub version: u64,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftManifestWalk {
    pub rel: *mut c_void,
    pub inl: *mut SiftPartitionEntry,
    pub ninl: c_int,
    pub root: u32,
    pub level: c_int,
    pub _pad: u32,
    pub version: u64,
    pub npartitions: u32,
    pub _pad2: u32,
}
impl Default for CSiftManifestWalk {
    fn default() -> Self {
        Self {
            rel: ptr::null_mut(),
            inl: ptr::null_mut(),
            ninl: 0,
            root: INVALID_BLOCK_NUMBER,
            level: 0,
            _pad: 0,
            version: 0,
            npartitions: 0,
            _pad2: 0,
        }
    }
}
const _: () = assert!(size_of::<CSiftManifestWalk>() == 48);

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftStructRead {
    pub rel: *mut c_void,
    pub meta: i32,
    pub holdoff: u32,
    pub outer: *mut CSiftStructRead,
}
const _: () = assert!(size_of::<CSiftStructRead>() == 24);

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftManifestPublish {
    pub lock: *mut c_void,
    pub holdoff: u32,
    pub _pad: u32,
}
impl Default for CSiftManifestPublish {
    fn default() -> Self {
        Self {
            lock: ptr::null_mut(),
            holdoff: 0,
            _pad: 0,
        }
    }
}
const _: () = assert!(size_of::<CSiftManifestPublish>() == 16);

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftPlanTailStats {
    pub addr_frac: f64,
    pub has_l0: bool,
    pub _pad: [u8; 7],
}
const _: () = assert!(size_of::<CSiftPlanTailStats>() == 16);

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftManifestEdit {
    pub part_id: u64,
    pub key_lo: *const u8,
    pub drop_gens: *const u64,
    pub ndrop: c_int,
    pub add_parts: *const SiftPartDesc,
    pub nadd: c_int,
    pub key_sig: u32,
    pub update_parts: *const SiftPartDesc,
    pub nupdate: c_int,
    pub expect_parts: *const SiftPartDesc,
    pub new_l0_slab_blk: u32,
    pub new_l0_pages: u32,
    pub new_l0_rows: u64,
    pub set_l0_slab: bool,
    pub set_l0_bounds: bool,
    pub new_l0_bounds: SiftL0Bounds,
    pub new_pend_del_blk: u32,
    pub new_pend_del_pages: u32,
    pub new_pend_del_recs: u64,
    pub set_pend_del: bool,
    pub relist: bool,
    pub set_col_delta: bool,
    pub new_col_delta: SiftColDeltaAnchor,
    pub release: *const CSiftExtent,
    pub nrelease: c_int,
    pub struct_release: *const u32,
    pub nstruct_release: c_int,
    pub update_scopes: *const SiftManifestScopeRef,
    pub nupdate_scopes: c_int,
    pub expect_scopes: *const SiftManifestScopeRef,
    pub scope_applied: *mut bool,
    pub committed: *mut bool,
    pub relist_scopes: bool,
    pub set_tier: *const SiftTierPartRef,
    pub nset_tier: c_int,
    pub drop_tier_gens: *const u64,
    pub ndrop_tier: c_int,
}
impl Default for CSiftManifestEdit {
    fn default() -> Self {
        // SAFETY: zero-initialized C struct matches C `{0}` initializer.
        unsafe { core::mem::zeroed() }
    }
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftOwnerStats {
    pub probes: u64,
    pub checks: u64,
    pub reads: u64,
    pub writes: u64,
    pub staged: u64,
    pub retired: u64,
    pub conflicts: u64,
    pub publications: u64,
    pub list_pages: u64,
    pub descriptors: u64,
    pub locked_pages: u64,
    pub spill_read: u64,
    pub spill_written: u64,
    pub alloc_pages: u64,
    pub alloc_wal: u64,
    pub queue_pages: u64,
    pub queue_wal: u64,
    pub node_wal: u64,
    pub peak: u64,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftRouteStats {
    pub entries: u64,
    pub descents: u64,
    pub pages: u64,
    pub misses: u64,
    pub checks: u64,
    pub moved: u64,
    pub stages: u64,
    pub deletes: u64,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftManifestExtent {
    pub start: u32,
    pub nblocks: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftManifestEntryDelta {
    pub part_id: u64,
    pub min_xid: u64,
    pub key_least_gen: u64,
    pub nrelease: u32,
    pub key_sig: u32,
    pub entry: [u8; SIFT_MC_ENTRY_BYTES],
    pub release: [CSiftManifestExtent; SIFT_MC_MAX_RELEASE],
    pub release_blk: u32,
    pub pad: u32,
}
const _: () = assert!(
    size_of::<CSiftManifestEntryDelta>() == 40 + SIFT_MC_ENTRY_BYTES + 8 * SIFT_MC_MAX_RELEASE
);

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftWalk {
    pub rel: *mut c_void,
    pub what: *const c_char,
    pub steps: u64,
    pub bound: u64,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftSourceCursor {
    pub next: u32,
    pub _pad0: u32,
    pub generation: u64,
    pub ordinal: u32,
    pub _pad1: u32,
    pub chain: CSiftWalk,
    pub reads: u64,
    pub peak: usize,
    pub checkpoint: bool,
    pub _pad2: [u8; 7],
    pub image: *mut u8,
    pub offset: u16,
    pub _pad3: [u8; 2],
    pub depth: c_int,
    pub add: c_int,
    pub _pad4: u32,
    pub deltas: [SourceDeltaInfo; SIFT_PARTLIST_DELTA_MAX_DEPTH + 4],
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftSourcePage {
    pub first: u32,
    pub n: u32,
    pub parts: [SiftPartDesc; 16],
}

pub type SiftMcPublishFn = unsafe extern "C" fn(
    ctx: *mut c_void,
    deltas: *const *const CSiftManifestEntryDelta,
    n: u32,
) -> u64;

pub(crate) use super::core_f2_leaf::sift_manifest_publish_unlock;
pub(crate) use super::core_f2_wrap_mf::{
    sift_mf_pg_bump_appends, sift_mf_pg_bump_meta_locks, sift_mf_pg_cddir_load_try,
    sift_mf_pg_col_meta_copy_inline_try, sift_mf_pg_col_meta_read_inline_try,
    sift_mf_pg_col_meta_recheck_ver_try, sift_mf_pg_col_meta_set_inline,
    sift_mf_pg_combine_available, sift_mf_pg_combine_submit_try, sift_mf_pg_dv_stream_len_try,
    sift_mf_pg_gate_try, sift_mf_pg_get_top_xid_try, sift_mf_pg_holdoff,
    sift_mf_pg_lease_take_gen_try, sift_mf_pg_limit, sift_mf_pg_log_scope_guarded,
    sift_mf_pg_match_cb_try, sift_mf_pg_max_standby_delay, sift_mf_pg_mcxt_enter_try,
    sift_mf_pg_mcxt_leave, sift_mf_pg_mcxt_reset, sift_mf_pg_mcxt_switch,
    sift_mf_pg_owner_spill_op_try, sift_mf_pg_owner_visit_cb_try, sift_mf_pg_page_expect_snap_try,
    sift_mf_pg_part_appends, sift_mf_pg_part_lock_held, sift_mf_pg_part_lock_release,
    sift_mf_pg_part_lock_try, sift_mf_pg_phase_visit, sift_mf_pg_plan_cache_get_try,
    sift_mf_pg_plan_match_cb_try, sift_mf_pg_plan_snap_cache_stats, sift_mf_pg_plan_snap_clone_try,
    sift_mf_pg_plan_snap_view, sift_mf_pg_publish_lock_try, sift_mf_pg_rel_unshared,
    sift_mf_pg_rs_own_try, sift_mf_pg_rs_owned_drop, sift_mf_pg_split_lock_try,
    sift_mf_pg_split_unlock, sift_mf_pg_spool_op_try, sift_mf_pg_standby_recycled,
    sift_mf_pg_standby_recycled_cd, sift_mf_pg_store_open_meta_try, sift_mf_pg_struct_epoch_enter,
    sift_mf_pg_struct_epoch_leave, sift_mf_pg_take_preferred_page_try, sift_mf_pg_test_fault_try,
    sift_mf_pg_test_postwal_fault, sift_mf_pg_usage, sift_mf_pg_visit_part_cb_try,
    sift_mf_pg_waits_own_xid, sift_mf_pg_write_image_try, sift_mf_pg_write_pages_try,
    sift_mf_pg_write_part_tail_xlog_try, sift_mf_pg_xlog_catch_release_buf,
};

unsafe extern "C" {
    pub static mut sift_owner_stats: CSiftOwnerStats;
    pub static mut sift_route_stats: CSiftRouteStats;
    #[cfg(feature = "testing")]
    pub static mut sift_test_manifest_full_reads: u64;
    #[cfg(feature = "testing")]
    pub static mut sift_test_manifest_dir_visits: u64;
    #[cfg(feature = "testing")]
    pub static mut sift_test_manifest_partlist_reads: u64;
    #[cfg(feature = "testing")]
    pub fn sift_f2_note_plan_tail_hydration(tv: *const CSiftPartTailView);
}

pub use super::mf_state::*;
