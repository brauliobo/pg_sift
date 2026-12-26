//! Shared C-ABI constants for `agg_core::exec`.

#![cfg_attr(not(feature = "host-pg"), allow(dead_code))]

#[allow(unused_imports)]
pub(crate) use crate::abi::consts::AGGGEN_INIT;
pub(crate) const AGGGEN_NULL: i64 = 2;
pub(crate) const CMP_NO_ID: u32 = u32::MAX;
#[allow(unused_imports)]
pub(crate) use crate::abi::consts::SIFT_ARENA_ALIGN;
pub(crate) const SIFT_KEYTAB_NONE: u32 = u32::MAX;
pub const SIFT_VK_AK_COUNT_STAR: u8 = 0;
pub const SIFT_VK_AK_MAX: u8 = 5;
pub const SIFT_VK_AK_MAX_F: u8 = 7;
pub const SIFT_VK_AK_MIN: u8 = 4;
pub const SIFT_VK_AK_MIN_F: u8 = 6;
pub const SIFT_VK_AK_SUM_F: u8 = 3;
pub const SIFT_VK_GRANULE_ROWS: u32 = 8192;
pub const SIFT_VK_MAXAGGS: usize = 16;
pub const SIFT_VK_MAXCOLS: usize = 16;
pub const SIFT_VK_MAXKEYS: usize = 8;
pub const SIFT_VK_NONE8: u8 = 255;
pub const SIFT_VK_OP_LOAD_COL: u32 = 0;
pub const SIFT_VK_OP_MASK_AND: u32 = 12;
pub const SIFT_VK_T_F64: u32 = 3;
pub const SIFT_VK_T_I32: u32 = 0;
pub const SIFT_VK_T_I64: u32 = 1;
pub(crate) const SVF_EPOCH: i32 = 9;
pub(crate) const SVX_ABS: u32 = 10;
pub(crate) const SVX_ADD: u32 = 4;
pub(crate) const SVX_AND: u32 = 13;
pub(crate) const SVX_BOOL_CONST: u32 = 19;
pub(crate) const SVX_CASE: u32 = 21;
pub(crate) const SVX_CAST: u32 = 3;
pub(crate) const SVX_CMP: u32 = 11;
pub(crate) const SVX_COALESCE: u32 = 20;
pub(crate) const SVX_COL: u32 = 0;
pub(crate) const SVX_CONST: u32 = 1;
pub(crate) const SVX_DATE_TRUNC: u32 = 22;
pub(crate) const SVX_DIV: u32 = 7;
pub(crate) const SVX_EXTRACT: u32 = 23;
pub(crate) const SVX_IS_NOT_NULL: u32 = 17;
pub(crate) const SVX_IS_NULL: u32 = 16;
pub(crate) const SVX_MASK_IN: u32 = 18;
pub(crate) const SVX_MOD: u32 = 8;
pub(crate) const SVX_MUL: u32 = 6;
pub(crate) const SVX_NEG: u32 = 9;
pub(crate) const SVX_NOT: u32 = 15;
pub(crate) const SVX_NULL: u32 = 2;
pub(crate) const SVX_OR: u32 = 14;
pub(crate) const SVX_SUB: u32 = 5;
pub(crate) const SWIN_ROW_NUMBER: u32 = 0;

use core::ffi::c_int;

pub use crate::abi::consts::SIFT_AGG_SCALE_DATUM;
pub use sift_abi::agg::{
    SAGG_ARG_MAX, SAGG_ARG_MIN, SAGG_AVG, SAGG_AVG_DISTINCT, SAGG_BOOL_OR, SAGG_C_BOOL, SAGG_C_F64,
    SAGG_C_I32, SAGG_C_I64, SAGG_C_TEXT, SAGG_COUNT, SAGG_COUNT_DISTINCT, SAGG_COUNT_STAR,
    SAGG_GROUPING, SAGG_MAX, SAGG_MIN, SAGG_STDDEV_SAMP, SAGG_SUM, SAGG_SUM_DISTINCT,
};
pub use sift_abi::pg::{
    BOOLOID, DATEOID, FLOAT4OID, FLOAT8OID, INT2OID, INT4OID, INT8OID, TEXTOID, TIMESTAMPOID,
    TIMESTAMPTZOID, VARCHAROID,
};
pub const SIFT_AGG_MAX_KEYS: usize = 32;
pub const SIFT_AGG_MAX_DERIVE: usize = 64;
pub const SIFT_AGG_CALL_SIZE: usize = 424;

// Measured byte offsets for `SiftAggCol` (size 44).
pub const COL_OFF_TYPID: usize = 4;
pub const COL_OFF_SCALE: usize = 8;

// Measured byte offsets for `SiftAggCall` (size 424).
pub const CALL_OFF_KIND: usize = 0;
pub const CALL_OFF_ARG: usize = 4;
pub const CALL_OFF_NXCOLS: usize = 92;

// Measured byte offsets for `SiftAggSpec` (size 26552).
pub const SPEC_OFF_NAGGS: usize = 120;
pub const SPEC_OFF_AGG: usize = 128;
pub const SPEC_OFF_NSETS: usize = 136;

// Measured byte offsets for `AggSet` (size 2616).

// Measured byte offsets for `SiftAggGroup` (size 71224).

// `SiftAggMemComp` discriminants (`src/agg/budget.h`).
pub const SIFT_AMEM_GROUP: usize = 0;
pub const SIFT_AMEM_DIST: usize = 1;
pub const SIFT_AMEM_COUNT: usize = 6;

pub const DIST_PHASE_FAST: u32 = 0;
pub const DIST_TIER_MOVED: u32 = 2;
pub const FMGR_INFO_SIZE: usize = 48;
pub const PG_CATALOG_NAMESPACE: u32 = 11;
pub const SIFT_AGG_ORD_LEAF: c_int = -2;
pub const SIFT_DIST_CACHE_BYTES: usize = 64;
pub const SIFT_GPU_ON: c_int = 2;
pub const SIFT_GPU_PART_ACC: u32 = 0;
pub const SIFT_GPU_W_READY: u32 = 2;
pub const SIFT_KEY_HEAD: usize = 3;
pub const SIFT_PACK_MAX_KEYS: usize = 12;
pub const SIFT_PAR_GROUP_KEY_WORDS: usize = 33;
pub const SIFT_PAR_ROWS_K_MAX: usize = 1024;
pub const SIFT_RADIX_BITS: u32 = 6;
pub const SIFT_REC_OWN: u32 = 4;
pub const SIFT_TIER_TAG_MASK: u64 = 0x7;
pub const SIFT_VK_CANCELLED: u32 = 9;
pub const SIFT_VK_DECODE: u32 = 4;
pub const SIFT_VK_DENSE: u32 = 1;
pub const SIFT_VK_FAIL: u32 = 3;
pub const SIFT_VK_FIN_DENSE_COUNT: u32 = 2;
pub const SIFT_VK_HASH: u32 = 2;
pub const SIFT_VK_LOST: u32 = 1;
pub const SIFT_VK_NEED_BYTES: u32 = 7;
pub const SIFT_VK_OK: u32 = 0;
pub const SIFT_VK_PARTIAL: u32 = 10;
pub const SIFT_VK_PROG_ERROR: u32 = 6;
pub const SIFT_VK_UNGROUPED: u32 = 0;
pub const SVD_CASE_STR: u32 = 4;
pub const SVD_STRLEN: u32 = 1;
pub const SVD_URL_HOST: u32 = 2;
pub const SWIN_AVG: u32 = 14;
pub const SWIN_COUNT: u32 = 12;
pub const SWIN_COUNT_STAR: u32 = 11;
pub const SWIN_DENSE_RANK: u32 = 2;
pub const SWIN_FIRST_VALUE: u32 = 5;
pub const SWIN_LAG: u32 = 3;
pub const SWIN_LEAD: u32 = 4;
pub const SWIN_MAX: u32 = 16;
pub const SWIN_MIN: u32 = 15;
pub const SWIN_RANK: u32 = 1;
pub const SWIN_SUM: u32 = 13;
pub const SWX_AVG: u32 = 6;
pub const SWX_COUNT: u32 = 4;
pub const SWX_COUNT_STAR: u32 = 3;
pub const SWX_FIRST_VALUE: u32 = 11;
pub const SWX_LAG: u32 = 9;
pub const SWX_LEAD: u32 = 10;
pub const SWX_MIN: u32 = 7;
pub const SWX_SUM: u32 = 5;
pub const SWX_VAR_POP: u32 = 12;
pub const VEC_PAD: usize = 64;
pub const AGG_KEYS_ALL: u32 = u32::MAX;
pub const AGG_RESET_EXPORT: u32 = 1;
pub const AGG_RESET_RECYCLE: u32 = 2;
pub const CMP_MAX_WORDS: usize = 32;
pub const MAX_ALLOC_SIZE: u64 = 0x3fff_ffff;
pub const SIFT_AGG_XFLAG_VATT: i32 = 3 << 12;
pub const SIFT_AGG_XTESTS: usize = 16;
pub const SIFT_GPU_OFF: c_int = 0;
pub const SIFT_HT_MIN_SLOTS: u32 = 64;
pub const SIFT_MAX_RADIX_PARTS: usize = 256;
pub const SIFT_PAR_GROUP_LOW: u32 = 4096;
pub const SIFT_PAR_GROUP_MAX_KEYS: usize = 32;
pub const SIFT_PAR_GROUP_MAX_SUM: i32 = 64;
pub const SIFT_PAR_GROUP_TOPK_MAX: u32 = 1024;
pub const SIFT_PAR_WORD_AGGS: usize = 16;
pub const SIFT_RADIX_LINE: usize = 64;
pub const SIFT_RADIX_MAX_WORKERS: usize = 256;
pub const SIFT_SPILL_MIN_PARTS: u32 = 16;
pub const SIFT_TOURN_MAX_K: u64 = 100_000;
pub const SIFT_TSLOT_INLINE: u64 = 1;
pub const SIFT_TS_LEAVES_MAX: usize = 160;
pub const SIFT_TWOLEVEL_BUCKETS: usize = 256;
pub const SIFT_TWOLEVEL_THRESHOLD: u32 = 98_304;
pub const SIFT_VK_OP_WORDS: usize = 8;
pub const SIFT_WIN_NO_LIMIT: u64 = u64::MAX;
pub const SSO_SCAN: i32 = 2;
pub const SVU_YEAR: c_int = 7;
pub const WAIT_SLICE_MS: i32 = 5;
pub const SIFT_AGG_MAX_CASE: usize = 4;
pub const SIFT_AGG_ELSE_BYTES: usize = 12;
