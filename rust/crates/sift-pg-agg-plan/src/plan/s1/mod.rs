pub use crate::plan::host::join::{p2u, u2p};
pub mod aggregate_nodes;
pub mod ast;
pub mod exec;
pub mod exports;
pub mod host;
pub mod hybrid;

pub mod qual;
pub mod star_plan;
use crate::plan::host::client::SiftApArgs;
use crate::plan::host::operations;
use sift_host::SiftError;
#[inline]
pub fn op_d(sub: u64, mut a: SiftApArgs) -> Result<SiftApArgs, SiftError> {
    a.u[0] = sub;
    operations::star_plan(&mut a)?;
    Ok(a)
}
#[inline]
pub fn op_e(
    op: operations::Operation,
    sub: u64,
    mut a: SiftApArgs,
) -> Result<SiftApArgs, SiftError> {
    a.u[0] = sub;
    op(&mut a)?;
    Ok(a)
}
