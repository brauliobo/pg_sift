//! C-ABI exports backing `src/col/f2/derived/inspect.c` (`sift-f2-derived::status`).

use core::ffi::{CStr, c_char, c_int};
use core::ptr;
use std::collections::HashSet;

use sift_f2_derived::ledger_ops::payload_slack_bytes;
use sift_f2_derived::record::is_lookup_route_gen;
pub(crate) use sift_f2_derived::status::SiftDerivedDirty;
use sift_f2_derived::status::{
    DiagSizes, DueInput, cached_diag_applies, maint_due, part_is_incremental, state_label,
    within_diag_budget,
};

use super::derived_abi::{SiftDerivedPartPlan, SiftDerivedRecord};
use crate::f2_derived_compact_ffi::SiftPartDesc;
use crate::guard::{opt_slice, opt_slice_mut};

/// # Safety
/// `dirty` is writable and `part` readable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_dirty_add_part(
    dirty: *mut SiftDerivedDirty,
    part: *const SiftPartDesc,
) {
    // SAFETY: both pointers are valid per the caller contract.
    let (dirty, part) = unsafe { (&mut *dirty, &*part) };
    dirty.add_part(part.ngranules, part.nrows, part.nbytes);
}

/// # Safety
/// `dirty` is readable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_dirty_quiet(dirty: *const SiftDerivedDirty) -> bool {
    // SAFETY: `dirty` is readable per the caller contract.
    unsafe { &*dirty }.quiet()
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_derived_within_diag_budget(
    links: u64,
    base_partitions: u32,
    base_rows: u64,
    granule_rows: u64,
    epoch_pages: c_int,
) -> bool {
    within_diag_budget(DiagSizes {
        links,
        base_partitions,
        base_rows,
        granule_rows,
        epoch_pages,
    })
}

/// # Safety
/// `dirty` is readable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_cached_diag_applies(
    ready: bool,
    dirty: *const SiftDerivedDirty,
    synced: u64,
    base_version: u64,
) -> bool {
    // SAFETY: `dirty` is readable per the caller contract.
    cached_diag_applies(ready, unsafe { &*dirty }, synced, base_version)
}

/// Whether a plan over `n` parts leaves some of the index in place.
///
/// # Safety
/// `parts` covers `n` planned parts.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_plan_is_incremental(
    parts: *const SiftDerivedPartPlan,
    n: c_int,
    dirty_parts: u64,
) -> bool {
    // SAFETY: `parts` covers `n` entries per the caller contract.
    let parts = unsafe { opt_slice(parts, n.max(0) as usize) };
    (!parts.is_empty() && dirty_parts < parts.len() as u64)
        || parts
            .iter()
            .any(|p| part_is_incremental(p.reuse, p.has_lineage, p.ngranules, p.dirty_granules))
}

/// # Safety
/// `dirty` is readable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_lag_asks_refresh(
    dirty: *const SiftDerivedDirty,
    scope: bool,
) -> bool {
    // SAFETY: `dirty` is readable per the caller contract.
    unsafe { &*dirty }.lag_asks_refresh(scope)
}

/// # Safety
/// `dirty` is readable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_lag_asks_pairs(
    dirty: *const SiftDerivedDirty,
    scope: bool,
    needs_refresh: bool,
) -> bool {
    // SAFETY: `dirty` is readable per the caller contract.
    unsafe { &*dirty }.lag_asks_pairs(scope, needs_refresh)
}

/// Writes why the index lags into `out`; false when it does not.
///
/// # Safety
/// `dirty` is readable, `lookup_label` is null or a C string and `out` covers `cap` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_lag_text(
    dirty: *const SiftDerivedDirty,
    scope: bool,
    needs_refresh: bool,
    pairs_changed: bool,
    lookup_label: *const c_char,
    out: *mut c_char,
    cap: usize,
) -> bool {
    // SAFETY: a non-null label is a NUL-terminated string.
    let label = (!lookup_label.is_null()).then(|| unsafe { CStr::from_ptr(lookup_label) });
    let label = label.and_then(|l| l.to_str().ok()).unwrap_or_default();
    // SAFETY: `dirty` is readable per the caller contract.
    let text = unsafe { &*dirty }.lag_text(scope, needs_refresh, pairs_changed, label);
    // SAFETY: `out` covers `cap` writable bytes.
    let out = unsafe { opt_slice_mut(out.cast::<u8>(), cap) };
    let Some((text, room)) = text.zip(out.len().checked_sub(1)) else {
        return false;
    };
    let n = text.len().min(room);
    out[..n].copy_from_slice(&text.as_bytes()[..n]);
    out[n] = 0;
    true
}

/// # Safety
/// `dirty` is readable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_maint_due(
    state: u8,
    lagging: bool,
    scope: bool,
    reusable_blocks: u64,
    high_water: i64,
    rel_blocks: i64,
    tail_blocks: i64,
    dirty: *const SiftDerivedDirty,
) -> *const c_char {
    let input = DueInput {
        state,
        lagging,
        scope,
        reusable_blocks,
        high_water,
        rel_blocks,
        tail_blocks,
    };
    // SAFETY: `dirty` is readable per the caller contract.
    maint_due(input, unsafe { &*dirty }).map_or(ptr::null(), CStr::as_ptr)
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_derived_state_label(state: u8, failures: u32, busy: bool) -> *const c_char {
    state_label(state, failures, busy).as_ptr()
}

/// Page slack of the payloads `records` name.
///
/// # Safety
/// `records` covers `n` entries.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_slack_bytes(
    records: *const SiftDerivedRecord,
    n: c_int,
) -> u64 {
    // SAFETY: `records` covers `n` entries per the caller contract.
    let records = unsafe { opt_slice(records, n.max(0) as usize) };
    records
        .iter()
        .map(|r| payload_slack_bytes(r.link.derived_gen, r.part.nbytes))
        .sum()
}

/// Stores the position of the first record of each distinct payload, the lookup routing
/// directories included when `routes`.
///
/// # Safety
/// `records` covers `n` entries and `out` room for `n` positions.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_payload_reps(
    records: *const SiftDerivedRecord,
    n: c_int,
    routes: bool,
    out: *mut c_int,
) -> c_int {
    let len = n.max(0) as usize;
    // SAFETY: `records` and `out` cover `n` entries per the caller contract.
    let (records, out) = unsafe { (opt_slice(records, len), opt_slice_mut(out, len)) };
    let mut seen = HashSet::with_capacity(len);
    let mut found = 0;
    for (i, r) in records.iter().enumerate() {
        let data = r.link.derived_gen != 0 && (routes || !is_lookup_route_gen(r.link.src_gen));
        if data && seen.insert(r.link.derived_gen) {
            out[found] = i as c_int;
            found += 1;
        }
    }
    found as c_int
}
