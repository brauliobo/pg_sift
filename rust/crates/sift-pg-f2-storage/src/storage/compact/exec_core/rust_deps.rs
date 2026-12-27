//! Direct Rust module forwarders replacing cross-branch `extern "C"` self-FFI imports
//! in `compact_core_ffi` and `compact_sink_ffi`.

use core::ffi::{c_int, c_void};

use crate::f2::storage::abi::base::{CExtent, CRelFileLocator};
use crate::f2::storage::abi::structs::{
    CSiftF2Store, CSiftManifestRead, CSiftPartDesc, CSiftPartSpec, CSiftPartTailView,
    CSiftPartitionEntry,
};
use crate::f2::storage::compact::exec_core::vac_run_api::CSiftTailShrinkResult;
use crate::f2::storage::compact::xform_root_cache::CSiftManifestScopeRef;

pub use crate::f2::manifest::common::CSiftFsmStats;
pub use crate::f2::manifest::fsm_quarantine::CSiftFsmQuarantinePeek;

pub use crate::f2::manifest::fsm_entry::{
    sift_fsm_quarantine_peek, sift_fsm_reusable_blocks, sift_fsm_stats_fast,
};
pub use crate::f2::manifest::fsm_rt_reclaim::sift_fsm_reclaim_maintenance;
pub use crate::f2::manifest::fsm_rt_release::{sift_fsm_meta_pool_drain, sift_fsm_reclaim};
pub(crate) use crate::f2::manifest::fsm_rt_release::{
    sift_fsm_quarantine_backpressure, sift_fsm_quarantine_backpressure_for,
};
pub(crate) use crate::f2::manifest::fsm_rt_sweep::sift_fsm_sweep_due;
pub(crate) use crate::f2::manifest::mf_rt_owners::{
    sift_manifest_batch_end, sift_manifest_batch_publish, sift_manifest_require_owners,
};
pub(crate) use crate::f2::manifest::mf_rt_read::sift_manifest_pack_due;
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

#[inline]
pub unsafe fn sift_fsm_note_orphans(loc: *const CRelFileLocator) {
    // SAFETY: forwards to canonical `fsm_rt_sweep::sift_fsm_note_orphans`.
    unsafe { crate::f2::manifest::fsm_rt_sweep::sift_fsm_note_orphans(loc.cast()) };
}

#[inline]
pub unsafe fn sift_fsm_tail_shrink(
    rel: *mut sift_abi::HostRel,
    force: bool,
) -> CSiftTailShrinkResult {
    // SAFETY: forwards to canonical `fsm_entry_ffi::sift_fsm_tail_shrink`.
    let r = unsafe { crate::f2::manifest::fsm_entry::sift_fsm_tail_shrink(rel, force) };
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
    // SAFETY: forwards to canonical `mf_rt_read::sift_manifest_find_entry`.
    unsafe {
        crate::f2::manifest::mf_rt_read::sift_manifest_find_entry(rel, part_id, key_lo, out.cast())
    }
}

#[inline]
pub(crate) unsafe fn sift_manifest_read_leaf_from(
    rel: *mut sift_abi::HostRel,
    key: *const u8,
) -> CSiftManifestRead {
    // SAFETY: forwards to canonical `mf_rt_read::sift_manifest_read_leaf_from`.
    let r = unsafe { crate::f2::manifest::mf_rt_read::sift_manifest_read_leaf_from(rel, key) };
    CSiftManifestRead {
        entries: r.entries.cast(),
        n: r.n,
        pages: r.pages,
        version: r.version,
        path_hi: r.path_hi,
        _pad0: 0,
    }
}

#[inline]
pub unsafe fn sift_manifest_commit(rel: *mut sift_abi::HostRel, edit: *mut c_void) -> u64 {
    // SAFETY: forwards to canonical `mf_rt_write::sift_manifest_commit`.
    unsafe { crate::f2::manifest::mf_rt_write::sift_manifest_commit(rel, edit.cast()) }
}

#[inline]
pub(crate) unsafe fn sift_manifest_batch_begin(
    rel: *mut sift_abi::HostRel,
    entry: *const CSiftPartitionEntry,
    version: u64,
    key_sig: u32,
) -> *mut c_void {
    // SAFETY: forwards to canonical `mf_rt_owners::sift_manifest_batch_begin`.
    unsafe {
        crate::f2::manifest::mf_rt_owners::sift_manifest_batch_begin(
            rel,
            entry.cast(),
            version,
            key_sig,
        )
    }
}

#[inline]
pub unsafe fn sift_manifest_batch_put(list: *mut c_void, d: *const CSiftPartDesc) {
    // SAFETY: forwards to canonical `mf_rt_owners::sift_manifest_batch_put`.
    unsafe { crate::f2::manifest::mf_rt_owners::sift_manifest_batch_put(list, d.cast()) };
}

#[inline]
pub unsafe fn sift_manifest_batch_expect(
    list: *mut c_void,
    d: *const CSiftPartDesc,
    stream_len: u32,
) {
    // SAFETY: forwards to canonical `manifest_batch_ffi::sift_manifest_batch_expect`.
    unsafe { crate::f2::manifest::batch::sift_manifest_batch_expect(list, d.cast(), stream_len) };
}

#[inline]
pub unsafe fn sift_manifest_batch_retire(list: *mut c_void, ext: *const CExtent, n: c_int) {
    // SAFETY: forwards to canonical `manifest_batch_ffi::sift_manifest_batch_retire`.
    unsafe { crate::f2::manifest::batch::sift_manifest_batch_retire(list, ext.cast(), n) };
}

#[inline]
pub(crate) unsafe fn sift_manifest_batch_set_scope_ref(
    list: *mut c_void,
    sref: *const CSiftManifestScopeRef,
) {
    // SAFETY: forwards to canonical `manifest_batch_ffi::sift_manifest_batch_set_scope_ref`.
    unsafe { crate::f2::manifest::batch::sift_manifest_batch_set_scope_ref(list, sref.cast()) };
}

#[inline]
pub unsafe fn sift_part_tail_read(
    rel: *mut sift_abi::HostRel,
    e: *const CSiftPartitionEntry,
    out: *mut CSiftPartTailView,
) {
    // SAFETY: forwards to canonical `mf_rt_tail::sift_part_tail_read`.
    unsafe { crate::f2::manifest::mf_rt_tail::sift_part_tail_read(rel, e.cast(), out.cast()) };
}

#[inline]
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_f2_tail_relocate_ex(
    rel: *mut sift_abi::HostRel,
    store: *mut CSiftF2Store,
    horizon: u64,
    hot_cut: i64,
    skip_scope: bool,
    only_stale: bool,
    pass_gen_floor: u64,
    lock_skipped: *mut bool,
) -> bool {
    // SAFETY: forwards to canonical `f2_tail_ffi::sift_f2_tail_relocate_ex`.
    unsafe {
        crate::f2::storage::root::tail::sift_f2_tail_relocate_ex(
            rel,
            store.cast(),
            horizon,
            hot_cut,
            skip_scope,
            only_stale,
            pass_gen_floor,
            lock_skipped,
        )
    }
}

#[inline]
pub unsafe fn sift_f2_settled_manifest(
    rel: *mut sift_abi::HostRel,
    spec: *const CSiftPartSpec,
) -> CSiftManifestRead {
    // SAFETY: forwards to canonical `f2_root_dml_ffi::write::sift_f2_settled_manifest`.
    unsafe { crate::f2::storage::root::dml::write::sift_f2_settled_manifest(rel, spec.cast()) }
}

pub use crate::f2::storage::store::sift_f2_store_open;
pub use crate::f2::storage::tier::step_run::sift_f2_tier_maintain;

#[inline]
pub(crate) unsafe fn sift_f2_unnamed_path_ids(s: *const CSiftF2Store) -> *const c_void {
    // SAFETY: forwards to canonical `f2_storage::store::sift_f2_unnamed_path_ids`.
    unsafe { crate::f2::storage::store::sift_f2_unnamed_path_ids(s).cast() }
}

#[inline]
pub unsafe fn sift_part_open_desc(
    rel: *mut sift_abi::HostRel,
    d: *const CSiftPartDesc,
    part_id: u32,
) -> *mut crate::f2::storage::abi::structs::CSiftPart {
    // SAFETY: forwards to canonical `f2_part_ffi::api::sift_part_open_desc`.
    unsafe {
        crate::f2::storage::part::base::api::sift_part_open_desc(rel, d.cast(), part_id).cast()
    }
}

#[inline]
pub(crate) unsafe fn sift_f2_pin_open(
    rel: *mut sift_abi::HostRel,
    store: *mut CSiftF2Store,
    d: *const CSiftPartDesc,
    part_id: u32,
) -> *mut crate::f2::storage::abi::structs::CSiftF2PartPin {
    // SAFETY: forwards to canonical `pin_cache::sift_f2_pin_open`.
    unsafe {
        crate::f2::storage::l0::gbuf::pin_cache::sift_f2_pin_open(
            rel,
            store.cast(),
            d.cast(),
            part_id,
        )
        .cast()
    }
}

#[inline]
pub unsafe fn sift_part_write(rel: *mut sift_abi::HostRel, inp: *const c_void) -> CSiftPartDesc {
    const _: () = assert!(
        core::mem::size_of::<crate::f2::storage::abi::base::CPartDesc>()
            == core::mem::size_of::<CSiftPartDesc>()
    );
    // SAFETY: `CPartDesc` and `CSiftPartDesc` are identical `#[repr(C)]` mirrors of `SiftPartDesc`.
    unsafe {
        let d = crate::f2::storage::part::base::api::sift_part_write(rel, inp.cast());
        core::ptr::read(core::ptr::from_ref(&d).cast::<CSiftPartDesc>())
    }
}

#[inline]
pub unsafe fn sift_f2_kll_begin(
    cx: *mut sift_abi::HostMemCtx,
    kll_spec: *const c_void,
    part_gen: u64,
) -> *mut crate::host::CSiftF2KllBuild {
    // SAFETY: forwards to canonical `kll_f2::sift_f2_kll_begin`.
    unsafe { crate::host::sift_f2_kll_begin(cx, kll_spec.cast(), part_gen) }
}

#[inline]
pub unsafe fn sift_f2_kll_add_granule(
    kll: *mut crate::host::CSiftF2KllBuild,
    v: *const c_void,
    kinds: *const i32,
    scales: *const u8,
) {
    // SAFETY: forwards to canonical `kll_f2::sift_f2_kll_add_granule`.
    unsafe { crate::host::sift_f2_kll_add_granule(kll, v.cast(), kinds, scales) };
}

#[inline]
pub unsafe fn sift_f2_kll_add_section(
    kll: *mut crate::host::CSiftF2KllBuild,
    secs: *mut c_void,
    nsec: *mut c_int,
) {
    // SAFETY: forwards to canonical `kll_f2::sift_f2_kll_add_section`.
    unsafe { crate::host::sift_f2_kll_add_section(kll, secs, nsec) };
}

#[inline]
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_del_bulk(
    rel: *mut sift_abi::HostRel,
    part_id: u64,
    key_lo: *const u8,
    recs: *const c_void,
    n: c_int,
    fold_pending: bool,
    spec: *const CSiftPartSpec,
) -> c_int {
    // SAFETY: forwards to canonical `del_ops_ffi::sift_del_bulk`.
    unsafe {
        crate::f2::storage::l0::del_ops::sift_del_bulk(
            rel,
            part_id,
            key_lo,
            recs.cast(),
            n,
            fold_pending,
            spec.cast(),
        )
    }
}

#[inline]
pub(crate) unsafe fn sift_l0_slab_due(
    rel: *mut sift_abi::HostRel,
    e: *const CSiftPartitionEntry,
    horizon: u64,
) -> crate::f2::storage::compact::exec_core::vac_run_api::CSiftSlabDue {
    // SAFETY: forwards to canonical `del_ops_ffi::sift_l0_slab_due`.
    let r = unsafe { crate::f2::storage::l0::del_ops::sift_l0_slab_due(rel, e.cast(), horizon) };
    crate::f2::storage::compact::exec_core::vac_run_api::CSiftSlabDue {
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
    // SAFETY: forwards to canonical `del_ops_ffi::sift_pend_del_worker_ready`.
    unsafe { crate::f2::storage::l0::del_ops::sift_pend_del_worker_ready(rel, e.cast(), rescan) }
}

#[inline]
pub(crate) unsafe fn sift_dict_merge_spec(
    m: *const crate::f2::storage::compact::dict::CDictMerge,
    spec: *const CSiftPartSpec,
) -> CSiftPartSpec {
    // SAFETY: forwards to canonical `compact_dict_ffi::sift_dict_merge_spec`.
    unsafe { crate::f2::storage::compact::dict::sift_dict_merge_spec(m, spec) }
}

#[inline]
#[allow(clippy::too_many_arguments)]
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
    // SAFETY: forwards to canonical `exec_core::part_io::sift_compact_join_outputs`.
    unsafe {
        crate::f2::storage::compact::exec_core::part_io::sift_compact_join_outputs(
            rel,
            part_id,
            out.cast(),
            slots,
            cnt,
            sp.cast(),
            cut.cast(),
            bounds_hold,
            horizon,
            res.cast(),
        )
    };
}

#[inline]
#[allow(clippy::too_many_arguments)]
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
    // SAFETY: forwards to canonical `exec_core::part_io::sift_compact_join_parts_at_level`.
    unsafe {
        crate::f2::storage::compact::exec_core::part_io::sift_compact_join_parts_at_level(
            rel,
            part_id,
            at.cast(),
            n,
            spec.cast(),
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
