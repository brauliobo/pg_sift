//! Direct Rust module forwarders replacing cross-branch `extern "C"` self-FFI imports
//! in `compact_core_ffi` and `compact_sink_ffi`.

use core::ffi::{c_int, c_void};

use crate::f2d_storage_ffi::abi::{CExtent, CRelFileLocator};
use crate::f2d_storage_ffi::abi_structs::{
    CSiftF2Rel, CSiftF2Store, CSiftManifestRead, CSiftPartDesc, CSiftPartSpec, CSiftPartTailView,
    CSiftPartitionEntry,
};
use crate::f2d_storage_ffi::compact_core_ffi::vac_run_api::CSiftTailShrinkResult;
use crate::f2d_storage_ffi::xform_root_cache_ffi::CSiftManifestScopeRef;

pub use crate::f2_fsm_manifest_ffi::CSiftFsmStats;
pub use crate::r3_f2_fm_ffi::fsm_quarantine::CSiftFsmQuarantinePeek;

pub(crate) use crate::f2_fsm_manifest_ffi::fsm_rt_reclaim::sift_fsm_reclaim_maintenance;
pub(crate) use crate::f2_fsm_manifest_ffi::fsm_rt_release::{
    sift_fsm_meta_pool_drain, sift_fsm_quarantine_backpressure,
    sift_fsm_quarantine_backpressure_for, sift_fsm_reclaim,
};
pub(crate) use crate::f2_fsm_manifest_ffi::fsm_rt_sweep::sift_fsm_sweep_due;
pub(crate) use crate::f2_fsm_manifest_ffi::mf_rt_owners::{
    sift_manifest_batch_end, sift_manifest_batch_publish, sift_manifest_require_owners,
};
pub(crate) use crate::f2_fsm_manifest_ffi::mf_rt_read::sift_manifest_pack_due;
pub(crate) use crate::f2d_storage_ffi::f2_cache_ffi::{
    sift_plan_cache_directory, sift_plan_cache_l0_count,
};
pub(crate) use crate::f2d_storage_ffi::f2_journal_ffi::ops::sift_f2_journal_trim;
pub(crate) use crate::f2d_storage_ffi::f2_root_dml_ffi::track::sift_f2_track_seal_step;
pub(crate) use crate::f2d_storage_ffi::f2_root_maint_ffi::pack::sift_compact_pack_tails;
pub(crate) use crate::f2d_storage_ffi::f2_root_rel_ffi::meta::{
    sift_col_meta_maybe_upgrade_24, sift_col_meta_preagg_extrema,
};
pub(crate) use crate::f2d_storage_ffi::f2_root_rel_ffi::rel::sift_f2_rel;
pub(crate) use crate::f2d_storage_ffi::f2_tail_ffi::rehome::sift_f2_tail_rehome_settled;
pub(crate) use crate::r3_f2_fm_ffi::fsm_entry_ffi::{
    sift_fsm_quarantine_peek, sift_fsm_reusable_blocks, sift_fsm_stats_fast,
};

#[inline]
pub(crate) unsafe fn sift_fsm_note_orphans(loc: *const CRelFileLocator) {
    // SAFETY: forwards to canonical `fsm_rt_sweep::sift_fsm_note_orphans`.
    unsafe { crate::f2_fsm_manifest_ffi::fsm_rt_sweep::sift_fsm_note_orphans(loc.cast()) };
}

#[inline]
pub(crate) unsafe fn sift_fsm_tail_shrink(rel: *mut c_void, force: bool) -> CSiftTailShrinkResult {
    // SAFETY: forwards to canonical `fsm_entry_ffi::sift_fsm_tail_shrink`.
    let r = unsafe { crate::r3_f2_fm_ffi::fsm_entry_ffi::sift_fsm_tail_shrink(rel, force) };
    CSiftTailShrinkResult {
        pages_freed: r.blocks_truncated,
        lock_skipped: r.lock_skipped,
        standby_skipped: r.standby_skipped,
        _pad: [0; 6],
    }
}

#[inline]
pub(crate) unsafe fn sift_manifest_find_entry(
    rel: *mut c_void,
    part_id: u64,
    key_lo: *const u8,
    out: *mut CSiftPartitionEntry,
) -> bool {
    // SAFETY: forwards to canonical `mf_rt_read::sift_manifest_find_entry`.
    unsafe {
        crate::f2_fsm_manifest_ffi::mf_rt_read::sift_manifest_find_entry(
            rel,
            part_id,
            key_lo,
            out.cast(),
        )
    }
}

#[inline]
pub(crate) unsafe fn sift_manifest_read_leaf_from(
    rel: *mut c_void,
    key: *const u8,
) -> CSiftManifestRead {
    // SAFETY: forwards to canonical `mf_rt_read::sift_manifest_read_leaf_from`.
    let r =
        unsafe { crate::f2_fsm_manifest_ffi::mf_rt_read::sift_manifest_read_leaf_from(rel, key) };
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
pub(crate) unsafe fn sift_manifest_commit(rel: *mut c_void, edit: *mut c_void) -> u64 {
    // SAFETY: forwards to canonical `mf_rt_write::sift_manifest_commit`.
    unsafe { crate::f2_fsm_manifest_ffi::mf_rt_write::sift_manifest_commit(rel, edit.cast()) }
}

#[inline]
pub(crate) unsafe fn sift_manifest_batch_begin(
    rel: *mut c_void,
    entry: *const CSiftPartitionEntry,
    version: u64,
    key_sig: u32,
) -> *mut c_void {
    // SAFETY: forwards to canonical `mf_rt_owners::sift_manifest_batch_begin`.
    unsafe {
        crate::f2_fsm_manifest_ffi::mf_rt_owners::sift_manifest_batch_begin(
            rel,
            entry.cast(),
            version,
            key_sig,
        )
    }
}

#[inline]
pub(crate) unsafe fn sift_manifest_batch_put(list: *mut c_void, d: *const CSiftPartDesc) {
    // SAFETY: forwards to canonical `mf_rt_owners::sift_manifest_batch_put`.
    unsafe { crate::f2_fsm_manifest_ffi::mf_rt_owners::sift_manifest_batch_put(list, d.cast()) };
}

#[inline]
pub(crate) unsafe fn sift_manifest_batch_expect(
    list: *mut c_void,
    d: *const CSiftPartDesc,
    stream_len: u32,
) {
    // SAFETY: forwards to canonical `manifest_batch_ffi::sift_manifest_batch_expect`.
    unsafe {
        crate::f2_fsm_manifest_ffi::manifest_batch_ffi::sift_manifest_batch_expect(
            list,
            d.cast(),
            stream_len,
        )
    };
}

#[inline]
pub(crate) unsafe fn sift_manifest_batch_retire(list: *mut c_void, ext: *const CExtent, n: c_int) {
    // SAFETY: forwards to canonical `manifest_batch_ffi::sift_manifest_batch_retire`.
    unsafe {
        crate::f2_fsm_manifest_ffi::manifest_batch_ffi::sift_manifest_batch_retire(
            list,
            ext.cast(),
            n,
        )
    };
}

#[inline]
pub(crate) unsafe fn sift_manifest_batch_set_scope_ref(
    list: *mut c_void,
    sref: *const CSiftManifestScopeRef,
) {
    // SAFETY: forwards to canonical `manifest_batch_ffi::sift_manifest_batch_set_scope_ref`.
    unsafe {
        crate::f2_fsm_manifest_ffi::manifest_batch_ffi::sift_manifest_batch_set_scope_ref(
            list,
            sref.cast(),
        )
    };
}

#[inline]
pub(crate) unsafe fn sift_part_tail_read(
    rel: *mut c_void,
    e: *const CSiftPartitionEntry,
    out: *mut CSiftPartTailView,
) {
    // SAFETY: forwards to canonical `mf_rt_tail::sift_part_tail_read`.
    unsafe {
        crate::f2_fsm_manifest_ffi::mf_rt_tail::sift_part_tail_read(rel, e.cast(), out.cast())
    };
}

#[inline]
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2_tail_relocate_ex(
    rel: *mut c_void,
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
        crate::f2d_storage_ffi::f2_tail_ffi::sift_f2_tail_relocate_ex(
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
pub(crate) unsafe fn sift_f2_settled_manifest(
    rel: *mut c_void,
    spec: *const CSiftPartSpec,
) -> CSiftManifestRead {
    // SAFETY: forwards to canonical `f2_root_dml_ffi::write::sift_f2_settled_manifest`.
    unsafe {
        crate::f2d_storage_ffi::f2_root_dml_ffi::write::sift_f2_settled_manifest(rel, spec.cast())
    }
}

pub(crate) use crate::f2_storage::store::sift_f2_store_open;
pub(crate) use crate::r3_f2_pc_ffi::tier_step_run::sift_f2_tier_maintain;

#[inline]
pub(crate) unsafe fn sift_f2_unnamed_path_ids(s: *const CSiftF2Store) -> *const c_void {
    // SAFETY: forwards to canonical `f2_storage::store::sift_f2_unnamed_path_ids`.
    unsafe { crate::f2_storage::store::sift_f2_unnamed_path_ids(s).cast() }
}

#[inline]
pub(crate) unsafe fn sift_part_open_desc(
    rel: *mut c_void,
    d: *const CSiftPartDesc,
    part_id: u32,
) -> *mut crate::f2d_storage_ffi::abi_structs::CSiftPart {
    // SAFETY: forwards to canonical `f2_part_ffi::api::sift_part_open_desc`.
    unsafe {
        crate::r3_f2_gp_ffi::f2_part_ffi::api::sift_part_open_desc(rel, d.cast(), part_id).cast()
    }
}

#[inline]
pub(crate) unsafe fn sift_f2_pin_open(
    rel: *mut c_void,
    store: *mut CSiftF2Store,
    d: *const CSiftPartDesc,
    part_id: u32,
) -> *mut crate::f2d_storage_ffi::abi_structs::CSiftF2PartPin {
    // SAFETY: forwards to canonical `pin_cache::sift_f2_pin_open`.
    unsafe {
        crate::r3_f2_gp_ffi::gbuf_ffi::pin_cache::sift_f2_pin_open(
            rel,
            store.cast(),
            d.cast(),
            part_id,
        )
        .cast()
    }
}

#[inline]
pub(crate) unsafe fn sift_part_write(rel: *mut c_void, inp: *const c_void) -> CSiftPartDesc {
    const _: () = assert!(
        core::mem::size_of::<crate::f2d_storage_ffi::abi::CPartDesc>()
            == core::mem::size_of::<CSiftPartDesc>()
    );
    // SAFETY: `CPartDesc` and `CSiftPartDesc` are identical `#[repr(C)]` mirrors of `SiftPartDesc`.
    unsafe {
        let d = crate::r3_f2_gp_ffi::f2_part_ffi::api::sift_part_write(rel, inp.cast());
        core::ptr::read(core::ptr::from_ref(&d).cast::<CSiftPartDesc>())
    }
}

#[inline]
pub(crate) unsafe fn sift_f2_kll_begin(
    cx: *mut sift_abi::HostMemCtx,
    kll_spec: *const c_void,
    part_gen: u64,
) -> *mut crate::r3_col_ffi::kll_f2::CSiftF2KllBuild {
    // SAFETY: forwards to canonical `kll_f2::sift_f2_kll_begin`.
    unsafe { crate::r3_col_ffi::kll_f2::sift_f2_kll_begin(cx, kll_spec.cast(), part_gen) }
}

#[inline]
pub(crate) unsafe fn sift_f2_kll_add_granule(
    kll: *mut crate::r3_col_ffi::kll_f2::CSiftF2KllBuild,
    v: *const c_void,
    kinds: *const i32,
    scales: *const u8,
) {
    // SAFETY: forwards to canonical `kll_f2::sift_f2_kll_add_granule`.
    unsafe { crate::r3_col_ffi::kll_f2::sift_f2_kll_add_granule(kll, v.cast(), kinds, scales) };
}

#[inline]
pub(crate) unsafe fn sift_f2_kll_add_section(
    kll: *mut crate::r3_col_ffi::kll_f2::CSiftF2KllBuild,
    secs: *mut c_void,
    nsec: *mut c_int,
) {
    // SAFETY: forwards to canonical `kll_f2::sift_f2_kll_add_section`.
    unsafe { crate::r3_col_ffi::kll_f2::sift_f2_kll_add_section(kll, secs, nsec) };
}

#[inline]
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_del_bulk(
    rel: *mut c_void,
    part_id: u64,
    key_lo: *const u8,
    recs: *const c_void,
    n: c_int,
    fold_pending: bool,
    spec: *const CSiftPartSpec,
) -> c_int {
    // SAFETY: forwards to canonical `del_ops_ffi::sift_del_bulk`.
    unsafe {
        crate::r3_f2_gp_ffi::del_ops_ffi::sift_del_bulk(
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
    rel: *mut c_void,
    e: *const CSiftPartitionEntry,
    horizon: u64,
) -> crate::f2d_storage_ffi::compact_core_ffi::vac_run_api::CSiftSlabDue {
    // SAFETY: forwards to canonical `del_ops_ffi::sift_l0_slab_due`.
    let r = unsafe { crate::r3_f2_gp_ffi::del_ops_ffi::sift_l0_slab_due(rel, e.cast(), horizon) };
    crate::f2d_storage_ffi::compact_core_ffi::vac_run_api::CSiftSlabDue {
        state: r.state,
        head: r.head,
        wait_xid: r.wait_xid,
    }
}

#[inline]
pub(crate) unsafe fn sift_pend_del_worker_ready(
    rel: *mut c_void,
    e: *const CSiftPartitionEntry,
    rescan: bool,
) -> bool {
    // SAFETY: forwards to canonical `del_ops_ffi::sift_pend_del_worker_ready`.
    unsafe { crate::r3_f2_gp_ffi::del_ops_ffi::sift_pend_del_worker_ready(rel, e.cast(), rescan) }
}

#[inline]
pub(crate) unsafe fn sift_dict_merge_spec(
    m: *const crate::f2d_storage_ffi::compact_dict_ffi::CDictMerge,
    spec: *const CSiftPartSpec,
) -> CSiftPartSpec {
    // SAFETY: forwards to canonical `compact_dict_ffi::sift_dict_merge_spec`.
    unsafe { crate::f2d_storage_ffi::compact_dict_ffi::sift_dict_merge_spec(m, spec) }
}

#[inline]
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_compact_join_outputs(
    rel: *mut c_void,
    part_id: u64,
    out: *mut CSiftPartDesc,
    slots: *const c_int,
    cnt: c_int,
    sp: *const CSiftPartSpec,
    cut: *const crate::f2d_storage_ffi::abi_structs::CSiftCompactCut,
    bounds_hold: bool,
    horizon: u64,
    res: *mut crate::f2d_storage_ffi::compact_exec_ffi::CSiftCompactResult,
) {
    // SAFETY: forwards to canonical `compact_core_ffi::ext::sift_compact_join_outputs`.
    unsafe {
        crate::f2d_storage_ffi::compact_core_ffi::ext::sift_compact_join_outputs(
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
    rel: *mut c_void,
    part_id: u64,
    at: *const *const CSiftPartDesc,
    n: c_int,
    spec: *const CSiftPartSpec,
    cut: *const crate::f2d_storage_ffi::abi_structs::CSiftCompactCut,
    bounds_hold: bool,
    horizon: u64,
    keep_level: bool,
    rel_ext: *mut *mut CExtent,
    nrel: *mut c_int,
    res: *mut crate::f2d_storage_ffi::compact_exec_ffi::CSiftCompactResult,
    out: *mut CSiftPartDesc,
) -> bool {
    // SAFETY: forwards to canonical `compact_core_ffi::ext::sift_compact_join_parts_at_level`.
    unsafe {
        crate::f2d_storage_ffi::compact_core_ffi::ext::sift_compact_join_parts_at_level(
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

pub(crate) fn _keep_rel_type(_: *mut CSiftF2Rel) {}
