//! `agg/plan/host` modules.

pub mod client;
pub mod cte;
pub mod exec;
pub mod externs;
pub mod fields;
pub mod inlines;
pub mod join;
#[cfg(feature = "host-pg")]
pub(crate) mod pg;
pub mod rewrite;
pub mod scope;
pub mod unnest;

pub(crate) mod inspect;
pub(crate) mod snapshot;

pub(crate) mod operations;

pub(crate) mod invoke;
