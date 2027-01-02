use super::api::abi::{CDerivedBase, CDerivedOps, CPreaggIndexSpec};
use super::derived_ledger_api::retain::{derived_epoch_add, sort_epochs};

use super::derived_plan_api::freshness::SourceCheck;
use super::derived_plan_api::planner::{DerivedPlanInputs, DirtyPlan, Purpose};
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
    sift_derived_list_mvcc_ok, sift_derived_list_prepare_on, sift_derived_list_unlock, sift_derived_list_view_end,
    sift_lookup_planner_open,
};
use crate::f2::preagg::part::sift_host_stat_add as sift_stat_add;
use crate::f2::preagg::pdl::derived_am::sift_derived_ops;
use crate::f2::preagg::pdl::derived_run::sift_host_derived_index_has_lookup;
use crate::f2::preagg::pdl::preagg::{sift_host_preagg_is_parallel_worker, sift_preagg_index_granularity};
use crate::f2::scope::store::am_rt::sift_scope_am_release_superseded;
use crate::host::{
    sift_f2_journal_flush, sift_f2_step_budget, sift_fsm_quarantine_backpressure_min, sift_horizon_read_unguard,
    sift_index_quarantined, sift_maint_step_can_write_est, sift_maint_step_watch_rel, sift_mem_budget_bytes,
    sift_progress_begin, sift_progress_build_phase, sift_progress_end_more, sift_tbl_f2_vis_begin,
    sift_vacuum_maint_snap,
};
use crate::preagg::derived::abi::{
    SiftDerivedBuild, SiftDerivedLedger, SiftDerivedPartPlan, SiftDerivedRecord, SiftDerivedSourcePart,
};
use crate::preagg::derived_run::sift_host_derived_ops_prepare;
use crate::preagg::lookup::deps::SiftDerivedListPart;
use crate::preagg::views::PlanSnapshotView;
use crate::shared::{CDerivedListBuildView, LookupView, SiftPartDesc};
use core::ffi::{c_int, c_void};
use core::mem::{offset_of, size_of};
use core::ptr::{self, NonNull};
use sift_f2_derived::status::{SiftDerivedDirty, part_is_incremental};
use sift_host::SiftError;
use sift_pg_base::abi::counted::CountedArray;
use sift_pg_base::pg::{McxtOps, McxtRef, guard};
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
pub(crate) use crate::preagg::lookup::orch::CLookupPlannerFull;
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
/* ---- 1. Public C-ABI derived source helpers ---- */
pub(crate) unsafe fn sift_derived_source_part(
    base: Option<&sift_abi::HostRel>,
    plan: &CPlanSnapshot,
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
                base.map_or(::core::ptr::null_mut(), |r| r.as_ptr()),
                core::ptr::from_ref(entry).cast(),
                core::ptr::from_ref(tv).cast(),
                part.cast(),
                vis.cast(),
                pv.raw().manifest_version,
                att_bloom,
            ) & att_bloom)
                != 0;
        SiftDerivedSourcePart { part: *part, part_id: entry.part_id as u32, patched, reuse: false, unchanged: false }
    }
}
pub(crate) fn sift_derived_track_col_delta(ops: &CDerivedOps) -> bool {
    ops.col_delta_bloom.is_some()
}
pub(crate) fn sift_host_derived_collect_sorted_sources(
    binding: &CDerivedBase,
    att_bloom: u64,
    plan: &CPlanSnapshot,
    budget: u64,
    unchanged: &[u64],
) -> NonNull<sift_abi::handles::SiftBlockSort> {
    unsafe {
        let base = &*binding.rel;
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
        let att_bloom = open_cd_vis(base, att_bloom, vis.as_mut_ptr().cast());
        let pv = crate::f2::preagg::views::PlanSnapshotView::new(plan);
        for i in 0..pv.npartitions() {
            let _ = crate::pg_result_val(Some(base), || {
                pv.visit_parts(base, i, |part| {
                    if part.level > 0 {
                        let mut src = sift_derived_source_part(
                            Some(base),
                            plan,
                            i as c_int,
                            core::ptr::from_ref(part).cast(),
                            att_bloom,
                            vis.as_mut_ptr().cast(),
                        );
                        src.unchanged = unchanged.binary_search(&part.part_gen).is_ok();
                        sift_bsort_put_raw(
                            parts.cast(),
                            part.part_gen,
                            (&raw const src).cast(),
                            size_of::<SiftDerivedSourcePart>() as u32,
                        );
                    }
                    core::ops::ControlFlow::Continue::<()>(())
                })
            });
        }
        sift_bsort_finish(parts.cast());
        NonNull::new_unchecked(parts.cast())
    }
}
/* ---- 2. Plan & inspect helpers ---- */
/// The parts of a base that a derived index is made from. `plan` is then complete.
unsafe fn base_sources(
    base: &sift_abi::HostRel,
    plan: &mut *const CPlanSnapshot,
    bloom: u64,
) -> Result<Vec<SiftDerivedSourcePart>, SiftError> {
    let mut sources = Vec::new();
    // SAFETY: the caller has the base open, and `plan` is its snapshot.
    guard(|| unsafe {
        crate::host::sift_plan_ensure_hydrated(base.as_ptr(), (&raw mut *plan).cast(), sift_f2c_current_mem_ctx());
        let mut vis = [0u64; 73];
        let vis = vis.as_mut_ptr().cast();
        let bloom = open_cd_vis(base, bloom, vis);
        let pv = PlanSnapshotView::new(&**plan);
        for at in 0..pv.npartitions() {
            let _ = pv.visit_parts(&*base.as_ptr(), at, |part| {
                if part.level > 0 {
                    let part = ptr::from_ref(part).cast();
                    sources.push(sift_derived_source_part(
                        Some(base),
                        &*((*plan).cast()),
                        at as c_int,
                        part,
                        bloom,
                        vis,
                    ));
                }
                core::ops::ControlFlow::Continue::<()>(())
            })?;
        }
        Ok::<_, SiftError>(())
    })??;
    Ok(sources)
}
pub(crate) fn sift_host_derived_scope_pairs_changed(index: &sift_abi::HostRel, scope_root: &SiftDerivedRecord) -> bool {
    unsafe {
        let mut one = SiftDerivedLedger::default();
        let root = core::slice::from_ref(&*scope_root);
        one.records = crate::pg_result_val(Some(index), || {
            sift_pg_base::abi::counted::BorrowedCountedArray::from_slice(root).map(|array| array.into_raw())
        });
        one.n = 1;
        crate::f2::scope::store::am_rt::sift_scope_am_pairs_changed_nowait(index, &one)
    }
}
pub(crate) unsafe fn sift_host_derived_inspect_check_dirty(
    heap: &sift_abi::HostRel,
    index: &sift_abi::HostRel,
    base: *const u8,
    ledger: &SiftDerivedLedger,
    scope_root: Option<&SiftDerivedRecord>,
    state: u8,
    dirty: &mut SiftDerivedDirty,
    lp: &mut CLookupPlannerFull,
    spec_out: &mut *const c_void,
) -> c_int {
    unsafe {
        let ops = sift_derived_ops(Some(index));
        *spec_out = ptr::null();
        if state == SIFT_DERIVED_READY {
            if ops.kind == SIFT_AM_SCOPE {
                if let Some(root) = scope_root.filter(|r| r.link.derived_gen != 0) {
                    dirty.pairs_dirty = sift_host_derived_scope_pairs_changed(index, root);
                }
            } else if ops.kind == SIFT_AM_PREAGG && sift_host_derived_index_has_lookup(Some(index)) {
                let spec = sift_host_derived_ops_prepare(ops, heap, index, base).cast::<CPreaggIndexSpec>();
                *spec_out = spec.cast();
                if !spec.is_null() && !(*spec).lookup.decl.is_null() {
                    sift_lookup_planner_open(index, &(*spec).lookup, lp);
                    let lp = &*lp;
                    if lp.ready {
                        if !ledger.lookup_certified {
                            dirty.lookup_dirty = true;
                        } else {
                            let dlp = SiftDerivedListPart::stamped(
                                index,
                                &lp.view.header,
                                (!lp.view.where_str.is_null()).then(|| core::ffi::CStr::from_ptr(lp.view.where_str)),
                                Some(&ledger.certified_lookup),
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
        ops.kind
    }
}
unsafe fn add_base_parts_leaf(
    base: &sift_abi::HostRel,
    plan: &mut *const CPlanSnapshot,
    sealed_only: bool,
    dirty: &mut SiftDerivedDirty,
) {
    unsafe {
        crate::host::sift_plan_ensure_inputs(
            &*base.as_ptr(),
            &mut *(&raw mut *plan).cast(),
            <sift_pg_base::pg::McxtRef<'_> as sift_pg_base::pg::McxtOps>::from_raw(sift_f2c_current_mem_ctx().cast()),
            0,
        );
        let pl = &*(*plan);
        for i in 0..pl.npartitions() {
            let _ = crate::pg_result_val(Some(base), || {
                pl.visit_parts(&*base.as_ptr(), i, |p| {
                    if !sealed_only || p.level == 0 {
                        (*dirty).add_part(p.ngranules, p.nrows, p.nbytes);
                    }
                    core::ops::ControlFlow::Continue::<()>(())
                })
            });
        }
    }
}
fn plan_is_incremental(parts: &[SiftDerivedPartPlan], dirty_parts: u64) -> bool {
    (!parts.is_empty() && dirty_parts < parts.len() as u64)
        || parts.iter().any(|p| part_is_incremental(p.reuse, p.has_lineage, p.ngranules, p.dirty_granules))
}
pub(crate) fn sift_host_derived_inspect_dirty_exact(
    heap: &sift_abi::HostRel,
    index: &sift_abi::HostRel,
    binding: &CDerivedBase,
    full: &SiftDerivedLedger,
    state: u8,
    spec_in: Option<&CPreaggIndexSpec>,
    lp: &mut CLookupPlannerFull,
    dirty: &mut SiftDerivedDirty,
) {
    unsafe {
        let ops = sift_derived_ops(Some(index));
        let mut spec: *const CPreaggIndexSpec = spec_in.map_or(ptr::null(), ptr::from_ref);
        let base_rel = binding.rel;
        let base_guarded = sift_horizon_read_guard(base_rel);
        let mut plan = sift_plan_cache_get::<CPlanSnapshot>(base_rel, sift_f2c_current_mem_ctx());
        if ops.build.is_some() {
            let mut splan = CScopeImpactPlan::default();
            if state == SIFT_DERIVED_READY
                && crate::f2::scope::store::io_api::sift_scope_am_plan_impact(
                    heap,
                    &*base_rel.cast::<sift_abi::HostRel>(),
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
                dirty_ref.full_rebuild =
                    !splan.can_handoff && splan.total_chunks > 0 && splan.dirty_chunks >= splan.total_chunks;
                dirty_ref.pairs_dirty = splan.pairs_dirty;
                dirty_ref.pairs_lock_busy = splan.pairs_lock_busy;
            } else {
                let bver = sift_col_meta_read(base_rel).manifest_version;
                (*dirty).full_rebuild = true;
                if state != SIFT_DERIVED_READY || bver > (*full).header.synced_base_manifest_version {
                    add_base_parts_leaf(
                        sift_pg_base::pg::held(base_rel.cast::<sift_abi::HostRel>()),
                        &mut plan,
                        false,
                        dirty,
                    );
                    let dirty_ref = &mut *dirty;
                    if dirty_ref.dirty_parts == 0 && bver > (*full).header.synced_base_manifest_version {
                        dirty_ref.dirty_parts = 1;
                        dirty_ref.dirty_granules = 1;
                    }
                }
            }
        } else {
            if spec.is_null() && ops.kind == SIFT_AM_PREAGG {
                spec = sift_host_derived_ops_prepare(ops, heap, index, ptr::from_ref(binding).cast());
            }
            if !(*lp).ready && !spec.is_null() && !(*spec).lookup.decl.is_null() && state == SIFT_DERIVED_READY {
                sift_lookup_planner_open(index, &(*spec).lookup, lp);
            }
            let lp_ref = &mut *lp;
            let base = binding;
            let known = state == SIFT_DERIVED_READY || state == SIFT_DERIVED_BUILDING;
            let inputs = DerivedPlanInputs {
                heap: heap.as_ptr(),
                index: &*index.as_ptr(),
                base,
                ops: &*ops,
                spec: if ops.kind == SIFT_AM_PREAGG { spec.as_ref() } else { None },
                previous: known.then_some(full),
                snapshot: plan.as_ref(),
                lookup: lp_ref.ready.then(|| LookupView::new(NonNull::from_mut(&mut lp_ref.view))),
                verdict: if lp_ref.ready { lp_ref.verdict } else { full.verdict },
            };
            let dplan = crate::pg_result_val(Some(index), || {
                let sources = base_sources(
                    sift_pg_base::pg::held(base_rel),
                    &mut plan,
                    inputs.spec.map_or(0, |spec| spec.att_bloom),
                )?;
                let ready = state == SIFT_DERIVED_READY;
                DirtyPlan::build(
                    DerivedPlanInputs { snapshot: plan.as_ref(), ..inputs },
                    &sources,
                    Purpose::Health { ready },
                )
            });
            let (dirty_ref, totals) = (&mut *dirty, &dplan.totals);
            dirty_ref.dirty_parts = totals.dirty_parts as i64;
            dirty_ref.dirty_granules = totals.candidate_granules as i64;
            dirty_ref.dirty_rows = totals.dirty_rows as i64;
            dirty_ref.est_rewrite_bytes = totals.est_rewrite_bytes as i64;
            dirty_ref.lookup_kinds = totals.lookup_kinds;
            dirty_ref.lookup_dirty_parts = totals.lookup_dirty_parts as i64;
            dirty_ref.lookup_dirty_granules = totals.lookup_dirty_granules as i64;
            dirty_ref.full_rebuild =
                state != SIFT_DERIVED_READY || !plan_is_incremental(dplan.parts, totals.dirty_parts);
            dplan.free();
            if (*dirty).base_behind && (*dirty).dirty_parts == 0 && (*dirty).dirty_granules == 0 {
                add_base_parts_leaf(
                    sift_pg_base::pg::held(base_rel.cast::<sift_abi::HostRel>()),
                    &mut plan,
                    true,
                    dirty,
                );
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
pub(crate) unsafe fn sift_host_derived_spec_prepare_lookup(
    ops: &CDerivedOps,
    spec: *const CPreaggIndexSpec,
    defer_busy: bool,
    build: *mut SiftDerivedBuild<'_>,
    status_out: &mut c_int,
) -> bool {
    unsafe {
        *status_out = SIFT_LOOKUP_OK;
        let pa = &*spec;
        if ops.kind != SIFT_AM_PREAGG || pa.lookup.decl.is_null() {
            return false;
        }
        let view = host_alloc_array::<CDerivedListBuildView>(1, false);
        *view = sift_derived_list_prepare_on(&*((&raw const pa.lookup).cast()), defer_busy);
        *status_out = (*view).status;
        if (*view).status != SIFT_LOOKUP_OK {
            sift_derived_list_view_end(view);
            sift_host_free(view);
            return true;
        }
        (*build).lookup_view = NonNull::new(view).map(|view| LookupView::new(view));
        true
    }
}
#[inline]
pub(crate) fn sift_host_derived_progress_build_parts_begin(
    index: &sift_abi::HostRel,
    info: Option<&sift_abi::PgIndexInfo>,
    total_rows: u64,
    n: c_int,
    cand_rows: u64,
) {
    unsafe {
        if info.is_some() {
            sift_f2_progress_parts(&*index.as_ptr(), total_rows, n);
        } else {
            sift_progress_build_phase(c"scan".as_ptr(), cand_rows);
        }
    }
}
#[inline]
pub(crate) fn sift_host_derived_progress_build_parts_raw(index: &sift_abi::HostRel, total_rows: u64) {
    unsafe { sift_f2_progress_parts(&*index.as_ptr(), total_rows, 0) }
}
#[inline]
pub(crate) fn sift_host_derived_progress_phase_finish(info: Option<&sift_abi::PgIndexInfo>) {
    unsafe {
        if info.is_none() {
            sift_progress_build_phase(c"finish".as_ptr(), 0);
        } else {
            sift_f2_progress_phase(SIFT_F2_PHASE_WRITE);
        }
    }
}
pub(crate) fn sift_host_derived_capture_epochs_pg(
    base_rel: &sift_abi::HostRel,
    plan: &CPlanSnapshot,
    ledger: &mut SiftDerivedLedger,
) {
    crate::f2::preagg::common::f2c_phase_visit(crate::f2::consts::F2C_PV_CAPTURE_EPOCHS);
    unsafe {
        let pv = crate::f2::preagg::views::PlanSnapshotView::new(&*plan);
        ledger.validated.version = pv.raw().manifest_version;
        ledger.validated.count = 0;
        ledger.has_dv = false;
        ledger.epochs = CountedArray::default();
        let cx = McxtRef::from_raw(ptr::null_mut());
        for (i, pe) in pv.partitions().iter().enumerate() {
            let pid = pe.part_id as u32;
            let _ = crate::pg_result_val(Some(base_rel), || {
                pv.visit_parts(base_rel, i, |part| {
                    if part.level > 0 {
                        let mut desc = *part;
                        let p_ptr = core::ptr::from_mut(&mut desc);
                        crate::host::sift_dv_refresh_desc(base_rel, &mut *p_ptr.cast());
                        crate::pg_result(base_rel.as_ptr(), || derived_epoch_add(ledger, cx, pid, &*p_ptr.cast()));
                    }
                    core::ops::ControlFlow::Continue::<()>(())
                })
            });
        }
        sort_epochs(ledger);
    }
}
pub(super) unsafe fn open_cd_vis(base_rel: &sift_abi::HostRel, bloom: u64, vis: *mut c_void) -> u64 {
    if bloom == 0 {
        return 0;
    }
    unsafe {
        let snap = sift_vacuum_maint_snap(true);
        if snap.is_null() {
            return 0;
        }
        sift_tbl_f2_vis_begin(vis.cast(), base_rel.as_ptr(), snap);
        bloom
    }
}
mod publication;
pub(crate) use publication::*;
