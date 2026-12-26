//! plan targets of the aggregate executor's host table.

use sift_pg_agg_exec::host::PlanFuseHooks;

pub const PLAN_FUSE: PlanFuseHooks = PlanFuseHooks {
    #[cfg(feature = "host-pg")]
    sift_agg_fuse_detach: crate::agg::plan::fuse::scope::sift_agg_fuse_detach,
};
