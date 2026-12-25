#![forbid(unsafe_code)]
//! Control-flow-inverted Two-Level Aggregate Engine (`sift-agg-two`).
//!
//! Mirrors `src/agg/two/*`:
//! - [`engine`]: Pollable [`TwoLevelEngine`] implementing [`sift_agg_exec::PollEngine`]
//! - [`cohort`]: Multi-arm cohort partitioning & paired-arm rollup verification
//! - [`join`]: Multi-dimension `INNER`/`SPINE_LEFT`/`DIM_LEFT`/`SEMI`/`ANTI` join loop
//! - [`fold`]: Outer [`TwoFold`] batch accumulator over [`sift_agg_group::AggGroup`]
//! - [`hash`]: Spillable [`TwoHash`] spine/dimension hash table (16-partition radix spill)
//! - [`spine`]: Spine key-uniqueness verifier & disjoint-arm proofs
//! - [`explain`]: Structured `EXPLAIN (ANALYZE)` reporting
//!
//! 100% safe Rust (`#![forbid(unsafe_code)]`) with zero `f32::mul_add` / `f64::mul_add`.

pub mod cohort;
pub mod cohort_exec;
pub mod engine;
pub mod exec_plan;
pub mod explain;
pub mod fold;
pub mod hash;
pub mod join;
pub mod plan_cost;
pub mod plan_helpers;
pub mod spine;

pub use cohort::{ArmExecMode, CohortArmMeta, CohortGroup, pair_rollup_ok, partition_cohorts};
pub use engine::{TwoLevelEngine, TwoLevelSpec};
pub use explain::{TwoExplainStats, build_two_explain};
pub use fold::{TwoFold, TwoFoldSpec, TwoInputSource};
pub use hash::{TWO_HASH_SPILL_PARTS, TwoDimKind, TwoDimSpec, TwoHash};
pub use join::{PostJoinFilter, TwoJoinLoop};
pub use spine::{DisjointArmProof, SpineUniqueness, SpineUniquenessVerifier};
