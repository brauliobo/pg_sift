//! Shared C-ABI mirrors, PG leaf externs, RAII guards, and pure-Rust internal state
//! (`MfCreated`, `MfChange`, `MfTree`) for Format 2 Manifest runtime (`mf_rt_*`).

use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;

use sift_f2_manifest::bounds::BoundBytes;
use sift_f2_manifest::wire::SiftPartitionEntry;
use sift_f2_wire::page::SiftPageType;

#[cfg(feature = "testing")]
use crate::manifest::CSiftPartTailView;

pub const SIFT_PARTDIR_MAGIC: u32 = 0x5044_4952;
pub const SIFT_PARTLIST_MAGIC: u32 = 0x504C_5354;
pub const SIFT_SCOPEDIR_MAGIC: u32 = 0x5343_5044;
pub const SIFT_PT_PARTDIR: u16 = SiftPageType::PartDir as u16;
pub const SIFT_PT_PARTLIST: u16 = SiftPageType::PartList as u16;
pub const SIFT_PT_PART_TAIL: u16 = SiftPageType::PartTail as u16;
pub use crate::abi::consts::SIFT_PARTENTRY_HAS_COL_DELTA;
pub use crate::f2::consts::SIFT_PARTENTRY_TAIL_BACKED;
pub const SIFT_PARTENTRY_PACK_SHIFT: u32 = 6;
pub const SIFT_PARTENTRY_PACK_MASK: u32 = 3 << SIFT_PARTENTRY_PACK_SHIFT;

pub use crate::f2::consts::SIFT_PACKED_MIN_BATCH;
pub use crate::f2::manifest::common::SIFT_COMPAT_PACK_OWNERS;
pub const SIFT_ROCOMPAT_PACK_COUNTS: u64 = 1 << 7;
pub const SIFT_META_INLINE_MAX_PARTS: usize = 16;
pub use crate::abi::consts::{
    SIFT_MC_ENTRY_BYTES, SIFT_MC_MAX_BATCH, SIFT_MC_MAX_RELEASE, SIFT_RETRY_TRIES,
};
pub use sift_f2_wire::page::SIFT_PART_ID_ANY;
pub const SIFT_OWNER_HEIGHT: u32 = 4;
pub const OWNER_LEAVES: u32 = 32;
pub const OWNER_RUN: i64 = 256;
pub const SIFT_SCOPE_ORD_MAX: u16 = 65534;
pub use crate::f2::manifest::common::{SIFT_PART_TAIL_VER, SIFT_WALK_EAGER};
pub use sift_abi::format::{SIFT_F2_FMT_2_1, SIFT_F2_FMT_2_3, SIFT_PART_FLAG_PACKED_SLOT};
pub const ZERO_BOUND: BoundBytes = [0u8; 40];

pub use crate::f2::storage::abi::structs::CSiftManifestRead;
impl Default for CSiftManifestRead {
    fn default() -> Self {
        Self {
            entries: ptr::null_mut(),
            n: 0,
            pages: 0,
            version: 0,
            path_hi: 0,
            _pad0: 0,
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

pub use sift_pg_table::types::CSiftManifestWalk;

pub use sift_pg_table::types::CSiftStructRead;

pub use sift_pg_table::types::CSiftManifestPublish;

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftPlanTailStats {
    pub addr_frac: f64,
    pub has_l0: bool,
    pub _pad: [u8; 7],
}
const _: () = assert!(size_of::<CSiftPlanTailStats>() == 16);

pub use sift_pg_table::types::CSiftManifestEdit;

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

pub use sift_pg_table::types::CSiftWalk;

pub use sift_pg_table::types::CSiftSourceCursor;

pub use sift_pg_table::types::CSiftSourcePage;

pub type SiftMcPublishFn = unsafe extern "C" fn(
    ctx: *mut c_void,
    deltas: *const *const CSiftManifestEntryDelta,
    n: u32,
) -> u64;

pub use crate::manifest::core_f2::sift_manifest_publish_unlock;
pub(crate) use crate::manifest::core_f2_wrap_mf::sift_mf_pg_bump_appends;
pub(crate) use crate::manifest::core_f2_wrap_mf::sift_mf_pg_bump_meta_locks;
pub(crate) use crate::manifest::core_f2_wrap_mf::sift_mf_pg_cddir_load_try;
pub(crate) use crate::manifest::core_f2_wrap_mf::sift_mf_pg_col_meta_copy_inline_try;
pub(crate) use crate::manifest::core_f2_wrap_mf::sift_mf_pg_col_meta_read_inline_try;
pub(crate) use crate::manifest::core_f2_wrap_mf::sift_mf_pg_col_meta_recheck_ver_try;
pub(crate) use crate::manifest::core_f2_wrap_mf::sift_mf_pg_col_meta_set_inline;
pub(crate) use crate::manifest::core_f2_wrap_mf::sift_mf_pg_combine_available;
pub(crate) use crate::manifest::core_f2_wrap_mf::sift_mf_pg_combine_submit_try;
pub(crate) use crate::manifest::core_f2_wrap_mf::sift_mf_pg_dv_stream_len_try;
pub(crate) use crate::manifest::core_f2_wrap_mf::sift_mf_pg_gate_try;
pub(crate) use crate::manifest::core_f2_wrap_mf::sift_mf_pg_get_top_xid_try;
pub(crate) use crate::manifest::core_f2_wrap_mf::sift_mf_pg_holdoff;
pub(crate) use crate::manifest::core_f2_wrap_mf::sift_mf_pg_lease_take_gen_try;
pub(crate) use crate::manifest::core_f2_wrap_mf::sift_mf_pg_limit;
pub(crate) use crate::manifest::core_f2_wrap_mf::sift_mf_pg_log_scope_guarded;
pub(crate) use crate::manifest::core_f2_wrap_mf::sift_mf_pg_match_cb_try;
pub(crate) use crate::manifest::core_f2_wrap_mf::sift_mf_pg_max_standby_delay;
pub(crate) use crate::manifest::core_f2_wrap_mf::sift_mf_pg_mcxt_enter_try;
pub(crate) use crate::manifest::core_f2_wrap_mf::sift_mf_pg_mcxt_leave;
pub(crate) use crate::manifest::core_f2_wrap_mf::sift_mf_pg_mcxt_reset;
pub(crate) use crate::manifest::core_f2_wrap_mf::sift_mf_pg_mcxt_switch;
pub(crate) use crate::manifest::core_f2_wrap_mf::sift_mf_pg_owner_spill_op_try;
pub(crate) use crate::manifest::core_f2_wrap_mf::sift_mf_pg_owner_visit_cb_try;
pub use crate::manifest::core_f2_wrap_mf::sift_mf_pg_page_expect_snap_try;
pub(crate) use crate::manifest::core_f2_wrap_mf::sift_mf_pg_part_appends;
pub(crate) use crate::manifest::core_f2_wrap_mf::sift_mf_pg_part_lock_held;
pub(crate) use crate::manifest::core_f2_wrap_mf::sift_mf_pg_part_lock_release;
pub(crate) use crate::manifest::core_f2_wrap_mf::sift_mf_pg_part_lock_try;
pub(crate) use crate::manifest::core_f2_wrap_mf::sift_mf_pg_phase_visit;
pub(crate) use crate::manifest::core_f2_wrap_mf::sift_mf_pg_plan_cache_get_try;
pub(crate) use crate::manifest::core_f2_wrap_mf::sift_mf_pg_plan_match_cb_try;
pub(crate) use crate::manifest::core_f2_wrap_mf::sift_mf_pg_plan_snap_cache_stats;
pub(crate) use crate::manifest::core_f2_wrap_mf::sift_mf_pg_plan_snap_clone_try;
pub(crate) use crate::manifest::core_f2_wrap_mf::sift_mf_pg_plan_snap_view;
pub(crate) use crate::manifest::core_f2_wrap_mf::sift_mf_pg_publish_lock_try;
pub(crate) use crate::manifest::core_f2_wrap_mf::sift_mf_pg_rel_unshared;
pub(crate) use crate::manifest::core_f2_wrap_mf::sift_mf_pg_rs_own_try;
pub(crate) use crate::manifest::core_f2_wrap_mf::sift_mf_pg_rs_owned_drop;
pub(crate) use crate::manifest::core_f2_wrap_mf::sift_mf_pg_split_lock_try;
pub(crate) use crate::manifest::core_f2_wrap_mf::sift_mf_pg_split_unlock;
pub(crate) use crate::manifest::core_f2_wrap_mf::sift_mf_pg_spool_op_try;
pub(crate) use crate::manifest::core_f2_wrap_mf::sift_mf_pg_standby_recycled;
pub(crate) use crate::manifest::core_f2_wrap_mf::sift_mf_pg_standby_recycled_cd;
pub(crate) use crate::manifest::core_f2_wrap_mf::sift_mf_pg_store_open_meta_try;
pub(crate) use crate::manifest::core_f2_wrap_mf::sift_mf_pg_struct_epoch_enter;
pub(crate) use crate::manifest::core_f2_wrap_mf::sift_mf_pg_struct_epoch_leave;
pub(crate) use crate::manifest::core_f2_wrap_mf::sift_mf_pg_take_preferred_page_try;
pub(crate) use crate::manifest::core_f2_wrap_mf::sift_mf_pg_test_fault_try;
pub(crate) use crate::manifest::core_f2_wrap_mf::sift_mf_pg_test_postwal_fault;
pub(crate) use crate::manifest::core_f2_wrap_mf::sift_mf_pg_usage;
pub(crate) use crate::manifest::core_f2_wrap_mf::sift_mf_pg_visit_part_cb_try;
pub(crate) use crate::manifest::core_f2_wrap_mf::sift_mf_pg_waits_own_xid;
pub(crate) use crate::manifest::core_f2_wrap_mf::sift_mf_pg_write_image_try;
pub(crate) use crate::manifest::core_f2_wrap_mf::sift_mf_pg_write_pages_try;
pub(crate) use crate::manifest::core_f2_wrap_mf::sift_mf_pg_write_part_tail_xlog_try;
pub(crate) use crate::manifest::core_f2_wrap_mf::sift_mf_pg_xlog_catch_release_buf;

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

pub use crate::manifest::mf::state::*;
