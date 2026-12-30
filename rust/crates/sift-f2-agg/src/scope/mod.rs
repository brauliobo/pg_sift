//! O(1) `Sift Scope Summary` Execution Engine (`src/col/f2/agg/scope/*`).
//!
//! Reads monthly/quarterly/yearly/member-level scope summaries directly from
//! `sift-f2-scope-store::ScopeOverlay` and `sift-f2-cube::SiftScopeCubeAcc`,
//! supporting `ScopeMerger`, `jsonb_each` map emission, 5-bin bands, Top-N,
//! and partitioned window evaluation.

pub mod exec;
pub mod list_cube_overlay;
pub mod merge_lookup;
pub mod window_membership;

pub use window_membership as exec_ext;
