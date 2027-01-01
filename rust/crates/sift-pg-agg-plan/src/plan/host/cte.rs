#![cfg(feature = "host-pg")]
use crate::abi::consts::{PVC_RECURSE_AGGREGATES, PVC_RECURSE_PLACEHOLDERS, PVC_RECURSE_WINDOWFUNCS};
use crate::plan::host::client as ap_host;
use crate::plan::host::inlines::copy_string;
use crate::plan::host::{inspect, operations, pg};
use core::ptr;
use sift_abi::PgNode;
use sift_host::SiftError;

pub(crate) mod expressions;
pub fn is_true(node: *mut PgNode) -> bool {
    let constant = crate::pg::planner_node(&node);
    use ap_host::read;
    read::const_isnull(constant) == 0
        && read::const_type(constant) as u32 == sift_abi::pg::BOOLOID
        && read::const_value(constant) != 0
}
pub fn procedure_flags(oid: u64) -> Result<u64, SiftError> {
    let proc = pg::lookup_procedure(oid)?;
    Ok(if proc.found == 0 { 0 } else { (proc.flags & 15) | ((proc.flags & 32) >> 1) })
}
pub fn operator_flags(oid: u64, ty: u64) -> Result<u64, SiftError> {
    if oid == 0 {
        return Ok(0);
    }
    let info = pg::operator_info(oid)?;
    let immutable = oid < u64::from(sift_abi::pg::FIRST_NORMAL_OID) && info.volatility == u64::from(b'i');
    Ok(u64::from(immutable) | ((pg::join_support(oid, ty)?.flags & 3) << 1))
}
