#![cfg(feature = "host-pg")]
use crate::abi::consts::{
    PVC_RECURSE_AGGREGATES, PVC_RECURSE_PLACEHOLDERS, PVC_RECURSE_WINDOWFUNCS,
};
use crate::plan::host::client as ap_host;
use crate::plan::host::inlines::{copy_string, host_op};
use crate::plan::host::{inspect, operations, pg};
use core::ptr;
use sift_abi::PgNode;
use sift_host::SiftError;

#[inline]
fn u2p(v: u64) -> *mut sift_abi::PgNode {
    v as usize as *mut sift_abi::PgNode
}
pub(crate) mod expressions;
pub fn is_true(node: *mut sift_abi::PgNode) -> bool {
    use ap_host::read;
    read::const_isnull(node) == 0
        && read::const_type(node) as u32 == sift_abi::pg::BOOLOID
        && read::const_value(node) != 0
}
pub fn procedure_flags(oid: u64) -> Result<u64, SiftError> {
    let proc = pg::lookup_procedure(oid)?;
    Ok(if proc.found == 0 {
        0
    } else {
        (proc.flags & 15) | ((proc.flags & 32) >> 1)
    })
}
pub fn operator_flags(oid: u64, ty: u64) -> Result<u64, SiftError> {
    if oid == 0 {
        return Ok(0);
    }
    let info = pg::operator_info(oid)?;
    let immutable =
        oid < u64::from(sift_abi::pg::FIRST_NORMAL_OID) && info.volatility == u64::from(b'i');
    Ok(u64::from(immutable) | ((pg::join_support(oid, ty)?.flags & 3) << 1))
}
pub fn plan(a: &[u64]) -> Result<[*mut PgNode; 8], SiftError> {
    let mut out = [core::ptr::null_mut::<PgNode>(); 8];
    if a[0] == 11 {
        pg::attribute_statistics(u2p(a[1]), u2p(a[2]), a[3] as i64)?;
    } else {
        let mut ap = crate::plan::host::operations::ApCteHost {
            action: a[0],
            plan: u2p(a[1]).cast(),
            input: u2p(a[2]).cast(),
            context: u2p(a[3]).cast(),
            target: u2p(a[4]).cast(),
            mode: a[2],
            kind: a[3] as i64,
            ..Default::default()
        };
        if a[0] == 6 {
            ap.input = u2p(a[3]).cast();
            ap.context = u2p(a[4]).cast();
            ap.target = u2p(a[5]).cast();
        } else if a[0] == 9 {
            ap.mode = a[1];
            ap.input = u2p(a[2]).cast();
        }
        operations::cte_host(&mut ap)?;
        match a[0] {
            0 | 2 | 3 | 9 => out[0] = (ap.plan).cast(),
            4 => {
                out[0] = (ap.plan).cast();
                out[1] = (ap.input).cast();
            }
            5 => out[0] = ap.action as usize as *mut PgNode,
            6 => {
                if a[2] == 2 {
                    out[0] = ap.action as usize as *mut PgNode;
                    out[1] = (ap.plan).cast();
                } else if a[2] == 3 {
                    out[0] = (ap.plan).cast();
                    out[1] = ap.action as usize as *mut PgNode;
                    out[2] = (ap.input).cast();
                }
            }
            _ => {}
        }
    }
    Ok(out)
}
pub fn columns(a: &[u64]) -> Result<[u64; 8], SiftError> {
    let mut out = [0u64; 8];
    let mut ap = crate::plan::host::operations::ApCteColumns::default();
    if a[0] == 4 {
        host_op!(
            ap,
            cte_columns,
            u = [a[4], a[5], a[6]],
            p = [u2p(a[1]), u2p(a[2]), u2p(a[3]), u2p(a[5])]
        )?;
        out[0..3].copy_from_slice(&[ap.kind, ap.numeric_paths, ap.type_id]);
    } else {
        let mut ap = crate::plan::host::operations::ApCteHost {
            action: a[0] + 10,
            plan: u2p(a[1]).cast(),
            input: u2p(a[2]).cast(),
            context: u2p(a[3]).cast(),
            target: u2p(a[4]).cast(),
            expression: u2p(a[5]).cast(),
            ..Default::default()
        };
        if a[0] == 3 {
            ap.kind = a[3] as i64;
        } else if a[0] == 5 {
            ap.mode = a[4];
            ap.flags = a[5];
        } else if a[0] == 7 {
            ap.mode = a[2];
            ap.input = u2p(a[3]).cast();
        } else if a[0] == 8 {
            ap.mode = a[2];
            ap.input = u2p(a[3]).cast();
            ap.context = u2p(a[4]).cast();
            ap.target = u2p(a[5]).cast();
            ap.expression = u2p(a[6]).cast();
            ap.kind = a[5] as i64;
            ap.attribute = a[6] as i64;
            ap.flags = a[3];
        }
        operations::cte_host(&mut ap)?;
        match a[0] {
            5 => {
                out[0] = ap.action;
                out[1] = ap.mode;
            }
            6 | 7 => out[0] = (ap.plan) as usize as u64,
            _ => {}
        }
    }
    Ok(out)
}
