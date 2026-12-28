pub use crate::f2::manifest::common::CSiftFsmStats;
pub use crate::f2::manifest::fsm::entry::{
    sift_fsm_quarantine_peek, sift_fsm_reusable_blocks, sift_fsm_stats_fast,
};
pub use crate::f2::manifest::fsm::rt_reclaim::sift_fsm_reclaim_maintenance;
pub use crate::f2::manifest::fsm::rt_release::{sift_fsm_meta_pool_drain, sift_fsm_reclaim};
pub(crate) use crate::f2::manifest::fsm::rt_release::{
    sift_fsm_quarantine_backpressure, sift_fsm_quarantine_backpressure_for,
};
pub(crate) use crate::f2::manifest::fsm::rt_sweep::sift_fsm_sweep_due;
pub use crate::f2::manifest::fsm_quarantine::CSiftFsmQuarantinePeek;
pub(crate) use crate::f2::manifest::mf::rt_owners::{
    sift_manifest_batch_end, sift_manifest_batch_publish, sift_manifest_require_owners,
};
pub(crate) use crate::f2::manifest::mf::rt_read::sift_manifest_pack_due;
use crate::f2::storage::abi::base::{CExtent, CRelFileLocator};
use crate::f2::storage::abi::structs::{
    CSiftF2Store, CSiftManifestRead, CSiftPartDesc, CSiftPartSpec, CSiftPartTailView,
    CSiftPartitionEntry,
};
use crate::f2::storage::compact::runner::vac::run_api::CSiftTailShrinkResult;
use crate::f2::storage::compact::xform::root_cache::CSiftManifestScopeRef;
pub(crate) use crate::f2::storage::root::cache::{
    sift_plan_cache_directory, sift_plan_cache_l0_count,
};
pub(crate) use crate::f2::storage::root::dml::track::sift_f2_track_seal_step;
pub(crate) use crate::f2::storage::root::journal::ops::sift_f2_journal_trim;
pub(crate) use crate::f2::storage::root::maint::pack::sift_compact_pack_tails;
pub(crate) use crate::f2::storage::root::rel::meta::{
    sift_col_meta_maybe_upgrade_24, sift_col_meta_preagg_extrema,
};
pub(crate) use crate::f2::storage::root::rel::rel::sift_f2_rel;
pub use crate::f2::storage::root::tail::rehome::sift_f2_tail_rehome_settled;
use core::ffi::{c_int, c_void};
use sift_abi::handles::{
    SiftF2KllCols, SiftManifestBatch, SiftManifestEdit, SiftPartIn, SiftSecInput,
};
#[inline]
pub unsafe fn sift_fsm_note_orphans(loc: *const CRelFileLocator) {
    unsafe { crate::f2::manifest::fsm::rt_sweep::sift_fsm_note_orphans(loc) };
}
#[inline]
pub unsafe fn sift_fsm_tail_shrink(
    rel: *mut sift_abi::HostRel,
    force: bool,
) -> CSiftTailShrinkResult {
    let r = unsafe { crate::f2::manifest::fsm::entry::sift_fsm_tail_shrink(rel, force) };
    CSiftTailShrinkResult {
        pages_freed: r.pages_freed,
        lock_skipped: r.lock_skipped,
        standby_skipped: r.standby_skipped,
        _pad: [0; 6],
    }
}
#[inline]
pub(crate) unsafe fn sift_manifest_find_entry(
    rel: *mut sift_abi::HostRel,
    part_id: u64,
    key_lo: *const u8,
    out: *mut CSiftPartitionEntry,
) -> bool {
    unsafe {
        crate::f2::manifest::mf::rt_read::sift_manifest_find_entry(rel, part_id, key_lo, out.cast())
    }
}
#[inline]
pub(crate) fn sift_manifest_read_leaf_from(
    rel: *mut sift_abi::HostRel,
    key: *const u8,
) -> CSiftManifestRead {
    let r = crate::f2::manifest::mf::rt_read::sift_manifest_read_leaf_from(rel, key);
    CSiftManifestRead {
        entries: r.entries,
        n: r.n,
        pages: r.pages,
        version: r.version,
        path_hi: r.path_hi,
        _pad0: 0,
    }
}
#[inline]
pub unsafe fn sift_manifest_commit(
    rel: *mut sift_abi::HostRel,
    edit: *mut SiftManifestEdit,
) -> u64 {
    unsafe { crate::f2::manifest::mf::rt_write::sift_manifest_commit(rel, edit.cast()) }
}
#[inline]
pub(crate) unsafe fn sift_manifest_batch_begin(
    rel: *mut sift_abi::HostRel,
    entry: *const CSiftPartitionEntry,
    version: u64,
    key_sig: u32,
) -> *mut SiftManifestBatch {
    unsafe {
        crate::f2::manifest::mf::rt_owners::sift_manifest_batch_begin(
            rel,
            entry.cast(),
            version,
            key_sig,
        )
        .cast()
    }
}
#[inline]
pub unsafe fn sift_manifest_batch_put(list: *mut SiftManifestBatch, d: *const CSiftPartDesc) {
    unsafe { crate::f2::manifest::mf::rt_owners::sift_manifest_batch_put(list.cast(), d.cast()) };
}
#[inline]
pub unsafe fn sift_manifest_batch_expect(
    list: *mut SiftManifestBatch,
    d: *const CSiftPartDesc,
    stream_len: u32,
) {
    unsafe { crate::f2::manifest::batch::sift_manifest_batch_expect(list, d.cast(), stream_len) };
}
#[inline]
pub unsafe fn sift_manifest_batch_retire(
    list: *mut SiftManifestBatch,
    ext: *const CExtent,
    n: c_int,
) {
    unsafe { crate::f2::manifest::batch::sift_manifest_batch_retire(list, ext, n) };
}
#[inline]
pub(crate) unsafe fn sift_manifest_batch_set_scope_ref(
    list: *mut sift_abi::PgList,
    sref: *const CSiftManifestScopeRef,
) {
    unsafe {
        crate::f2::manifest::batch::sift_manifest_batch_set_scope_ref(list.cast(), sref.cast())
    };
}
#[inline]
pub unsafe fn sift_part_tail_read(
    rel: *mut sift_abi::HostRel,
    e: *const CSiftPartitionEntry,
    out: *mut CSiftPartTailView,
) {
    unsafe { crate::f2::manifest::mf::rt_tail::sift_part_tail_read(rel, e.cast(), out) };
}
pub use crate::f2::storage::root::dml::write::sift_f2_settled_manifest;
pub use crate::f2::storage::root::tail::{SiftF2TailRelocateExArgs, sift_f2_tail_relocate_ex};
pub use crate::f2::storage::store::sift_f2_store_open;
pub use crate::f2::storage::tier::step_run::sift_f2_tier_maintain;
#[inline]
pub(crate) unsafe fn sift_f2_unnamed_path_ids(s: *const CSiftF2Store) -> *const c_void {
    unsafe { crate::f2::storage::store::sift_f2_unnamed_path_ids(s).cast() }
}
#[inline]
pub unsafe fn sift_part_open_desc(
    rel: *mut sift_abi::HostRel,
    d: *const CSiftPartDesc,
    part_id: u32,
) -> *mut crate::f2::storage::abi::structs::CSiftPart {
    unsafe { crate::f2::storage::part::base::api::sift_part_open_desc(rel, d.cast(), part_id) }
}
#[inline]
pub(crate) unsafe fn sift_f2_pin_open(
    rel: *mut sift_abi::HostRel,
    store: *mut CSiftF2Store,
    d: *const CSiftPartDesc,
    part_id: u32,
) -> *mut crate::f2::storage::abi::structs::CSiftF2PartPin {
    unsafe {
        crate::f2::storage::l0::gbuf::pin_cache::sift_f2_pin_open(rel, store, d.cast(), part_id)
            .cast()
    }
}
#[inline]
pub unsafe fn sift_part_write(
    rel: *mut sift_abi::HostRel,
    inp: *const SiftPartIn,
) -> CSiftPartDesc {
    const _: () = assert!(
        core::mem::size_of::<crate::f2::storage::abi::base::CPartDesc>()
            == core::mem::size_of::<CSiftPartDesc>()
    );
    unsafe {
        let d = crate::f2::storage::part::base::api::sift_part_write(rel, inp.cast());
        core::ptr::read(core::ptr::from_ref(&d).cast::<CSiftPartDesc>())
    }
}
#[inline]
pub unsafe fn sift_f2_kll_begin(
    cx: *mut sift_abi::HostMemCtx,
    kll_spec: *const SiftF2KllCols,
    part_gen: u64,
) -> *mut crate::host::CSiftF2KllBuild {
    unsafe { crate::host::sift_f2_kll_begin(cx, kll_spec.cast(), part_gen) }
}
#[inline]
pub unsafe fn sift_f2_kll_add_granule(
    kll: *mut crate::host::CSiftF2KllBuild,
    v: *const c_void,
    kinds: *const i32,
    scales: *const u8,
) {
    unsafe { crate::host::sift_f2_kll_add_granule(kll, v.cast(), kinds, scales) };
}
#[inline]
pub unsafe fn sift_f2_kll_add_section(
    kll: *mut crate::host::CSiftF2KllBuild,
    secs: *mut SiftSecInput,
    nsec: *mut c_int,
) {
    unsafe { crate::host::sift_f2_kll_add_section(kll, secs.cast(), nsec) };
}
#[inline]
pub unsafe fn sift_del_bulk(
    rel: *mut sift_abi::HostRel,
    part_id: u64,
    key_lo: *const u8,
    recs: *const c_void,
    n: c_int,
    fold_pending: bool,
    spec: *const CSiftPartSpec,
) -> c_int {
    unsafe {
        crate::f2::storage::l0::del::sift_del_bulk(
            rel,
            part_id,
            key_lo,
            recs.cast(),
            n,
            fold_pending,
            spec,
        )
    }
}
#[inline]
pub(crate) unsafe fn sift_l0_slab_due(
    rel: *mut sift_abi::HostRel,
    e: *const CSiftPartitionEntry,
    horizon: u64,
) -> crate::f2::storage::compact::runner::vac::run_api::CSiftSlabDue {
    let r = unsafe { crate::f2::storage::l0::del::sift_l0_slab_due(rel, e.cast(), horizon) };
    crate::f2::storage::compact::runner::vac::run_api::CSiftSlabDue {
        state: r.state,
        head: r.head,
        wait_xid: r.wait_xid,
    }
}
#[inline]
pub(crate) unsafe fn sift_pend_del_worker_ready(
    rel: *mut sift_abi::HostRel,
    e: *const CSiftPartitionEntry,
    rescan: bool,
) -> bool {
    unsafe { crate::f2::storage::l0::del::sift_pend_del_worker_ready(rel, e.cast(), rescan) }
}
pub(crate) use crate::f2::storage::compact::dict::sift_dict_merge_spec;
#[inline]
pub(crate) unsafe fn sift_compact_join_outputs(
    rel: *mut sift_abi::HostRel,
    part_id: u64,
    out: *mut CSiftPartDesc,
    slots: *const c_int,
    cnt: c_int,
    sp: *const CSiftPartSpec,
    cut: *const crate::f2::storage::abi::structs::CSiftCompactCut,
    bounds_hold: bool,
    horizon: u64,
    res: *mut crate::f2::storage::compact::exec::CSiftCompactResult,
) {
    unsafe {
        crate::f2::storage::compact::runner::part_io::sift_compact_join_outputs(
            rel,
            part_id,
            out.cast(),
            slots,
            cnt,
            sp,
            cut.cast(),
            bounds_hold,
            horizon,
            res.cast(),
        )
    };
}
#[inline]
pub(crate) unsafe fn sift_compact_join_parts_at_level(
    rel: *mut sift_abi::HostRel,
    part_id: u64,
    at: *const *const CSiftPartDesc,
    n: c_int,
    spec: *const CSiftPartSpec,
    cut: *const crate::f2::storage::abi::structs::CSiftCompactCut,
    bounds_hold: bool,
    horizon: u64,
    keep_level: bool,
    rel_ext: *mut *mut CExtent,
    nrel: *mut c_int,
    res: *mut crate::f2::storage::compact::exec::CSiftCompactResult,
    out: *mut CSiftPartDesc,
) -> bool {
    unsafe {
        crate::f2::storage::compact::runner::part_io::sift_compact_join_parts_at_level(
            rel,
            part_id,
            at.cast(),
            n,
            spec,
            cut.cast(),
            bounds_hold,
            horizon,
            keep_level,
            rel_ext,
            nrel,
            res.cast(),
            out.cast(),
        )
    }
}
