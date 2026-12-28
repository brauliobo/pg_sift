use crate::guard::{opt_slice, opt_slice_mut};
use crate::preagg::derived::abi::{SiftDerivedPartPlan, SiftDerivedRecord};
use crate::shared::SiftPartDesc;
use core::ffi::{CStr, c_char, c_int};
use core::ptr;
use sift_f2_derived::ledger_ops::payload_slack_bytes;
use sift_f2_derived::record::is_lookup_route_gen;
pub(crate) use sift_f2_derived::status::SiftDerivedDirty;
use sift_f2_derived::status::{
    DiagSizes, DueInput, cached_diag_applies, maint_due, part_is_incremental, state_label,
    within_diag_budget,
};
use std::collections::HashSet;
pub(crate) unsafe fn sift_derived_dirty_add_part(
    dirty: *mut SiftDerivedDirty,
    part: *const SiftPartDesc,
) {
    let (dirty, part) = unsafe { (&mut *dirty, &*part) };
    dirty.add_part(part.ngranules, part.nrows, part.nbytes);
}
pub(crate) fn sift_derived_dirty_quiet(dirty: &SiftDerivedDirty) -> bool {
    dirty.quiet()
}
pub(crate) fn sift_derived_within_diag_budget(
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
pub(crate) fn sift_derived_cached_diag_applies(
    ready: bool,
    dirty: &SiftDerivedDirty,
    synced: u64,
    base_version: u64,
) -> bool {
    cached_diag_applies(ready, &*dirty, synced, base_version)
}
pub(crate) unsafe fn sift_derived_plan_is_incremental(
    parts: *const SiftDerivedPartPlan,
    n: c_int,
    dirty_parts: u64,
) -> bool {
    let parts = unsafe { opt_slice(parts, n.max(0) as usize) };
    (!parts.is_empty() && dirty_parts < parts.len() as u64)
        || parts
            .iter()
            .any(|p| part_is_incremental(p.reuse, p.has_lineage, p.ngranules, p.dirty_granules))
}
pub(crate) fn sift_derived_lag_asks_refresh(dirty: &SiftDerivedDirty, scope: bool) -> bool {
    dirty.lag_asks_refresh(scope)
}
pub(crate) fn sift_derived_lag_asks_pairs(
    dirty: &SiftDerivedDirty,
    scope: bool,
    needs_refresh: bool,
) -> bool {
    dirty.lag_asks_pairs(scope, needs_refresh)
}
pub(crate) unsafe fn sift_derived_lag_text(
    dirty: &SiftDerivedDirty,
    scope: bool,
    needs_refresh: bool,
    pairs_changed: bool,
    lookup_label: *const c_char,
    out: *mut c_char,
    cap: usize,
) -> bool {
    unsafe {
        let label = (!lookup_label.is_null()).then(|| CStr::from_ptr(lookup_label));
        let label = label.and_then(|l| l.to_str().ok()).unwrap_or_default();
        let text = dirty.lag_text(scope, needs_refresh, pairs_changed, label);
        let out = opt_slice_mut(out.cast::<u8>(), cap);
        let Some((text, room)) = text.zip(out.len().checked_sub(1)) else {
            return false;
        };
        let n = text.len().min(room);
        out[..n].copy_from_slice(&text.as_bytes()[..n]);
        out[n] = 0;
        true
    }
}
pub(crate) struct SiftDerivedMaintDueArgs<'a0> {
    pub(crate) state: u8,
    pub(crate) lagging: bool,
    pub(crate) scope: bool,
    pub(crate) reusable_blocks: u64,
    pub(crate) high_water: i64,
    pub(crate) rel_blocks: i64,
    pub(crate) tail_blocks: i64,
    pub(crate) dirty: &'a0 SiftDerivedDirty,
}
pub(crate) fn sift_derived_maint_due(
    SiftDerivedMaintDueArgs {
        state,
        lagging,
        scope,
        reusable_blocks,
        high_water,
        rel_blocks,
        tail_blocks,
        dirty,
    }: SiftDerivedMaintDueArgs<'_>,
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
    maint_due(input, dirty).map_or(ptr::null(), CStr::as_ptr)
}
pub(crate) fn sift_derived_state_label(state: u8, failures: u32, busy: bool) -> *const c_char {
    state_label(state, failures, busy).as_ptr()
}
pub(crate) unsafe fn sift_derived_slack_bytes(records: *const SiftDerivedRecord, n: c_int) -> u64 {
    let records = unsafe { opt_slice(records, n.max(0) as usize) };
    records
        .iter()
        .map(|r| payload_slack_bytes(r.link.derived_gen, r.part.nbytes))
        .sum()
}
pub(crate) unsafe fn sift_derived_payload_reps(
    records: *const SiftDerivedRecord,
    n: c_int,
    routes: bool,
    out: *mut c_int,
) -> c_int {
    let len = n.max(0) as usize;
    let (records, out) = unsafe { (opt_slice(records, len), opt_slice_mut(out, len)) };
    let mut seen = HashSet::with_capacity(len);
    let mut found = 0;
    for (i, r) in records.iter().enumerate() {
        let data = r.link.derived_gen != 0 && (routes || !is_lookup_route_gen(r.link.src_gen));
        if data && seen.insert(r.link.derived_gen) {
            out[found] = i as i32;
            found += 1;
        }
    }
    found as i32
}
