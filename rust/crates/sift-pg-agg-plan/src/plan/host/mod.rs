//! `agg/plan/host` modules.

pub mod client;
pub mod cte_leaf;
pub mod exec;
pub mod externs;
pub mod fields;
pub mod inlines;
pub mod join;
pub mod rewrite;
pub mod scope;
pub mod unnest;

pub(crate) mod inspect;
pub(crate) mod snapshot;

pub(crate) mod operations;
#[cfg(feature = "host-pg")]
pub(crate) mod pg_leaf;

pub(crate) mod invoke;
