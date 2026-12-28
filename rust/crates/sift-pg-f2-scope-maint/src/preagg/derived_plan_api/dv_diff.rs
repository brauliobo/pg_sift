use super::super::derived_ledger_api::{
    record_granule_span, sift_derived_lower, sift_derived_next_record, sift_derived_record,
};
use super::dv_bits::{DiffPreaggDvBitsArgs, check_part_lineage, diff_preagg_dv_bits};
use super::{
    CDerivedDirtyPlan, CPlanSpecMeta, MemoryContextDelete, MemoryContextSwitchTo,
    derived_records_unsettled_carry_ok, derived_source_checked, sift_f2c_current_mem_ctx,
    sift_host_derived_ops_has_merge, sift_mem_allocset_create,
};
use crate::c::sift_host_free;
use crate::f2::preagg::common::{
    SIFT_DERIVED_BATCH_CD, SIFT_DERIVED_GRANULE_LINKS, SIFT_DERIVED_PART_PARTIALS,
};
use crate::f2::preagg::derived_run::sift_host_derived_step_budget_spent;
use crate::host::{
    SiftLookupPlanPartArgs, host_alloc_bytes, sift_lookup_plan_part, sift_maint_step_active,
};
use crate::preagg::api::am::{SiftPreaggValidateLookupArgs, sift_preagg_validate_lookup};
use crate::preagg::derived::abi::{
    SiftDerivedLedger, SiftDerivedPartPlan, SiftDerivedRecord, SiftDerivedResumeCursor,
    SiftDerivedSourcePart,
};
use crate::preagg::derived::io_read::{
    SiftRsDerivedFullPartDirtyRowsArgs, sift_rs_derived_full_part_dirty_rows,
};
use crate::preagg::derived_plan_api::DerivedSourceCheckedArgs;
use crate::preagg::lookup::route::{SiftPlanBudget, sift_plan_budget_charge};
use crate::shared::{CDerivedListBuildView, CLookupPartImpact, CLookupPlanCtx};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::format::SIFT_PART_FLAG_DV_SETTLED;
use sift_abi::pg::{BLCKSZ, INVALID_BLOCK_NUMBER};
use sift_pg_base::pg::frame::global as pg_global;
const SIFT_DREBUILD_NEW_PART: u16 = 1u16 << 0;
const SIFT_DREBUILD_FULL_PART: u16 = 128;
use crate::f2::preagg::common::{
    SIFT_DREBUILD_COL_DELTA, SIFT_DREBUILD_DV, SIFT_DREBUILD_UNSETTLED_DV,
};
const SIFT_DREBUILD_LOOKUP: u16 = 16;
use crate::f2::preagg::common::{
    SIFT_DDEFER_BUDGET, SIFT_DREBUILD_DICT_OR_META, SIFT_DREBUILD_LINEAGE,
};
const SIFT_DDEFER_CURSOR: u16 = 4;
const SIFT_DDEFER_UNSETTLED_CARRY: u16 = 1u16 << 3;
#[inline]
unsafe fn mark_range(bits: *mut u64, start: u32, count: u32) {
    for g in start..(start + count) {
        unsafe { *bits.add((g / 64) as usize) |= 1u64 << (g % 64) };
    }
}
#[inline]
fn derived_dirty_rows(dead_rows: u64, affected_rows: u64, has_non_dead_dirty: bool) -> u64 {
    if has_non_dead_dirty {
        dead_rows.max(affected_rows)
    } else {
        dead_rows
    }
}
#[inline]
fn part_admit_bytes(pp: &SiftDerivedPartPlan) -> u64 {
    if pp.reuse || pp.unsettled_carry {
        0
    } else if pp.has_lineage {
        pp.est_rewrite_bytes
    } else {
        pp.candidate_bytes
    }
}
unsafe fn ledger_part_bytes(ledger: *const SiftDerivedLedger, src_gen: u64) -> u64 {
    if ledger.is_null() {
        return 0;
    }
    unsafe {
        let mut bytes = 0u64;
        let mut pos = sift_derived_lower(ledger, src_gen);
        let mut item = SiftDerivedRecord::default();
        while sift_derived_next_record(ledger, src_gen, &mut pos, &raw mut item) {
            bytes += (&item).part.nbytes;
        }
        bytes
    }
}
unsafe fn part_has_batch_cd(previous: *const SiftDerivedLedger, pgen: u64) -> bool {
    if previous.is_null() {
        return false;
    }
    unsafe {
        let mut pos = sift_derived_lower(previous, pgen);
        let mut item = SiftDerivedRecord::default();
        while sift_derived_next_record(previous, pgen, &mut pos, &raw mut item) {
            if ((&item).link.flags & SIFT_DERIVED_BATCH_CD) != 0 {
                return true;
            }
        }
        false
    }
}
unsafe fn plan_set_full_part(
    pp: *mut SiftDerivedPartPlan,
    source: *const SiftDerivedSourcePart,
    old: *const SiftDerivedRecord,
    ng: u32,
    dirty_bits: *mut u64,
) {
    unsafe {
        sift_pg_base::guard::free_opt(dirty_bits);
        (*pp).dirty_granules = ng;
        let old_ndead = if !old.is_null() {
            (*old).link.src_ndead
        } else {
            0
        };
        let (mut dr, mut rr) = (0u64, (*pp).rebuild_reasons);
        pg_global::result(|| {
            sift_rs_derived_full_part_dirty_rows(SiftRsDerivedFullPartDirtyRowsArgs {
                has_old: !old.is_null(),
                src_nrows: (*source).part.nrows,
                src_ndead: (*source).part.ndead,
                old_ndead: u64::from(old_ndead),
                lookup_dirty_granules: (*pp).lookup_dirty_granules,
                rebuild_reasons: rr,
                patched: (*source).patched,
                dirty_rows_out: &mut dr,
                reasons_out: &mut rr,
            })
        });
        (*pp).dirty_rows = dr;
        (*pp).rebuild_reasons = rr;
        (*pp).candidate_rows = (*source).part.nrows;
        (*pp).candidate_bytes = (*source).part.nbytes;
        (*pp).est_rewrite_bytes = (*source).part.nbytes;
    }
}
struct PlanOnePartArgs<'a0, 'a1, 'a2> {
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
    base: *const u8,
    ops: *const c_void,
    skip_check_src: bool,
    preagg: *const crate::preagg::api::abi::CPreaggIndexSpec,
    sm: &'a0 CPlanSpecMeta,
    previous: *const SiftDerivedLedger,
    plan: *const sift_abi::handles::Plan,
    lookup_view: *mut CDerivedListBuildView,
    verdict: *mut c_void,
    lctx: *mut CLookupPlanCtx,
    budget: &'a1 mut SiftPlanBudget,
    source: *const SiftDerivedSourcePart,
    allow_reuse: bool,
    for_health: bool,
    note_stats: bool,
    by_granule: bool,
    cursor: SiftDerivedResumeCursor,
    defer_by_cursor: bool,
    pp: *mut SiftDerivedPartPlan,
    matched_gens: &'a2 mut c_int,
}
unsafe fn plan_one_part(
    PlanOnePartArgs {
        heap,
        index,
        base,
        ops,
        skip_check_src,
        preagg,
        sm,
        previous,
        plan,
        lookup_view,
        verdict,
        lctx,
        budget,
        source,
        allow_reuse,
        for_health,
        note_stats,
        by_granule,
        cursor,
        defer_by_cursor,
        pp,
        matched_gens,
    }: PlanOnePartArgs<'_, '_, '_>,
) {
    unsafe {
        let sr = &*source;
        let pgen = sr.part.part_gen;
        let ng = sr.part.ngranules.max(1);
        let nwords = (ng + 63) / 64;
        let has_dv = sr.part.dv_blk != INVALID_BLOCK_NUMBER;
        let unsettled = has_dv && (sr.part.flags & (SIFT_PART_FLAG_DV_SETTLED as u16)) == 0;
        let old = if !previous.is_null() {
            sift_derived_record(previous, pgen)
        } else {
            ptr::null()
        };
        let covered = previous.is_null()
            || (*previous).header.link_mode != SIFT_DERIVED_GRANULE_LINKS
            || (!old.is_null() && record_granule_span(&*old) > 0);
        ptr::write_bytes(pp, 0, 1);
        (*pp).source = *sr;
        (*pp).has_old = !old.is_null();
        (*pp).covered = covered;
        (*pp).ngranules = ng;
        if !old.is_null() {
            *matched_gens += 1;
        }
        let _ = sift_plan_budget_charge(budget, size_of::<SiftDerivedRecord>() as u64);
        let base_current = allow_reuse
            && !old.is_null()
            && covered
            && check_source_current(
                (index, base, skip_check_src, ops.cast()),
                (previous, source, old),
                (plan, preagg),
            );
        if defer_by_cursor {
            if base_current
                && (lookup_view.is_null()
                    || sift_lookup_plan_part(SiftLookupPlanPartArgs {
                        index,
                        base,
                        spec: preagg.cast(),
                        source,
                        ledger: previous,
                        view: lookup_view,
                        verdict,
                        lctx,
                        stop_on_first_dirty: true,
                        note_stats: false,
                        dirty_bits: ptr::null_mut(),
                        impact: ptr::null_mut(),
                    }))
            {
                (*pp).reuse = true;
                (*pp).source.reuse = true;
                return;
            }
            (*pp).dirty_granules = ng;
            (*pp).candidate_rows = sr.part.nrows;
            (*pp).candidate_bytes = sr.part.nbytes;
            (*pp).est_rewrite_bytes = sr.part.nbytes;
            (*pp).rebuild_reasons |= if old.is_null() {
                SIFT_DREBUILD_NEW_PART
            } else {
                SIFT_DREBUILD_FULL_PART
            };
            return;
        }
        let mut dirty_bits: *mut u64 = ptr::null_mut();
        let mut lookup_current = true;
        if !lookup_view.is_null() && !preagg.is_null() && !old.is_null() && covered && allow_reuse {
            dirty_bits = host_alloc_bytes((nwords as usize) * size_of::<u64>(), true).cast::<u64>();
            let mut limpact = CLookupPartImpact::default();
            lookup_current = sift_preagg_validate_lookup(SiftPreaggValidateLookupArgs {
                index,
                base,
                spec: preagg,
                source,
                ledger: previous,
                lookup_view,
                verdict,
                lctx,
                note_stats,
                dirty_bits,
                impact: &mut limpact,
            });
            (*pp).lookup_kinds = limpact.kinds;
            if !lookup_current {
                (*pp).lookup_dirty_granules = limpact.dirty_granules;
                (*pp).rebuild_reasons |= SIFT_DREBUILD_LOOKUP;
            }
        }
        if base_current && lookup_current {
            (*pp).reuse = true;
            (*pp).source.reuse = true;
            sift_pg_base::guard::free_opt(dirty_bits);
            return;
        }
        let can_carry = allow_reuse
            && !preagg.is_null()
            && unsettled
            && !sr.patched
            && !old.is_null()
            && covered
            && lookup_current
            && derived_records_unsettled_carry_ok(previous, pgen, by_granule);
        if can_carry {
            (*pp).unsettled_carry = true;
            (*pp).defer_reasons |= SIFT_DDEFER_UNSETTLED_CARRY;
            sift_pg_base::guard::free_opt(dirty_bits);
            return;
        }
        if sift_host_derived_ops_has_merge(ops.cast())
            && old.is_null()
            && check_part_lineage(
                base,
                source,
                previous,
                by_granule,
                if !preagg.is_null() { sm.att_bloom } else { 0 },
            )
        {
            (*pp).has_lineage = true;
            (*pp).rebuild_reasons |= SIFT_DREBUILD_LINEAGE;
            (*pp).dirty_granules = 0;
            (*pp).est_rewrite_bytes = sr.part.nbytes;
            sift_pg_base::guard::free_opt(dirty_bits);
            return;
        }
        if !preagg.is_null()
            && !old.is_null()
            && covered
            && allow_reuse
            && (by_granule
                || ((*old).link.flags & SIFT_DERIVED_PART_PARTIALS) != 0
                || (!by_granule && !sm.has_lookup && !sr.patched && has_dv && !unsettled))
        {
            let outer = sift_f2c_current_mem_ctx().cast::<u8>();
            let tmp = sift_mem_allocset_create(outer.cast(), c"sift derived part plan".as_ptr());
            let g_start = if !for_health
                && cursor.src_gen == pgen
                && cursor.granule > 0
                && cursor.granule < ng
            {
                cursor.granule
            } else {
                0
            };
            if dirty_bits.is_null() {
                dirty_bits =
                    host_alloc_bytes((nwords as usize) * size_of::<u64>(), true).cast::<u64>();
            }
            let has_bcd = part_has_batch_cd(previous, pgen);
            MemoryContextSwitchTo(tmp.cast());
            let (mut dg, mut cand_rows, mut cand_bytes) = (0u32, 0u64, 0u64);
            diff_preagg_dv_bits(DiffPreaggDvBitsArgs {
                heap,
                index,
                base,
                preagg,
                source,
                previous,
                plan,
                ng,
                g_start,
                by_granule,
                base_current,
                has_batch_cd: has_bcd,
                dirty_bits,
                reasons: &raw mut (*pp).rebuild_reasons,
                dg_out: &mut dg,
                cand_rows_out: &mut cand_rows,
                cand_bytes_out: &mut cand_bytes,
                budget,
            });
            MemoryContextSwitchTo(outer.cast());
            MemoryContextDelete(tmp.cast());
            if dg == 0 && g_start == 0 {
                if !base_current && lookup_current && (*pp).rebuild_reasons == 0 {
                    (*pp).reuse = true;
                    (*pp).source.reuse = true;
                    sift_host_free(dirty_bits);
                    return;
                }
                mark_range(dirty_bits, 0, ng);
                dg = ng;
                cand_rows = sr.part.nrows;
                cand_bytes = sr.part.nbytes;
                (*pp).rebuild_reasons |= SIFT_DREBUILD_DICT_OR_META;
            }
            let mut payload_bytes = ledger_part_bytes(previous, pgen);
            if payload_bytes == 0 {
                payload_bytes = sr.part.nbytes;
            }
            (*pp).dirty_bits = dirty_bits;
            (*pp).nwords = nwords;
            (*pp).dirty_granules = dg;
            let old_ndead = u64::from((*old).link.src_ndead);
            let dead_delta = sr.part.ndead.abs_diff(old_ndead);
            let has_non_dead = (*pp).lookup_dirty_granules > 0
                || ((*pp).rebuild_reasons & (SIFT_DREBUILD_LOOKUP | SIFT_DREBUILD_DICT_OR_META))
                    != 0
                || (sr.part.ndead == 0 && ((*pp).rebuild_reasons & SIFT_DREBUILD_COL_DELTA) != 0);
            (*pp).dirty_rows = derived_dirty_rows(
                if dead_delta > 0 {
                    dead_delta
                } else {
                    sr.part.ndead
                },
                cand_rows,
                has_non_dead,
            );
            (*pp).candidate_rows = cand_rows;
            (*pp).candidate_bytes = cand_bytes;
            (*pp).est_rewrite_bytes =
                (payload_bytes * u64::from(dg) + u64::from(ng) - 1) / u64::from(ng);
            return;
        }
        plan_set_full_part(pp, source, old, ng, dirty_bits);
        if sr.patched {
            (*pp).rebuild_reasons |= SIFT_DREBUILD_COL_DELTA;
        }
        if has_dv {
            (*pp).rebuild_reasons |= if unsettled {
                SIFT_DREBUILD_UNSETTLED_DV
            } else {
                SIFT_DREBUILD_DV
            };
        }
        let _ = BLCKSZ;
    }
}
pub(super) fn plan_accum_part(
    o: &mut CDerivedDirtyPlan,
    p: &mut SiftDerivedPartPlan,
    for_health: bool,
    before: bool,
    after: bool,
) {
    {
        o.total_rows += p.source.part.nrows;
        o.lookup_kinds |= p.lookup_kinds;
        if p.lookup_dirty_granules > 0 {
            o.lookup_dirty_parts += 1;
            o.lookup_dirty_granules += u64::from(p.lookup_dirty_granules);
        }
        o.defer_reasons |= p.defer_reasons;
        if !p.reuse {
            if !p.unsettled_carry {
                o.dirty_parts += 1;
            }
            o.dirty_rows += p.dirty_rows;
            o.candidate_granules += u64::from(p.dirty_granules);
            o.candidate_rows += p.candidate_rows;
            o.candidate_bytes += p.candidate_bytes;
            o.est_rewrite_bytes += p.est_rewrite_bytes;
            o.admit_bytes += part_admit_bytes(p);
            o.rebuild_reasons |= p.rebuild_reasons;
            if !for_health && !p.unsettled_carry {
                p.before_cursor = before;
                p.after_target = after;
                if before || after {
                    p.defer_reasons |= SIFT_DDEFER_CURSOR;
                    o.defer_reasons |= SIFT_DDEFER_CURSOR;
                } else {
                    o.has_work_after = true;
                }
            }
        }
    }
}
unsafe fn plan_budget_full(
    out: *const CDerivedDirtyPlan,
    budget: &SiftPlanBudget,
    scan_cap: u64,
    for_health: bool,
    in_window_done: c_int,
) -> bool {
    unsafe {
        if for_health || in_window_done == 0 || !(*out).has_work_after {
            return false;
        }
        if budget.exhausted {
            return true;
        }
        if scan_cap > 0 && scan_cap < u64::MAX && (*out).candidate_bytes >= scan_cap {
            return true;
        }
        sift_maint_step_active() && sift_host_derived_step_budget_spent()
    }
}
struct PlanDeferBudgetPartArgs<'a0> {
    index: *mut sift_abi::HostRel,
    base: *const u8,
    ops: *const c_void,
    skip_check_src: bool,
    preagg: *const crate::preagg::api::abi::CPreaggIndexSpec,
    previous: *const SiftDerivedLedger,
    plan: *const sift_abi::handles::Plan,
    lookup_view: *mut CDerivedListBuildView,
    lctx: *mut CLookupPlanCtx,
    source: *const SiftDerivedSourcePart,
    allow_reuse: bool,
    pp: *mut SiftDerivedPartPlan,
    out: *mut CDerivedDirtyPlan,
    matched_gens: &'a0 mut c_int,
}
unsafe fn plan_defer_budget_part(
    PlanDeferBudgetPartArgs {
        index,
        base,
        ops,
        skip_check_src,
        preagg,
        previous,
        plan,
        lookup_view,
        lctx,
        source,
        allow_reuse,
        pp,
        out,
        matched_gens,
    }: PlanDeferBudgetPartArgs<'_>,
) -> bool {
    unsafe {
        let sr = &*source;
        let pgen = sr.part.part_gen;
        let old = if !previous.is_null() {
            sift_derived_record(previous, pgen)
        } else {
            ptr::null()
        };
        let covered = previous.is_null()
            || (*previous).header.link_mode != SIFT_DERIVED_GRANULE_LINKS
            || (!old.is_null() && record_granule_span(&*old) > 0);
        let base_current = allow_reuse
            && !old.is_null()
            && covered
            && check_source_current(
                (index, base, skip_check_src, ops.cast()),
                (previous, source, old),
                (plan, preagg),
            );
        ptr::write_bytes(pp, 0, 1);
        (*pp).source = *sr;
        (*pp).has_old = !old.is_null();
        (*pp).covered = covered;
        (*pp).ngranules = sr.part.ngranules.max(1);
        if !old.is_null() {
            *matched_gens += 1;
        }
        (*out).total_rows += sr.part.nrows;
        if base_current
            && (lookup_view.is_null()
                || sift_lookup_plan_part(SiftLookupPlanPartArgs {
                    index,
                    base,
                    spec: preagg.cast(),
                    source,
                    ledger: previous,
                    view: lookup_view,
                    verdict: ptr::null_mut(),
                    lctx,
                    stop_on_first_dirty: true,
                    note_stats: false,
                    dirty_bits: ptr::null_mut(),
                    impact: ptr::null_mut(),
                }))
        {
            (*pp).reuse = true;
            (*pp).source.reuse = true;
            return false;
        }
        (*pp).budget_deferred = true;
        (*pp).defer_reasons = SIFT_DDEFER_BUDGET;
        (*out).defer_reasons |= SIFT_DDEFER_BUDGET;
        true
    }
}
pub(super) struct PlanStepPartArgs<'a0, 'a1, 'a2, 'a3, 'a4> {
    pub(super) heap: *mut sift_abi::HostRel,
    pub(super) index: *mut sift_abi::HostRel,
    pub(super) base: *const u8,
    pub(super) ops: *const c_void,
    pub(super) skip_check_src: bool,
    pub(super) preagg: *const crate::preagg::api::abi::CPreaggIndexSpec,
    pub(super) sm: &'a0 CPlanSpecMeta,
    pub(super) previous: *const SiftDerivedLedger,
    pub(super) plan: *const sift_abi::handles::Plan,
    pub(super) lookup_view: *mut CDerivedListBuildView,
    pub(super) verdict: *mut c_void,
    pub(super) lctx: &'a1 mut CLookupPlanCtx,
    pub(super) budget: &'a2 mut SiftPlanBudget,
    pub(super) source: *const SiftDerivedSourcePart,
    pub(super) allow_reuse: bool,
    pub(super) for_health: bool,
    pub(super) note_stats: bool,
    pub(super) by_granule: bool,
    pub(super) cursor: SiftDerivedResumeCursor,
    pub(super) scan_cap: u64,
    pub(super) before: bool,
    pub(super) after: bool,
    pub(super) pp: *mut SiftDerivedPartPlan,
    pub(super) out: *mut CDerivedDirtyPlan,
    pub(super) matched_gens: &'a3 mut c_int,
    pub(super) in_window_done: &'a4 mut c_int,
}
pub(super) unsafe fn plan_step_part(
    PlanStepPartArgs {
        heap,
        index,
        base,
        ops,
        skip_check_src,
        preagg,
        sm,
        previous,
        plan,
        lookup_view,
        verdict,
        lctx,
        budget,
        source,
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
        matched_gens,
        in_window_done,
    }: PlanStepPartArgs<'_, '_, '_, '_, '_>,
) {
    unsafe {
        if !before && !after && plan_budget_full(out, budget, scan_cap, for_health, *in_window_done)
        {
            if plan_defer_budget_part(PlanDeferBudgetPartArgs {
                index,
                base,
                ops,
                skip_check_src,
                preagg,
                previous,
                plan,
                lookup_view,
                lctx,
                source,
                allow_reuse,
                pp,
                out,
                matched_gens,
            }) {
                (*out).plan_budget_deferred = true;
            }
            return;
        }
        plan_one_part(PlanOnePartArgs {
            heap,
            index,
            base,
            ops,
            skip_check_src,
            preagg,
            sm,
            previous,
            plan,
            lookup_view,
            verdict,
            lctx,
            budget,
            source,
            allow_reuse,
            for_health,
            note_stats,
            by_granule,
            cursor,
            defer_by_cursor: before || after,
            pp,
            matched_gens,
        });
        if !before && !after {
            *in_window_done += 1;
            (*out).last_planned_gen = (*source).part.part_gen;
        }
        plan_accum_part(&mut *out, &mut *pp, for_health, before, after);
    }
}
unsafe fn check_source_current(
    rel: (*mut sift_abi::HostRel, *const u8, bool, *const u8),
    src: (
        *const SiftDerivedLedger,
        *const SiftDerivedSourcePart,
        *const SiftDerivedRecord,
    ),
    spec: (
        *const sift_abi::handles::Plan,
        *const crate::preagg::api::abi::CPreaggIndexSpec,
    ),
) -> bool {
    let src_rel = if rel.2 { ptr::null() } else { rel.1 };
    unsafe {
        derived_source_checked(
            rel.0,
            src_rel,
            rel.3.cast(),
            src.0,
            src.1,
            src.2,
            DerivedSourceCheckedArgs::new(rel.1.cast(), spec.0, spec.1),
        )
    }
}
