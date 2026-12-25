#![forbid(unsafe_code)]
//! Vectorized group aggregation engine (`AggGroup`), cache-line `CompactTable`,
//! `LIMIT K` `LockSet`, `GROUPING SETS`/`ROLLUP`/`CUBE` rollup, safe
//! `FrozenRowSpill`, `COUNT`/`SUM`/`AVG(DISTINCT)` phase machine, ordered-set
//! aggregates (`mode`, `percentile_disc`, `percentile_cont`, `rank`, `dense_rank`),
//! and streaming T-Digest (`sift-agg-group`).
//!
//! 100% safe Rust (`#![forbid(unsafe_code)]`) with zero `f32::mul_add` /
//! `f64::mul_add`.

pub mod compact;
pub mod derive;
pub mod dist_fold;
mod emit;
pub mod ext_aggs;
pub mod filter;
pub mod frozen_rows;
pub mod gid_fold;
pub mod group;
pub mod grouping_sets;
pub mod keytab_ops;
pub mod lock_k;
pub mod order;
pub mod osa;
pub mod pack;
pub mod spec;
pub mod spill;

pub use compact::CompactTable;
pub use derive::{DerivedColPlan, eval_derived_batch};
pub use dist_fold::{DistFoldEngine, DistPhase, DistResult};
pub use ext_aggs::{GroupAggState, StringAggState, TextArena, col_val_at};
pub use filter::{GroupFilterProofGuard, GroupFilterState};
pub use frozen_rows::{FROZEN_SPILL_PARTS, FrozenRowSpill, FrozenRowStats, ReplayedRowBatch};
pub use gid_fold::{CellBatch, fold_gid_batch};
pub use group::{AggGroup, AggGroupStats};
pub use grouping_sets::{
    choose_fold_set, cube_masks, is_rollable_agg, plan_rollup_schedule, rollup_masks,
};
pub use lock_k::{LOCK_SET_MAX, LockSet};
pub use order::{TopKGroups, cmp_group_rows, sort_group_rows};
pub use osa::{
    ModeState, OsaState, PercentileState, RankState, TDIGEST_BUF_MIN, TDIGEST_DEFAULT_COMPRESSION,
    TDigest, TDigestCentroid, pct_cont_interpolate, pct_cont_positions, pct_disc_position,
    validate_fraction,
};
pub use pack::{
    PACK_MAX_BYTES, PACK_MAX_KEYS, PackSpec, decode_wide_key, encode_wide_key_row,
    encode_wide_key_vals,
};
pub use spec::{
    AggCallSpec, AggKind, GroupRow, GroupSpec, GroupVal, KeySpec, SortKeySpec, SortTarget,
};
pub use spill::{GroupKeyRepr, GroupStateRecord, SetSpillState, absorb_states, spill_part_file};
