//! C-ABI data shared by the aggregate planner and `sift-pg-f1` (f1 abi ws).

pub use sift_pg_base::abi::consts::SIFT_VEC_PAD;

pub use sift_pg_base::abi::consts::SIFT_VEC_ALIGN;

pub use sift_pg_agg_exec::shared::plan::expr_lower::SIFT_AGG_MAX_MASKS;

pub use sift_pg_base::abi::sift_types::SiftParPlanC;
