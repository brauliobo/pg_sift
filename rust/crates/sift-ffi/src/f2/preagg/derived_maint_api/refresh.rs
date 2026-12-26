//! Direct Rust orchestration replacing `src/col/f2/derived/refresh.c`.

pub(crate) use crate::f2::preagg::pdl_pg::derived_ops::sift_host_derived_check_interrupts;
pub(crate) use crate::f2::preagg::pdl_pg::derived_par::sift_derived_refresh_max_workers;

#[inline]
pub(crate) unsafe fn sift_f2c_current_mem_ctx() -> *mut HostMemCtx {
    unsafe { (crate::f2::preagg::pdl_pg::preagg_core::sift_f2c_current_mem_ctx()).cast() }
}
#[inline]
pub(crate) unsafe fn sift_derived_ops(index: *mut c_void) -> *const c_void {
    unsafe { (crate::f2::preagg::pdl_pg::derived_am::sift_derived_ops(index)).cast() }
}
#[inline]
pub(crate) unsafe fn sift_derived_schedule(
    heap: *mut c_void,
    index: *mut c_void,
    base: *const c_void,
    info: *const c_void,
    build: *mut c_void,
) -> bool {
    unsafe {
        crate::f2::preagg::pdl_pg::derived_par::sift_derived_schedule(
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
    heap: *mut c_void,
    index: *mut c_void,
    base: *const c_void,
    info: *const c_void,
    parts: *const SiftDerivedSourcePart,
    n: c_int,
    spec: *const c_void,
    build: *mut c_void,
) -> bool {
    unsafe {
        crate::f2::preagg::pdl_pg::derived_par::sift_derived_parallel_build(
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
pub(crate) use crate::f2::manifest::fsm_rt_reclaim::sift_fsm_reclaim_maintenance;
pub(crate) use crate::maint_pg_ffi::runtime_loops::sift_maint_step_active;
pub(crate) use crate::maint_pg_ffi::step_drain::sift_maint_step_cap_yield;
pub(crate) use crate::maint_pg_ffi::step_drain::sift_maint_step_lock_waiter;

#[inline]
pub(crate) unsafe fn sift_maint_stage(phase: c_int, done: u64, total: u64) {
    crate::maint_pg_ffi::runtime_loops::sift_maint_stage(phase as _, done, total)
}
#[inline]
pub(crate) unsafe fn sift_maint_set_phase(phase: c_int) {
    crate::maint_pg_ffi::runtime_loops::sift_maint_set_phase(phase as _)
}
#[cfg(feature = "testing")]
pub(super) use crate::f2::preagg::derived_host_ops::sift_host_derived_set_build_parts_test;
pub(super) use crate::f2::preagg::derived_host_ops::{
    sift_host_derived_base_rel, sift_host_derived_maint_skip_snapshot,
    sift_host_derived_ops_build_or_merge_one, sift_host_derived_ops_finish,
    sift_host_derived_ops_has_finish, sift_host_derived_ops_kind,
    sift_host_derived_ops_parallel_ok, sift_host_derived_ops_prepare,
    sift_host_derived_progress_part_done, sift_host_derived_progress_subphase,
    sift_host_derived_spec_is_global, sift_host_derived_step_budget_spent,
    sift_host_derived_trim_part_scratch, sift_host_derived_u64set_from_array,
    sift_host_derived_vac_pace_pay,
};
pub(super) use crate::f2::preagg::derived_host_plan::{
    sift_host_derived_capture_epochs_pg, sift_host_derived_collect_sorted_sources,
    sift_host_derived_l1_parts_current_pg, sift_host_derived_plan_has_col_delta,
    sift_host_derived_progress_build_parts_begin, sift_host_derived_progress_phase_finish,
    sift_host_derived_spec_prepare_lookup,
};
pub(super) use crate::f2::preagg::inline_compat::pg_memctx_switch as MemoryContextSwitchTo;
pub(super) use crate::f2::preagg::lookup_host_rs::sift_derived_list_view_end;
use core::ffi::{c_char, c_int, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;
use core::sync::atomic::AtomicBool;

use sift_abi::HostMemCtx;
use sift_f2_derived::orchestrate::SiftDerivedRun;
use sift_f2_derived::record::is_synthetic_gen;

use crate::c_host::sift_host_free;
use crate::f2_derived_compact_ffi::host_alloc_bytes;
use crate::r3_f2_pc_ffi::derived_apply::sift_rs_derived_apply_carried_disp;
use crate::r3_f2_pc_ffi::lookup_route_ffi::CDerivedListBuildView;
use crate::r3_f2_pc_ffi::pg_rs_call;

use super::super::derived_abi::{
    SiftDerivedBuildPrefix, SiftDerivedLedger, SiftDerivedLinkHeader, SiftDerivedRecord,
    SiftDerivedResumeCursor, SiftDerivedSourcePart,
};
use super::super::derived_budget::{sift_derived_budget_hit, sift_derived_progress_decoded};
use super::super::derived_dirty::sift_derived_range_has_dirty;
use super::super::derived_epochs::SiftDerivedEpoch;
use super::super::derived_ledger_api::dir::derived_epochs_current;
use super::super::derived_ledger_api::{
    CDerivedOutput, derived_copy_granule_prefix, derived_epoch_of, derived_finish_source,
    derived_note_prev_tail, derived_retain_superseded, sift_derived_get,
};
use super::super::derived_ops::sift_rs_derived_unchanged_sources;
use super::super::derived_par::sift_derived_part_disp;
use super::super::derived_plan_api::{
    CDerivedDirtyPlan, derived_epochs_sufficient, derived_parallel_refresh,
    derived_plan_from_sorted, derived_report_telemetry, sift_derived_dirty_plan_free,
};
use super::super::derived_refresh::{
    sift_derived_can_skip_unchanged, sift_derived_epochs_at, sift_derived_epochs_checkable,
    sift_derived_parallel_admission, sift_derived_refresh_trigger, sift_derived_run_carried,
    sift_derived_run_resume, sift_derived_should_certify_lookup, sift_derived_should_run_finish,
};
use super::inspect::derived_ledger_gens;

pub(super) use crate::f2::preagg::common::SIFT_MSTEP_DONE;
pub(super) use crate::f2::preagg::common::SIFT_MSTEP_MORE;
pub(super) const SIFT_MSTEP_BUSY: c_int = 2;
#[allow(unused_imports)]
pub(super) use crate::f2::consts::SIFT_PREAGG_GLOBAL;
pub(super) use crate::f2::preagg::common::SIFT_AM_PREAGG;
pub(super) use crate::f2::preagg::common::SIFT_AM_PROJ;
pub(super) use crate::f2::preagg::common::SIFT_AM_SCOPE;
pub(super) use crate::f2::preagg::common::SIFT_DDEFER_BUDGET;
pub(super) use crate::f2::preagg::common::SIFT_DDEFER_LOCK_WAITER;
pub(super) use crate::f2::preagg::common::SIFT_DERIVED_BUILDING;
pub(super) use crate::f2::preagg::common::SIFT_DERIVED_DETACHED;
pub(super) use crate::f2::preagg::common::SIFT_DERIVED_DIAG_HAS_DIRTY;
pub(super) use crate::f2::preagg::common::SIFT_DERIVED_GLOBAL_MEMBER;
pub(super) use crate::f2::preagg::common::SIFT_DERIVED_GRANULE_LINKS;
pub(super) use crate::f2::preagg::common::SIFT_DERIVED_READY;
pub(super) use crate::f2::preagg::common::SIFT_DPART_LINEAGE;
pub(super) use crate::f2::preagg::common::SIFT_DPART_REBUILD;
pub(super) use crate::f2::preagg::common::SIFT_DREBUILD_LINEAGE;
pub(super) use crate::f2::preagg::common::SIFT_MSTEP_DEFERRED;
pub(super) const SIFT_PHASE_PLAN: c_int = 13;
#[allow(unused_imports)]
pub(super) use crate::f2::consts::SIFT_PHASE_PREAGG;
pub(super) const SIFT_PHASE_PROJ_REFRESH: c_int = 9;
#[allow(unused_imports)]
pub(super) use crate::f2::consts::SIFT_PHASE_SCOPE_REFRESH;
pub(super) const SIFT_PHASE_FINISH: c_int = 14;
pub(super) const SIFT_PHASE_PUBLISH: c_int = 15;
pub(super) use crate::f2::preagg::common::SIFT_LOOKUP_BUSY;
pub(super) use crate::f2::preagg::common::SIFT_LOOKUP_SNAPSHOT;

pub(super) static LAST_REFRESH_PAYLOAD_UNCHANGED: AtomicBool = AtomicBool::new(false);

pub(super) use crate::f2::preagg::common::MemoryContextDelete;
pub(super) use crate::f2::preagg::common::MemoryContextReset;

#[inline]
pub(super) unsafe fn sift_mem_allocset_create(
    parent: *mut c_void,
    name: *const c_char,
) -> *mut c_void {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::r3_core_ffi::crt::runtime_ext::sift_mem_allocset_create(parent, name) }
}

pub(super) use crate::core_runtime::spool_ffi::{
    sift_spool_budget, sift_spool_close, sift_spool_rewind,
};

unsafe fn source_record(
    ledger: *const SiftDerivedLedger,
    pgen: u64,
    pos: *mut c_int,
    item: *mut SiftDerivedRecord,
    last_gen: *mut u64,
    missing: *mut bool,
) -> *const SiftDerivedRecord {
    crate::f2::preagg::f2c_phase_visit(crate::f2::preagg::F2C_PV_SOURCE_RECORD);
    if ledger.is_null() {
        return ptr::null();
    }
    // SAFETY: `ledger`, `pos`, `item` are valid.
    unsafe {
        while *pos < (*ledger).n {
            let r = sift_derived_get(ledger, *pos, item);
            let sg = (*r).link.src_gen;
            if sg >= pgen {
                if sg == pgen {
                    if !last_gen.is_null() {
                        *last_gen = pgen;
                    }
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

pub(super) unsafe extern "C" fn build_parts_cb(
    heap: *mut c_void,
    index: *mut c_void,
    base: *const c_void,
    previous: *const SiftDerivedLedger,
    plan: *const c_void,
    build: *mut SiftDerivedBuildPrefix,
    info: *const c_void,
    cap: u64,
    building: bool,
) -> c_int {
    crate::f2::preagg::f2c_phase_visit(crate::f2::preagg::F2C_PV_BUILD_PARTS);
    // SAFETY: zero live `Drop` locals across PG/ops calls.
    unsafe {
        let ops = sift_derived_ops(index);
        let spec = sift_host_derived_ops_prepare(ops, heap, index, base);
        if spec.is_null() {
            (*build).ledger.header.derived_state = SIFT_DERIVED_DETACHED;
            return SIFT_MSTEP_DONE;
        }
        (*build).previous = previous;
        (*build).plan = plan;
        let mut lstatus: c_int = 0;
        if sift_host_derived_spec_prepare_lookup(
            ops,
            spec,
            info.is_null(),
            build.cast(),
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
            base,
            ops,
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
        derived_plan_from_sorted(
            heap,
            index,
            base,
            ops,
            spec,
            previous,
            plan,
            (*build).lookup_view.cast(),
            if !previous.is_null() {
                (*previous).verdict
            } else {
                ptr::null_mut()
            },
            sorted,
            cursor,
            if !info.is_null() { 0 } else { cap },
            &mut dplan,
        );
        let n = dplan.nparts;
        cursor = dplan.cursor;
        (*build).trigger =
            sift_derived_refresh_trigger((*build).trigger as c_int, dplan.rebuild_reasons) as u32;
        (*build).scan_cap = cap;
        (*build).scanned_bytes = 0;
        (*build).report_progress = info.is_null();
        sift_host_derived_progress_build_parts_begin(
            index,
            info,
            dplan.total_rows,
            n,
            dplan.candidate_rows,
        );

        let par_allowed = sift_host_derived_ops_parallel_ok(ops, spec);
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
        let kind = sift_host_derived_ops_kind(ops);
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
                base,
                info,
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
            && derived_parallel_refresh(
                heap,
                index,
                base,
                previous,
                spec,
                &dplan,
                cap,
                building,
                phase,
                build,
                &mut run.more,
                &mut next_cursor,
                &mut run.did_work,
                &mut defer_reasons,
            )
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
            (*out).records = sift_spool_budget(((*build).budget / 8) as usize);
            (*build).ledger.output = out.cast();
            (*build).checked_missing_prev = true;
            (*build).settled =
                host_alloc_bytes((n.max(1) as usize) * size_of::<SiftDerivedEpoch>(), false)
                    .cast::<SiftDerivedEpoch>();
            let part_cx = sift_mem_allocset_create(
                sift_f2c_current_mem_ctx().cast(),
                c"sift derived base part".as_ptr(),
            );
            let mut pending: *mut c_void = ptr::null_mut();
            let mut yielded = false;
            let mut dirty_done = 0u64;
            for i in 0..n {
                let pp = dplan.parts.add(i as usize);
                let s = &raw const (*pp).source;
                let mut item = MaybeUninit::<SiftDerivedRecord>::zeroed();
                let old = source_record(
                    previous,
                    (*s).part.part_gen,
                    &mut pos,
                    item.as_mut_ptr(),
                    &mut last_prev_gen,
                    &raw mut (*build).has_missing_prev,
                );
                sift_host_derived_check_interrupts();
                busy = sift_maint_step_lock_waiter();
                if busy {
                    defer_reasons |= SIFT_DDEFER_LOCK_WAITER;
                    break;
                }
                if !yielded && sift_maint_step_cap_yield() {
                    if !run.did_work {
                        busy = true;
                        break;
                    }
                    yielded = true;
                }
                let disp = sift_derived_part_disp(
                    pp,
                    yielded || (run.did_work && sift_derived_budget_hit(build)),
                    &mut defer_reasons,
                );
                if disp != SIFT_DPART_LINEAGE && disp != SIFT_DPART_REBUILD {
                    pg_rs_call(ptr::null_mut(), |eb| {
                        sift_rs_derived_apply_carried_disp(
                            disp,
                            ops,
                            previous.cast(),
                            s.cast(),
                            old.cast(),
                            by_granule,
                            &mut pos,
                            build.cast(),
                            &mut pending,
                            eb,
                        )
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
                    let cx = MemoryContextSwitchTo(part_cx);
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
                        ops,
                        heap,
                        index,
                        base,
                        spec,
                        s,
                        previous,
                        build.cast(),
                        (*pp).dirty_bits,
                        building,
                    );
                    MemoryContextSwitchTo(cx);
                    MemoryContextReset(part_cx);
                    sift_host_derived_trim_part_scratch();
                    busy = sift_maint_step_lock_waiter();
                    if busy {
                        (*build).yielded = false;
                        defer_reasons |= SIFT_DDEFER_LOCK_WAITER;
                        break;
                    }
                    let whole = !(*build).yielded && !prefix_stale;
                    derived_finish_source(
                        ops,
                        s,
                        previous,
                        old,
                        build,
                        before_bytes,
                        before_scanned,
                        merged,
                        &mut next_cursor,
                        &mut yielded,
                        &mut run.more,
                    );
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
                    if sift_maint_step_cap_yield() {
                        yielded = true;
                    }
                }
                if !info.is_null() {
                    sift_host_derived_progress_part_done(index, (*s).part.nrows);
                }
            }
            MemoryContextDelete(part_cx);
            if !pending.is_null() {
                if !busy {
                    derived_retain_superseded(
                        sift_host_derived_base_rel(base),
                        previous,
                        build,
                        pending,
                    );
                }
                sift_spool_close(pending);
            }
        }
        sift_derived_run_resume(
            &run,
            dplan.plan_budget_deferred,
            dplan.last_planned_gen,
            dplan.target_gen,
            &cursor,
            &next_cursor,
            dplan.candidate_granules,
            (*build).granules_read,
            &raw mut (*build).ledger,
        );
        if info.is_null() && !busy {
            derived_report_telemetry(&dplan, build, defer_reasons);
        }
        sift_derived_dirty_plan_free(&mut dplan);
        if !parts.is_null() {
            sift_host_free(parts.cast());
        }
        let out_p = (*build).ledger.output.cast::<CDerivedOutput>();
        if !out_p.is_null() {
            sift_spool_rewind((*out_p).records);
        }
        if busy {
            sift_derived_list_view_end((*build).lookup_view.cast());
            (*build).lookup_view = ptr::null_mut();
            return SIFT_MSTEP_BUSY;
        }
        if info.is_null() {
            sift_maint_set_phase(SIFT_PHASE_FINISH);
        }
        sift_host_derived_progress_phase_finish(index, info);
        if (*build).checked_missing_prev {
            derived_note_prev_tail(previous, pos, last_prev_gen, build);
        }
        (*build).partial_step = run.more;
        if sift_derived_should_run_finish(
            sift_host_derived_ops_has_finish(ops),
            run.more,
            building,
            sift_host_derived_spec_is_global(ops, spec),
        ) {
            sift_host_derived_ops_finish(ops, index, spec, previous, build.cast());
        }
        let lv = (*build).lookup_view.cast::<CDerivedListBuildView>();
        if sift_derived_should_certify_lookup(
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
        sift_derived_list_view_end(lv.cast());
        (*build).lookup_view = ptr::null_mut();
        #[cfg(feature = "testing")]
        if !info.is_null() {
            sift_host_derived_set_build_parts_test(n, build.cast());
        }
        let _ = (
            SIFT_PREAGG_GLOBAL,
            SIFT_DERIVED_DIAG_HAS_DIRTY,
            SIFT_PHASE_SCOPE_REFRESH,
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

pub(super) unsafe extern "C" fn checked_epochs_cb(
    index: *mut c_void,
    base_rel: *mut c_void,
    ops: *const c_void,
    plan: *const c_void,
    previous: *const SiftDerivedLedger,
    nlinks: u32,
    check: *mut SiftDerivedLedger,
) -> bool {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        if !sift_derived_epochs_checkable(previous, nlinks) {
            return false;
        }
        let mut nparts = 0;
        let mut cd_parts: *mut u32 = ptr::null_mut();
        let mut ncd = 0;
        if sift_host_derived_plan_has_col_delta(ops, plan, &mut nparts, &mut cd_parts, &mut ncd) {
            if !cd_parts.is_null() {
                sift_host_free(cd_parts.cast());
            }
            return false;
        }
        if !cd_parts.is_null() {
            sift_host_free(cd_parts.cast());
        }
        sift_host_derived_capture_epochs_pg(
            base_rel,
            plan,
            check,
            super::super::derived_ledger_api::derived_epoch_cmp_qsort,
        );
        let bver = (*check).validated.part_gen;
        if sift_derived_epochs_at(previous, bver) {
            return true;
        }
        derived_epochs_current(index, previous, check)
    }
}

pub(super) unsafe extern "C" fn unchanged_sources_cb(
    index: *mut c_void,
    ops: *const c_void,
    plan: *const c_void,
    previous: *const SiftDerivedLedger,
    fresh: *const SiftDerivedLedger,
) -> *mut c_void {
    crate::f2::preagg::f2c_phase_visit(crate::f2::preagg::F2C_PV_UNCHANGED_SOURCES);
    // SAFETY: zero live `Drop` locals across PG allocations.
    unsafe {
        if !sift_derived_can_skip_unchanged(previous)
            || (*previous).epochs.is_null()
            || (*fresh).epochs.is_null()
            || !derived_epochs_sufficient(index, ops, ptr::null(), previous)
        {
            return ptr::null_mut();
        }
        let mut nparts = 0;
        let mut cd_parts: *mut u32 = ptr::null_mut();
        let mut ncd = 0;
        let _ =
            sift_host_derived_plan_has_col_delta(ops, plan, &mut nparts, &mut cd_parts, &mut ncd);
        if nparts < 0 {
            if !cd_parts.is_null() {
                sift_host_free(cd_parts.cast());
            }
            return ptr::null_mut();
        }
        let fcount = (*fresh).validated.count;
        let mut kept: *mut u64 = ptr::null_mut();
        let mut nkept = 0u32;
        if fcount > 0 {
            kept = host_alloc_bytes((fcount as usize) * size_of::<u64>(), false).cast::<u64>();
            pg_rs_call(ptr::null_mut(), |eb| {
                sift_rs_derived_unchanged_sources(
                    (*previous).epochs,
                    (*previous).validated.count,
                    (*fresh).epochs,
                    fcount,
                    cd_parts,
                    ncd,
                    kept,
                    &mut nkept,
                    eb,
                )
            });
        }
        let set = sift_host_derived_u64set_from_array(kept, nkept);
        if !kept.is_null() {
            sift_host_free(kept.cast());
        }
        if !cd_parts.is_null() {
            sift_host_free(cd_parts.cast());
        }
        set
    }
}

pub(super) unsafe extern "C" fn l1_parts_current_cb(
    heap: *mut c_void,
    index: *mut c_void,
    base: *const c_void,
    ops: *const c_void,
    ledger: *const SiftDerivedLedger,
    plan: *const c_void,
    sync_stamps: bool,
    unchanged: *const c_void,
) -> bool {
    // SAFETY: `ledger` is valid.
    unsafe {
        if (*ledger).header.derived_state != SIFT_DERIVED_READY {
            return false;
        }
        let prev_gens = derived_ledger_gens(ledger);
        sift_host_derived_l1_parts_current_pg(
            heap,
            index,
            base,
            ops,
            ledger,
            plan,
            sync_stamps,
            unchanged,
            prev_gens,
        )
    }
}
