//! Dirty-Plan Incremental Refresh, Resume Watermark, and Budget-Bounded Steps
//! (`src/col/f2/derived/{dirty_plan*,build_budget,refresh}.*`).

pub mod schedule;

pub(crate) use schedule::build_span_level;

// ---------------------------------------------------------------------------
// Rebuild & Defer Reason Bitmasks (`src/core/ffi.h`)
// ---------------------------------------------------------------------------

/// Effective dirty-row count (`sift_derived_dirty_rows`).
#[inline]
pub(crate) const fn effective_dirty_rows(
    dead_rows: u64,
    affected_rows: u64,
    has_non_dead_dirty: bool,
) -> u64 {
    if has_non_dead_dirty {
        if dead_rows > affected_rows {
            dead_rows
        } else {
            affected_rows
        }
    } else {
        dead_rows
    }
}

/// Returns true when the planned scan/admit byte budget (`scan_cap`) is reached.
/// Accounts for both `candidate_bytes` and `admit_bytes` (which includes
/// `est_rewrite_bytes` for lineage-relinked parts whose `candidate_bytes` is 0).
#[inline]
pub const fn plan_budget_cap_reached(candidate_bytes: u64, admit_bytes: u64, scan_cap: u64) -> bool {
    if scan_cap == 0 || scan_cap == u64::MAX {
        return false;
    }
    let used = if candidate_bytes > admit_bytes {
        candidate_bytes
    } else {
        admit_bytes
    };
    used >= scan_cap
}

/// Disposition of a base part in a snapshot-bound dirty plan (`SiftDerivedPartDisp`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum PartDisp {
    CleanCarry,
    UnsettledCarry,
    DeferredCarry,
    DeferredPending,
    Lineage,
    Rebuild,
}
