//! C-ABI data shared by aggregate execution and `sift-ffi` (plan consts).

pub const OUTER_VAR: u32 = (-2i32) as u32;

pub const SIFT_FUSE_MAX_SPANS: usize = 32;

pub use sift_pg_base::abi::consts::TAG_BOOLEXPR_WORD as TAG_BOOLEXPR;

pub use sift_pg_base::abi::consts::TAG_CONST_WORD as TAG_CONST;

pub use sift_pg_base::abi::consts::TAG_FUNCEXPR_WORD as TAG_FUNCEXPR;

pub use sift_pg_base::abi::consts::TAG_NULLTEST_WORD as TAG_NULLTEST;

pub use sift_pg_base::abi::consts::TAG_OPEXPR_WORD as TAG_OPEXPR;

pub const PLAN_RECURSE_PLACEHOLDERS: i64 =
    sift_pg_base::abi::consts::PVC_RECURSE_PLACEHOLDERS as i64;
pub use PLAN_RECURSE_PLACEHOLDERS as PVC_RECURSE_PLACEHOLDERS;

pub const SDB_OK: u32 = 0;

pub const SSC_INT: u32 = 0;

pub use sift_pg_base::abi::consts::TAG_AGGREF_WORD as TAG_AGGREF;

pub use sift_pg_base::abi::consts::TAG_PARAM_WORD as TAG_PARAM;

pub const TAG_PHV: u64 = 24;

pub use sift_pg_base::abi::consts::TAG_VAR_WORD as TAG_VAR;

pub const TAG_WINDOWFUNC: u64 = 13;

pub const SIFT_AGG_PGX_RELID: u32 = 1;

pub const SVD_NUM_EXPR: u32 = 6;
