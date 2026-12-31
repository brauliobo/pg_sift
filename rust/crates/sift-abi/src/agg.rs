//! Aggregate engine codes (`src/agg/engine.h`, `vclass.h`, `vec.h`, `kern/kern.h`, `core/scan_types.h`).

pub const JSON_EXTRACT_RAISES: u32 = 2;
pub const SAGG_V_INT2: u32 = 6;
pub const SAGG_V_RAW: u32 = 2;
pub const CELL_DAY: i32 = 0x1;
pub const CELL_MONTH: i32 = 0x2;
pub const CELL_YEAR: i32 = 0x4;
pub const JSON_LEAF_VIRTUAL_ATT: i32 = 1 << 14;
pub const MAX_GROUP_KEYS: usize = 32;
pub const MAX_ELEMENT_COLUMNS: usize = 16;
pub const MAX_UNNEST_STREAMS: usize = 4;
pub const MAX_UNNEST_TESTS: usize = 16;
pub const ELEMENT_VALUE: i64 = 1;
pub const SIFT_TWO_BIN_MAX_CLAUSES: usize = 4;
pub const UNNEST_BATCH_SIZE: usize = 1024;
pub const SPO_LIKE: u32 = 10;
pub const SPO_NOT_IN: u32 = 9;
pub const FACT_COUNT: u32 = 1;
pub const STWO_PRED_IS_NULL: u8 = 0;
pub const STWO_PRED_NOT_NULL: u8 = 1;
pub const STWO_PRED_LT: u8 = 2;
pub const STWO_PRED_LE: u8 = 3;
pub const STWO_PRED_EQ: u8 = 4;
pub const STWO_PRED_GE: u8 = 5;
pub const STWO_PRED_GT: u8 = 6;
pub const STWO_PRED_NE: u8 = 7;
pub const DERIVE_ARITH: u32 = 5;
pub const DERIVE_EXTRACT: u32 = 3;

pub const SAGG_COUNT_STAR: u32 = 0;
pub const SAGG_COUNT: u32 = 1;
pub const SAGG_SUM: u32 = 2;
pub const SAGG_AVG: u32 = 3;
pub const SAGG_MIN: u32 = 4;
pub const SAGG_MAX: u32 = 5;
pub const SAGG_COUNT_DISTINCT: u32 = 6;
pub const SAGG_GROUPING: u32 = 7;
pub const SAGG_ARG_MAX: u32 = 8;
pub const SAGG_ARG_MIN: u32 = 9;
pub const SAGG_STDDEV_POP: u32 = 10;
pub const SAGG_STDDEV_SAMP: u32 = 11;
pub const SAGG_VAR_POP: u32 = 12;
pub const SAGG_VAR_SAMP: u32 = 13;
pub const SAGG_BOOL_OR: u32 = 14;
pub const SAGG_BOOL_AND: u32 = 15;
pub const SAGG_GEN_PG: u32 = 16;
pub const SAGG_OSA: u32 = 17;
pub const SAGG_SUM_DISTINCT: u32 = 18;
pub const SAGG_AVG_DISTINCT: u32 = 19;
pub const SAGG_COUNT_ROWS: u32 = 20;
pub const SAGG_STRING_AGG: u32 = 21;

pub const SAGG_C_NONE: u32 = 0;
pub const SAGG_C_I32: u32 = 1;
pub const SAGG_C_I64: u32 = 2;
pub const SAGG_C_F64: u32 = 3;
pub const SAGG_C_BOOL: u32 = 4;
pub const SAGG_C_TEXT: u32 = 5;
pub const SAGG_C_DATUM: u32 = 6;

/// `SiftTopNSchedTok.tie_prio` of a unit whose second key has no bound; bounded keys use `0..=2`.
pub const TOURN_NO_TIE: u8 = 3;

/// Elements of one unnest chunk (`4 * SIFT_VEC_LEN`), and the pairs a worker holds (one vector more).
pub const SIFT_UN_CHUNK_ELEMS: u32 = 8192;
pub const SIFT_UN_PAIRS_MAX: u32 = SIFT_UN_CHUNK_ELEMS + 2048;

pub const SVEC_BOOL: u32 = 0;
pub const SVEC_I32: u32 = 1;
pub const SVEC_I64: u32 = 2;
pub const SVEC_F64: u32 = 3;
pub const SVEC_NUM64: u32 = 4;
pub const SVEC_NUM128: u32 = 5;
pub const SVEC_UUID: u32 = 6;
pub const SVEC_STRVIEW: u32 = 7;
pub const SVEC_DICT32: u32 = 8;
pub const SVEC_INTERVAL: u32 = 9;
pub const SVEC_DATUM: u32 = 10;
pub const SVEC_NUM256: u32 = 11;

pub const SCMP_EQ: i32 = 0;
pub const SCMP_NE: i32 = 1;
pub const SCMP_LT: i32 = 2;
pub const SCMP_LE: i32 = 3;
pub const SCMP_GT: i32 = 4;
pub const SCMP_GE: i32 = 5;

pub const SIFT_CELL_INT: u32 = 1;
pub const SIFT_CELL_STR: u32 = 2;
pub const SIFT_CELL_F8: u32 = 3;

pub const SIFT_VEC_LEN: usize = 2048;
pub const SIFT_VEC_WORDS: usize = SIFT_VEC_LEN / 64;
pub const SIFT_STR_NULL: u32 = u32::MAX;

/// C-ABI mirror of `SiftStrView` in `agg/vec.h`: `u` holds the rest of a string of up to 12 bytes, else its address.
#[repr(C, align(16))]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftStrView {
    pub len: u32,
    pub prefix: [u8; 4],
    pub u: u64,
}
