#![cfg_attr(not(feature = "host-pg"), allow(dead_code))]
pub use crate::shared::exec_consts::SIFT_AMEM_COUNT;
pub use sift_abi::agg::MAX_GROUP_KEYS as SIFT_AGG_MAX_KEYS;
pub use sift_abi::agg::MAX_UNNEST_TESTS as SIFT_AGG_XTESTS;
pub use sift_abi::agg::{
    SAGG_ARG_MAX, SAGG_ARG_MIN, SAGG_AVG, SAGG_AVG_DISTINCT, SAGG_BOOL_OR, SAGG_C_BOOL, SAGG_C_F64,
    SAGG_C_I32, SAGG_C_I64, SAGG_C_TEXT, SAGG_COUNT, SAGG_COUNT_DISTINCT, SAGG_COUNT_STAR,
    SAGG_GROUPING, SAGG_MAX, SAGG_MIN, SAGG_STDDEV_SAMP, SAGG_SUM, SAGG_SUM_DISTINCT,
};
pub use sift_abi::pg::{
    BOOLOID, DATEOID, FLOAT4OID, FLOAT8OID, INT2OID, INT4OID, INT8OID, TEXTOID, TIMESTAMPOID,
    TIMESTAMPTZOID, VARCHAROID,
};
pub use sift_agg_exec::abi_consts::*;
pub use sift_pg_base::abi::agg_types::SIFT_AGG_MAX_DERIVE;
pub use sift_pg_base::abi::agg_types::{SIFT_AGG_ELSE_BYTES, SIFT_AGG_MAX_CASE};
pub use sift_pg_base::abi::consts::AGGGEN_INIT;
pub use sift_pg_base::abi::consts::MAX_ALLOC_SIZE;
pub use sift_pg_base::abi::consts::SIFT_AGG_SCALE_DATUM;
pub use sift_pg_base::abi::consts::SIFT_ARENA_ALIGN;
