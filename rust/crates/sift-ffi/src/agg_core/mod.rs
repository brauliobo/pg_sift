//! Consolidated analytical execution (`exec`) and planning (`plan`) C-ABI modules.

pub(crate) use crate::agg::compat::agg_core_consts as consts;
#[cfg(feature = "host-pg")]
pub(crate) use crate::agg::compat::agg_core_plan as plan;
pub(crate) use crate::agg::exec;
