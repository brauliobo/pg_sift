//! Parallel refresh dispatch, sorted-source planning, and telemetry (`par.c`, `schedule.c`).

use core::ffi::{c_int, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;

use sift_abi::pg::PG_MAX_ALLOC_SIZE;

use super::super::derived_dirty::sift_derived_split_bisect;
use crate::c_host::sift_host_free;
#[cfg(feature = "testing")]
use crate::f2::preagg::sift_preagg_refresh_stats;
use crate::f2_derived_compact_ffi::host_alloc_bytes;
use crate::r3_apc_ffi::bsort::sift_bsort_end;
use crate::r3_core_ffi::progress_ops::sift_progress_build_refresh;
use crate::r3_f2_pc_ffi::derived_apply::sift_rs_derived_apply_carried_disp;
use crate::r3_f2_pc_ffi::derived_split::{
    CPreaggSplitOut, sift_rs_derived_split_add_part, sift_rs_derived_split_dirty_part,
};
use crate::r3_f2_pc_ffi::lookup_route_ffi::CDerivedListBuildView;
use crate::r3_f2_pc_ffi::pg_rs_call;

use super::super::derived_abi::{
    SiftDerivedBuildPrefix, SiftDerivedLedger, SiftDerivedRecord, SiftDerivedResumeCursor,
    SiftDerivedSourcePart,
};
use super::super::derived_budget::sift_derived_progress_carried;
#[cfg(feature = "testing")]
use super::super::derived_ledger_api::record_granule_span;
use super::super::derived_ledger_api::{
    derived_finish_source, derived_retain_superseded, sift_derived_append_carried,
    sift_derived_record,
};
use super::super::derived_par::{
    sift_derived_order_ledger, sift_derived_par_outcome, sift_derived_par_scan_part,
    sift_derived_par_splits_ranges,
};
use super::super::derived_sched_tail::sift_derived_clamp_telemetry;
use super::{
    CDerivedDirtyPlan, CPlanSpecMeta, CRefreshTelemetry, MemoryContextDelete, SIFT_AM_PREAGG,
    SIFT_DDEFER_BUDGET, SIFT_DDEFER_LOCK_WAITER, SIFT_DERIVED_GRANULE_LINKS,
    SIFT_DPART_DEFERRED_PENDING, SIFT_DPART_LINEAGE, SIFT_DPART_REBUILD,
    SIFT_DPART_UNSETTLED_CARRY, SIFT_DSCAN_ABORT, SIFT_DSCAN_KEEP, SIFT_DSCAN_SPLIT_ADD,
    SIFT_DSCAN_SPLIT_DIRTY, SIFT_DSCAN_WHOLE, SIFT_PREAGG_GRANULE, SIFT_PREAGG_PART,
    derived_part_needs_repack, sift_bsort_next_raw, sift_derived_dirty_plan_build,
    sift_derived_guard_in_parallel, sift_derived_ops, sift_derived_parallel_build,
    sift_derived_refresh_max_workers, sift_host_derived_base_rel,
    sift_host_derived_launch_dirty_ranges, sift_host_derived_ops_kind,
    sift_host_derived_ops_merge_or_build, sift_host_derived_preagg_spec_meta,
    sift_host_derived_repalloc_sources, sift_maint_stage, sift_maint_step_lock_waiter,
    sift_spool_close,
};
use sift_f2_derived::parallel::SiftDerivedRefreshScan;

/// Drains `SiftBlockSort` into `sift_derived_dirty_plan_build` (`sift_derived_plan_from_sorted`).
///
/// # Safety
/// All pointers must be valid.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn derived_plan_from_sorted(
    heap: *mut c_void,
    index: *mut c_void,
    base: *const c_void,
    ops: *const c_void,
    spec: *const c_void,
    previous: *const SiftDerivedLedger,
    plan: *const c_void,
    lookup_view: *mut CDerivedListBuildView,
    verdict: *mut c_void,
    sorted: *mut c_void,
    cursor: SiftDerivedResumeCursor,
    scan_cap: u64,
    out: *mut CDerivedDirtyPlan,
) {
    // SAFETY: zero live `Drop` locals across PG bsort / allocations.
    unsafe {
        let mut raw: *mut SiftDerivedSourcePart = ptr::null_mut();
        let mut data: *const u8 = ptr::null();
        let mut len: u32 = 0;
        let mut n: c_int = 0;
        let mut cap: c_int = 0;
        let max_cap = (PG_MAX_ALLOC_SIZE / size_of::<SiftDerivedSourcePart>()) as c_int;
        while sift_bsort_next_raw(sorted, &mut data, &mut len) {
            if n == cap {
                cap = (cap * 2).max(16).min(max_cap);
                raw = sift_host_derived_repalloc_sources(raw, cap);
            }
            ptr::copy_nonoverlapping(
                data,
                raw.add(n as usize).cast::<u8>(),
                size_of::<SiftDerivedSourcePart>(),
            );
            n += 1;
        }
        sift_bsort_end(sorted.cast());
        sift_derived_dirty_plan_build(
            heap,
            index,
            base,
            ops,
            spec,
            previous,
            plan,
            lookup_view,
            verdict,
            raw,
            n,
            !previous.is_null(),
            false,
            true,
            cursor,
            scan_cap,
            out,
        );
        if !raw.is_null() {
            sift_host_free(raw.cast());
        }
    }
}

/// Reports clamped refresh telemetry (`sift_derived_report_telemetry`).
///
/// # Safety
/// Pointers may be null or valid.
pub(crate) unsafe fn derived_report_telemetry(
    dplan: *const CDerivedDirtyPlan,
    build: *const SiftDerivedBuildPrefix,
    defer_reasons: u16,
) {
    // SAFETY: reads optional `dplan` and `build`.
    unsafe {
        let mut t = CRefreshTelemetry {
            candidate_rows: if !dplan.is_null() {
                (*dplan).candidate_rows
            } else {
                0
            },
            candidate_bytes: if !dplan.is_null() {
                (*dplan).candidate_bytes
            } else {
                0
            },
            decoded_bytes: if !build.is_null() {
                (*build).scanned_bytes
            } else {
                0
            },
            unique_written_bytes: if !build.is_null() {
                (*build).written_bytes
            } else {
                0
            },
            rebuild_reasons: if !dplan.is_null() {
                (*dplan).rebuild_reasons
            } else {
                0
            },
            ..CRefreshTelemetry::default()
        };
        sift_derived_clamp_telemetry(
            if !dplan.is_null() {
                (*dplan).candidate_granules
            } else {
                0
            },
            if !build.is_null() {
                (*build).granules_read
            } else {
                0
            },
            if !dplan.is_null() {
                (*dplan).defer_reasons
            } else {
                0
            },
            defer_reasons,
            &mut t.candidate_granules,
            &mut t.decoded_granules,
            &mut t.defer_reasons,
        );
        sift_progress_build_refresh((&raw const t).cast());
    }
}

/// Frees a `SiftDerivedDirtyPlan`'s memory context (`sift_derived_dirty_plan_free`).
///
/// # Safety
/// `plan` may be null or valid.
pub(crate) unsafe fn sift_derived_dirty_plan_free(plan: *mut CDerivedDirtyPlan) {
    if plan.is_null() {
        return;
    }
    // SAFETY: deletes PG context and zeroes `plan`.
    unsafe {
        if !(*plan).cx.is_null() {
            MemoryContextDelete((*plan).cx);
            ptr::write_bytes(plan, 0, 1);
        }
    }
}

/// Parallel incremental refresh coordinator (`sift_derived_parallel_refresh`).
///
/// # Safety
/// All pointers must be valid.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn derived_parallel_refresh(
    heap: *mut c_void,
    index: *mut c_void,
    base: *const c_void,
    previous: *const SiftDerivedLedger,
    spec: *const c_void,
    dplan: *const CDerivedDirtyPlan,
    cap: u64,
    building: bool,
    phase: c_int,
    build: *mut SiftDerivedBuildPrefix,
    more: *mut bool,
    next_cursor: *mut SiftDerivedResumeCursor,
    did_work: *mut bool,
    defer_reasons: *mut u16,
) -> bool {
    // SAFETY: zero live `Drop` locals across PG/DSM calls.
    unsafe {
        let ops = sift_derived_ops(index);
        let is_preagg = sift_host_derived_ops_kind(ops) == SIFT_AM_PREAGG;
        let preagg = if is_preagg { spec } else { ptr::null() };
        let mut sm = CPlanSpecMeta::default();
        if !preagg.is_null() {
            sift_host_derived_preagg_spec_meta(preagg, &mut sm);
        }
        let by_granule =
            !preagg.is_null() && (sm.granularity == SIFT_PREAGG_GRANULE || sm.has_lookup);
        let n = (*dplan).nparts;
        let max_workers = sift_derived_refresh_max_workers(heap, index);
        let lv = (*build).lookup_view.cast::<CDerivedListBuildView>();
        if max_workers < 1
            || n == 0
            || sift_derived_guard_in_parallel()
            || previous.is_null()
            || (*previous).n == 0
            || (*dplan).cursor.granule > 0
            || (!lv.is_null() && (*lv).snapshot.is_null())
        {
            return false;
        }
        let nu = n as usize;
        let parts = host_alloc_bytes(nu * size_of::<SiftDerivedSourcePart>(), false)
            .cast::<SiftDerivedSourcePart>();
        let state = host_alloc_bytes(nu, true);
        let mut split = MaybeUninit::<CPreaggSplitOut>::zeroed().assume_init();
        let part_preagg = !preagg.is_null() && sm.granularity == SIFT_PREAGG_PART;
        let mut scan = SiftDerivedRefreshScan {
            cap,
            par_min: if building { max_workers + 1 } else { 1 },
            preagg: !preagg.is_null(),
            by_granule,
            part_preagg,
            granule_links: (*build).ledger.header.link_mode == SIFT_DERIVED_GRANULE_LINKS,
            ..SiftDerivedRefreshScan::default()
        };
        let can_range_split = by_granule || part_preagg;
        let dirty_parts = if can_range_split {
            ptr::null_mut()
        } else {
            host_alloc_bytes(nu * size_of::<SiftDerivedSourcePart>(), false)
                .cast::<SiftDerivedSourcePart>()
        };
        let base_rel = sift_host_derived_base_rel(base);
        let mut ok = true;
        for i in 0..n {
            if !ok {
                break;
            }
            let pp = (*dplan).parts.add(i as usize);
            parts.add(i as usize).write((*pp).source);
            let act =
                sift_derived_par_scan_part(&mut scan, pp, state.add(i as usize), defer_reasons);
            if act == SIFT_DSCAN_KEEP {
            } else if act == SIFT_DSCAN_SPLIT_DIRTY {
                ok = !derived_part_needs_repack(previous, (*pp).source.part.part_gen);
                if ok {
                    pg_rs_call(base_rel, |eb| {
                        sift_rs_derived_split_dirty_part(
                            base_rel,
                            pp.cast(),
                            i,
                            previous.cast(),
                            if !preagg.is_null() { sm.att_bloom } else { 0 },
                            (&raw mut split).cast(),
                            eb,
                        )
                    });
                }
            } else if act == SIFT_DSCAN_SPLIT_ADD {
                pg_rs_call(ptr::null_mut(), |eb| {
                    sift_rs_derived_split_add_part(
                        pp.cast(),
                        i,
                        previous.cast(),
                        (&raw mut split).cast(),
                        eb,
                    )
                });
            } else if act == SIFT_DSCAN_WHOLE {
                dirty_parts
                    .add((scan.ndirty_parts - 1) as usize)
                    .write((*pp).source);
            } else if act == SIFT_DSCAN_ABORT {
                ok = false;
            }
        }
        let mut ran = false;
        if ok && sift_derived_par_splits_ranges(&scan, split.ndirty, (*dplan).candidate_granules) {
            if by_granule {
                sift_derived_split_bisect((&raw mut split).cast(), (*dplan).parts, max_workers + 1);
            }
            let nworkers = max_workers.min(split.ndirty - 1);
            if nworkers >= 1 {
                sift_maint_stage(phase, 0, scan.total_dirty as u64);
                ran = sift_host_derived_launch_dirty_ranges(
                    heap,
                    index,
                    base,
                    preagg,
                    previous,
                    parts,
                    n,
                    (&raw const split).cast(),
                    scan.has_patched,
                    nworkers,
                    build.cast(),
                );
            }
        } else if ok && !can_range_split && scan.ndirty_parts >= 2 {
            sift_maint_stage(phase, 0, scan.total_dirty as u64);
            ran = sift_derived_parallel_build(
                heap,
                index,
                base,
                ptr::null(),
                dirty_parts,
                scan.ndirty_parts,
                spec,
                build.cast(),
            );
        }
        if ran {
            let l = &raw mut (*build).ledger;
            let mut lineage_cursor = SiftDerivedResumeCursor::default();
            let mut pending: *mut c_void = ptr::null_mut();
            let mut lineage_yielded = false;
            let mut lineage_more = false;
            let mut lineage_deferred = false;
            let gran_links = (*l).header.link_mode == SIFT_DERIVED_GRANULE_LINKS;
            (*build).rebuilt_batches += if can_range_split {
                (*l).n as u64
            } else {
                scan.ndirty_parts as u64
            };
            (*build).written_bytes += (*build).source_written_bytes;
            (*build).source_written_bytes = 0;
            for i in 0..n {
                let disp = c_int::from(*state.add(i as usize));
                if disp != SIFT_DPART_LINEAGE && disp != SIFT_DPART_REBUILD {
                    let old = if disp == SIFT_DPART_UNSETTLED_CARRY
                        && (*(*dplan).parts.add(i as usize)).has_old
                    {
                        sift_derived_record(previous, (*parts.add(i as usize)).part.part_gen)
                    } else {
                        ptr::null()
                    };
                    pg_rs_call(ptr::null_mut(), |eb| {
                        sift_rs_derived_apply_carried_disp(
                            disp,
                            ops,
                            previous.cast(),
                            parts.add(i as usize).cast(),
                            old.cast(),
                            gran_links,
                            ptr::null_mut(),
                            build.cast(),
                            &mut pending,
                            eb,
                        )
                    });
                } else if disp == SIFT_DPART_LINEAGE {
                    if lineage_yielded {
                        lineage_deferred = true;
                        *defer_reasons |= SIFT_DDEFER_BUDGET;
                        pg_rs_call(ptr::null_mut(), |eb| {
                            sift_rs_derived_apply_carried_disp(
                                SIFT_DPART_DEFERRED_PENDING,
                                ops,
                                previous.cast(),
                                parts.add(i as usize).cast(),
                                ptr::null(),
                                gran_links,
                                ptr::null_mut(),
                                build.cast(),
                                &mut pending,
                                eb,
                            )
                        });
                        continue;
                    }
                    let before_bytes = (*build).ledger.header.total_derived_bytes;
                    let before_scanned = (*build).scanned_bytes;
                    let merged = sift_host_derived_ops_merge_or_build(
                        ops,
                        heap,
                        index,
                        base,
                        spec,
                        parts.add(i as usize),
                        previous,
                        build.cast(),
                    );
                    derived_finish_source(
                        ops,
                        parts.add(i as usize),
                        previous,
                        ptr::null(),
                        build,
                        before_bytes,
                        before_scanned,
                        merged,
                        &mut lineage_cursor,
                        &mut lineage_yielded,
                        &mut lineage_more,
                    );
                    if lineage_yielded {
                        *defer_reasons |= SIFT_DDEFER_BUDGET;
                    }
                }
            }
            for k in 0..split.ncarried {
                let rec = split.carried.cast::<SiftDerivedRecord>().add(k as usize);
                sift_derived_append_carried(build.cast(), rec);
                (*build).reused_batches += 1;
                sift_derived_progress_carried(build, (*rec).part.nrows);
                #[cfg(feature = "testing")]
                {
                    sift_preagg_refresh_stats.summary_granules_reused +=
                        i64::from(record_granule_span(&*rec));
                }
            }
            if !pending.is_null() {
                if !sift_maint_step_lock_waiter() {
                    derived_retain_superseded(base_rel, previous, build, pending);
                }
                sift_spool_close(pending);
            }
            sift_derived_order_ledger(l);
            if sift_maint_step_lock_waiter() {
                *defer_reasons |= SIFT_DDEFER_LOCK_WAITER;
            } else {
                sift_maint_stage(phase, scan.ndirty_parts as u64, scan.total_dirty as u64);
            }
            did_work.write(true);
            let m = sift_derived_par_outcome(
                &scan,
                &lineage_cursor,
                lineage_more || lineage_deferred,
                (*dplan).target_gen,
                next_cursor,
            );
            more.write(m);
            if m {
                (*build).global_member_invalidated = true;
            }
        }
        if !split.carried.is_null() {
            sift_host_free(split.carried.cast());
        }
        if !split.dirty.is_null() {
            sift_host_free(split.dirty.cast());
        }
        if !split.priors.is_null() {
            sift_host_free(split.priors.cast());
        }
        if !dirty_parts.is_null() {
            sift_host_free(dirty_parts.cast());
        }
        sift_host_free(state.cast());
        sift_host_free(parts.cast());
        ran
    }
}
