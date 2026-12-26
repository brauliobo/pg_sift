//! Consolidated analytical execution (`exec`) and planning (`plan`) C-ABI modules.

pub(crate) use crate::agg::exec;
pub(crate) use crate::agg::plan::compat::agg_core_consts as consts;
#[cfg(feature = "host-pg")]
pub(crate) use crate::agg::plan::compat::agg_core_plan as plan;
