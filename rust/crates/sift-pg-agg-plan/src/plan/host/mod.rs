//! `agg/plan/host` modules.

#[cfg(feature = "host-pg")]
pub mod client;
#[cfg(feature = "host-pg")]
pub mod cte_leaf;
#[cfg(feature = "host-pg")]
pub mod exec;
#[cfg(feature = "host-pg")]
pub mod externs;
#[cfg(feature = "host-pg")]
pub mod fields;
#[cfg(feature = "host-pg")]
pub mod inlines;
#[cfg(feature = "host-pg")]
pub mod join;
#[cfg(feature = "host-pg")]
pub mod rewrite;
#[cfg(feature = "host-pg")]
pub mod scope;
#[cfg(feature = "host-pg")]
pub mod unnest;

#[cfg(feature = "host-pg")]
pub(crate) mod inspect;
#[cfg(feature = "host-pg")]
pub(crate) mod snapshot;

#[cfg(feature = "host-pg")]
pub(crate) mod operations;
pub(crate) mod pg_leaf;

#[cfg(feature = "host-pg")]
pub(crate) mod invoke;
