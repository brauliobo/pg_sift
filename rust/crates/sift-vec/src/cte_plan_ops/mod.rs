//! Safe planner IR evaluators and stateful walkers for CTE read/left/series
//! proofs, lateral inlining/mapping/placement, and top-level aggregate plan
//! compilation/costing.
//!
//! 100% safe Rust (`#![forbid(unsafe_code)]`) consumed through thin FFI shims
//! in `sift-ffi::f2f_scope_unnest_ffi`.

pub mod lateral;
pub mod lateral_engine;
pub mod left_engine;
pub mod left_lat_engine;
pub mod left_spine;
pub mod pg_host;
pub mod plan_core;
pub mod read_engine;
pub mod read_engine_props;
pub mod read_walk;
pub mod read_walk_from;
pub mod series;
pub mod series_engine;

/// Join type tags in word 0 (`(w0 >> 4) & 0xF`).
pub const JOIN_KIND_INNER: u32 = 0;
pub const JOIN_KIND_LEFT: u32 = 1;
pub const JOIN_KIND_FULL: u32 = 2;
pub const JOIN_KIND_RIGHT: u32 = 3;

/// Packed structural query flags (`u64`) shared across CTE/lateral C extractors.
pub const QF_SELECT: u64 = 1 << 0;
pub const QF_SETOP: u64 = 1 << 1;
pub const QF_LIMIT: u64 = 1 << 2;
pub(crate) const QF_OFFSET: u64 = 1 << 3;
pub(crate) const QF_HAVING: u64 = 1 << 4;
pub const QF_HAS_JT: u64 = 1 << 5;
pub const QF_JT_QUALS: u64 = 1 << 6;
pub const QF_HAS_AGGS: u64 = 1 << 7;
pub(crate) const QF_GROUP: u64 = 1 << 8;
pub const QF_GSETS: u64 = 1 << 9;
pub(crate) const QF_WINDOW: u64 = 1 << 10;
pub(crate) const QF_DISTINCT: u64 = 1 << 11;
pub(crate) const QF_SUBLINKS: u64 = 1 << 12;
pub(crate) const QF_ROWMARKS: u64 = 1 << 13;
pub const QF_TARGET_SRFS: u64 = 1 << 14;
pub(crate) const QF_CTES: u64 = 1 << 15;
pub(crate) const QF_SORT: u64 = 1 << 16;
pub(crate) const QF_MOD_CTE: u64 = 1 << 17;
pub(crate) const QF_RLS: u64 = 1 << 18;
pub const QF_FROM_EMPTY: u64 = 1 << 19;
pub const QF_FROM_ONE: u64 = 1 << 20;
pub const QF_FROM_ONE_REF: u64 = 1 << 21;
pub const QF_FROM_ONE_JOIN: u64 = 1 << 22;
pub const QF_FROM_ONE_FN: u64 = 1 << 23;
pub const QF_RTABLE_EMPTY: u64 = 1 << 24;
pub const QF_RTABLE_ONE: u64 = 1 << 25;
pub const QF_RTABLE_THREE: u64 = 1 << 26;
pub(crate) const QF_QUALS_CONST: u64 = 1 << 27;
pub const QF_LIMIT_OPT_COUNT: u64 = 1 << 28;
pub(crate) const QF_FROM_ONE_REF1_FN: u64 = 1 << 29;
