pub use crate::f2::manifest::batch::{sift_manifest_batch_end, sift_manifest_batch_publish};
pub use crate::f2::manifest::common::CSiftFsmStats;
pub use crate::f2::manifest::fsm::entry::{sift_fsm_quarantine_peek, sift_fsm_reusable_blocks, sift_fsm_stats_fast};
pub use crate::f2::manifest::fsm::rt_reclaim::sift_fsm_reclaim_maintenance;
pub use crate::f2::manifest::fsm::rt_release::{sift_fsm_meta_pool_drain, sift_fsm_reclaim};
pub use crate::f2::manifest::fsm::rt_release::{sift_fsm_quarantine_backpressure, under_backpressure};
pub use crate::f2::manifest::fsm::rt_sweep::sift_fsm_note_orphans;
pub use crate::f2::manifest::fsm::rt_sweep::sift_fsm_sweep_due;
pub use crate::f2::manifest::fsm_quarantine::CSiftFsmQuarantinePeek;
pub use crate::f2::manifest::mf::rt_owners::sift_manifest_require_owners;
pub use crate::f2::manifest::mf::rt_read::sift_manifest_pack_due;

use crate::f2::storage::abi::structs::{CSiftManifestRead, CSiftPartDesc, CSiftPartitionEntry};
use crate::f2::storage::compact::runner::vac::run_types::CSiftTailShrinkResult;

pub use crate::f2::storage::root::cache::{sift_plan_cache_directory, sift_plan_cache_l0_count};
pub use crate::f2::storage::root::dml::track::sift_f2_track_seal_step;
pub use crate::f2::storage::root::journal::ops::sift_f2_journal_trim;
pub use crate::f2::storage::root::maint::pack::sift_compact_pack_tails;
pub use crate::f2::storage::root::rel::meta::{sift_col_meta_maybe_upgrade_24, sift_col_meta_preagg_extrema};
pub use crate::f2::storage::root::rel::rel::sift_f2_rel;
pub use crate::f2::storage::root::tail::rehome::sift_f2_tail_rehome_settled;
use crate::storage::granule::part::write_abi::CPartIn;
#[inline]
pub unsafe fn sift_fsm_tail_shrink(rel: &sift_abi::HostRel, force: bool) -> CSiftTailShrinkResult {
    let r = unsafe { crate::f2::manifest::fsm::entry::sift_fsm_tail_shrink(rel, force) };
    CSiftTailShrinkResult {
        pages_freed: r.pages_freed,
        lock_skipped: r.lock_skipped,
        standby_skipped: r.standby_skipped,
        _pad: [0; 6],
    }
}
pub use crate::f2::manifest::mf::rt_read::sift_manifest_find_entry;
#[inline]
pub fn sift_manifest_read_leaf_from(
    rel: &sift_abi::HostRel,
    key: &sift_f2_manifest::bounds::BoundBytes,
) -> CSiftManifestRead {
    let r = crate::f2::manifest::mf::rt_read::sift_manifest_read_leaf_from(rel, key);
    CSiftManifestRead { entries: r.entries, n: r.n, pages: r.pages, version: r.version, path_hi: r.path_hi, _pad0: 0 }
}
pub(crate) use crate::f2::manifest::batch::sift_manifest_batch_set_scope_ref;
pub use crate::f2::manifest::batch::{
    sift_manifest_batch_begin, sift_manifest_batch_expect, sift_manifest_batch_put, sift_manifest_batch_retire,
};
pub use crate::f2::manifest::mf::rt_write::sift_manifest_commit;
pub(crate) use crate::f2::storage::part::base::api::sift_part_open_desc;
pub use crate::f2::storage::root::dml::write::sift_f2_settled_manifest;
pub use crate::f2::storage::root::tail::{SiftF2TailRelocateExArgs, sift_f2_tail_relocate_ex};
pub use crate::f2::storage::store::sift_f2_store_open;
pub(crate) use crate::storage::store::sift_f2_unnamed_path_ids;
#[inline]
pub unsafe fn sift_part_write(rel: &sift_abi::HostRel, inp: &CPartIn) -> CSiftPartDesc {
    const _: () = assert!(
        core::mem::size_of::<crate::f2::storage::abi::base::CPartDesc>() == core::mem::size_of::<CSiftPartDesc>()
    );
    unsafe {
        let d = crate::f2::storage::part::base::api::sift_part_write(rel.as_ptr(), inp);
        core::ptr::read(core::ptr::from_ref(&d).cast::<CSiftPartDesc>())
    }
}
pub use crate::f2::storage::l0::del::sift_del_bulk;
pub(crate) use crate::host::sift_f2_kll_begin;
#[inline]
pub unsafe fn sift_l0_slab_due(
    rel: &sift_abi::HostRel,
    e: &CSiftPartitionEntry,
    horizon: u64,
) -> crate::f2::storage::compact::runner::vac::run_types::CSiftSlabDue {
    unsafe { crate::storage::l0::del::sift_l0_slab_due(rel, &*core::ptr::from_ref(e).cast(), horizon) }
}
pub use crate::f2::storage::l0::del::sift_pend_del_worker_ready;
