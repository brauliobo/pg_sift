//! `sift-ffi` targets of the aggregate planner's host table: sys.

use sift_pg_agg_plan::hooks::SysHooks;

pub const PLAN_SYS: SysHooks = SysHooks {
    agg_hash_bytes: crate::sys::simd::agg_kern::agg_hash_bytes,
};
