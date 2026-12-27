#![allow(dead_code)]
pub use crate::plan::host::join::{p2u, u2p};
pub mod ast;
pub mod exec;
pub mod exports;
pub mod host;
pub mod hybrid;
pub mod qual;
pub mod star_plan;
use crate::plan::host::client::SiftApArgs;
use crate::plan::host::operations;
use crate::plan::s1::host::S1Io;
use sift_host::SiftError;
#[inline]
pub fn op_d(sub: u64, mut a: SiftApArgs) -> Result<SiftApArgs, SiftError> {
    a.u[0] = sub;
    operations::star_plan(&mut a)?;
    Ok(a)
}
#[inline]
pub fn op_e(
    op: crate::plan::host::operations::Operation,
    sub: u64,
    mut a: SiftApArgs,
) -> Result<SiftApArgs, SiftError> {
    a.u[0] = sub;
    op(&mut a)?;
    Ok(a)
}
pub fn s1_ast_ap(op: u32, io: &mut S1Io) -> Result<u64, SiftError> {
    io.out = [0; 4];
    let v = match op {
        30 => qual::qual_leaf(io)?,
        31 => qual::jsonb_leaf(io)?,
        40 => star_plan::star_plan_leaf(io)?,
        50 => hybrid::hyb_plan_leaf(io)?,
        _ => ast::ast_leaf(op, io)?,
    };
    io.out[0] = v;
    Ok(v)
}
pub fn s1_exec_ap(op: u32, io: &mut S1Io) -> Result<u64, SiftError> {
    io.out = [0; 4];
    let v = match op {
        50 => hybrid::hyb_exec_leaf(io)?,
        _ => exec::exec_leaf(op, io)?,
    };
    io.out[0] = v;
    Ok(v)
}
