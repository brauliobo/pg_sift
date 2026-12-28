pub use crate::plan::host::join::{p2u, u2p};
pub mod aggregate_nodes;
pub mod ast;
pub mod exec;
pub mod exports;
pub mod host;
pub mod hybrid;

pub mod qual;
pub mod star_plan;
use crate::plan::host::operations;
use sift_host::SiftError;
#[inline]
pub fn op_d(
    sub: u64,
    mut a: crate::plan::host::operations::ApStarPlan,
) -> Result<crate::plan::host::operations::ApStarPlan, SiftError> {
    a.action = sub;
    operations::star_plan(&mut a)?;
    Ok(a)
}
#[inline]
pub(crate) fn op_e<T: operations::ApAction>(
    op: fn(&mut T) -> Result<(), SiftError>,
    sub: u64,
    mut a: T,
) -> Result<T, SiftError> {
    a.set_action(sub);
    op(&mut a)?;
    Ok(a)
}
