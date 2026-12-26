//! Rust dispatcher replacing `src/host_pg/agg_plan_leaf_{ast,exec,hybrid}.c`
//! (2,463 C LOC) + `agg_plan_leaf.h` on top of the unified `ap_host` leaf
//! protocol (`agg_plan_pg_{a,b,c,d,e}.c`).
#![allow(dead_code)]

pub(crate) use crate::agg::plan::host::join::{p2u, u2p};
#[cfg(feature = "host-pg")]
pub(crate) mod ast;
#[cfg(feature = "host-pg")]
pub(crate) mod exec;
#[cfg(feature = "host-pg")]
pub mod exports;
#[cfg(feature = "host-pg")]
pub mod host;
#[cfg(feature = "host-pg")]
pub(crate) mod hybrid;
#[cfg(feature = "host-pg")]
pub(crate) mod qual;
#[cfg(feature = "host-pg")]
pub(crate) mod star_plan;

use core::ffi::c_void;

use sift_host::SiftError;

use crate::agg::plan::host::client::{SiftApArgs, ap_op, try_fn};
use crate::agg::plan::s1::host::S1Io;

#[inline]
pub(crate) fn tfn(sig: u32, f: *mut c_void, args: &[u64]) -> Result<u64, SiftError> {
    Ok(try_fn(sig, f, args)?[0])
}

#[inline]
pub(crate) fn op_d(sub: u64, mut a: SiftApArgs) -> Result<SiftApArgs, SiftError> {
    a.u[0] = sub;
    ap_op(305, &mut a)?;
    Ok(a)
}

#[inline]
pub(crate) fn op_e(op: u32, sub: u64, mut a: SiftApArgs) -> Result<SiftApArgs, SiftError> {
    a.u[0] = sub;
    ap_op(op, &mut a)?;
    Ok(a)
}

/// Dispatches `s1_ast(op, io)` through unified `ap_host` leaves.
pub(crate) fn s1_ast_ap(op: u32, io: &mut S1Io) -> Result<u64, SiftError> {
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

/// Dispatches `s1_exec(op, io)` through unified `ap_host` leaves.
pub(crate) fn s1_exec_ap(op: u32, io: &mut S1Io) -> Result<u64, SiftError> {
    io.out = [0; 4];
    let v = match op {
        50 => hybrid::hyb_exec_leaf(io)?,
        _ => exec::exec_leaf(op, io)?,
    };
    io.out[0] = v;
    Ok(v)
}
