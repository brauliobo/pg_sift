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
