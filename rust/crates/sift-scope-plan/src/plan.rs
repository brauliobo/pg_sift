//! Top-level scope plan selector (`Cube` vs `ScopeScan` vs `ScopeTopK` vs
//! `UnionSemiProbe` vs `Fallback`) and granule router binding
//! (`src/agg/scope/{plan,route,union_semi_probe}.c`).

use sift_plan_ir::{RefusalSlug, ScopeReadiness};

/// Maps [`ScopeReadiness`] to a refusal slug when a summary cannot be read.
pub const fn readiness_refusal(readiness: ScopeReadiness) -> Option<RefusalSlug> {
    match readiness {
        ScopeReadiness::Ready => None,
        ScopeReadiness::Stale => Some(RefusalSlug::Stale),
        ScopeReadiness::Serializable => Some(RefusalSlug::Serializable),
        ScopeReadiness::TrackingUnsealed => Some(RefusalSlug::TrackingUnsealed),
        ScopeReadiness::Snapshot => Some(RefusalSlug::Snapshot),
        ScopeReadiness::Staged => Some(RefusalSlug::Staged),
        ScopeReadiness::Unlinked => Some(RefusalSlug::Unlinked),
        ScopeReadiness::Detached => Some(RefusalSlug::Detached),
    }
}
