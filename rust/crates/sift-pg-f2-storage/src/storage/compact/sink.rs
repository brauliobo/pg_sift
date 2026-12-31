pub use crate::f2::storage::abi::consts::{SIFT_COMPACT_JOIN_ONLY, SIFT_MEM_INIT_BLOCK, SIFT_PARTENTRY_HAS_COL_DELTA};
use crate::f2::storage::compact::exec::CSiftCompactResult;
use crate::f2::storage::compact::job::CompactJob;
use crate::f2::storage::compact::runner::online::OnlineRun;
use crate::host::CSiftLineageFoldBuf;
pub(crate) use crate::host::sift_wal_snapshot_conflict;
pub use crate::host::{sift_maint_objects, sift_maint_step_active};
use core::ffi::c_void;
use sift_abi::HostRel;
use sift_pg_core::sys::root::extent::SiftExtVec;
pub(crate) const SIFT_COMPACT_DICT_SHARE: usize = 8;
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub(crate) struct CSiftGranuleSource {
    pub part_gen: u64,
    pub ngranules: u32,
    pub _pad: u32,
    pub grows: *const u16,
}
pub use crate::f2::storage::abi::granule::CGranuleView as CSiftGranuleView;
#[repr(C)]
#[derive(Copy, Clone)]
pub(crate) struct CSiftCompactRowFilter {
    pub(crate) dead: *mut *mut u64,
    pub(crate) settled: *mut u64,
    pub(crate) part_gen: u64,
    pub(crate) granule: u32,
    pub(crate) row0: u32,
    pub(crate) hc: *mut c_void,
    pub(crate) res: *mut CSiftCompactResult,
    pub(crate) rel: *mut HostRel,
    pub(crate) wide: *mut SiftExtVec,
    pub(crate) fold_buf: *mut CSiftLineageFoldBuf,
    pub(crate) keep_dead: bool,
    pub(crate) _pad: [u8; 7],
}
const _: () = assert!(size_of::<CSiftGranuleSource>() == 24);
const _: () = assert!(size_of::<CSiftGranuleView>() == 64);
const _: () = assert!(size_of::<CSiftCompactRowFilter>() == 80);
pub(crate) use crate::f2::storage::abi::sift_granule_open_part;
pub use crate::f2::storage::abi::sift_part_granule_dir;
pub use crate::f2::storage::build::hooks::sift_f2d_granule_rows;
pub use crate::f2::storage::compact::runner::batch_api::{
    sift_derived_list_view_end, sift_f2s_bridge_begin, sift_f2s_bridge_needed,
};
pub use crate::f2::storage::compact::runner::compact_api::sift_f2s_lineage_abort;
pub use crate::f2::storage::compact::runner::drop_api::sift_manifest_read_parts;
pub(crate) use crate::f2::storage::compact::runner::f2cv_op::sift_f2c_mem_cx_allocated;
#[cfg(feature = "testing")]
pub(crate) use crate::f2::storage::compact::runner::f2cv_op::sift_f2c_test_compact_delete_pending;
pub use crate::f2::storage::compact::runner::hybrid::dict_api::sift_part_read_granule_into;
pub use crate::f2::storage::compact::runner::hybrid::emit_api::sift_manifest_new_gen;
pub(crate) use crate::f2::storage::compact::runner::hybrid::init_api::sift_part_read_vers;
pub(crate) use crate::f2::storage::compact::runner::pg_leaves::{
    sift_f2c_col_delta_anchor_flags, sift_f2c_edit_init_online, sift_f2c_edit_set_publish, sift_f2c_fold_commit,
    sift_f2c_fold_finish, sift_f2c_fold_folds_part, sift_f2c_fold_leaves, sift_f2c_fold_open, sift_f2c_fold_prepare,
    sift_f2c_fold_row_tids_fn,
};
pub(crate) use crate::f2::storage::compact::runner::rust_deps::{
    sift_col_meta_maybe_upgrade_24, sift_compact_join_outputs, sift_compact_join_parts_at_level,
    sift_f2_unnamed_path_ids, sift_manifest_find_entry, sift_manifest_require_owners,
};
pub use crate::f2::storage::compact::runner::rust_deps::{
    sift_f2_store_open, sift_fsm_meta_pool_drain, sift_manifest_commit,
};
/// A compaction as the drivers of `sift_f2_compact` see it.
pub(crate) struct PgCompact<'a> {
    pub job: CompactJob<'a>,
    pub online: Option<OnlineRun<'a>>,
}
pub use crate::f2::storage::compact::runner::adopt_api::sift_mem_allocset_create;
pub(crate) use crate::f2::storage::compact::runner::batch_api::sift_mem_allocset_exact_create;
