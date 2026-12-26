//! Per-part dirty-plan evaluation & DV diffing (`dirty_plan.c` inner helpers).

use crate::f2::preagg::derived_host_ops::sift_host_derived_step_budget_spent;
use crate::maint_pg_ffi::runtime_loops::sift_maint_step_active;
use core::ffi::{c_int, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;

use sift_abi::format::SIFT_PART_FLAG_DV_SETTLED;
use sift_abi::pg::{BLCKSZ, INVALID_BLOCK_NUMBER};

use crate::c_host::sift_host_free;
use crate::f2_derived_compact_ffi::host_alloc_bytes;
use crate::r3_f2_pc_ffi::lookup_impact_ffi::{
    CLookupPartImpact, CLookupPlanCtx, sift_lookup_plan_part,
};
use crate::r3_f2_pc_ffi::lookup_route_ffi::CDerivedListBuildView;
use crate::r3_f2_pc_ffi::pg_rs_call;

use super::super::api::am_bridge::sift_preagg_validate_lookup;
use super::super::derived_abi::{
    SiftDerivedLedger, SiftDerivedPartPlan, SiftDerivedRecord, SiftDerivedResumeCursor,
    SiftDerivedSourcePart,
};
use super::super::derived_io_read::sift_rs_derived_full_part_dirty_rows;
use super::super::derived_ledger_api::{
    record_granule_span, sift_derived_lower, sift_derived_next_record, sift_derived_record,
};
use super::super::lookup_route::{SiftPlanBudget, sift_plan_budget_charge};
use super::dv_bits::{check_part_lineage, diff_preagg_dv_bits};
use super::{
    CDerivedDirtyPlan, CPlanSpecMeta, MemoryContextDelete, MemoryContextSwitchTo,
    derived_records_unsettled_carry_ok, derived_source_checked, sift_f2c_current_mem_ctx,
    sift_host_derived_ops_has_merge, sift_mem_allocset_create,
};

use crate::f2::preagg::common::SIFT_DERIVED_BATCH_CD;
use crate::f2::preagg::common::SIFT_DERIVED_GRANULE_LINKS;
use crate::f2::preagg::common::SIFT_DERIVED_PART_PARTIALS;
const SIFT_DREBUILD_NEW_PART: u16 = 1u16 << 0;
const SIFT_DREBUILD_FULL_PART: u16 = 128;
use crate::f2::preagg::common::SIFT_DREBUILD_COL_DELTA;
use crate::f2::preagg::common::SIFT_DREBUILD_DV;
use crate::f2::preagg::common::SIFT_DREBUILD_UNSETTLED_DV;
const SIFT_DREBUILD_LOOKUP: u16 = 16;
use crate::f2::preagg::common::SIFT_DDEFER_BUDGET;
use crate::f2::preagg::common::SIFT_DREBUILD_DICT_OR_META;
use crate::f2::preagg::common::SIFT_DREBUILD_LINEAGE;
const SIFT_DDEFER_CURSOR: u16 = 4;
const SIFT_DDEFER_UNSETTLED_CARRY: u16 = 1u16 << 3;

#[inline]
unsafe fn mark_range(bits: *mut u64, start: u32, count: u32) {
    for g in start..(start + count) {
        // SAFETY: `bits` covers `start + count` bits.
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
    // SAFETY: `ledger` is valid.
    unsafe {
        let mut bytes = 0u64;
        let mut pos = sift_derived_lower(ledger, src_gen);
        let mut item = MaybeUninit::<SiftDerivedRecord>::zeroed();
        while sift_derived_next_record(ledger, src_gen, &mut pos, item.as_mut_ptr()) {
            bytes += item.assume_init_ref().part.nbytes;
        }
        bytes
    }
}

unsafe fn part_has_batch_cd(previous: *const SiftDerivedLedger, pgen: u64) -> bool {
    if previous.is_null() {
        return false;
    }
    // SAFETY: `previous` is valid.
    unsafe {
        let mut pos = sift_derived_lower(previous, pgen);
        let mut item = MaybeUninit::<SiftDerivedRecord>::zeroed();
        while sift_derived_next_record(previous, pgen, &mut pos, item.as_mut_ptr()) {
            if (item.assume_init_ref().link.flags & SIFT_DERIVED_BATCH_CD) != 0 {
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
    // SAFETY: `pp` and `source` are valid.
    unsafe {
        if !dirty_bits.is_null() {
            sift_host_free(dirty_bits.cast());
        }
        (*pp).dirty_granules = ng;
        let old_ndead = if !old.is_null() {
            (*old).link.src_ndead
        } else {
            0
        };
        let mut dr = 0u64;
        let mut rr = (*pp).rebuild_reasons;
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_derived_full_part_dirty_rows(
                !old.is_null(),
                (*source).part.nrows,
                (*source).part.ndead,
                u64::from(old_ndead),
                (*pp).lookup_dirty_granules,
                rr,
                (*source).patched,
                &mut dr,
                &mut rr,
                eb,
            )
        });
        (*pp).dirty_rows = dr;
        (*pp).rebuild_reasons = rr;
        (*pp).candidate_rows = (*source).part.nrows;
        (*pp).candidate_bytes = (*source).part.nbytes;
        (*pp).est_rewrite_bytes = (*source).part.nbytes;
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn plan_one_part(
    heap: *mut c_void,
    index: *mut c_void,
    base: *const c_void,
    ops: *const c_void,
    skip_check_src: bool,
    preagg: *const c_void,
    sm: &CPlanSpecMeta,
    previous: *const SiftDerivedLedger,
    plan: *const c_void,
    lookup_view: *mut CDerivedListBuildView,
    verdict: *mut c_void,
    lctx: *mut CLookupPlanCtx,
    budget: *mut SiftPlanBudget,
    source: *const SiftDerivedSourcePart,
    allow_reuse: bool,
    for_health: bool,
    note_stats: bool,
    by_granule: bool,
    cursor: SiftDerivedResumeCursor,
    defer_by_cursor: bool,
    pp: *mut SiftDerivedPartPlan,
    matched_gens: *mut c_int,
) {
    // SAFETY: zero live `Drop` locals across PG/ops calls.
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
            && derived_source_checked(
                index,
                if skip_check_src { ptr::null() } else { base },
                ops,
                previous,
                source,
                old,
                base,
                plan,
                preagg,
            );
        if defer_by_cursor {
            if base_current
                && (lookup_view.is_null()
                    || sift_lookup_plan_part(
                        index,
                        base,
                        preagg,
                        source,
                        previous,
                        lookup_view,
                        verdict,
                        lctx,
                        true,
                        false,
                        ptr::null_mut(),
                        ptr::null_mut(),
                    ))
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
            lookup_current = sift_preagg_validate_lookup(
                index,
                base,
                preagg,
                source,
                previous,
                lookup_view,
                verdict,
                lctx,
                note_stats,
                dirty_bits,
                &mut limpact,
            );
            (*pp).lookup_kinds = limpact.kinds;
            if !lookup_current {
                (*pp).lookup_dirty_granules = limpact.dirty_granules;
                (*pp).rebuild_reasons |= SIFT_DREBUILD_LOOKUP;
            }
        }
        if base_current && lookup_current {
            (*pp).reuse = true;
            (*pp).source.reuse = true;
            if !dirty_bits.is_null() {
                sift_host_free(dirty_bits.cast());
            }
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
            if !dirty_bits.is_null() {
                sift_host_free(dirty_bits.cast());
            }
            return;
        }
        if sift_host_derived_ops_has_merge(ops)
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
            if !dirty_bits.is_null() {
                sift_host_free(dirty_bits.cast());
            }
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
            let outer = sift_f2c_current_mem_ctx().cast::<c_void>();
            let tmp = sift_mem_allocset_create(outer, c"sift derived part plan".as_ptr());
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
            MemoryContextSwitchTo(tmp);
            let mut dg = 0u32;
            let mut cand_rows = 0u64;
            let mut cand_bytes = 0u64;
            diff_preagg_dv_bits(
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
                has_bcd,
                dirty_bits,
                &raw mut (*pp).rebuild_reasons,
                &mut dg,
                &mut cand_rows,
                &mut cand_bytes,
                budget,
            );
            MemoryContextSwitchTo(outer);
            MemoryContextDelete(tmp);
            if dg == 0 && g_start == 0 {
                if !base_current && lookup_current && (*pp).rebuild_reasons == 0 {
                    (*pp).reuse = true;
                    (*pp).source.reuse = true;
                    sift_host_free(dirty_bits.cast());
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

pub(super) unsafe fn plan_accum_part(
    out: *mut CDerivedDirtyPlan,
    pp: *mut SiftDerivedPartPlan,
    for_health: bool,
    before: bool,
    after: bool,
) {
    // SAFETY: `out` and `pp` are valid.
    unsafe {
        let o = &mut *out;
        let p = &mut *pp;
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
    budget: *const SiftPlanBudget,
    scan_cap: u64,
    for_health: bool,
    in_window_done: c_int,
) -> bool {
    // SAFETY: `out` and optional `budget` are valid.
    unsafe {
        if for_health || in_window_done == 0 || !(*out).has_work_after {
            return false;
        }
        if !budget.is_null() && (*budget).exhausted {
            return true;
        }
        if scan_cap > 0 && scan_cap < u64::MAX && (*out).candidate_bytes >= scan_cap {
            return true;
        }
        sift_maint_step_active() && sift_host_derived_step_budget_spent()
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn plan_defer_budget_part(
    index: *mut c_void,
    base: *const c_void,
    ops: *const c_void,
    skip_check_src: bool,
    preagg: *const c_void,
    previous: *const SiftDerivedLedger,
    plan: *const c_void,
    lookup_view: *mut CDerivedListBuildView,
    lctx: *mut CLookupPlanCtx,
    source: *const SiftDerivedSourcePart,
    allow_reuse: bool,
    pp: *mut SiftDerivedPartPlan,
    out: *mut CDerivedDirtyPlan,
    matched_gens: *mut c_int,
) -> bool {
    // SAFETY: all pointers valid per caller contract.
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
            && derived_source_checked(
                index,
                if skip_check_src { ptr::null() } else { base },
                ops,
                previous,
                source,
                old,
                base,
                plan,
                preagg,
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
                || sift_lookup_plan_part(
                    index,
                    base,
                    preagg,
                    source,
                    previous,
                    lookup_view,
                    ptr::null_mut(),
                    lctx,
                    true,
                    false,
                    ptr::null_mut(),
                    ptr::null_mut(),
                ))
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

#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn plan_step_part(
    heap: *mut c_void,
    index: *mut c_void,
    base: *const c_void,
    ops: *const c_void,
    skip_check_src: bool,
    preagg: *const c_void,
    sm: &CPlanSpecMeta,
    previous: *const SiftDerivedLedger,
    plan: *const c_void,
    lookup_view: *mut CDerivedListBuildView,
    verdict: *mut c_void,
    lctx: *mut CLookupPlanCtx,
    budget: *mut SiftPlanBudget,
    source: *const SiftDerivedSourcePart,
    allow_reuse: bool,
    for_health: bool,
    note_stats: bool,
    by_granule: bool,
    cursor: SiftDerivedResumeCursor,
    scan_cap: u64,
    before: bool,
    after: bool,
    pp: *mut SiftDerivedPartPlan,
    out: *mut CDerivedDirtyPlan,
    matched_gens: *mut c_int,
    in_window_done: *mut c_int,
) {
    // SAFETY: delegates to `plan_defer_budget_part` or `plan_one_part` + `plan_accum_part`.
    unsafe {
        if !before && !after && plan_budget_full(out, budget, scan_cap, for_health, *in_window_done)
        {
            if plan_defer_budget_part(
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
            ) {
                (*out).plan_budget_deferred = true;
            }
            return;
        }
        plan_one_part(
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
            before || after,
            pp,
            matched_gens,
        );
        if !before && !after {
            *in_window_done += 1;
            (*out).last_planned_gen = (*source).part.part_gen;
        }
        plan_accum_part(out, pp, for_health, before, after);
    }
}
