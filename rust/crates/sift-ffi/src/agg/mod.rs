//! Aggregate execution and planning domains.

pub use sift_pg_agg_exec as exec;
pub(crate) mod exec_bind;
#[cfg(feature = "host-pg")]
pub(crate) mod pipe;
#[cfg(feature = "host-pg")]
pub(crate) mod rt;
pub use sift_pg_agg_plan::plan;
