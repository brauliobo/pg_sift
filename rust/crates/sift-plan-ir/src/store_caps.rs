//! Store capabilities, schema/stats snapshots, and `ScopeLayout` decoupled from PG `Relation`.

pub const SCOPE_LAYOUT_DIMS: usize = 8;
pub const SCOPE_LAYOUT_ROLLUPS: usize = 4;
pub const SCOPE_MAX_PER_INDEX: usize = 4;

/// Scope summary readiness status (`SiftScopeReadiness`).
#[derive(Copy, Clone, Default, Eq, PartialEq, Hash, Debug)]
pub enum ScopeReadiness {
    #[default]
    Ready,
    Stale,
    Serializable,
    TrackingUnsealed,
    Snapshot,
    Staged,
    Unlinked,
    Detached,
}
