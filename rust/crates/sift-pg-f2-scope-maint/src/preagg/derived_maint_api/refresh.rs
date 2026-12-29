pub(crate) use crate::f2::preagg::api::am::sift_f2c_current_mem_ctx;
pub(crate) use crate::f2::preagg::pdl::derived_par::sift_derived_refresh_max_workers;
pub(crate) use crate::f2::preagg::pdl::derived_run::sift_host_derived_check_interrupts;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::guard::opt_slice_mut;
use sift_pg_base::pg::frame::global as pg_global;
#[inline]
pub(crate) unsafe fn sift_derived_ops(index: *mut sift_abi::HostRel) -> *const c_void {
    unsafe { (crate::f2::preagg::pdl::derived_am::sift_derived_ops(index)).cast() }
}
#[inline]
pub(crate) unsafe fn sift_derived_schedule(
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
    base: *const u8,
    info: *const sift_abi::PgIndexInfo,
    build: *mut c_void,
) -> bool {
    unsafe {
        crate::f2::preagg::pdl::derived_par::sift_derived_schedule(
            heap,
            index,
            base.cast(),
            info,
            build.cast(),
        )
    }
}
#[inline]
pub(crate) unsafe fn sift_derived_parallel_build(
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
    base: *const u8,
    info: *const sift_abi::PgIndexInfo,
    parts: *const SiftDerivedSourcePart,
    n: c_int,
    spec: *const crate::preagg::api::abi::CPreaggIndexSpec,
    build: *mut c_void,
) -> bool {
    unsafe {
        crate::f2::preagg::pdl::derived_par::sift_derived_parallel_build(
            heap,
            index,
            base.cast(),
            info,
            parts,
            n,
            spec,
            build.cast(),
        )
    }
}
pub(crate) use crate::host::{
    sift_fsm_reclaim_maintenance, sift_maint_step_active, sift_maint_step_cap_yield,
    sift_maint_step_lock_waiter,
};
#[inline]
pub(crate) fn sift_maint_stage(phase: c_int, done: u64, total: u64) {
    crate::host::sift_maint_stage(phase as _, done, total)
}
#[inline]
pub(crate) fn sift_maint_set_phase(phase: c_int) {
    crate::host::sift_maint_set_phase(phase as _)
}
use super::super::derived_ledger_api::dir::derived_epochs_current;
use super::super::derived_ledger_api::{
    CDerivedOutput, DerivedFinishSourceArgs, derived_copy_granule_prefix, derived_epoch_of,
    derived_finish_source, derived_note_prev_tail, derived_retain_superseded, sift_derived_get,
};
use super::super::derived_plan_api::{
    CDerivedDirtyPlan, DerivedParallelRefreshArgs, DerivedPlanFromSortedArgs,
    derived_epochs_sufficient, derived_parallel_refresh, derived_plan_from_sorted,
    derived_report_telemetry, sift_derived_dirty_plan_free,
};
use super::inspect::derived_ledger_gens;
pub(super) use crate::f2::consts::{SIFT_MSTEP_BUSY, SIFT_PREAGG_GLOBAL};
pub(super) use crate::f2::preagg::common::{
    SIFT_AM_PREAGG, SIFT_AM_PROJ, SIFT_AM_SCOPE, SIFT_DDEFER_BUDGET, SIFT_DDEFER_LOCK_WAITER,
    SIFT_DERIVED_BUILDING, SIFT_DERIVED_DETACHED, SIFT_DERIVED_DIAG_HAS_DIRTY,
    SIFT_DERIVED_GLOBAL_MEMBER, SIFT_DERIVED_GRANULE_LINKS, SIFT_DERIVED_READY, SIFT_DPART_LINEAGE,
    SIFT_DPART_REBUILD, SIFT_DREBUILD_LINEAGE, SIFT_MSTEP_DEFERRED, SIFT_MSTEP_DONE,
    SIFT_MSTEP_MORE,
};
pub(super) use crate::f2::preagg::derived_host_plan::{
    SiftHostDerivedL1PartsCurrentPgArgs, sift_host_derived_capture_epochs_pg,
    sift_host_derived_collect_sorted_sources, sift_host_derived_l1_parts_current_pg,
    sift_host_derived_plan_has_col_delta, sift_host_derived_progress_build_parts_begin,
    sift_host_derived_progress_phase_finish, sift_host_derived_spec_prepare_lookup,
};
#[cfg(feature = "testing")]
pub(super) use crate::f2::preagg::derived_run::sift_host_derived_set_build_parts_test;
pub(super) use crate::f2::preagg::derived_run::{
    SiftHostDerivedOpsBuildOrMergeOneArgs, sift_host_derived_base_rel,
    sift_host_derived_maint_skip_snapshot, sift_host_derived_ops_build_or_merge_one,
    sift_host_derived_ops_finish, sift_host_derived_ops_has_finish, sift_host_derived_ops_kind,
    sift_host_derived_ops_parallel_ok, sift_host_derived_ops_prepare,
    sift_host_derived_progress_part_done, sift_host_derived_progress_subphase,
};
pub(super) use crate::f2::preagg::derived_run::{
    sift_host_derived_spec_is_global, sift_host_derived_step_budget_spent,
    sift_host_derived_trim_part_scratch, sift_host_derived_u64set_from_array,
    sift_host_derived_vac_pace_pay,
};
pub(super) use crate::f2::preagg::lookup::orch::sift_derived_list_view_end;
pub(super) use crate::f2::preagg::part::pg_memctx_switch as MemoryContextSwitchTo;
use crate::host::{
    SiftRsDerivedApplyCarriedDispArgs, host_alloc_bytes, sift_rs_derived_apply_carried_disp,
};
use crate::preagg::derived::abi::{
    SiftDerivedBuildPrefix, SiftDerivedLedger, SiftDerivedLinkHeader, SiftDerivedRecord,
    SiftDerivedResumeCursor, SiftDerivedSourcePart,
};
use crate::preagg::derived::budget::{sift_derived_budget_hit, sift_derived_progress_decoded};
use crate::preagg::derived::dirty::sift_derived_range_has_dirty;
use crate::preagg::derived::epochs::SiftDerivedEpoch;
use crate::preagg::derived::ops::sift_rs_derived_unchanged_sources;
use crate::preagg::derived::par::sift_derived_part_disp;
use crate::preagg::derived::refresh::{
    SiftDerivedRunResumeArgs, sift_derived_can_skip_unchanged, sift_derived_epochs_at,
    sift_derived_epochs_checkable, sift_derived_parallel_admission, sift_derived_refresh_trigger,
    sift_derived_run_carried, sift_derived_run_resume,
};
use crate::shared::CDerivedListBuildView;
use core::ffi::{c_int, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;
use core::sync::atomic::AtomicBool;
use sift_f2_derived::orchestrate::SiftDerivedRun;
use sift_f2_derived::record::is_synthetic_gen;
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
pub(super) use sift_pg_core::sys::runtime::spool::{
    sift_spool_budget, sift_spool_close, sift_spool_rewind,
};
use sift_maint::step_policy::derived_step_amortized;

unsafe fn source_record(
    ledger: *const SiftDerivedLedger,
    pgen: u64,
    pos: &mut c_int,
    item: *mut SiftDerivedRecord,
    last_gen: &mut u64,
    missing: *mut bool,
) -> *const SiftDerivedRecord {
    crate::f2::preagg::common::f2c_phase_visit(crate::f2::consts::F2C_PV_SOURCE_RECORD);
    if ledger.is_null() {
        return ptr::null();
    }
    unsafe {
        while *pos < (*ledger).n {
            let r = sift_derived_get(ledger, *pos, item);
            let sg = (*r).link.src_gen;
            if sg >= pgen {
                if sg == pgen {
                    *last_gen = pgen;
                    return r;
                }
                return ptr::null();
            }
            if !missing.is_null() && !is_synthetic_gen(sg) && sg != *last_gen {
                *missing = true;
            }
            *pos += 1;
        }
        ptr::null()
    }
}
pub(super) struct BuildPartsCbArgs {
    pub(super) heap: *mut sift_abi::HostRel,
    pub(super) index: *mut sift_abi::HostRel,
    pub(super) base: *const c_void,
    pub(super) previous: *const SiftDerivedLedger,
    pub(super) plan: *const sift_abi::handles::Plan,
    pub(super) build: *mut SiftDerivedBuildPrefix,
    pub(super) info: *const c_void,
    pub(super) cap: u64,
    pub(super) building: bool,
}
pub(super) unsafe fn build_parts_cb(
    BuildPartsCbArgs {
        heap,
        index,
        base,
        previous,
        plan,
        build,
        info,
        cap,
        building,
    }: BuildPartsCbArgs,
) -> c_int {
    crate::f2::preagg::common::f2c_phase_visit(crate::f2::consts::F2C_PV_BUILD_PARTS);
    unsafe {
        let ops = sift_derived_ops(index);
        let spec = sift_host_derived_ops_prepare(ops.cast(), heap, index, base.cast());
        if spec.is_null() {
            (*build).ledger.header.derived_state = SIFT_DERIVED_DETACHED;
            return SIFT_MSTEP_DONE;
        }
        (*build).previous = previous;
        (*build).plan = plan.cast();
        let mut lstatus: c_int = 0;
        if sift_host_derived_spec_prepare_lookup(
            ops.cast(),
            spec,
            info.is_null(),
            build,
            &mut lstatus,
        ) {
            if lstatus == SIFT_LOOKUP_BUSY {
                return SIFT_MSTEP_BUSY;
            }
            if lstatus == SIFT_LOOKUP_SNAPSHOT {
                sift_host_derived_maint_skip_snapshot();
                return SIFT_MSTEP_DEFERRED;
            }
        }
        sift_host_derived_progress_subphase(c"source_collect".as_ptr());
        let sorted = sift_host_derived_collect_sorted_sources(
            base.cast(),
            ops.cast(),
            spec,
            plan,
            (*build).budget,
            (*build).unchanged,
        );
        if info.is_null() {
            sift_maint_set_phase(SIFT_PHASE_PLAN);
        }
        sift_host_derived_progress_subphase(c"dirty_plan".as_ptr());
        let mut cursor = if !previous.is_null() {
            (*previous).resume
        } else {
            SiftDerivedResumeCursor::default()
        };
        let mut dplan = MaybeUninit::<CDerivedDirtyPlan>::zeroed().assume_init();
        derived_plan_from_sorted(DerivedPlanFromSortedArgs {
            heap: heap,
            index: index,
            base: base.cast(),
            ops: ops,
            spec: spec,
            previous: previous,
            plan: plan,
            lookup_view: (*build).lookup_view.cast(),
            verdict: if !previous.is_null() {
                (*previous).verdict
            } else {
                ptr::null_mut()
            },
            sorted: sorted,
            cursor: cursor,
            scan_cap: if !info.is_null() { 0 } else { cap },
            out: &mut dplan,
        });
        let n = dplan.nparts;
        cursor = dplan.cursor;
        (*build).trigger =
            sift_derived_refresh_trigger((*build).trigger as c_int, dplan.rebuild_reasons) as u32;
        (*build).scan_cap = cap;
        (*build).scanned_bytes = 0;
        (*build).report_progress = info.is_null();
        sift_host_derived_progress_build_parts_begin(
            index,
            info.cast(),
            dplan.total_rows,
            n,
            dplan.candidate_rows,
        );
        let par_allowed = sift_host_derived_ops_parallel_ok(ops.cast(), spec);
        let mut parts: *mut SiftDerivedSourcePart = ptr::null_mut();
        let mut parallel_n: c_int = 0;
        if (!info.is_null() || (building && (previous.is_null() || (*previous).n == 0)))
            && n > 0
            && par_allowed
            && (n as u64) <= (*build).budget / 8 / (size_of::<SiftDerivedSourcePart>() as u64)
        {
            let par_w = if info.is_null() {
                sift_derived_refresh_max_workers(heap, index)
            } else {
                0
            };
            parts = host_alloc_bytes((n as usize) * size_of::<SiftDerivedSourcePart>(), false)
                .cast::<SiftDerivedSourcePart>();
            for i in 0..n {
                parts
                    .add(i as usize)
                    .write((*dplan.parts.add(i as usize)).source);
            }
            parallel_n = sift_derived_parallel_admission(parts, n, !info.is_null(), cap, par_w);
        }
        let kind = sift_host_derived_ops_kind(ops.cast());
        let phase = if kind == SIFT_AM_PROJ {
            SIFT_PHASE_PROJ_REFRESH
        } else {
            SIFT_PHASE_PREAGG
        };
        let mut defer_reasons = 0u16;
        let mut busy = sift_maint_step_lock_waiter();
        if busy {
            defer_reasons |= SIFT_DDEFER_LOCK_WAITER;
        } else if sift_maint_step_cap_yield() {
            busy = true;
        }
        let par_ok = !busy && par_allowed;
        if !previous.is_null()
            && (*previous).n > 0
            && !(dplan.dirty_parts > 0
                && dplan.rebuild_reasons == SIFT_DREBUILD_LINEAGE
                && n == (*previous).n)
        {
            sift_fsm_reclaim_maintenance(index);
        }
        let mut run = SiftDerivedRun::default();
        let mut next_cursor = SiftDerivedResumeCursor::default();
        let mut pos: c_int = 0;
        let mut last_prev_gen = 0u64;
        if par_ok && parallel_n > 0 && {
            if info.is_null() {
                sift_maint_stage(phase, 0, n as u64);
            }
            sift_derived_parallel_build(
                heap,
                index,
                base.cast(),
                info.cast(),
                parts,
                parallel_n,
                spec,
                build.cast(),
            )
        } {
            busy = sift_maint_step_lock_waiter();
            if busy {
                defer_reasons |= SIFT_DDEFER_LOCK_WAITER;
            }
            (*build).rebuilt_batches += parallel_n as u64;
            (*build).written_bytes += (*build).source_written_bytes;
            (*build).source_written_bytes = 0;
            if info.is_null() && !busy {
                sift_maint_stage(phase, parallel_n as u64, n as u64);
            }
            run.more = parallel_n < n;
            run.remaining_after = parallel_n < n;
            run.did_work = true;
            if run.more {
                defer_reasons |= SIFT_DDEFER_BUDGET;
                if info.is_null() {
                    next_cursor.src_gen = (*parts.add((parallel_n - 1) as usize)).part.part_gen;
                }
            }
        } else if par_ok
            && info.is_null()
            && !previous.is_null()
            && (*previous).n > 0
            && dplan.dirty_parts > 0
            && cursor.granule == 0
            && (n as u64) <= (*build).budget / 8 / (size_of::<SiftDerivedSourcePart>() as u64)
            && derived_parallel_refresh(DerivedParallelRefreshArgs {
                heap,
                index,
                base: base.cast(),
                previous,
                spec,
                dplan: &dplan,
                cap,
                building,
                phase,
                build,
                more: &mut run.more,
                next_cursor: &mut next_cursor,
                did_work: &mut run.did_work,
                defer_reasons: &mut defer_reasons,
            })
        {
            busy = sift_maint_step_lock_waiter();
            if busy {
                defer_reasons |= SIFT_DDEFER_LOCK_WAITER;
            }
            run.remaining_after |= run.more;
        } else if !busy {
            let by_granule = (*build).ledger.header.link_mode == SIFT_DERIVED_GRANULE_LINKS;
            if info.is_null() && dplan.dirty_parts > 0 {
                sift_maint_stage(phase, 0, dplan.dirty_parts);
            }
            let out = host_alloc_bytes(size_of::<CDerivedOutput>(), true).cast::<CDerivedOutput>();
            (*out).records = (sift_spool_budget(((*build).budget / 8) as usize)).cast();
            (*build).ledger.output = out.cast();
            (*build).checked_missing_prev = true;
            (*build).settled =
                host_alloc_bytes((n.max(1) as usize) * size_of::<SiftDerivedEpoch>(), false)
                    .cast::<SiftDerivedEpoch>();
            let part_cx = sift_mem_allocset_create(
                sift_f2c_current_mem_ctx(),
                c"sift derived base part".as_ptr(),
            );
            let mut pending = core::ptr::null_mut();
            let mut yielded = false;
            let mut dirty_done = 0u64;
            let prev_records = if previous.is_null() {
                0u64
            } else {
                (*previous).n.max(0) as u64
            };
            for i in 0..n {
                let pp = dplan.parts.add(i as usize);
                let s = &raw const (*pp).source;
                let mut item = SiftDerivedRecord::default();
                let old = source_record(
                    previous,
                    (*s).part.part_gen,
                    &mut pos,
                    &raw mut item,
                    &mut last_prev_gen,
                    &raw mut (*build).has_missing_prev,
                );
                sift_host_derived_check_interrupts();
                busy = sift_maint_step_lock_waiter();
                if busy {
                    defer_reasons |= SIFT_DDEFER_LOCK_WAITER;
                    break;
                }
                if !yielded
                    && (!run.did_work
                        || derived_step_amortized(
                            prev_records,
                            dirty_done,
                            (*build).scanned_bytes,
                            (*build).written_bytes,
                            cap,
                        ))
                    && sift_maint_step_cap_yield()
                {
                    if !run.did_work {
                        busy = true;
                        break;
                    }
                    yielded = true;
                }
                let disp = sift_derived_part_disp(
                    &*pp,
                    yielded || (run.did_work && sift_derived_budget_hit(build)),
                    &mut defer_reasons,
                );
                if disp != SIFT_DPART_LINEAGE && disp != SIFT_DPART_REBUILD {
                    pg_global::result(|| {
                        sift_rs_derived_apply_carried_disp(SiftRsDerivedApplyCarriedDispArgs {
                            disp,
                            ops,
                            previous: previous.cast(),
                            s: s.cast(),
                            old: old.cast(),
                            by_granule,
                            pos: &mut pos,
                            build: build.cast(),
                            pending: &mut pending,
                        })
                    });
                    sift_derived_run_carried(
                        &mut run,
                        disp as u8,
                        (*pp).before_cursor || (*pp).after_target,
                    );
                } else {
                    if !old.is_null() && ((*old).link.flags & SIFT_DERIVED_GLOBAL_MEMBER) != 0 {
                        (*build).global_member_invalidated = true;
                    }
                    let cx = MemoryContextSwitchTo(part_cx.cast());
                    let mut prefix_stale = false;
                    if cursor.src_gen == (*s).part.part_gen
                        && cursor.granule > 0
                        && by_granule
                        && !old.is_null()
                        && derived_copy_granule_prefix(
                            index,
                            ops,
                            s,
                            previous,
                            cursor.granule,
                            build,
                            &mut prefix_stale,
                        )
                    {
                        (*build).resume_granule = cursor.granule;
                        if !(*pp).dirty_bits.is_null() {
                            prefix_stale =
                                sift_derived_range_has_dirty((*pp).dirty_bits, 0, cursor.granule);
                        }
                        run.more |= prefix_stale;
                    }
                    let before_bytes = (*build).ledger.header.total_derived_bytes;
                    let before_scanned = (*build).scanned_bytes;
                    let before_rows = (*build).progress_rows;
                    let before_rescanned = (*build).base_rows_rescanned;
                    let merged = sift_host_derived_ops_build_or_merge_one(
                        SiftHostDerivedOpsBuildOrMergeOneArgs {
                            ops: ops.cast(),
                            heap,
                            index,
                            base: base.cast(),
                            spec,
                            s,
                            previous,
                            build,
                            dirty_bits: (*pp).dirty_bits,
                            building,
                        },
                    );
                    MemoryContextSwitchTo(cx);
                    MemoryContextReset(part_cx.cast());
                    sift_host_derived_trim_part_scratch();
                    busy = sift_maint_step_lock_waiter();
                    if busy {
                        (*build).yielded = false;
                        defer_reasons |= SIFT_DDEFER_LOCK_WAITER;
                        break;
                    }
                    let whole = !(*build).yielded && !prefix_stale;
                    derived_finish_source(DerivedFinishSourceArgs {
                        ops,
                        s,
                        previous,
                        old,
                        build,
                        before_bytes,
                        before_scanned,
                        merged,
                        next_cursor: &mut next_cursor,
                        yielded: &mut yielded,
                        more: &mut run.more,
                    });
                    if whole {
                        let idx = (*build).nsettled as usize;
                        (*build).nsettled += 1;
                        (*build)
                            .settled
                            .add(idx)
                            .write(derived_epoch_of((*s).part_id, &(*s).part));
                    }
                    if yielded {
                        defer_reasons |= SIFT_DDEFER_BUDGET;
                    }
                    run.did_work = true;
                    if info.is_null() && dplan.dirty_parts > 0 {
                        dirty_done += 1;
                        sift_maint_stage(phase, dirty_done, dplan.dirty_parts);
                    }
                    if info.is_null() {
                        sift_derived_progress_decoded(build, before_rescanned, before_rows);
                    }
                    if !building {
                        sift_host_derived_vac_pace_pay();
                    }
                    busy = sift_maint_step_lock_waiter();
                    if busy {
                        defer_reasons |= SIFT_DDEFER_LOCK_WAITER;
                        break;
                    }
                    if derived_step_amortized(
                        prev_records,
                        dirty_done,
                        (*build).scanned_bytes,
                        (*build).written_bytes,
                        cap,
                    ) && sift_maint_step_cap_yield()
                    {
                        yielded = true;
                    }
                }
                if !info.is_null() {
                    sift_host_derived_progress_part_done(index, (*s).part.nrows);
                }
            }
            MemoryContextDelete(part_cx.cast());
            if !pending.is_null() {
                if !busy {
                    derived_retain_superseded(
                        sift_host_derived_base_rel(base.cast()).cast(),
                        previous,
                        build,
                        pending,
                    );
                }
                sift_spool_close(pending.cast());
            }
        }
        sift_derived_run_resume(SiftDerivedRunResumeArgs {
            run: &run,
            budget_deferred: dplan.plan_budget_deferred,
            last_planned_gen: dplan.last_planned_gen,
            target_gen: dplan.target_gen,
            cursor: &cursor,
            next: &next_cursor,
            candidate_granules: dplan.candidate_granules,
            granules_read: (*build).granules_read,
            ledger: &raw mut (*build).ledger,
        });
        if info.is_null() && !busy {
            derived_report_telemetry(&dplan, build, defer_reasons);
        }
        sift_derived_dirty_plan_free(&mut dplan);
        sift_pg_base::guard::free_opt(parts);
        let out_p = (*build).ledger.output.cast::<CDerivedOutput>();
        if !out_p.is_null() {
            sift_spool_rewind((*out_p).records.cast());
        }
        if busy {
            sift_derived_list_view_end((*build).lookup_view.cast());
            (*build).lookup_view = ptr::null_mut();
            return SIFT_MSTEP_BUSY;
        }
        if info.is_null() {
            sift_maint_set_phase(SIFT_PHASE_FINISH);
        }
        sift_host_derived_progress_phase_finish(index.cast(), info.cast());
        if (*build).checked_missing_prev {
            derived_note_prev_tail(previous, pos, last_prev_gen, build);
        }
        (*build).partial_step = run.more;
        if sift_f2_derived::orchestrate::should_run_ops_finish(
            sift_host_derived_ops_has_finish(ops.cast()),
            run.more,
            building,
            sift_host_derived_spec_is_global(ops.cast(), &*spec),
        ) {
            sift_host_derived_ops_finish(ops.cast(), index, spec, previous, build.cast());
        }
        let lv = (*build).lookup_view.cast::<CDerivedListBuildView>();
        if sift_f2_derived::orchestrate::should_certify_lookup(
            !lv.is_null(),
            run.more,
            !previous.is_null() && (*previous).lookup_certified,
        ) {
            if run.more {
                (*build).ledger.certified_lookup = (*previous).certified_lookup;
            } else {
                ptr::copy_nonoverlapping(
                    (*lv).stamps_raw.as_ptr().add(16),
                    (*build).ledger.certified_lookup.as_mut_ptr().cast::<u8>(),
                    32,
                );
            }
            (*build).ledger.lookup_certified = true;
        }
        sift_derived_list_view_end(lv);
        (*build).lookup_view = ptr::null_mut();
        #[cfg(feature = "testing")]
        if !info.is_null() {
            sift_host_derived_set_build_parts_test(n, build.cast());
        }
        let _ = (
            SIFT_PREAGG_GLOBAL,
            SIFT_DERIVED_DIAG_HAS_DIRTY,
            SCOPE_REFRESH_PHASE,
            SIFT_PHASE_PUBLISH,
            SiftDerivedLinkHeader::default,
        );
        if run.more {
            SIFT_MSTEP_MORE
        } else {
            SIFT_MSTEP_DONE
        }
    }
}
pub(super) unsafe fn checked_epochs_cb(
    index: *mut sift_abi::HostRel,
    base_rel: *mut sift_abi::HostRel,
    ops: *const c_void,
    plan: *const sift_abi::handles::Plan,
    previous: *const SiftDerivedLedger,
    nlinks: u32,
    check: *mut SiftDerivedLedger,
) -> bool {
    unsafe {
        if !sift_derived_epochs_checkable(&*previous, nlinks) {
            return false;
        }
        let (mut nparts, mut cd_parts, mut ncd) = (0, ptr::null_mut(), 0);
        if sift_host_derived_plan_has_col_delta(
            ops,
            plan.cast(),
            &mut nparts,
            &mut cd_parts,
            &mut ncd,
        ) {
            sift_pg_base::guard::free_opt(cd_parts);
            return false;
        }
        sift_pg_base::guard::free_opt(cd_parts);
        sift_host_derived_capture_epochs_pg(
            base_rel,
            plan.cast(),
            check,
            super::super::derived_ledger_api::derived_epoch_cmp_qsort,
        );
        let bver = (*check).validated.part_gen;
        if sift_derived_epochs_at(&*previous, bver) {
            return true;
        }
        derived_epochs_current(index, previous, check)
    }
}
pub(super) unsafe fn unchanged_sources_cb(
    index: *mut sift_abi::HostRel,
    ops: *const c_void,
    plan: *const sift_abi::handles::Plan,
    previous: *const SiftDerivedLedger,
    fresh: *const SiftDerivedLedger,
) -> *mut c_void {
    crate::f2::preagg::common::f2c_phase_visit(crate::f2::consts::F2C_PV_UNCHANGED_SOURCES);
    unsafe {
        if !sift_derived_can_skip_unchanged(&*previous)
            || (*previous).epochs.is_null()
            || (*fresh).epochs.is_null()
            || !derived_epochs_sufficient(index, ops, ptr::null(), previous)
        {
            return ptr::null_mut();
        }
        let (mut nparts, mut cd_parts, mut ncd) = (0, ptr::null_mut(), 0);
        let _ = sift_host_derived_plan_has_col_delta(
            ops,
            plan.cast(),
            &mut nparts,
            &mut cd_parts,
            &mut ncd,
        );
        if nparts < 0 {
            sift_pg_base::guard::free_opt(cd_parts);
            return ptr::null_mut();
        }
        let fcount = (*fresh).validated.count;
        let mut kept: *mut u64 = ptr::null_mut();
        let mut nkept = 0u32;
        if fcount > 0 {
            kept = host_alloc_bytes((fcount as usize) * size_of::<u64>(), false).cast::<u64>();
            pg_global::result(|| {
                sift_rs_derived_unchanged_sources(
                    opt_slice((*previous).epochs, (*previous).validated.count as usize),
                    opt_slice((*fresh).epochs, fcount as usize),
                    opt_slice(cd_parts, ncd.max(0) as usize),
                    opt_slice_mut(kept, fcount as usize),
                    &mut nkept,
                )
            });
        }
        let set = sift_host_derived_u64set_from_array(kept, nkept);
        sift_pg_base::guard::free_opt(kept);
        sift_pg_base::guard::free_opt(cd_parts);
        set
    }
}
pub(super) struct L1PartsCurrentCbArgs {
    pub(super) heap: *mut sift_abi::HostRel,
    pub(super) index: *mut sift_abi::HostRel,
    pub(super) base: *const c_void,
    pub(super) ops: *const c_void,
    pub(super) ledger: *const SiftDerivedLedger,
    pub(super) plan: *const sift_abi::handles::Plan,
    pub(super) sync_stamps: bool,
    pub(super) unchanged: *const c_void,
}
pub(super) unsafe fn l1_parts_current_cb(
    L1PartsCurrentCbArgs {
        heap,
        index,
        base,
        ops,
        ledger,
        plan,
        sync_stamps,
        unchanged,
    }: L1PartsCurrentCbArgs,
) -> bool {
    unsafe {
        if (*ledger).header.derived_state != SIFT_DERIVED_READY {
            return false;
        }
        let prev_gens = derived_ledger_gens(ledger);
        sift_host_derived_l1_parts_current_pg(SiftHostDerivedL1PartsCurrentPgArgs {
            heap,
            index,
            base: base.cast(),
            ops: ops.cast(),
            ledger,
            plan: plan.cast(),
            sync_stamps,
            unchanged,
            prev_gens,
        })
    }
}
