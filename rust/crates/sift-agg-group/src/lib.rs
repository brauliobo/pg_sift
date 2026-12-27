#![forbid(unsafe_code)]
//! Vectorized group aggregation engine (`AggGroup`), cache-line `CompactTable`,
//! `LIMIT K` `LockSet`, `GROUPING SETS`/`ROLLUP`/`CUBE` rollup, safe
//! `FrozenRowSpill`, `COUNT`/`SUM`/`AVG(DISTINCT)` phase machine, ordered-set
//! aggregates (`mode`, `percentile_disc`, `percentile_cont`, `rank`, `dense_rank`),
//! and streaming T-Digest (`sift-agg-group`).
//!
//! 100% safe Rust (`#![forbid(unsafe_code)]`) with zero `f32::mul_add` /
//! `f64::mul_add`.

pub mod ext_aggs;
pub mod filter;
pub mod grouping_sets;
pub mod keytab_ops;
pub mod lock_k;
pub mod osa;
pub mod pack;
pub mod spec;

pub use ext_aggs::{GroupAggState, TextArena};
pub use grouping_sets::is_rollable_agg;
pub use lock_k::{LOCK_SET_MAX, LockSet};
pub use osa::{
    TDIGEST_BUF_MIN, TDIGEST_DEFAULT_COMPRESSION, TDigest, TDigestCentroid, pct_cont_positions,
    pct_disc_position,
};
pub use pack::PACK_MAX_KEYS;
pub use spec::{AggCallSpec, GroupRow, GroupSpec, GroupVal};
