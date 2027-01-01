pub use crate::f2::storage::abi::consts::{SIFT_COMPACT_JOIN_ONLY, SIFT_MEM_INIT_BLOCK, SIFT_PARTENTRY_HAS_COL_DELTA};
use crate::f2::storage::compact::exec::CSiftCompactResult;
use crate::f2::storage::compact::job::CompactJob;
use crate::f2::storage::compact::runner::online::OnlineRun;
use crate::host::CSiftLineageFoldBuf;
use crate::host::CXidHorizonCache;
use sift_abi::HostRel;
use sift_pg_core::sys::root::extent::SiftExtVec;
pub(crate) const SIFT_COMPACT_DICT_SHARE: usize = 8;
pub use crate::f2::storage::abi::granule::CGranuleView as CSiftGranuleView;
pub(crate) struct CompactRowFilter<'a> {
    pub(crate) dead: &'a [u64],
    pub(crate) settled: Option<&'a mut [u64]>,
    pub(crate) part_gen: u64,
    pub(crate) granule: u32,
    pub(crate) row0: u32,
    pub(crate) hc: &'a mut CXidHorizonCache,
    pub(crate) res: &'a mut CSiftCompactResult,
    pub(crate) rel: &'a HostRel,
    pub(crate) wide: &'a mut SiftExtVec,
    pub(crate) fold_buf: Option<&'a mut CSiftLineageFoldBuf>,
    pub(crate) keep_dead: bool,
}
const _: () = assert!(size_of::<CSiftGranuleView>() == 64);
pub(crate) use crate::f2::storage::abi::sift_granule_open_part;
pub use crate::f2::storage::abi::sift_part_granule_dir;
pub use crate::f2::storage::build::hooks::sift_f2d_granule_rows;
pub use crate::f2::storage::compact::runner::batch_api::sift_derived_list_view_end;
pub(crate) use crate::f2::storage::compact::runner::compact_api::sift_f2s_lineage_abort;
pub use crate::f2::storage::compact::runner::drop_api::sift_manifest_read_parts;
pub(crate) use crate::f2::storage::compact::runner::f2cv_op::sift_f2c_mem_cx_allocated;
#[cfg(feature = "testing")]
pub(crate) use crate::f2::storage::compact::runner::f2cv_op::sift_f2c_test_compact_delete_pending;
pub(crate) use crate::f2::storage::compact::runner::hybrid::dict_api::read_granule;
pub use crate::f2::storage::compact::runner::hybrid::emit_api::sift_manifest_new_gen;
pub(crate) use crate::f2::storage::compact::runner::hybrid::init_api::sift_part_read_vers;
pub(crate) use crate::f2::storage::compact::runner::pg_leaves::{
    sift_f2c_col_delta_anchor_flags, sift_f2c_fold_commit, sift_f2c_fold_finish, sift_f2c_fold_folds_part,
    sift_f2c_fold_leaves, sift_f2c_fold_open, sift_f2c_fold_prepare,
};
pub(crate) use crate::f2::storage::compact::runner::rust_deps::{
    sift_col_meta_maybe_upgrade_24, sift_f2_unnamed_path_ids, sift_manifest_find_entry, sift_manifest_require_owners,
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
