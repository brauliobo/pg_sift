//! Consolidated analytical execution (`exec`) and planning (`plan`) C-ABI modules.

pub mod consts;
pub mod exec;
#[cfg(feature = "host-pg")]
pub mod plan;
