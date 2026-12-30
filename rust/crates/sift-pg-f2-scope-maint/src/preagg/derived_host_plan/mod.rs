use super::api::abi::{CColMetaPageData, CDerivedBase, CDerivedOps, CPreaggIndexSpec};
use super::derived_ledger_api::retain::derived_epoch_add;
use super::derived_ledger_api::sift_derived_record;
use super::derived_maint_api::step::CRefreshMetaSnap;
use super::derived_plan_api::{
    CPlanSpecMeta, sift_derived_dirty_plan_build, sift_derived_dirty_plan_free,
    sift_derived_source_current,
};
use crate::abi::consts::{SIFT_BUDGET_MAINT_MEM, SIFT_JOB_ROLLUP};
use crate::c::sift_host_free;
use crate::f2::consts::{SIFT_MK_TAIL_SHRINK, SIFT_PREAGG_GLOBAL};
use crate::f2::preagg::api::am::sift_f2c_current_mem_ctx;
use crate::f2::preagg::common::host_alloc_array;
use crate::f2::preagg::common::{
    SIFT_AM_PREAGG, SIFT_AM_SCOPE, SIFT_DERIVED_BUILDING, SIFT_DERIVED_READY, SIFT_LOOKUP_OK,
};
use crate::f2::preagg::common::{
    pod_cast, sift_bsort_begin_raw, sift_bsort_finish, sift_bsort_put_raw, sift_plan_cache_get,
};
use crate::f2::preagg::lookup::orch::{
    sift_derived_list_mvcc_ok, sift_derived_list_prepare_on, sift_derived_list_unlock,
    sift_derived_list_view_end, sift_lookup_planner_close, sift_lookup_planner_open,
};
use crate::f2::preagg::part::sift_host_stat_add as sift_stat_add;
use crate::f2::preagg::part::u64set_has as sift_u64set_has;
use crate::f2::preagg::pdl::derived_am::sift_derived_ops;
use crate::f2::preagg::pdl::derived_run::sift_host_derived_index_has_lookup;
use crate::f2::preagg::pdl::preagg::{
    sift_host_preagg_is_parallel_worker, sift_host_preagg_stamp_part, sift_preagg_index_granularity,
};
use crate::f2::scope::store::am_rt::sift_scope_am_release_superseded;
use crate::host::{
    sift_f2_journal_flush, sift_f2_step_budget, sift_fsm_quarantine_backpressure_min,
    sift_horizon_read_unguard, sift_index_quarantined, sift_maint_step_can_write_est,
    sift_maint_step_watch_rel, sift_mem_budget_bytes, sift_mem_end, sift_progress_begin,
    sift_progress_build_phase, sift_progress_end_more, sift_tbl_f2_vis_begin,
    sift_transform_max_seq_at_version, sift_vacuum_maint_snap,
};
use crate::preagg::derived::abi::{
    SiftDerivedBuildPrefix, SiftDerivedLedger, SiftDerivedRecord, SiftDerivedResumeCursor,
    SiftDerivedSourcePart,
};
use crate::preagg::derived::epochs::SiftDerivedEpoch;
use crate::preagg::derived::status::sift_derived_dirty_add_part;
use crate::preagg::derived_run::{
    sift_host_derived_ops_prepare, sift_host_derived_repalloc_sources,
};
use crate::preagg::lookup::deps::SiftDerivedListPart;
use crate::shared::{CDerivedListBuildView, SiftPartDesc};
use core::ffi::{c_char, c_int, c_void};
use core::mem::{offset_of, size_of};
use core::ptr;
use sift_f2_derived::status::SiftDerivedDirty;
const SKIP_STORAGE_PRESSURE: c_int = 10;
const SKIP_QUARANTINED_DEPENDENCY: c_int = 13;
const SIFT_STAT_BASE_ROWS_RESCANNED: c_int = 31;
use crate::f2::consts::SIFT_F2_PHASE_WRITE;
#[repr(C)]
#[derive(Copy, Clone)]
pub(crate) struct CPartitionEntry {
    pub(crate) part_id: u64,
    _mid: [u8; 104],
    flags: u32,
    _tail: [u8; 76],
}
const _: () = assert!(size_of::<CPartitionEntry>() == 192);
const _: () = assert!(offset_of!(CPartitionEntry, flags) == 112);
#[repr(C)]
#[derive(Copy, Clone)]
pub(crate) struct CPartTailView {
    _head: [u8; 217],
    pub(crate) has_col_delta: bool,
    _tail: [u8; 46],
}
const _: () = assert!(size_of::<CPartTailView>() == 264);
const _: () = assert!(offset_of!(CPartTailView, has_col_delta) == 217);
pub(crate) use crate::shared::CPlanSnapshot;
const _: () = assert!(size_of::<CPlanSnapshot>() == 608);
const _: () = assert!(offset_of!(CPlanSnapshot, manifest_version) == 16);
const _: () = assert!(offset_of!(CPlanSnapshot, total_rows) == 32);
const _: () = assert!(offset_of!(CPlanSnapshot, npartitions) == 84);
const _: () = assert!(offset_of!(CPlanSnapshot, partitions) == 88);
const _: () = assert!(offset_of!(CPlanSnapshot, partlists) == 96);
const _: () = assert!(offset_of!(CPlanSnapshot, tails) == 104);
#[repr(C)]
#[derive(Copy, Clone)]
pub(crate) struct CLookupPlanner {
    view: CDerivedListBuildView,
    verdict: *mut c_void,
    ready: bool,
    _pad: [u8; 7],
}
const _: () = assert!(size_of::<CLookupPlanner>() == 296);
const _: () = assert!(offset_of!(CLookupPlanner, verdict) == 280);
const _: () = assert!(offset_of!(CLookupPlanner, ready) == 288);
#[repr(C)]
#[derive(Copy, Clone, Default)]
struct CScopeImpactPlan {
    _head: [u8; 2],
    can_handoff: bool,
    metadata_only_handoff: bool,
    pairs_dirty: bool,
    pairs_lock_busy: bool,
    _pad0: [u8; 2],
    dirty_parts: u32,
    _pad1: u32,
    dirty_granules: u64,
    dirty_rows: u64,
    est_rewrite_bytes: u64,
    _mid: [u8; 4],
    dirty_chunks: u32,
    total_chunks: u32,
    _pad2: u32,
}
const _: () = assert!(size_of::<CScopeImpactPlan>() == 56);
const _: () = assert!(offset_of!(CScopeImpactPlan, dirty_parts) == 8);
const _: () = assert!(offset_of!(CScopeImpactPlan, dirty_granules) == 16);
const _: () = assert!(offset_of!(CScopeImpactPlan, dirty_rows) == 24);
const _: () = assert!(offset_of!(CScopeImpactPlan, est_rewrite_bytes) == 32);
const _: () = assert!(offset_of!(CScopeImpactPlan, dirty_chunks) == 44);
const _: () = assert!(offset_of!(CScopeImpactPlan, total_chunks) == 48);
use crate::f2::preagg::derived_plan_api::CDerivedDirtyPlan;
const _: () = assert!(size_of::<CDerivedDirtyPlan>() == 152);
const _: () = assert!(offset_of!(CDerivedDirtyPlan, parts) == 8);
const _: () = assert!(offset_of!(CDerivedDirtyPlan, nparts) == 16);
const _: () = assert!(offset_of!(CDerivedDirtyPlan, dirty_parts) == 32);
const _: () = assert!(offset_of!(CDerivedDirtyPlan, dirty_rows) == 40);
const _: () = assert!(offset_of!(CDerivedDirtyPlan, candidate_granules) == 48);
const _: () = assert!(offset_of!(CDerivedDirtyPlan, est_rewrite_bytes) == 72);
const _: () = assert!(offset_of!(CDerivedDirtyPlan, lookup_dirty_parts) == 88);
const _: () = assert!(offset_of!(CDerivedDirtyPlan, lookup_dirty_granules) == 96);
const _: () = assert!(offset_of!(CDerivedDirtyPlan, lookup_kinds) == 104);
#[repr(C)]
#[derive(Copy, Clone, Default)]
struct CTailShrinkRes {
    blocks_truncated: u64,
    lock_skipped: bool,
    standby_skipped: bool,
    _pad: [u8; 6],
}
unsafe extern "C" {
    #[cfg(feature = "testing")]
    static mut sift_test_derived_plan_hydrations: u64;
    #[cfg(feature = "testing")]
    static mut sift_test_derived_l1_parts_walked: u64;
}
use crate::f2::preagg::api::synopsis_kll::sift_horizon_read_guard;
use crate::f2::preagg::common::{sift_f2c_phase_visit, sift_manifest_new_gen};
use crate::f2::preagg::derived_run::sift_col_meta_read;
use crate::host::{sift_col_meta_note_ok, sift_f2_progress_parts, sift_f2_progress_phase};
use crate::pg::externs::qsort;
/* ---- 1. Public C-ABI derived source helpers ---- */
pub(crate) unsafe fn sift_derived_source_part(
    base: *mut sift_abi::HostRel,
    plan: *const CPlanSnapshot,
    i: c_int,
    part: *const SiftPartDesc,
    att_bloom: u64,
    vis: *mut c_void,
) -> SiftDerivedSourcePart {
    unsafe {
        let pv = crate::f2::preagg::views::PlanSnapshotView::new(&*plan);
        let entry = &pv.partitions()[i as usize];
        let tv = &pv.tails()[i as usize];
        let patched = att_bloom != 0
            && tv.has_col_delta
            && (crate::host::sift_col_delta_part_att_bloom(
                base,
                core::ptr::from_ref(entry).cast(),
                core::ptr::from_ref(tv).cast(),
                part.cast(),
                vis.cast(),
                pv.raw().manifest_version,
                att_bloom,
            ) & att_bloom)
                != 0;
        SiftDerivedSourcePart {
            part: *part,
            part_id: entry.part_id as u32,
            patched,
            reuse: false,
            unchanged: false,
        }
    }
}
pub(crate) unsafe fn sift_derived_track_col_delta(ops: *const CDerivedOps) -> bool {
    unsafe { (*ops).col_delta_bloom.is_some() }
}
pub(crate) unsafe fn sift_derived_sources(
    base: *mut sift_abi::HostRel,
    plan: *const CPlanSnapshot,
    mut att_bloom: u64,
    budget: u64,
    unchanged: *const c_void,
) -> *mut c_void {
    unsafe {
        sift_f2c_phase_visit(68);
        let parts = sift_bsort_begin_raw(
            sift_f2c_current_mem_ctx().cast(),
            (budget / 4) as usize,
            -1,
            false,
            false,
            crate::host::sift_bsort_bytes_cmp,
            ptr::null_mut(),
        );
        let mut vis = [0u64; 73];
        att_bloom = open_cd_vis(base, att_bloom, vis.as_mut_ptr().cast());
        let pv = crate::f2::preagg::views::PlanSnapshotView::new(&*plan);
        for (i, list) in pv.partlists().iter().enumerate() {
            for part in crate::f2::preagg::views::PlanSnapshotView::partlist_parts(list) {
                if part.level > 0 {
                    let mut src = sift_derived_source_part(
                        base,
                        plan.cast(),
                        i as c_int,
                        core::ptr::from_ref(part).cast(),
                        att_bloom,
                        vis.as_mut_ptr().cast(),
                    );
                    src.unchanged =
                        !unchanged.is_null() && sift_u64set_has(unchanged.cast(), part.part_gen);
                    sift_bsort_put_raw(
                        parts.cast(),
                        part.part_gen,
                        (&raw const src).cast(),
                        size_of::<SiftDerivedSourcePart>() as u32,
                    );
                }
            }
        }
        sift_bsort_finish(parts.cast());
        parts
    }
}
/* ---- 2. Plan & inspect helpers ---- */
pub(crate) unsafe fn sift_host_derived_preagg_spec_meta(
    spec: *const CPreaggIndexSpec,
    out: &mut CPlanSpecMeta,
) {
    unsafe {
        let s = &*spec;
        *out = CPlanSpecMeta {
            granularity: s.granularity,
            ncols: s.plan.ncols,
            has_lookup: !s.lookup.decl.is_null(),
            has_predicate: !s.predicate.is_null(),
            has_dict_leaves: !s.dict_leaves.is_null(),
            _pad0: 0,
            _pad1: 0,
            att_bloom: s.att_bloom,
        };
    }
}
pub(crate) unsafe fn sift_host_derived_plan_collect_sources(
    base: *const CDerivedBase,
    _ops: *const c_void,
    preagg: *const CPreaggIndexSpec,
    plan_ptr: &mut *const c_void,
    cx: *mut sift_abi::HostMemCtx,
    n_out: &mut c_int,
) -> *mut SiftDerivedSourcePart {
    unsafe {
        let base_rel = (*base).rel;
        let mut plan = (*plan_ptr).cast::<CPlanSnapshot>();
        let mut att_bloom = if !preagg.is_null() {
            (*preagg).att_bloom
        } else {
            0
        };
        if plan.is_null() {
            plan = sift_plan_cache_get(base_rel, cx);
        }
        crate::host::sift_plan_ensure_hydrated(base_rel, (&raw mut plan).cast(), cx);
        *plan_ptr = plan.cast();
        let mut vis = [0u64; 73];
        if att_bloom != 0 {
            let snap = sift_vacuum_maint_snap(true);
            if snap.is_null() {
                att_bloom = 0;
            } else {
                sift_tbl_f2_vis_begin(vis.as_mut_ptr().cast(), base_rel, snap);
            }
        }
        let mut arr: *mut SiftDerivedSourcePart = ptr::null_mut();
        let mut n: c_int = 0;
        let mut cap: c_int = 0;
        for i in 0..(*plan).npartitions {
            let list = &*(*plan).partlists.add(i as usize);
            for j in 0..(list.nparts as usize) {
                let part = list.parts.add(j);
                if (*part).level == 0 {
                    continue;
                }
                if n == cap {
                    cap = (cap * 2).max(16);
                    arr = sift_host_derived_repalloc_sources(arr, cap);
                }
                *arr.add(n as usize) = sift_derived_source_part(
                    base_rel.cast(),
                    plan,
                    i,
                    part.cast(),
                    att_bloom,
                    vis.as_mut_ptr().cast(),
                );
                n += 1;
            }
        }
        *n_out = n;
        arr
    }
}
pub(crate) unsafe fn sift_host_derived_scope_pairs_changed(
    index: *mut sift_abi::HostRel,
    scope_root: *const SiftDerivedRecord,
) -> bool {
    unsafe {
        let mut one = SiftDerivedLedger::default();
        one.records = scope_root.cast_mut();
        one.n = 1;
        crate::f2::scope::store::am_rt::sift_scope_am_pairs_changed_nowait(
            index,
            (&raw const one).cast(),
        )
    }
}
pub(crate) unsafe fn sift_host_derived_inspect_check_dirty(
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
    base: *const u8,
    ledger: *const SiftDerivedLedger,
    scope_root: *const SiftDerivedRecord,
    state: u8,
    dirty: &mut SiftDerivedDirty,
    lplanner_buf: *mut CLookupPlanner,
    spec_out: &mut *const c_void,
) -> c_int {
    unsafe {
        let ledger = &*ledger;
        let ops = sift_derived_ops(index);
        let lp = lplanner_buf;
        *spec_out = ptr::null();
        *lp = sift_pg_base::zero::FromZeros::new_zeroed();
        if ops.is_null() {
            return 0;
        }
        if state == SIFT_DERIVED_READY {
            if (*ops).kind == SIFT_AM_SCOPE {
                if !scope_root.is_null() && (*scope_root).link.derived_gen != 0 {
                    dirty.pairs_dirty = sift_host_derived_scope_pairs_changed(index, scope_root);
                }
            } else if (*ops).kind == SIFT_AM_PREAGG && sift_host_derived_index_has_lookup(index) {
                let spec = sift_host_derived_ops_prepare(ops, heap, index, base)
                    .cast::<CPreaggIndexSpec>();
                *spec_out = spec.cast();
                if !spec.is_null() && !(*spec).lookup.decl.is_null() {
                    sift_lookup_planner_open(
                        index,
                        (&raw const (*spec).lookup).cast(),
                        true,
                        lp.cast(),
                    );
                    let lp = &*lp;
                    if lp.ready {
                        if !ledger.lookup_certified {
                            dirty.lookup_dirty = true;
                        } else {
                            let mut dlp =
                                <SiftDerivedListPart as sift_pg_base::zero::FromZeros>::new_zeroed(
                                );
                            sift_host_preagg_stamp_part(
                                (&raw const lp.view.header).cast(),
                                index,
                                lp.view.where_str,
                                &ledger.certified_lookup[0],
                                &ledger.certified_lookup[1],
                                &mut dlp,
                            );
                            if !sift_host_preagg_is_parallel_worker() {
                                sift_f2_journal_flush();
                            }
                            if sift_derived_list_mvcc_ok(&dlp, lp.view.snapshot) {
                                sift_derived_list_unlock(&dlp);
                            } else {
                                dirty.lookup_dirty = true;
                            }
                        }
                    } else {
                        dirty.lookup_unknown = true;
                    }
                }
            }
        }
        (*ops).kind
    }
}
#[inline]
pub(crate) unsafe fn sift_host_derived_inspect_close_lplanner(lplanner_buf: *mut CLookupPlanner) {
    unsafe {
        let lp = lplanner_buf;
        if (*lp).ready {
            sift_lookup_planner_close(lp.cast());
        }
    }
}
unsafe fn add_base_parts_leaf(
    base: *mut sift_abi::HostRel,
    plan: &mut *const CPlanSnapshot,
    sealed_only: bool,
    dirty: *mut SiftDerivedDirty,
) {
    unsafe {
        crate::host::sift_plan_ensure_inputs(
            base,
            (&raw mut *plan).cast(),
            sift_f2c_current_mem_ctx().cast(),
            0,
        );
        let pl = &*(*plan);
        let partlists_s = sift_pg_base::guard::opt_slice(pl.partlists, (pl.npartitions) as usize);
        for i in 0..pl.npartitions {
            let list = &partlists_s[i as usize];
            for j in 0..(list.nparts as usize) {
                let p = list.parts.add(j);
                if !sealed_only || (*p).level == 0 {
                    sift_derived_dirty_add_part(dirty, p.cast());
                }
            }
        }
    }
}
pub(crate) unsafe fn sift_host_derived_inspect_dirty_exact(
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
    binding: *const c_void,
    full: &SiftDerivedLedger,
    state: u8,
    spec_in: *const CPreaggIndexSpec,
    lplanner_buf: *mut CLookupPlanner,
    dirty: &mut SiftDerivedDirty,
    is_inc_check: unsafe fn(*const c_void, c_int, u64) -> bool,
) {
    unsafe {
        let ops = sift_derived_ops(index);
        let (mut spec, lp) = (spec_in, lplanner_buf);
        let base_rel = (*binding.cast::<CDerivedBase>()).rel;
        let base_guarded = sift_horizon_read_guard(base_rel);
        let mut plan = sift_plan_cache_get::<CPlanSnapshot>(base_rel, sift_f2c_current_mem_ctx());
        if (*ops).build.is_some() {
            let mut splan = CScopeImpactPlan::default();
            if state == SIFT_DERIVED_READY
                && crate::f2::scope::store::io_api::sift_scope_am_plan_impact(
                    heap,
                    base_rel.cast(),
                    index,
                    (&raw const *full).cast(),
                    plan.cast(),
                    (&raw mut splan).cast(),
                )
            {
                let dirty_ref = &mut *dirty;
                dirty_ref.dirty_parts = i64::from(splan.dirty_parts);
                dirty_ref.dirty_granules = splan.dirty_granules as i64;
                dirty_ref.dirty_rows = splan.dirty_rows as i64;
                dirty_ref.est_rewrite_bytes = splan.est_rewrite_bytes as i64;
                dirty_ref.metadata_only_handoff = splan.metadata_only_handoff;
                dirty_ref.full_rebuild = !splan.can_handoff
                    && splan.total_chunks > 0
                    && splan.dirty_chunks >= splan.total_chunks;
                dirty_ref.pairs_dirty = splan.pairs_dirty;
                dirty_ref.pairs_lock_busy = splan.pairs_lock_busy;
            } else {
                let bver = sift_col_meta_read(base_rel).manifest_version;
                (*dirty).full_rebuild = true;
                if state != SIFT_DERIVED_READY || bver > (*full).header.synced_base_manifest_version
                {
                    add_base_parts_leaf(base_rel.cast(), &mut plan, false, dirty);
                    let dirty_ref = &mut *dirty;
                    if dirty_ref.dirty_parts == 0
                        && bver > (*full).header.synced_base_manifest_version
                    {
                        dirty_ref.dirty_parts = 1;
                        dirty_ref.dirty_granules = 1;
                    }
                }
            }
        } else {
            let mut dplan: CDerivedDirtyPlan = sift_pg_base::zero::FromZeros::new_zeroed();
            let prev = if state == SIFT_DERIVED_READY || state == SIFT_DERIVED_BUILDING {
                full
            } else {
                ptr::null()
            };
            if spec.is_null() && (*ops).kind == SIFT_AM_PREAGG {
                spec = sift_host_derived_ops_prepare(ops, heap, index, binding.cast());
            }
            if !(*lp).ready
                && !spec.is_null()
                && !(*spec).lookup.decl.is_null()
                && state == SIFT_DERIVED_READY
            {
                sift_lookup_planner_open(
                    index,
                    (&raw const (*spec).lookup).cast(),
                    true,
                    lp.cast(),
                );
            }
            let lp_ref = &mut *lp;
            sift_derived_dirty_plan_build(
                heap,
                index,
                binding.cast(),
                ops.cast(),
                spec,
                prev,
                plan.cast(),
                if lp_ref.ready {
                    (&raw mut lp_ref.view)
                } else {
                    ptr::null_mut()
                },
                if lp_ref.ready {
                    lp_ref.verdict
                } else {
                    (*full).verdict
                },
                ptr::null(),
                0,
                state == SIFT_DERIVED_READY,
                true,
                false,
                SiftDerivedResumeCursor::default(),
                0,
                &raw mut dplan,
            );
            let dirty_ref = &mut *dirty;
            dirty_ref.dirty_parts = dplan.dirty_parts as i64;
            dirty_ref.dirty_granules = dplan.candidate_granules as i64;
            dirty_ref.dirty_rows = dplan.dirty_rows as i64;
            dirty_ref.est_rewrite_bytes = dplan.est_rewrite_bytes as i64;
            dirty_ref.lookup_kinds = dplan.lookup_kinds;
            dirty_ref.lookup_dirty_parts = dplan.lookup_dirty_parts as i64;
            dirty_ref.lookup_dirty_granules = dplan.lookup_dirty_granules as i64;
            dirty_ref.full_rebuild = state != SIFT_DERIVED_READY
                || !is_inc_check(dplan.parts.cast(), dplan.nparts, dplan.dirty_parts);
            sift_derived_dirty_plan_free(&raw mut dplan);
            if (*dirty).base_behind && (*dirty).dirty_parts == 0 && (*dirty).dirty_granules == 0 {
                add_base_parts_leaf(base_rel.cast(), &mut plan, true, dirty);
                let dirty_ref = &mut *dirty;
                if dirty_ref.dirty_parts > 0 {
                    dirty_ref.full_rebuild = false;
                }
            }
        }
        let dirty_ref = &mut *dirty;
        dirty_ref.exact = true;
        dirty_ref.dirty_known = true;
        sift_horizon_read_unguard(base_rel, base_guarded);
    }
}
/* ---- 3. Refresh & step direct Rust helpers ---- */
pub(crate) unsafe fn sift_host_derived_read_meta_snap(
    rel: *mut sift_abi::HostRel,
    meta_buf: *mut CColMetaPageData,
    snap: &mut CRefreshMetaSnap,
) {
    unsafe {
        let m = sift_col_meta_read(rel);
        *meta_buf = m;
        *snap = CRefreshMetaSnap {
            compat_flags: m.compat_flags,
            derived_links: m.nderived_links,
            failures_consec: m.failures_consec,
            manifest_version: m.manifest_version,
            shrink_blocked: m.shrink_blocked,
            _pad: [0; 6],
        };
    }
}
pub(crate) unsafe fn sift_host_derived_spec_prepare_lookup(
    ops: *const CDerivedOps,
    spec: *const CPreaggIndexSpec,
    defer_busy: bool,
    build: *mut SiftDerivedBuildPrefix,
    status_out: &mut c_int,
) -> bool {
    unsafe {
        *status_out = SIFT_LOOKUP_OK;
        let pa = &*spec;
        if (*ops).kind != SIFT_AM_PREAGG || pa.lookup.decl.is_null() {
            return false;
        }
        let view = host_alloc_array::<CDerivedListBuildView>(1, false);
        *view = sift_derived_list_prepare_on((&raw const pa.lookup).cast(), defer_busy);
        *status_out = (*view).status;
        if (*view).status != SIFT_LOOKUP_OK {
            sift_derived_list_view_end(view);
            sift_host_free(view);
            return true;
        }
        (*build).lookup_view = view.cast();
        true
    }
}
pub(crate) unsafe fn sift_host_derived_collect_sorted_sources(
    base: *const CDerivedBase,
    ops: *const CDerivedOps,
    spec: *const crate::preagg::api::abi::CPreaggIndexSpec,
    plan: *const sift_abi::handles::Plan,
    budget: u64,
    unchanged: *const c_void,
) -> *mut c_void {
    unsafe {
        let bloom = match (*ops).col_delta_bloom {
            Some(f) => f(spec),
            None => 0,
        };
        sift_derived_sources((*base).rel.cast(), plan.cast(), bloom, budget, unchanged)
    }
}
#[inline]
pub(crate) unsafe fn sift_host_derived_progress_build_parts_begin(
    index: *mut sift_abi::HostRel,
    info: *const sift_abi::PgIndexInfo,
    total_rows: u64,
    n: c_int,
    cand_rows: u64,
) {
    unsafe {
        if !info.is_null() {
            sift_f2_progress_parts(index, total_rows, n);
        } else {
            sift_progress_build_phase(c"scan".as_ptr(), cand_rows);
        }
    }
}
#[inline]
pub(crate) unsafe fn sift_host_derived_progress_build_parts_raw(
    index: *mut sift_abi::HostRel,
    total_rows: u64,
) {
    unsafe { sift_f2_progress_parts(index, total_rows, 0) }
}
#[inline]
pub(crate) unsafe fn sift_host_derived_progress_phase_finish(
    _index: *mut c_void,
    info: *const sift_abi::PgIndexInfo,
) {
    unsafe {
        if info.is_null() {
            sift_progress_build_phase(c"finish".as_ptr(), 0);
        } else {
            sift_f2_progress_phase(SIFT_F2_PHASE_WRITE);
        }
    }
}
pub(crate) unsafe fn sift_host_derived_capture_epochs_pg(
    base_rel: *mut sift_abi::HostRel,
    plan: *const CPlanSnapshot,
    ledger: *mut SiftDerivedLedger,
    epoch_cmp: unsafe extern "C" fn(*const c_void, *const c_void) -> c_int,
) {
    crate::f2::preagg::common::f2c_phase_visit(crate::f2::consts::F2C_PV_CAPTURE_EPOCHS);
    unsafe {
        let ledger = &mut *ledger;
        let pv = crate::f2::preagg::views::PlanSnapshotView::new(&*plan);
        let cap: usize = pv
            .partlists()
            .iter()
            .map(|list| list.nparts.max(0) as usize)
            .sum();
        ledger.validated.part_gen = pv.raw().manifest_version;
        ledger.validated.count = 0;
        ledger.has_dv = false;
        if cap == 0 {
            return;
        }
        ledger.epochs = host_alloc_array::<SiftDerivedEpoch>(cap, false);
        for (pe, list) in pv.partitions().iter().zip(pv.partlists().iter()) {
            let pid = pe.part_id as u32;
            for part in crate::f2::preagg::views::PlanSnapshotView::partlist_parts(list) {
                if part.level > 0 {
                    let p_ptr = core::ptr::from_ref(part);
                    crate::host::sift_dv_refresh_desc(base_rel.cast(), p_ptr.cast_mut().cast());
                    derived_epoch_add(&mut *ledger, pid, p_ptr.cast());
                }
            }
        }
        if ledger.validated.count > 1 {
            qsort(
                ledger.epochs.cast(),
                ledger.validated.count as usize,
                size_of::<SiftDerivedEpoch>(),
                epoch_cmp,
            );
        }
    }
}
pub(super) unsafe fn open_cd_vis(
    base_rel: *mut sift_abi::HostRel,
    bloom: u64,
    vis: *mut c_void,
) -> u64 {
    if bloom == 0 {
        return 0;
    }
    unsafe {
        let snap = sift_vacuum_maint_snap(true);
        if snap.is_null() {
            return 0;
        }
        sift_tbl_f2_vis_begin(vis.cast(), base_rel, snap);
        bloom
    }
}
mod publication;
pub(crate) use publication::*;

sift_pg_base::from_zeros!(CLookupPlanner);
