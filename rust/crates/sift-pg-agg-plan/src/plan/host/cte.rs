#![cfg(feature = "host-pg")]
use crate::abi::consts::{
    PVC_RECURSE_AGGREGATES, PVC_RECURSE_PLACEHOLDERS, PVC_RECURSE_WINDOWFUNCS,
};
use crate::plan::host::client as ap_host;
use crate::plan::host::client::SiftApArgs;
use crate::plan::host::inlines::{copy_string, host_op};
use crate::plan::host::{inspect, operations, pg};
use core::ffi::c_void;
use core::ptr;
use sift_abi::PgNode;
use sift_host::SiftError;

#[inline]
fn u2p(v: u64) -> *mut c_void {
    v as usize as *mut c_void
}
pub(crate) mod expressions;
pub fn is_true(node: *mut core::ffi::c_void) -> bool {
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
        let mut ap = SiftApArgs::default();
        ap.u[0] = a[0];
        ap.p[0] = u2p(a[1]);
        ap.p[1] = u2p(a[2]);
        ap.p[2] = u2p(a[3]);
        ap.p[3] = u2p(a[4]);
        ap.u[1] = a[2];
        ap.i[0] = a[3] as i64;
        if a[0] == 6 {
            ap.p[1] = u2p(a[3]);
            ap.p[2] = u2p(a[4]);
            ap.p[3] = u2p(a[5]);
        } else if a[0] == 9 {
            ap.u[1] = a[1];
            ap.p[1] = u2p(a[2]);
        }
        operations::cte_host(&mut ap)?;
        match a[0] {
            0 | 2 | 3 | 9 => out[0] = (ap.p[0]).cast(),
            4 => {
                out[0] = (ap.p[0]).cast();
                out[1] = (ap.p[1]).cast();
            }
            5 => out[0] = ap.u[0] as usize as *mut PgNode,
            6 => {
                if a[2] == 2 {
                    out[0] = ap.u[0] as usize as *mut PgNode;
                    out[1] = (ap.p[0]).cast();
                } else if a[2] == 3 {
                    out[0] = (ap.p[0]).cast();
                    out[1] = ap.u[0] as usize as *mut PgNode;
                    out[2] = (ap.p[1]).cast();
                }
            }
            _ => {}
        }
    }
    Ok(out)
}
pub fn columns(a: &[u64]) -> Result<[u64; 8], SiftError> {
    let mut out = [0u64; 8];
    let mut ap = SiftApArgs::default();
    if a[0] == 4 {
        host_op!(
            ap,
            cte_columns,
            u = [a[4], a[5], a[6]],
            p = [u2p(a[1]), u2p(a[2]), u2p(a[3]), u2p(a[5])]
        )?;
        out[0..3].copy_from_slice(&ap.u[0..3]);
    } else {
        ap.u[0] = a[0] + 10;
        ap.p[0] = u2p(a[1]);
        ap.p[1] = u2p(a[2]);
        ap.p[2] = u2p(a[3]);
        ap.p[3] = u2p(a[4]);
        ap.p[4] = u2p(a[5]);
        if a[0] == 3 {
            ap.i[0] = a[3] as i64;
        } else if a[0] == 5 {
            ap.u[1] = a[4];
            ap.u[2] = a[5];
        } else if a[0] == 7 {
            ap.u[1] = a[2];
            ap.p[1] = u2p(a[3]);
        } else if a[0] == 8 {
            ap.u[1] = a[2];
            ap.p[1] = u2p(a[3]);
            ap.p[2] = u2p(a[4]);
            ap.p[3] = u2p(a[5]);
            ap.p[4] = u2p(a[6]);
            ap.i[0] = a[5] as i64;
            ap.i[1] = a[6] as i64;
            ap.u[2] = a[3];
        }
        operations::cte_host(&mut ap)?;
        match a[0] {
            5 => {
                out[0] = ap.u[0];
                out[1] = ap.u[1];
            }
            6 | 7 => out[0] = (ap.p[0]) as usize as u64,
            _ => {}
        }
    }
    Ok(out)
}
