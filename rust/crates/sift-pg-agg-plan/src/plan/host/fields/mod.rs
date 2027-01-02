#[cfg(feature = "host-pg")]
pub mod descriptors;
pub use crate::plan::cte::leaf::{FD_ALIAS_COLNAMES, FD_PLAN_EXTPARAM, FD_PLAN_QUAL};
pub use crate::plan::host::fields::descriptors::*;
