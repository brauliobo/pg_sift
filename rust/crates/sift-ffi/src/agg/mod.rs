//! Aggregate execution and planning domains.

pub use sift_pg_agg_exec as exec;
#[cfg(feature = "host-pg")]
pub(crate) mod compat;
pub(crate) mod exec_host;
#[cfg(feature = "host-pg")]
pub(crate) mod host;
#[cfg(feature = "host-pg")]
pub(crate) mod pipe_host;
pub use sift_pg_agg_plan::plan;
