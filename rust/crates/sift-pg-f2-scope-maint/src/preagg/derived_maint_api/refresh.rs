pub(crate) use crate::f2::preagg::api::am::sift_f2c_current_mem_ctx;
use crate::f2::preagg::common::host_alloc_array;
use crate::f2::preagg::derived_host_plan::CPlanSnapshot;
pub(crate) use crate::f2::preagg::pdl::derived_am::sift_derived_ops;
pub(crate) use crate::f2::preagg::pdl::derived_par::{
    BuildEnv, sift_derived_parallel_build, sift_derived_refresh_max_workers, sift_derived_schedule,
};
pub(crate) use crate::f2::preagg::pdl::derived_run::sift_host_derived_check_interrupts;
pub(crate) use crate::host::{
    sift_fsm_reclaim_maintenance, sift_maint_step_active, sift_maint_step_cap_yield, sift_maint_step_lock_waiter,
};
use sift_pg_base::guard::opt_slice;
#[inline]
pub(crate) fn sift_maint_stage(phase: c_int, done: u64, total: u64) {
    crate::host::sift_maint_stage(phase as _, done, total)
}
#[inline]
pub(crate) fn sift_maint_set_phase(phase: c_int) {
    crate::host::sift_maint_set_phase(phase as _)
}
use super::super::derived_ledger_api::carry::{SourceRefresh, SourceStart, is_global_member, source_record};
use super::super::derived_ledger_api::derived_epoch_of;
use super::super::derived_ledger_api::dir::derived_epochs_current;
use super::super::derived_plan_api::freshness::derived_epochs_sufficient;
use super::super::derived_plan_api::par_refresh::{derived_parallel_refresh, derived_report_telemetry};
use super::super::derived_plan_api::planner::{DerivedPlanInputs, DirtyPlan, Purpose};
pub(super) use crate::f2::consts::SIFT_MSTEP_BUSY;
pub(super) use crate::f2::preagg::common::{
    SIFT_AM_PREAGG, SIFT_AM_PROJ, SIFT_AM_SCOPE, SIFT_DDEFER_BUDGET, SIFT_DERIVED_BUILDING, SIFT_DERIVED_DETACHED,
    SIFT_DERIVED_DIAG_HAS_DIRTY, SIFT_DERIVED_GRANULE_LINKS, SIFT_DERIVED_READY, SIFT_DREBUILD_LINEAGE,
    SIFT_MSTEP_DEFERRED, SIFT_MSTEP_DONE, SIFT_MSTEP_MORE,
};
pub(super) use crate::f2::preagg::derived_host_plan::{
    plan_col_delta_parts, sift_host_derived_capture_epochs_pg, sift_host_derived_collect_sorted_sources,
    sift_host_derived_l1_parts_current_pg, sift_host_derived_progress_build_parts_begin,
    sift_host_derived_progress_phase_finish, sift_host_derived_spec_prepare_lookup,
};
#[cfg(feature = "testing")]
pub(super) use crate::f2::preagg::derived_run::sift_host_derived_set_build_parts_test;
pub(super) use crate::f2::preagg::derived_run::{
    sift_host_derived_base_rel, sift_host_derived_maint_skip_snapshot, sift_host_derived_ops_build_or_merge_one,
    sift_host_derived_ops_finish, sift_host_derived_ops_has_finish, sift_host_derived_ops_has_merge,
    sift_host_derived_ops_kind, sift_host_derived_ops_parallel_ok, sift_host_derived_ops_prepare,
    sift_host_derived_progress_part_done, sift_host_derived_progress_subphase,
};
pub(super) use crate::f2::preagg::derived_run::{
    sift_host_derived_spec_is_global, sift_host_derived_step_budget_spent, sift_host_derived_trim_part_scratch,
    sift_host_derived_vac_pace_pay,
};
pub(super) use crate::f2::preagg::lookup::orch::sift_derived_list_view_end;
use crate::host::host_alloc_bytes;
use crate::preagg::derived::abi::{
    SiftDerivedBuild, SiftDerivedLedger, SiftDerivedResumeCursor, SiftDerivedSourcePart,
};
use crate::preagg::derived::epochs::SiftDerivedEpoch;
use crate::preagg::derived::ledger::ledger_facts;
use crate::shared::LookupView;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::AtomicBool;
use sift_f2_derived::dir_codec::{
    ComputeRefreshResumeArgs, compute_refresh_resume, compute_unchanged_source_gens, range_has_dirty,
};
use sift_f2_derived::orchestrate::{parallel_admission, refresh_trigger};
use sift_f2_derived::parallel::PartDisp;
use sift_f2_derived::refresh::serial::SerialRefresh;
use sift_pg_base::abi::counted::CountedArray;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::{McxtOps, McxtRef};
pub(super) const SIFT_PHASE_PLAN: c_int = 13;
pub(super) use crate::f2::consts::SIFT_PHASE_PREAGG;
pub(super) const SIFT_PHASE_PROJ_REFRESH: c_int = 9;
pub(super) use crate::f2::consts::SCOPE_REFRESH_PHASE;
pub(super) const SIFT_PHASE_FINISH: c_int = 14;
pub(super) const SIFT_PHASE_PUBLISH: c_int = 15;
pub(super) use crate::f2::preagg::common::{SIFT_LOOKUP_BUSY, SIFT_LOOKUP_SNAPSHOT};
pub(super) static LAST_REFRESH_PAYLOAD_UNCHANGED: AtomicBool = AtomicBool::new(false);
pub(super) use crate::f2::preagg::api::delta_merge::sift_mem_allocset_create;
pub(super) use crate::f2::preagg::common::{MemoryContextDelete, MemoryContextReset};
use sift_maint::step_policy::derived_step_amortized;
use sift_pg_core::sys::runtime::spool::RecordSpool;
use sift_pg_f2_storage::host::SiftDerivedOutput;

pub(super) unsafe fn build_parts_cb<'a>(
    heap: &sift_abi::HostRel,
    index: &sift_abi::HostRel,
    base: *const c_void,
    previous: Option<&'a SiftDerivedLedger>,
    plan: *const sift_pg_sys::pg::Plan,
    build: *mut SiftDerivedBuild<'a>,
    info: *const c_void,
    cap: u64,
    building: bool,
) -> c_int {
    crate::f2::preagg::common::f2c_phase_visit(crate::f2::consts::F2C_PV_BUILD_PARTS);
    unsafe {
        let ops = sift_derived_ops(Some(index));
        let spec = sift_host_derived_ops_prepare(ops, heap, index, base.cast());
        if spec.is_null() {
            (*build).ledger.header.derived_state = SIFT_DERIVED_DETACHED;
            return SIFT_MSTEP_DONE;
        }
        (*build).previous = previous;
        (*build).plan = plan.cast::<CPlanSnapshot>().as_ref();
        let mut lstatus: c_int = 0;
        if sift_host_derived_spec_prepare_lookup(ops, spec, info.is_null(), build, &mut lstatus) {
            if lstatus == SIFT_LOOKUP_BUSY {
                return SIFT_MSTEP_BUSY;
            }
            if lstatus == SIFT_LOOKUP_SNAPSHOT {
                sift_host_derived_maint_skip_snapshot();
                return SIFT_MSTEP_DEFERRED;
            }
        }
        sift_host_derived_progress_subphase(c"source_collect");
        let build_ref = &mut *build;
        let sorted = sift_host_derived_collect_sorted_sources(
            base.cast(),
            ops,
            spec,
            plan,
            build_ref.budget,
            &build_ref.unchanged,
        );
        if info.is_null() {
            sift_maint_set_phase(SIFT_PHASE_PLAN);
        }
        sift_host_derived_progress_subphase(c"dirty_plan");
        let mut cursor = previous.map_or_else(SiftDerivedResumeCursor::default, |p| p.resume);
        let kind = sift_host_derived_ops_kind(ops);
        let inputs = DerivedPlanInputs {
            heap: heap.as_ptr(),
            index: &*index.as_ptr(),
            base: &*base.cast(),
            ops,
            spec: if kind == SIFT_AM_PREAGG { spec.as_ref() } else { None },
            previous,
            snapshot: plan.cast::<CPlanSnapshot>().as_ref(),
            lookup: build_ref.lookup_view,
            verdict: previous.map_or(ptr::null_mut(), |ledger| ledger.verdict),
        };
        let purpose = Purpose::Refresh { cursor, scan_cap: if info.is_null() { cap } else { 0 } };
        let dplan = crate::pg_result_val(Some(index), || DirtyPlan::from_sorted(inputs, sorted.cast(), purpose));
        let n = dplan.parts.len() as c_int;
        cursor = dplan.cursor;
        build_ref.trigger = refresh_trigger(build_ref.trigger, dplan.totals.rebuild_reasons);
        build_ref.scan_cap = cap;
        build_ref.scanned_bytes = 0;
        build_ref.report_progress = info.is_null();
        sift_host_derived_progress_build_parts_begin(
            index,
            info.cast(),
            dplan.totals.total_rows,
            n,
            dplan.totals.candidate_rows,
        );
        let par_allowed = sift_host_derived_ops_parallel_ok(ops, spec);
        let mut parts: *mut SiftDerivedSourcePart = ptr::null_mut();
        let mut parallel_n: c_int = 0;
        if (!info.is_null() || (building && previous.is_none_or(|p| p.n == 0)))
            && n > 0
            && par_allowed
            && (n as u64) <= build_ref.budget / 8 / (size_of::<SiftDerivedSourcePart>() as u64)
        {
            let par_w = if info.is_null() { sift_derived_refresh_max_workers(heap, index) } else { 0 };
            parts = host_alloc_array::<SiftDerivedSourcePart>(n as usize, false);
            for (at, part) in dplan.parts.iter().enumerate() {
                parts.add(at).write(part.source);
            }
            let sizes = dplan.parts.iter().map(|p| p.source.part.nbytes);
            parallel_n = parallel_admission(sizes, !info.is_null(), cap, par_w);
        }
        let phase = if kind == SIFT_AM_PROJ { SIFT_PHASE_PROJ_REFRESH } else { SIFT_PHASE_PREAGG };
        let mut step = SerialRefresh::default();
        let ready = !step.stop_for_waiter(sift_maint_step_lock_waiter())
            && step.enter_part(false, || sift_maint_step_cap_yield());
        let par_ok = ready && par_allowed;
        if let Some(previous) = previous.filter(|p| p.n > 0)
            && !(dplan.totals.dirty_parts > 0
                && dplan.totals.rebuild_reasons == SIFT_DREBUILD_LINEAGE
                && n == previous.n)
        {
            sift_fsm_reclaim_maintenance(&*index.as_ptr());
        }
        let mut next_cursor = SiftDerivedResumeCursor::default();
        let mut pos = 0;
        let mut last_prev_gen = 0u64;
        if par_ok && parallel_n > 0 && {
            if info.is_null() {
                sift_maint_stage(phase, 0, n as u64);
            }
            let env =
                BuildEnv { heap: heap.as_ptr(), index: index.as_ptr(), base: base.cast(), spec, build: build.cast() };
            sift_derived_parallel_build(env, info.cast(), opt_slice(parts, parallel_n as usize))
        } {
            step.stop_for_waiter(sift_maint_step_lock_waiter());
            let build_ref = &mut *build;
            build_ref.rebuilt_batches += parallel_n as u64;
            build_ref.written_bytes += build_ref.source_written_bytes;
            build_ref.source_written_bytes = 0;
            if info.is_null() && !step.busy {
                sift_maint_stage(phase, parallel_n as u64, n as u64);
            }
            step.run.more = parallel_n < n;
            step.run.remaining_after = parallel_n < n;
            step.run.did_work = true;
            if step.run.more {
                step.defer_reasons |= SIFT_DDEFER_BUDGET;
                if info.is_null() {
                    next_cursor.src_gen = (*parts.add((parallel_n - 1) as usize)).part.part_gen;
                }
            }
        } else if par_ok
            && info.is_null()
            && let Some(previous) = previous.filter(|p| p.n > 0)
            && dplan.totals.dirty_parts > 0
            && (n as u64) <= (*build).budget / 8 / (size_of::<SiftDerivedSourcePart>() as u64)
            && derived_parallel_refresh(
                heap,
                index,
                base.cast(),
                previous,
                spec,
                &dplan,
                cap,
                building,
                phase,
                build,
                &mut step.run.more,
                &mut next_cursor,
                &mut step.run.did_work,
                &mut step.defer_reasons,
            )
        {
            step.stop_for_waiter(sift_maint_step_lock_waiter());
            step.run.remaining_after |= step.run.more;
        } else if !step.busy {
            let build_ref = &mut *build;
            let by_granule = build_ref.ledger.header.link_mode == SIFT_DERIVED_GRANULE_LINKS;
            if info.is_null() && dplan.totals.dirty_parts > 0 {
                sift_maint_stage(phase, 0, dplan.totals.dirty_parts);
            }
            let records = crate::pg_result_val(Some(index), || RecordSpool::begin((build_ref.budget / 8) as usize));
            build_ref.ledger.output = SiftDerivedOutput { records: Some(records), open: true, ..Default::default() };
            build_ref.checked_missing_prev = true;
            build_ref.settled =
                host_alloc_bytes((n.max(1) as usize) * size_of::<SiftDerivedEpoch>(), false).cast::<SiftDerivedEpoch>();
            let part_cx = sift_mem_allocset_create(sift_f2c_current_mem_ctx(), c"sift derived base part".as_ptr());
            let mut sources = SourceRefresh {
                previous,
                preagg: kind == SIFT_AM_PREAGG,
                by_granule,
                merges: sift_host_derived_ops_has_merge(ops),
                pending: None,
            };
            let prev_records = previous.map_or(0, |p| p.n.max(0) as u64);
            for pp in dplan.parts.iter() {
                let s = &pp.source;
                let build_ref = &mut *build;
                let old = crate::pg_result_val(Some(index), || match sources.previous {
                    Some(previous) => {
                        let missing = &mut build_ref.has_missing_prev;
                        source_record(previous, s.part.part_gen, &mut pos, &mut last_prev_gen, missing)
                    }
                    None => Ok(None),
                });
                let old = old.as_ref();
                sift_host_derived_check_interrupts();
                if step.stop_for_waiter(sift_maint_step_lock_waiter()) {
                    break;
                }
                let worked_enough = |parts_done, build: &SiftDerivedBuild<'_>| {
                    derived_step_amortized(prev_records, parts_done, build.scanned_bytes, build.written_bytes, cap)
                };
                let enough = worked_enough(step.parts_done, build_ref);
                if !step.enter_part(enough, || sift_maint_step_cap_yield()) {
                    break;
                }
                let disp = step.place(pp.flags(), || (*build).budget_hit());
                if !matches!(disp, PartDisp::Lineage | PartDisp::Rebuild) {
                    crate::pg_result(index.as_ptr(), || sources.carry(disp, s, old, Some(&mut pos), &mut *build));
                } else {
                    (*build).global_member_invalidated |= is_global_member(old);
                    let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(part_cx.cast());
                    let mut prefix_stale = false;
                    if cursor.src_gen == s.part.part_gen
                        && cursor.granule > 0
                        && by_granule
                        && old.is_some()
                        && let Some(stale) = crate::pg_result_val(Some(index), || {
                            sources.carry_prefix(index, ops, s, cursor.granule, &mut *build)
                        })
                    {
                        (*build).resume_granule = cursor.granule;
                        prefix_stale = match pp.dirty_words() {
                            Some(dirty) => range_has_dirty(Some(dirty), 0, cursor.granule),
                            None => stale,
                        };
                    }
                    let start = SourceStart::of(&*build);
                    let merged = sift_host_derived_ops_build_or_merge_one(
                        ops,
                        heap,
                        index,
                        base.cast(),
                        spec,
                        s,
                        previous,
                        build,
                        pp.dirty,
                        building,
                    );
                    drop(_mcxt);
                    MemoryContextReset(part_cx.cast());
                    sift_host_derived_trim_part_scratch();
                    if step.stop_for_waiter(sift_maint_step_lock_waiter()) {
                        (*build).yielded = false;
                        break;
                    }
                    let whole = !(*build).yielded && !prefix_stale;
                    let end = crate::pg_result_val(Some(index), || sources.finish(s, old, start, merged, &mut *build));
                    next_cursor = end.cursor;
                    step.built(end.yielded, end.more || prefix_stale);
                    if whole {
                        let idx = (*build).nsettled as usize;
                        (*build).nsettled += 1;
                        (*build).settled.add(idx).write(derived_epoch_of(s.part_id, &s.part));
                    }
                    if info.is_null() && dplan.totals.dirty_parts > 0 {
                        sift_maint_stage(phase, step.parts_done, dplan.totals.dirty_parts);
                    }
                    if info.is_null() {
                        start.report_rows(&mut *build);
                    }
                    if !building {
                        sift_host_derived_vac_pace_pay();
                    }
                    if step.stop_for_waiter(sift_maint_step_lock_waiter()) {
                        break;
                    }
                    let enough = worked_enough(step.parts_done, &*build);
                    step.leave_part(enough, || sift_maint_step_cap_yield());
                }
                if !info.is_null() {
                    sift_host_derived_progress_part_done(index.as_ptr(), s.part.nrows);
                }
            }
            MemoryContextDelete(part_cx.cast());
            let base_rel = sift_host_derived_base_rel(base.cast()).cast();
            crate::pg_result(base_rel, || sources.end(base_rel, step.busy, &mut *build));
        }
        let found = compute_refresh_resume(ComputeRefreshResumeArgs {
            more: step.run.more,
            did_work: step.run.did_work,
            plan_budget_deferred: dplan.totals.budget_deferred,
            last_planned_gen: dplan.totals.last_planned_gen,
            target_gen: dplan.target_gen,
            prev_cursor: cursor,
            next_cursor,
            remaining_after: step.run.remaining_after,
            candidate_granules: dplan.totals.candidate_granules,
            granules_read: (*build).granules_read,
        });
        let ledger = &mut (*build).ledger;
        ledger.resume = found.resume;
        ledger.diag_dirty_granules = found.diag_dirty_granules;
        ledger.diag_flags &= !SIFT_DERIVED_DIAG_HAS_DIRTY;
        if found.diag_has_dirty {
            ledger.diag_flags |= SIFT_DERIVED_DIAG_HAS_DIRTY;
        }
        if info.is_null() && !step.busy {
            derived_report_telemetry(Some(&dplan.totals), build.as_ref(), step.defer_reasons);
        }
        dplan.free();
        sift_pg_base::guard::free_opt(parts);
        let build_ref = &mut *build;
        if step.busy {
            sift_derived_list_view_end(LookupView::raw(build_ref.lookup_view.take()));
            return SIFT_MSTEP_BUSY;
        }
        if info.is_null() {
            sift_maint_set_phase(SIFT_PHASE_FINISH);
        }
        sift_host_derived_progress_phase_finish(index.as_ptr().cast(), info.cast());
        if let Some(previous) = previous.filter(|_| (*build).checked_missing_prev) {
            crate::pg_result(index.as_ptr(), || (*build).note_missing_sources(previous, pos, last_prev_gen));
        }
        (*build).partial_step = step.run.more;
        if sift_f2_derived::orchestrate::should_run_ops_finish(
            sift_host_derived_ops_has_finish(ops),
            step.run.more,
            building,
            sift_host_derived_spec_is_global(ops, &*spec),
        ) {
            sift_host_derived_ops_finish(ops, index, spec, previous, build.cast());
        }
        let build_ref = &mut *build;
        let lookup = build_ref.lookup_view.take();
        let stamps = lookup.and_then(|view| {
            if step.run.more {
                previous.filter(|p| p.lookup_certified).map(|p| p.certified_lookup)
            } else {
                Some(view.stamps())
            }
        });
        if let Some(stamps) = stamps {
            build_ref.ledger.certified_lookup = stamps;
            build_ref.ledger.lookup_certified = true;
        }
        sift_derived_list_view_end(LookupView::raw(lookup));
        #[cfg(feature = "testing")]
        if !info.is_null() {
            sift_host_derived_set_build_parts_test(n, build.cast());
        }
        if step.run.more { SIFT_MSTEP_MORE } else { SIFT_MSTEP_DONE }
    }
}
pub(super) unsafe fn checked_epochs_cb(
    index: Option<&sift_abi::HostRel>,
    base_rel: &sift_abi::HostRel,
    ops: &crate::preagg::api::abi::CDerivedOps,
    plan: *const sift_pg_sys::pg::Plan,
    previous: &SiftDerivedLedger,
    nlinks: u32,
    check: &mut SiftDerivedLedger,
) -> bool {
    unsafe {
        if !ledger_facts(previous).epochs_checkable(nlinks) {
            return false;
        }
        let cd = plan_col_delta_parts(ops, plan.cast());
        sift_pg_base::guard::free_opt(cd.parts);
        if cd.ncd > 0 {
            return false;
        }
        sift_host_derived_capture_epochs_pg(base_rel.as_ptr(), plan.cast(), check);
        if ledger_facts(previous).epochs_at(check.validated.version) {
            return true;
        }
        derived_epochs_current(index.map_or(::core::ptr::null_mut(), |r| r.as_ptr()), previous, check)
    }
}
pub(super) unsafe fn unchanged_sources_cb(
    index: &sift_abi::HostRel,
    ops: &crate::preagg::api::abi::CDerivedOps,
    plan: *const sift_pg_sys::pg::Plan,
    previous: &SiftDerivedLedger,
    fresh: &SiftDerivedLedger,
) -> CountedArray<u64> {
    crate::f2::preagg::common::f2c_phase_visit(crate::f2::consts::F2C_PV_UNCHANGED_SOURCES);
    unsafe {
        if !ledger_facts(previous).can_skip_unchanged()
            || previous.epochs.is_empty()
            || fresh.epochs.is_empty()
            || !derived_epochs_sufficient(Some(index), ops, ptr::null(), previous)
        {
            return CountedArray::default();
        }
        let cd = plan_col_delta_parts(ops, plan.cast());
        let (nparts, cd_parts, ncd) = (cd.nparts, cd.parts, cd.ncd);
        if nparts < 0 {
            sift_pg_base::guard::free_opt(cd_parts);
            return CountedArray::default();
        }
        let kept = pg_global::result_out(CountedArray::default(), |kept| {
            let col_delta = opt_slice(cd_parts, ncd.max(0) as usize);
            let mut gens = compute_unchanged_source_gens(&previous.epochs, &fresh.epochs, col_delta);
            gens.sort_unstable();
            *kept = CountedArray::copy_in(McxtRef::from_raw(ptr::null_mut()), &gens)?;
            Ok(())
        });
        sift_pg_base::guard::free_opt(cd_parts);
        kept
    }
}
pub(super) unsafe fn l1_parts_current_cb(
    heap: &sift_abi::HostRel,
    index: &sift_abi::HostRel,
    base: *const c_void,
    ops: &crate::preagg::api::abi::CDerivedOps,
    ledger: &SiftDerivedLedger,
    plan: *const sift_pg_sys::pg::Plan,
    sync_stamps: bool,
    unchanged: &[u64],
) -> bool {
    unsafe {
        if ledger.header.derived_state != SIFT_DERIVED_READY {
            return false;
        }
        let prev_gens = crate::pg_result_val(Some(index), || ledger.source_count());
        sift_host_derived_l1_parts_current_pg(
            heap,
            index,
            base.cast(),
            ops,
            ledger,
            plan.cast(),
            sync_stamps,
            unchanged,
            prev_gens,
        )
    }
}
