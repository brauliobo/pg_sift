//! C-ABI data shared by aggregate execution and `sift-ffi` (plan consts).

pub const OUTER_VAR: u32 = (-2i32) as u32;

pub const SIFT_FUSE_MAX_SPANS: usize = 32;

pub const TAG_BOOLEXPR: u64 = 6;

pub const TAG_CONST: u64 = 2;

pub const TAG_FUNCEXPR: u64 = 5;

pub const TAG_NULLTEST: u64 = 7;

pub const TAG_OPEXPR: u64 = 4;

pub const PLAN_RECURSE_PLACEHOLDERS: i64 =
    sift_pg_base::abi::consts::PVC_RECURSE_PLACEHOLDERS as i64;
pub use PLAN_RECURSE_PLACEHOLDERS as PVC_RECURSE_PLACEHOLDERS;

pub const SDB_OK: u32 = 0;

pub const SSC_INT: u32 = 0;

pub const TAG_AGGREF: u64 = 12;

pub const TAG_PARAM: u64 = 3;

pub const TAG_PHV: u64 = 24;

pub const TAG_VAR: u64 = 1;

pub const TAG_WINDOWFUNC: u64 = 13;

pub const SIFT_AGG_PGX_RELID: u32 = 1;

pub const SVD_NUM_EXPR: u32 = 6;
