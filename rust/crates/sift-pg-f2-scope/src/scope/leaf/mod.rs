//! C leaf dispatchers for scope aggregation and unnest.

pub(crate) mod custom_scan;
pub(crate) mod entity_probe;
pub(crate) mod plan_ops;
pub(crate) mod unnest_expr;
pub(crate) mod unnest_pairs;
pub(crate) mod unnest_plan;
pub(crate) mod unnest_scan;
