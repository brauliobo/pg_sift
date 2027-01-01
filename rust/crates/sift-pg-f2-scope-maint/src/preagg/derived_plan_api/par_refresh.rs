use super::super::derived_ledger_api::carry::{SourceRefresh, SourceStart, is_global_member};
use super::planner::{DirtyPlan, PlanTotals};
use super::{CRefreshTelemetry, derived_part_needs_repack};
use crate::c::sift_host_free;
use crate::f2::preagg::common::host_alloc_array;
use crate::f2::preagg::common::{
    SIFT_AM_PREAGG, SIFT_DDEFER_BUDGET, SIFT_DDEFER_LOCK_WAITER, SIFT_DERIVED_GRANULE_LINKS, SIFT_PREAGG_GRANULE,
    SIFT_PREAGG_PART,
};
use crate::f2::preagg::derived_maint_api::refresh::{sift_derived_ops, sift_maint_stage};
use crate::f2::preagg::derived_run::{
    sift_host_derived_base_rel, sift_host_derived_ops_has_merge, sift_host_derived_ops_kind,
    sift_host_derived_ops_merge_or_build,
};
use crate::f2::preagg::pdl::derived_par::{
    BuildEnv, sift_derived_parallel_build, sift_derived_refresh_dirty_ranges, sift_derived_refresh_max_workers,
};
#[cfg(feature = "testing")]
use crate::f2::preagg::sift_preagg_refresh_stats;
use crate::host::{sift_maint_step_lock_waiter, sift_progress_build_refresh};
use crate::preagg::derived::abi::{
    SiftDerivedBuild, SiftDerivedLedger, SiftDerivedResumeCursor, SiftDerivedSourcePart,
};
use crate::preagg::derived::ledger::order_ledger;
use core::ffi::c_int;
use core::{ptr, slice};
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_f2_derived::dir_codec::range_has_dirty;
use sift_f2_derived::parallel::{
    PartDisp, ScanAction, SiftDerivedRefreshScan, parallel_resume_allowed, single_part_preagg_by_range_ok,
};
use sift_f2_derived::schedule_exec::clamp_refresh_telemetry;
use sift_pg_base::abi::counted::CountedArray;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::McxtOps;
use sift_pg_base::pg::McxtRef;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_f2_storage::storage::derived::split::{RangeSplit, StalePart};
/// Reports what a refresh planned and did, or that there was nothing to do.
pub(crate) unsafe fn derived_report_telemetry(
    totals: Option<&PlanTotals>,
    build: Option<&SiftDerivedBuild<'_>>,
    defer_reasons: u16,
) {
    let nothing = PlanTotals::default();
    let plan = totals.unwrap_or(&nothing);
    let read = build.map_or(0, |build| build.granules_read);
    let clamped = clamp_refresh_telemetry(plan.candidate_granules, read, plan.defer_reasons, defer_reasons);
    let telemetry = CRefreshTelemetry {
        candidate_granules: clamped.candidate_granules,
        decoded_granules: clamped.decoded_granules,
        defer_reasons: clamped.defer_reasons,
        candidate_rows: plan.candidate_rows,
        candidate_bytes: plan.candidate_bytes,
        decoded_bytes: build.map_or(0, |build| build.scanned_bytes),
        unique_written_bytes: build.map_or(0, |build| build.written_bytes),
        rebuild_reasons: plan.rebuild_reasons,
        ..CRefreshTelemetry::default()
    };
    // SAFETY: the report is read in the call.
    unsafe { sift_progress_build_refresh(&raw const telemetry) };
}
pub(crate) unsafe fn derived_parallel_refresh(
    heap: &sift_abi::HostRel,
    index: &sift_abi::HostRel,
    base: *const u8,
    previous: &SiftDerivedLedger,
    spec: *const crate::preagg::api::abi::CPreaggIndexSpec,
    dplan: &DirtyPlan<'_>,
    cap: u64,
    building: bool,
    phase: c_int,
    build: *mut SiftDerivedBuild<'_>,
    more: *mut bool,
    next_cursor: &mut SiftDerivedResumeCursor,
    did_work: *mut bool,
    defer_reasons: &mut u16,
) -> bool {
    unsafe {
        let ops = sift_derived_ops(Some(index));
        let is_preagg = sift_host_derived_ops_kind(ops) == SIFT_AM_PREAGG;
        let preagg = if is_preagg { spec.as_ref() } else { None };
        let has_lookup = preagg.is_some_and(|spec| !spec.lookup.decl.is_null());
        let granularity = preagg.map(|spec| spec.granularity);
        let by_granule = has_lookup || granularity == Some(SIFT_PREAGG_GRANULE as i32);
        let n = dplan.parts.len() as c_int;
        let max_workers = sift_derived_refresh_max_workers(heap, index);
        let lookup = (*build).lookup_view;
        if max_workers < 1
            || n == 0
            || sift_pg_sys::pg::IsInParallelMode()
            || !parallel_resume_allowed(by_granule, dplan.cursor.granule)
            || lookup.is_some_and(|view| view.snapshot().is_null())
        {
            return false;
        }
        let nu = n as usize;
        let parts = host_alloc_array::<SiftDerivedSourcePart>(nu, false);
        let state = host_alloc_array::<PartDisp>(nu, true);
        let mut split = RangeSplit::new_in(McxtRef::from_raw(ptr::null_mut()));
        let part_preagg = granularity == Some(SIFT_PREAGG_PART as i32);
        let mut scan = SiftDerivedRefreshScan {
            cap,
            par_min: if building { max_workers + 1 } else { 1 },
            preagg: preagg.is_some(),
            by_granule,
            part_preagg,
            granule_links: (*build).ledger.header.link_mode == SIFT_DERIVED_GRANULE_LINKS,
            ..SiftDerivedRefreshScan::default()
        };
        let can_range_split = by_granule || part_preagg;
        let dirty_parts =
            if can_range_split { ptr::null_mut() } else { host_alloc_array::<SiftDerivedSourcePart>(nu, false) };
        let base_rel = sift_host_derived_base_rel(base.cast());
        let att_bloom = preagg.map_or(0, |spec| spec.att_bloom);
        let mut ok = true;
        for i in 0..n {
            if !ok {
                break;
            }
            let pp = &dplan.parts[i as usize];
            parts.add(i as usize).write(pp.source);
            let (disp, action) = scan.step(pp.scan_part(), defer_reasons);
            let part = StalePart { at: i, source: &pp.source, dirty: pp.dirty_words() };
            state.add(i as usize).write(disp);
            if action == ScanAction::SplitDirty {
                let start_gran = if dplan.cursor.granule > 0
                    && pp.source.part.part_gen == dplan.cursor.src_gen
                    && dplan.cursor.granule < pp.source.part.ngranules
                {
                    dplan.cursor.granule
                } else {
                    0
                };
                let part_gen = pp.source.part.part_gen;
                if crate::pg_result_val(base_rel.cast::<sift_abi::HostRel>().as_ref(), || {
                    derived_part_needs_repack(previous, part_gen)
                }) {
                    if start_gran > 0 {
                        ok = false;
                    } else {
                        // Route only repacking parts to the serial post-parallel
                        // leader pass instead of aborting parallelism for all clean
                        // dirty parts.
                        state.add(i as usize).write(PartDisp::Lineage);
                    }
                } else {
                    let split_ok = crate::pg_result_val(base_rel.cast::<sift_abi::HostRel>().as_ref(), || {
                        split.split_part(&*base_rel.cast(), previous, part, att_bloom, start_gran)
                    });
                    if !split_ok {
                        ok = false;
                    } else if start_gran > 0 {
                        scan.deferred_before |= range_has_dirty(part.dirty, 0, start_gran);
                    }
                }
            } else if action == ScanAction::SplitAdd {
                pg_global::result(|| split.add_part(previous, part, pp.has_old));
            } else if action == ScanAction::Whole {
                dirty_parts.add((scan.ndirty_parts - 1) as usize).write(pp.source);
            } else if action == ScanAction::Abort {
                ok = false;
            }
        }
        let env = BuildEnv { heap: heap.as_ptr(), index: index.as_ptr(), base: base.cast(), spec, build: build.cast() };
        let mut ran = false;
        let ndirty = split.dirty().len() as c_int;
        if ok && scan.splits_ranges(ndirty, dplan.totals.candidate_granules) {
            if by_granule {
                let plans = &dplan.parts;
                pg_global::result(|| split.bisect(|at| plans[at as usize].dirty_words(), max_workers as usize + 1));
            }
            let nworkers = max_workers.min(split.dirty().len() as c_int - 1);
            if nworkers >= 1 {
                sift_maint_stage(phase, 0, scan.total_dirty as u64);
                ran = sift_derived_refresh_dirty_ranges(
                    BuildEnv { spec: preagg.map_or(ptr::null(), ptr::from_ref), ..env },
                    previous,
                    opt_slice(parts, nu),
                    split.dirty(),
                    split.priors(),
                    scan.has_patched,
                    nworkers,
                );
            } else if split.dirty().len() == 1 {
                let single_part = &sift_pg_base::guard::opt_slice(parts, nu)[split.dirty()[0].part_idx as usize];
                if single_part_preagg_by_range_ok(
                    by_granule,
                    part_preagg,
                    scan.ndirty_parts,
                    split.dirty().len() as c_int,
                    has_lookup,
                    preagg.is_some_and(|spec| !spec.dict_leaves.is_null()),
                    single_part.patched,
                    single_part.part.dv_blk != INVALID_BLOCK_NUMBER,
                    single_part.part.ngranules,
                ) {
                    sift_maint_stage(phase, 0, scan.total_dirty as u64);
                    ran = sift_derived_parallel_build(env, ptr::null(), slice::from_ref(single_part));
                }
            }
        } else if ok && !can_range_split && scan.ndirty_parts >= 2 {
            sift_maint_stage(phase, 0, scan.total_dirty as u64);
            ran = sift_derived_parallel_build(env, ptr::null(), opt_slice(dirty_parts, scan.ndirty_parts as usize));
        }
        if ran {
            let l = &(*build).ledger;
            let mut lineage_cursor = SiftDerivedResumeCursor::default();
            let (mut lineage_yielded, mut lineage_more, mut lineage_deferred) = (false, false, false);
            let mut sources = SourceRefresh {
                previous: Some(previous),
                preagg: is_preagg,
                by_granule: l.header.link_mode == SIFT_DERIVED_GRANULE_LINKS,
                merges: sift_host_derived_ops_has_merge(ops),
                pending: None,
            };
            (*build).rebuilt_batches += if can_range_split { l.n as u64 } else { scan.ndirty_parts as u64 };
            (*build).written_bytes += (*build).source_written_bytes;
            (*build).source_written_bytes = 0;
            let state_s = sift_pg_base::guard::opt_slice(state, (n) as usize);
            for (pp, &disp) in dplan.parts.iter().zip(state_s) {
                let (source, src_gen) = (&pp.source, pp.source.part.part_gen);
                let disp = match disp {
                    PartDisp::Rebuild => continue,
                    PartDisp::Lineage if lineage_yielded => {
                        lineage_deferred = true;
                        *defer_reasons |= SIFT_DDEFER_BUDGET;
                        if pp.has_old && pp.covered { PartDisp::DeferredCarry } else { PartDisp::DeferredPending }
                    }
                    disp => disp,
                };
                let old = crate::pg_result_val(Some(index), || match sources.previous {
                    Some(previous) if pp.has_old && matches!(disp, PartDisp::UnsettledCarry | PartDisp::Lineage) => {
                        Ok(previous.find(src_gen)?.map(|(_, record)| record))
                    }
                    _ => Ok(None),
                });
                let old = old.as_ref();
                if disp != PartDisp::Lineage {
                    crate::pg_result(index.as_ptr(), || sources.carry(disp, source, old, None, &mut *build));
                    continue;
                }
                (*build).global_member_invalidated |= is_global_member(old);
                let start = SourceStart::of(&*build);
                (*build).plan_dirty = pp.dirty;
                let merged = sift_host_derived_ops_merge_or_build(
                    ops,
                    heap,
                    index,
                    base,
                    spec,
                    source,
                    Some(previous),
                    build.cast(),
                );
                (*build).plan_dirty = CountedArray::default();
                let end = crate::pg_result_val(Some(index), || sources.finish(source, old, start, merged, &mut *build));
                lineage_cursor = end.cursor;
                lineage_yielded = end.yielded;
                lineage_more |= end.more;
                if lineage_yielded {
                    *defer_reasons |= SIFT_DDEFER_BUDGET;
                }
            }
            for record in split.carried() {
                crate::pg_result(index.as_ptr(), || (*build).append(record, true));
                (*build).reused_batches += 1;
                (*build).count_carried_rows(record.part.nrows);
                #[cfg(feature = "testing")]
                {
                    sift_preagg_refresh_stats.summary_granules_reused += i64::from(record.granule_span());
                }
            }
            crate::pg_result(base_rel.cast(), || {
                sources.end(base_rel.cast(), sift_maint_step_lock_waiter(), &mut *build)
            });
            order_ledger(&mut (*build).ledger);
            if sift_maint_step_lock_waiter() {
                *defer_reasons |= SIFT_DDEFER_LOCK_WAITER;
            } else {
                sift_maint_stage(phase, scan.ndirty_parts as u64, scan.total_dirty as u64);
            }
            did_work.write(true);
            let (m, cursor) = scan.outcome(lineage_cursor, lineage_more || lineage_deferred, dplan.target_gen);
            if let Some(cursor) = cursor {
                *next_cursor = cursor;
            }
            more.write(m);
            if m {
                (*build).global_member_invalidated = true;
            }
        }
        split.free();
        sift_pg_base::guard::free_opt(dirty_parts);
        sift_host_free(state);
        sift_host_free(parts);
        ran
    }
}
