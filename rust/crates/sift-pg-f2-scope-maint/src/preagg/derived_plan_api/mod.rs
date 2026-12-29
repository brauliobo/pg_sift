pub(crate) use crate::f2::preagg::api::am::sift_f2c_current_mem_ctx;
pub(crate) use crate::f2::preagg::derived_maint_api::refresh::{
    sift_derived_ops, sift_derived_parallel_build,
};
pub(crate) use crate::f2::preagg::pdl::derived_par::sift_derived_refresh_max_workers;
pub(crate) use crate::f2::preagg::pdl::derived_run::{
    sift_derived_guard_in_parallel, sift_host_derived_index_has_lookup,
};
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_f2_storage::storage::lookup::impact::SiftLookupPlanCtxInitArgs;
#[inline]
pub(crate) unsafe fn sift_host_derived_launch_dirty_ranges(
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
    base: *const u8,
    spec: *const crate::preagg::api::abi::CPreaggIndexSpec,
    previous: &SiftDerivedLedger,
    parts: *const SiftDerivedSourcePart,
    n: c_int,
    split: *const SiftPreaggSplitOut,
    has_patched: bool,
    nworkers: c_int,
    build: *mut c_void,
) -> bool {
    unsafe {
        crate::f2::preagg::pdl::derived_par::sift_host_derived_launch_dirty_ranges(
            heap,
            index,
            base.cast(),
            spec,
            previous,
            parts,
            n,
            split.cast(),
            has_patched,
            nworkers,
            build.cast(),
        )
    }
}
pub(crate) use crate::f2::preagg::derived_ledger_api::dir::sift_bsort_next_raw;
pub(crate) use crate::host::{sift_maint_step_active, sift_maint_step_lock_waiter};
#[inline]
pub(crate) fn sift_maint_stage(phase: c_int, done: u64, total: u64) {
    crate::host::sift_maint_stage(phase as _, done, total)
}
pub(super) use crate::f2::preagg::derived_host_plan::{
    sift_host_derived_plan_collect_sources, sift_host_derived_preagg_spec_meta,
};
pub(super) use crate::f2::preagg::derived_run::{
    SiftHostDerivedOpsMergeOrBuildArgs, sift_host_derived_base_is_table_global,
    sift_host_derived_base_rel, sift_host_derived_ops_check_source,
    sift_host_derived_ops_has_check_source, sift_host_derived_ops_has_merge,
    sift_host_derived_ops_kind, sift_host_derived_ops_merge_or_build,
    sift_host_derived_ops_reuse_part, sift_host_derived_repalloc_sources,
};
pub(super) use crate::f2::preagg::part::pg_memctx_switch as MemoryContextSwitchTo;
pub(super) use crate::f2::preagg::trampoline::sift_derived_rec_get_try;
pub mod dv_bits;
pub mod dv_diff;
pub mod par_exec;
pub mod par_refresh;
pub mod sched_exec;
use super::api::cd_stamp::sift_preagg_cd_source_current;
use super::derived_ledger_api::{
    derived_cursor_before, record_granule_span, sift_derived_get, sift_derived_lower,
    sift_derived_next_record,
};
use super::derived_maint_api::inspect::derived_ledger_gens;
use crate::c::sift_host_free;
pub(super) use crate::f2::consts::{SIFT_DPART_DEFERRED_PENDING, SIFT_DPART_UNSETTLED_CARRY};
pub(super) use crate::f2::preagg::common::{
    SIFT_AM_PREAGG, SIFT_DDEFER_BUDGET, SIFT_DDEFER_LOCK_WAITER, SIFT_DERIVED_GRANULE_LINKS,
    SIFT_DPART_LINEAGE, SIFT_DPART_REBUILD, SIFT_PREAGG_GRANULE, SIFT_PREAGG_PART,
};
use crate::f2::preagg::common::{
    SIFT_DERIVED_BATCH_CD, SIFT_DERIVED_READY, SIFT_DERIVED_SRC_PATCHED,
};
use crate::guard::opt_slice;
use crate::host::{host_alloc_bytes, sift_lookup_plan_ctx_end, sift_lookup_plan_ctx_init};
use crate::preagg::api::am::sift_preagg_certified_lookup_current;
use crate::preagg::derived::abi::{
    SiftDerivedLedger, SiftDerivedPartPlan, SiftDerivedRecord, SiftDerivedResumeCursor,
    SiftDerivedSourcePart,
};
use crate::preagg::derived::epochs::SiftDerivedEpoch;
use crate::preagg::derived::io::SiftRecGetTryFn;
use crate::preagg::derived::io_read::sift_rs_derived_unsettled_carry_ok;
use crate::preagg::derived::ledger::to_wire_epoch;
use crate::preagg::lookup::route::SiftPlanBudget;
use crate::shared::CPreaggSplitOut as SiftPreaggSplitOut;
use crate::shared::{CDerivedListBuildView, CLookupPlanCtx};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
pub(crate) use par_refresh::*;
use sift_abi::format::SIFT_PART_FLAG_DV_SETTLED;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_f2_derived::ledger_ops::cmp_epoch;
pub(super) const SIFT_DSCAN_KEEP: c_int = 0;
pub(super) const SIFT_DSCAN_SPLIT_DIRTY: c_int = 1;
pub(super) const SIFT_DSCAN_SPLIT_ADD: c_int = 2;
pub(super) const SIFT_DSCAN_WHOLE: c_int = 3;
pub(super) const SIFT_DSCAN_ABORT: c_int = 4;
use crate::f2::consts::SIFT_PREAGG_DEAD_PCT;
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CDerivedDirtyPlan {
    pub cx: *mut sift_abi::HostMemCtx,
    pub parts: *mut SiftDerivedPartPlan,
    pub nparts: c_int,
    pub _pad0: u32,
    pub total_rows: u64,
    pub dirty_parts: u64,
    pub dirty_rows: u64,
    pub candidate_granules: u64,
    pub candidate_rows: u64,
    pub candidate_bytes: u64,
    pub est_rewrite_bytes: u64,
    pub admit_bytes: u64,
    pub lookup_dirty_parts: u64,
    pub lookup_dirty_granules: u64,
    pub lookup_kinds: u32,
    pub rebuild_reasons: u16,
    pub defer_reasons: u16,
    pub has_work_after: bool,
    pub plan_budget_deferred: bool,
    pub _pad1: [u8; 6],
    pub last_planned_gen: u64,
    pub cursor: SiftDerivedResumeCursor,
    pub target_gen: u64,
}
const _: () = assert!(size_of::<CDerivedDirtyPlan>() == 152);
#[derive(Copy, Clone, Debug, Default)]
pub struct CPlanSpecMeta {
    pub granularity: c_int,
    pub ncols: c_int,
    pub has_lookup: bool,
    pub has_predicate: bool,
    pub has_dict_leaves: bool,
    pub _pad0: u8,
    pub _pad1: u32,
    pub att_bloom: u64,
}
/// C-ABI mirror of `SiftRefreshTelemetry` (`src/core/f2/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CRefreshTelemetry {
    pub candidate_granules: u32,
    pub decoded_granules: u32,
    pub candidate_rows: u64,
    pub candidate_bytes: u64,
    pub decoded_bytes: u64,
    pub unique_written_bytes: u64,
    pub rebuild_reasons: u16,
    pub defer_reasons: u16,
    pub _pad0: u32,
}
unsafe extern "C" {
    #[cfg(feature = "testing")]
    pub(super) static mut sift_test_dirty_plan_builds: u64;
    #[cfg(feature = "testing")]
    pub(super) static sift_test_derived_change_audit: bool;
}
pub(super) use crate::f2::preagg::api::delta_merge::sift_mem_allocset_create;
pub(super) use crate::f2::preagg::common::MemoryContextDelete;
pub(super) use sift_pg_core::sys::runtime::spool::sift_spool_close;
pub(crate) unsafe fn derived_records_unsettled_carry_ok(
    previous: *const SiftDerivedLedger,
    src_gen: u64,
    by_granule: bool,
) -> bool {
    if previous.is_null() {
        return false;
    }
    let mut ok = false;
    unsafe {
        let pos = sift_derived_lower(previous, src_gen);
        let get_fn: SiftRecGetTryFn = sift_derived_rec_get_try;
        pg_global::result(|| {
            sift_rs_derived_unsettled_carry_ok(previous, get_fn, pos, src_gen, by_granule, &mut ok)
        });
    }
    ok
}
pub(crate) unsafe fn derived_epochs_sufficient(
    index: *mut sift_abi::HostRel,
    ops: *const c_void,
    meta: *const c_void,
    ledger: *const SiftDerivedLedger,
) -> bool {
    unsafe {
        if (*ledger).header.derived_state != SIFT_DERIVED_READY {
            return false;
        }
        if sift_host_derived_ops_kind(ops.cast()) == SIFT_AM_PREAGG
            && sift_host_derived_ops_has_check_source(ops.cast())
            && sift_host_derived_index_has_lookup(index)
        {
            return sift_preagg_certified_lookup_current(index, meta, ledger);
        }
        true
    }
}
pub(crate) struct SiftDerivedSourceCurrentArgs {
    pub(crate) index: *mut sift_abi::HostRel,
    pub(crate) base: *const u8,
    pub(crate) ops: *const c_void,
    pub(crate) ledger: *const SiftDerivedLedger,
    pub(crate) source: *const SiftDerivedSourcePart,
    pub(crate) old: *const SiftDerivedRecord,
    pub(crate) cd_base: *const c_void,
    pub(crate) plan: *const sift_abi::handles::Plan,
    pub(crate) spec: *const crate::preagg::api::abi::CPreaggIndexSpec,
}
pub(crate) unsafe fn sift_derived_source_current(
    SiftDerivedSourceCurrentArgs {
        index,
        base,
        ops,
        ledger,
        source,
        old,
        cd_base,
        plan,
        spec,
    }: SiftDerivedSourceCurrentArgs,
) -> bool {
    crate::f2::preagg::common::f2c_phase_visit(crate::f2::consts::F2C_PV_DER_SOURCE_CURRENT);
    unsafe {
        let (lr, sr) = (&*ledger, &*source);
        let (mut validated, mut has_cd) = (false, sr.patched);
        if !old.is_null()
            && lr.validated.count != 0
            && lr.header.link_mode == SIFT_DERIVED_GRANULE_LINKS
            && (lr.resume.src_gen != 0 || lr.validated.count <= (lr.n as u32))
            && !lr.epochs.is_null()
        {
            let key = to_wire_epoch(&SiftDerivedEpoch {
                src_gen: sr.part.part_gen,
                dv_gen: 0,
                ndead: 0,
                part_id: sr.part_id,
                settled: 0,
            });
            let eps = opt_slice(lr.epochs, lr.validated.count as usize);
            if let Ok(idx) = eps.binary_search_by(|e| cmp_epoch(&to_wire_epoch(e), &key)) {
                let e = &eps[idx];
                let want_dv_gen = if sr.part.dv_blk != INVALID_BLOCK_NUMBER {
                    sr.part.dv_gen
                } else {
                    0
                };
                validated = e.dv_gen == want_dv_gen
                    && e.ndead == sr.part.ndead
                    && e.settled
                        == u32::from((sr.part.flags & (SIFT_PART_FLAG_DV_SETTLED as u16)) != 0);
            }
        }
        if validated
            && !has_cd
            && !lr.has_batch_cd
            && derived_epochs_sufficient(index, ops, ptr::null(), ledger)
        {
            return true;
        }
        if (!validated && !sift_host_derived_ops_reuse_part(ops.cast(), index, source, old))
            || !sift_host_derived_ops_check_source(ops.cast(), index, base, old, lr.verdict)
        {
            return false;
        }
        let or = &*old;
        has_cd |= (or.link.flags & SIFT_DERIVED_BATCH_CD) != 0;
        let kind = sift_host_derived_ops_kind(ops.cast());
        if lr.header.link_mode != SIFT_DERIVED_GRANULE_LINKS {
            return !has_cd
                || kind != SIFT_AM_PREAGG
                || ((or.link.flags & SIFT_DERIVED_SRC_PATCHED) != 0
                    && sr.patched
                    && sift_host_derived_base_is_table_global(index, cd_base.cast()))
                || sift_preagg_cd_source_current(
                    index,
                    cd_base.cast(),
                    spec,
                    plan,
                    ledger,
                    source,
                );
        }
        let mut covered = record_granule_span(or);
        let mut item = SiftDerivedRecord::default();
        let start = sift_derived_lower(ledger, or.link.src_gen) + 1;
        for i in start..lr.n {
            let r = &*sift_derived_get(ledger, i, &raw mut item);
            if r.link.src_gen != or.link.src_gen {
                break;
            }
            if (!validated && !sift_host_derived_ops_reuse_part(ops.cast(), index, source, r))
                || !sift_host_derived_ops_check_source(ops.cast(), index, base, r, lr.verdict)
            {
                return false;
            }
            has_cd |= (r.link.flags & SIFT_DERIVED_BATCH_CD) != 0;
            covered += record_granule_span(r);
        }
        if covered != sr.part.ngranules {
            return false;
        }
        !has_cd
            || kind != SIFT_AM_PREAGG
            || sift_preagg_cd_source_current(index, cd_base.cast(), spec, plan, ledger, source)
    }
}
pub(crate) struct DerivedSourceCheckedArgs {
    pub(crate) cd_base: *const c_void,
    pub(crate) plan: *const sift_abi::handles::Plan,
    pub(crate) spec: *const crate::preagg::api::abi::CPreaggIndexSpec,
}
impl DerivedSourceCheckedArgs {
    #[inline(always)]
    pub(crate) fn new(
        cd_base: *const c_void,
        plan: *const sift_abi::handles::Plan,
        spec: *const crate::preagg::api::abi::CPreaggIndexSpec,
    ) -> Self {
        Self {
            cd_base,
            plan,
            spec,
        }
    }
}

pub(crate) unsafe fn derived_source_checked(
    index: *mut sift_abi::HostRel,
    base: *const u8,
    ops: *const c_void,
    ledger: *const SiftDerivedLedger,
    source: *const SiftDerivedSourcePart,
    old: *const SiftDerivedRecord,
    DerivedSourceCheckedArgs {
        cd_base,
        plan,
        spec,
    }: DerivedSourceCheckedArgs,
) -> bool {
    unsafe {
        if !(*source).unchanged {
            return sift_derived_source_current(SiftDerivedSourceCurrentArgs {
                index,
                base,
                ops,
                ledger,
                source,
                old,
                cd_base,
                plan,
                spec,
            });
        }
        #[cfg(feature = "testing")]
        if sift_test_derived_change_audit {
            debug_assert!(sift_derived_source_current(SiftDerivedSourceCurrentArgs {
                index,
                base,
                ops,
                ledger,
                source,
                old,
                cd_base,
                plan,
                spec
            }));
        }
        true
    }
}
pub(crate) unsafe fn derived_part_needs_repack(
    previous: *const SiftDerivedLedger,
    part_gen: u64,
) -> bool {
    if previous.is_null() {
        return false;
    }
    unsafe {
        let mut seen = [(0u64, 0u64, 0u64, 0u64); 64];
        let (mut nseen, mut nrecs) = (0usize, 0usize);
        let mut pos = sift_derived_lower(previous, part_gen);
        let mut rec = SiftDerivedRecord::default();
        while sift_derived_next_record(previous, part_gen, &mut pos, &raw mut rec) {
            let r = &rec;
            let (pid, rec_total) = (r.link.derived_gen, u64::from(r.part.ngranules));
            let rec_live = u64::from(record_granule_span(r));
            if pid == 0 || rec_total == 0 {
                continue;
            }
            nrecs += 1;
            let mut found = false;
            if nseen > 0 && seen[nseen - 1].0 == pid {
                seen[nseen - 1].2 += rec_live;
                found = true;
            } else {
                for entry in seen.iter_mut().take(nseen) {
                    if entry.0 == pid {
                        entry.2 += rec_live;
                        found = true;
                        break;
                    }
                }
            }
            if !found {
                if nseen == 64 {
                    return true;
                }
                seen[nseen] = (pid, rec_total, rec_live, r.part.nbytes);
                nseen += 1;
            }
        }
        if nrecs == 0 {
            return false;
        }
        let mut total_bytes = 0u64;
        for &(pid, total, live, nbytes) in seen.iter().take(nseen) {
            let _ = pid;
            total_bytes = total_bytes.saturating_add(nbytes);
            if total > live && (total - live) * 100 >= total * SIFT_PREAGG_DEAD_PCT {
                return true;
            }
        }
        sift_f2_preagg::merge_plan::is_small_payload_fragmented(nseen, total_bytes)
    }
}
pub(crate) struct SiftDerivedDirtyPlanBuildArgs {
    pub(crate) heap: *mut sift_abi::HostRel,
    pub(crate) index: *mut sift_abi::HostRel,
    pub(crate) base: *const u8,
    pub(crate) ops: *const c_void,
    pub(crate) spec: *const crate::preagg::api::abi::CPreaggIndexSpec,
    pub(crate) previous: *const SiftDerivedLedger,
    pub(crate) plan: *const sift_abi::handles::Plan,
    pub(crate) lookup_view: *mut CDerivedListBuildView,
    pub(crate) verdict: *mut c_void,
    pub(crate) sources: *const SiftDerivedSourcePart,
    pub(crate) nsources: c_int,
    pub(crate) allow_reuse: bool,
    pub(crate) for_health: bool,
    pub(crate) note_stats: bool,
    pub(crate) cursor: SiftDerivedResumeCursor,
    pub(crate) scan_cap: u64,
    pub(crate) out: *mut CDerivedDirtyPlan,
}
pub(crate) unsafe fn sift_derived_dirty_plan_build(
    SiftDerivedDirtyPlanBuildArgs {
        heap,
        index,
        base,
        ops,
        spec,
        previous,
        mut plan,
        lookup_view,
        verdict,
        mut sources,
        nsources,
        allow_reuse,
        for_health,
        note_stats,
        mut cursor,
        scan_cap,
        out,
    }: SiftDerivedDirtyPlanBuildArgs,
) {
    unsafe {
        let outer = sift_f2c_current_mem_ctx().cast::<u8>();
        let cx = sift_mem_allocset_create(outer.cast(), c"sift derived dirty plan".as_ptr());
        let is_preagg = sift_host_derived_ops_kind(ops.cast()) == SIFT_AM_PREAGG;
        let preagg = if is_preagg { spec } else { ptr::null() };
        let mut sm = CPlanSpecMeta::default();
        if !preagg.is_null() {
            sift_host_derived_preagg_spec_meta(preagg, &mut sm);
        }
        let by_granule = !preagg.is_null()
            && (sm.granularity == SIFT_PREAGG_GRANULE as i32
                || sm.has_lookup
                || (!previous.is_null()
                    && (*previous).header.link_mode == SIFT_DERIVED_GRANULE_LINKS));
        let mut budget = SiftPlanBudget {
            cap: if !for_health && sift_maint_step_active() && scan_cap > 0 && scan_cap < u64::MAX {
                scan_cap.max(256 * 1024)
            } else {
                0
            },
            spent: 0,
            exhausted: false,
        };
        let mut lctx = CLookupPlanCtx::default();
        ptr::write_bytes(out, 0, 1);
        #[cfg(feature = "testing")]
        {
            sift_test_dirty_plan_builds += 1;
        }
        (*out).cx = cx.cast();
        (*out).cursor = cursor;
        MemoryContextSwitchTo(cx.cast());
        let mut n = nsources;
        if sources.is_null() {
            sources = sift_host_derived_plan_collect_sources(
                base.cast(),
                ops,
                preagg,
                &mut *(&raw mut plan).cast(),
                cx.cast(),
                &mut n,
            );
        }
        (*out).nparts = n;
        (*out).parts =
            host_alloc_bytes((n.max(1) as usize) * size_of::<SiftDerivedPartPlan>(), true)
                .cast::<SiftDerivedPartPlan>();
        if !for_health && n > 0 {
            let tgt = if (cursor.flags & 0x8000_0000) != 0 && cursor.src_gen != 0 {
                cursor.src_gen + u64::from(cursor.flags & 0x7FFF_FFFF)
            } else {
                0
            };
            (*out).target_gen = if tgt != 0 {
                tgt
            } else {
                (*sources.add((n - 1) as usize)).part.part_gen
            };
        }
        if !lookup_view.is_null() && !preagg.is_null() && !previous.is_null() && allow_reuse {
            sift_lookup_plan_ctx_init(SiftLookupPlanCtxInitArgs {
                lctx: &mut lctx,
                index,
                spec: preagg.cast(),
                ledger: previous,
                view: lookup_view,
                verdict,
                cx: cx.cast(),
                budget: &mut budget,
            });
        }
        let mut matched_gens: c_int = 0;
        let mut in_window_done: c_int = 0;
        let skip_check_src = !lookup_view.is_null();
        for i in 0..n {
            let pp = (*out).parts.add(i as usize);
            let src = sources.add(i as usize);
            let before = !for_health && derived_cursor_before(&cursor, (*src).part.part_gen);
            let after =
                !for_health && (*out).target_gen != 0 && (*src).part.part_gen > (*out).target_gen;
            dv_diff::plan_step_part(dv_diff::PlanStepPartArgs {
                heap,
                index,
                base,
                ops,
                skip_check_src,
                preagg,
                sm: &sm,
                previous,
                plan,
                lookup_view,
                verdict,
                lctx: &mut lctx,
                budget: &mut budget,
                source: src,
                allow_reuse,
                for_health,
                note_stats,
                by_granule,
                cursor,
                scan_cap,
                before,
                after,
                pp,
                out,
                matched_gens: &mut matched_gens,
                in_window_done: &mut in_window_done,
            });
        }
        if !for_health
            && !(*out).has_work_after
            && !(*out).plan_budget_deferred
            && cursor.src_gen != 0
        {
            cursor = SiftDerivedResumeCursor::default();
            matched_gens = 0;
            in_window_done = 0;
            (*out).total_rows = 0;
            (*out).dirty_parts = 0;
            (*out).dirty_rows = 0;
            (*out).candidate_granules = 0;
            (*out).candidate_rows = 0;
            (*out).candidate_bytes = 0;
            (*out).est_rewrite_bytes = 0;
            (*out).admit_bytes = 0;
            (*out).lookup_dirty_parts = 0;
            (*out).lookup_dirty_granules = 0;
            (*out).lookup_kinds = 0;
            (*out).rebuild_reasons = 0;
            (*out).defer_reasons = 0;
            (*out).has_work_after = false;
            (*out).plan_budget_deferred = false;
            (*out).last_planned_gen = 0;
            (*out).cursor = cursor;
            (*out).target_gen = if n > 0 {
                (*sources.add((n - 1) as usize)).part.part_gen
            } else {
                0
            };
            for i in 0..n {
                let pp = (*out).parts.add(i as usize);
                if !(*pp).before_cursor && !(*pp).after_target {
                    if (*pp).has_old {
                        matched_gens += 1;
                    }
                    dv_diff::plan_accum_part(&mut *out, &mut *pp, false, false, false);
                    continue;
                }
                if !(*pp).dirty_bits.is_null() {
                    sift_host_free((*pp).dirty_bits);
                }
                dv_diff::plan_step_part(dv_diff::PlanStepPartArgs {
                    heap,
                    index,
                    base,
                    ops,
                    skip_check_src,
                    preagg,
                    sm: &sm,
                    previous,
                    plan,
                    lookup_view,
                    verdict,
                    lctx: &mut lctx,
                    budget: &mut budget,
                    source: sources.add(i as usize),
                    allow_reuse,
                    for_health,
                    note_stats,
                    by_granule,
                    cursor,
                    scan_cap,
                    before: false,
                    after: false,
                    pp,
                    out,
                    matched_gens: &mut matched_gens,
                    in_window_done: &mut in_window_done,
                });
            }
        }
        sift_lookup_plan_ctx_end(&mut lctx);
        if for_health && allow_reuse && !previous.is_null() && (*out).dirty_parts == 0 {
            let prev_gens = derived_ledger_gens(previous);
            if prev_gens > matched_gens {
                let diff = (prev_gens - matched_gens) as u64;
                (*out).dirty_parts = diff;
                (*out).candidate_granules = diff;
            }
        }
        MemoryContextSwitchTo(outer.cast());
    }
}
