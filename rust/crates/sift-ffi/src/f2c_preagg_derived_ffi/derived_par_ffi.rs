//! C-ABI exports backing `src/col/f2/derived/par.c` (`sift-f2-derived::parallel`).

use core::ffi::c_int;
use core::mem::size_of;

use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_f2_derived::ledger_ops::compare_ledger_records;
use sift_f2_derived::parallel::{
    BuildSpec, DIRTY_RANGE_BYTES, PartPlanFlags, SOURCE_PART_BYTES, ScanPart,
    SiftDerivedBuildShape, SiftDerivedDirtyLayout, SiftDerivedRefreshScan, SourceShape,
    build_bytes, build_shape, dirty_layout, dirty_record_cap, part_disp,
};
use sift_f2_wire::caps::SiftDerivedLinkMode;
use sift_f2_wire::epoch_wire::SiftDerivedResumeCursor as WireResume;

use super::derived_abi::{
    SiftDerivedLedger, SiftDerivedPartPlan, SiftDerivedRecord, SiftDerivedResumeCursor,
    SiftDerivedSourcePart,
};
use super::derived_dirty::SiftPreaggDirtyRange;
use crate::guard::{opt_slice, opt_slice_mut};

const _: () = assert!(size_of::<SiftDerivedSourcePart>() as u64 == SOURCE_PART_BYTES);
const _: () = assert!(size_of::<SiftPreaggDirtyRange>() as u64 == DIRTY_RANGE_BYTES);

const fn plan_flags(p: &SiftDerivedPartPlan) -> PartPlanFlags {
    PartPlanFlags {
        reuse: p.reuse,
        unsettled_carry: p.unsettled_carry,
        has_old: p.has_old,
        covered: p.covered,
        has_lineage: p.has_lineage,
        before_cursor: p.before_cursor,
        after_target: p.after_target,
        budget_deferred: p.budget_deferred,
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_derived_par_dirty_layout(
    n: u32,
    record_cap: u32,
    ndirty: u32,
    npriors: u32,
) -> SiftDerivedDirtyLayout {
    dirty_layout(n, record_cap, ndirty, npriors)
}

/// # Safety
/// `dirty` covers `ndirty` ranges and `cap` is writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_par_dirty_record_cap(
    dirty: *const SiftPreaggDirtyRange,
    ndirty: c_int,
    cap: *mut u32,
) -> bool {
    // SAFETY: `dirty` covers `ndirty` entries per the caller contract.
    let ranges = unsafe { opt_slice(dirty, ndirty.max(0) as usize) };
    let found = dirty_record_cap(ranges.iter().map(|r| (r.first, r.end)));
    // SAFETY: `cap` is writable per the caller contract.
    unsafe { *cap = found.unwrap_or(0) };
    found.is_some()
}

/// # Safety
/// `parts` covers `n` source parts and `shape` is writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_par_build_shape(
    parts: *const SiftDerivedSourcePart,
    n: c_int,
    requested: c_int,
    preagg: bool,
    granular: bool,
    lookup: bool,
    dict_leaves: bool,
    shape: *mut SiftDerivedBuildShape,
) -> bool {
    // SAFETY: `parts` covers `n` entries per the caller contract.
    let parts = unsafe { opt_slice(parts, n.max(0) as usize) };
    let spec = BuildSpec {
        preagg,
        granular,
        lookup,
        dict_leaves,
    };
    let sources = parts.iter().map(|p| SourceShape {
        ngranules: p.part.ngranules,
        splittable: p.part.ngranules > 0 && !p.patched && p.part.dv_blk == INVALID_BLOCK_NUMBER,
    });
    let found = build_shape(spec, sources, requested);
    // SAFETY: `shape` is writable per the caller contract.
    unsafe { *shape = found.unwrap_or_default() };
    found.is_some()
}

/// Returns the bytes of the shared part area and stores the range buffer size.
///
/// # Safety
/// `shape` is readable and `range_bytes` writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_par_build_bytes(
    shape: *const SiftDerivedBuildShape,
    n: u32,
    share: u64,
    budget: u64,
    range_bytes: *mut u64,
) -> u64 {
    // SAFETY: both pointers are valid per the caller contract.
    let (ranges, total) = build_bytes(unsafe { *shape }, n, share, budget);
    // SAFETY: `range_bytes` is writable.
    unsafe { *range_bytes = ranges };
    total
}

/// Disposition of one planned source part; ORs its deferral reason in.
///
/// # Safety
/// `pp` is readable and `defer_reasons` is null or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_part_disp(
    pp: *const SiftDerivedPartPlan,
    budget_defer: bool,
    defer_reasons: *mut u16,
) -> c_int {
    // SAFETY: `pp` is readable per the caller contract.
    let (disp, reason) = part_disp(plan_flags(unsafe { &*pp }), budget_defer);
    // SAFETY: `defer_reasons` is null or writable.
    if let Some(out) = unsafe { defer_reasons.as_mut() } {
        *out |= reason;
    }
    disp as c_int
}

/// # Safety
/// `scan`, `pp`, `disp` and `defer_reasons` are valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_par_scan_part(
    scan: *mut SiftDerivedRefreshScan,
    pp: *const SiftDerivedPartPlan,
    disp: *mut u8,
    defer_reasons: *mut u16,
) -> c_int {
    // SAFETY: all pointers are valid per the caller contract.
    let (scan, pp, disp, reasons) = unsafe { (&mut *scan, &*pp, &mut *disp, &mut *defer_reasons) };
    let part = ScanPart {
        flags: plan_flags(pp),
        part_gen: pp.source.part.part_gen,
        patched: pp.source.patched,
        admit_bytes: pp.candidate_bytes + pp.est_rewrite_bytes,
    };
    let (found, action) = scan.step(part, reasons);
    *disp = found as u8;
    action as c_int
}

/// # Safety
/// `scan` is readable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_par_splits_ranges(
    scan: *const SiftDerivedRefreshScan,
    ndirty: c_int,
    candidate_granules: u64,
) -> bool {
    // SAFETY: `scan` is readable per the caller contract.
    unsafe { &*scan }.splits_ranges(ndirty, candidate_granules)
}

/// Returns whether work is left; rewrites `next` when the resume point moved.
///
/// # Safety
/// `scan`, `lineage` and `next` are valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_par_outcome(
    scan: *const SiftDerivedRefreshScan,
    lineage: *const SiftDerivedResumeCursor,
    lineage_left: bool,
    target_gen: u64,
    next: *mut SiftDerivedResumeCursor,
) -> bool {
    // SAFETY: all pointers are valid per the caller contract.
    let (scan, at) = unsafe { (&*scan, *lineage) };
    let lineage = WireResume {
        src_gen: at.src_gen,
        granule: at.granule,
        flags: at.flags,
    };
    let (more, cursor) = scan.outcome(lineage, lineage_left, target_gen);
    if let Some(c) = cursor {
        // SAFETY: `next` is writable.
        unsafe {
            *next = SiftDerivedResumeCursor {
                src_gen: c.src_gen,
                granule: c.granule,
                flags: c.flags,
            }
        };
    }
    more
}

/// Whether `derived_gen` is the payload of one of the shared prior records.
///
/// # Safety
/// `priors` is null or covers `n` records.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_par_is_prior_payload(
    derived_gen: u64,
    priors: *const SiftDerivedRecord,
    n: c_int,
) -> bool {
    // SAFETY: `priors` covers `n` records per the caller contract.
    let priors = unsafe { opt_slice(priors, n.max(0) as usize) };
    derived_gen != 0 && priors.iter().any(|p| p.link.derived_gen == derived_gen)
}

/// Sorts the records parallel workers emitted and notes sources with several generations.
///
/// # Safety
/// `ledger` is writable and its `records` covers `n` entries.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_order_ledger(ledger: *mut SiftDerivedLedger) {
    // SAFETY: `ledger` is writable per the caller contract.
    let l = unsafe { &mut *ledger };
    // SAFETY: `records` holds `n` entries.
    let records = unsafe { opt_slice_mut(l.records, l.n.max(0) as usize) };
    let mode = l.header.link_mode;
    records.sort_unstable_by(|a, b| {
        compare_ledger_records(
            mode,
            a.link.src_gen,
            a.link.derived_gen,
            a.granule,
            b.link.src_gen,
            b.link.derived_gen,
            b.granule,
        )
        .cmp(&0)
    });
    if mode != SiftDerivedLinkMode::GranuleLinks as u8
        && records
            .windows(2)
            .any(|w| w[0].link.src_gen == w[1].link.src_gen)
    {
        l.header.link_mode = SiftDerivedLinkMode::MultiGen as u8;
    }
}
