//! plan targets of the aggregate executor's host table.

use sift_pg_agg_exec::host::PlanBridgeHooks;

pub const PLAN_BRIDGE: PlanBridgeHooks = PlanBridgeHooks {
    #[cfg(feature = "host-pg")]
    root_pg_call: crate::agg::plan::bridge::ast::root_pg_call,
    #[cfg(feature = "host-pg")]
    sift_agg_root_pg_cb: crate::agg::plan::bridge::ast::sift_agg_root_pg_cb,
    #[cfg(feature = "host-pg")]
    sift_f4_datum_wide: crate::agg::plan::bridge::pg_common::sift_f4_datum_wide,
    #[cfg(feature = "host-pg")]
    sift_hash_budget: crate::agg::plan::bridge::pg_common::sift_hash_budget,
};
