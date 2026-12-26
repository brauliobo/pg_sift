//! Shared C-ABI constants for `agg_core`.

#![cfg_attr(not(feature = "host-pg"), allow(dead_code))]

pub(crate) const END_TIMESTAMP: i64 = 9_223_371_331_200_000_000;
pub(crate) const FIRST_LOW_INVALID_HEAP_ATT: i32 = -7;
pub(crate) const F_JSONB_TYPEOF: u32 = 3210;
pub(crate) const PVC_RECURSE_PLACEHOLDERS: i64 = 1 << 4;
pub const SAGG_J_INNER_EQUI: u32 = 1;
pub const SAGG_J_LEFT_EQUI: u32 = 2;
pub const SAGG_J_SEMI_EQUI: u32 = 3;
pub(crate) const SAGG_SRC_ATTR: u32 = 0;
pub(crate) const SAGG_SRC_DIM: u32 = 1;
pub(crate) const SAGG_SRC_ELEM: u32 = 2;
pub(crate) const SDB_OK: u32 = 0;
pub(crate) const SEEK_SET: i32 = 0;
pub(crate) const SIFT_AGG_BQ_RELID: u32 = 1;
pub(crate) const SIFT_AGG_SCORE_ATTNO: i32 = -1;
pub(crate) const SIFT_CLAUSE_MAX_PREDS: usize = 16;
pub(crate) const SIFT_KEY_COLS_MAX: usize = 8;
pub(crate) const SIFT_VEC_ALIGN: usize = 64;
pub(crate) const SIFT_VEC_PAD: usize = 64;
pub const SSC_INT: u32 = 0;
pub const SSC_STR: u32 = 2;
pub const SSP_EXACT: u32 = 1;
pub(crate) const SVD_PG_EXPR: u32 = 7;
pub(crate) const TAG_AGGREF: u64 = 12;
pub(crate) const TAG_PARAM: u64 = 3;
pub(crate) const TAG_PHV: u64 = 24;
pub(crate) const TAG_VAR: u64 = 1;
pub(crate) const TAG_WINDOWFUNC: u64 = 13;
pub(crate) const UUID_LEN: usize = 16;
