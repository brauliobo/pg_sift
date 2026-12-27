//! Rust implementation of `tail_a` (`key_push`, `mark_join`, `filter`,
//! `prednorm`, `union_buckets`), replacing `src/host_pg/agg_plan_pl_tail_a.c`.

#![cfg(feature = "host-pg")]

use core::ffi::c_void;

use sift_cost::plan_tail::run_plan_tail_entry;
use sift_host::SiftError;

use crate::plan::bridge::ast_helpers::single_rel_query_impl;
use crate::plan::bridge::pg::copy_object;
use crate::plan::bridge::pg::list_make1;
use crate::plan::bridge::pg::list_make2;
use crate::plan::bridge::pg::list_nth;
use crate::plan::bridge::pg::make_ands_explicit;
use crate::plan::bridge::pg::make_string_node;
use crate::plan::bridge::pg::make_tlist_entry;
use crate::plan::bridge::pg::pstrdup_bytes;
use crate::plan::bridge::pg::run_pg;
use crate::plan::bridge::pt::PtRestHost;
use crate::plan::bridge::rewrite::p2u;
use crate::plan::bridge::rewrite::u2p;
use crate::plan::host::rewrite::node_get;
use crate::plan::host::rewrite::node_set::node_set;
use crate::plan::host::rewrite::throwing::pg_try;

fn make_key_subquery(
    drte: u64,
    perminfos: u64,
    d: u32,
    dv: u64,
    dconds: u64,
) -> Result<u64, SiftError> {
    let rte = copy_object(drte)?;
    let out = copy_object(dv)?;
    let quals = copy_object(dconds)?;
    if d != 1 {
        let _ = pg_try(47, &[quals, u64::from(d), 1, 0, 1])?;
        let att = node_get(11, out, 0)[1];
        node_set(19, out, 1, 1, att);
        node_set(19, out, 2, 1, att);
    }
    let funcs = node_get(2, rte, 2)[1];
    node_set(15, rte, 14, funcs, u64::from(perminfos != 0));
    let kn = pstrdup_bytes(b"k\0")?;
    single_rel_query_impl(
        rte,
        perminfos,
        make_ands_explicit(quals)?,
        list_make1(make_tlist_entry(out, 1, kn, false)?)?,
    )
}

pub fn key_sublink_impl(
    q: u64,
    drte: u64,
    d: u32,
    dv: u64,
    key: u64,
    eq: u64,
    dconds: u64,
) -> Result<u64, SiftError> {
    let pinfo = node_get(2, drte, 0)[3];
    let perms = if pinfo == 0 {
        0
    } else {
        let qp = node_get(1, q, 3)[2];
        list_make1(copy_object(pg_try(57, &[qp, drte, 0, 8])?[0])?)?
    };
    let k = make_key_subquery(drte, perms, d, dv, dconds)?;
    let sl = crate::plan::host::pg::make_or_copy(19, core::ptr::null_mut())? as u64;
    let op = copy_object(eq)?;
    let p = crate::plan::host::pg::make_or_copy(8, core::ptr::null_mut())? as u64;
    let v0 = node_get(11, dv, 0);
    let v1 = node_get(11, dv, 1);
    node_set(22, p, 28, 1, (v0[2] >> 32) | ((v1[0] & 0xFFFF_FFFF) << 32));
    node_set(22, p, 29, v0[3] & 0xFFFF_FFFF, 0);
    let a0 = list_nth(node_get(14, op, 0)[3], 0)?;
    let s0 = pg_try(41, &[a0, 0, 5])?[0];
    let new_args = if (node_get(11, s0, 0)[0] as u32) == d {
        list_make2(p, copy_object(key)?)?
    } else {
        list_make2(copy_object(key)?, p)?
    };
    node_set(22, op, 5, new_args, 0);
    node_set(16, sl, 0, 2, 0);
    node_set(16, sl, 1, k, op);
    node_set(16, sl, 3, list_make1(make_string_node(b"=")?)?, 0);
    node_set(16, sl, 2, (-1i64) as u64, 0);
    Ok(sl)
}

#[allow(clippy::too_many_arguments)]
fn make_key_array_saop(
    drte: u64,
    perminfos: u64,
    d: u32,
    dv: u64,
    key: u64,
    opno: u32,
    inputcollid: u32,
    dconds: u64,
) -> Result<u64, SiftError> {
    let vt = (node_get(11, dv, 0)[2] >> 32) as u32;
    if pg_try(78, &[u64::from(vt), 0, 0, 0, 0])?[2] == 0 {
        return Ok(0);
    }
    let arr = crate::plan::host::pg::make_or_copy(19, core::ptr::null_mut())? as u64;
    node_set(16, arr, 0, 4, 0);
    node_set(
        16,
        arr,
        1,
        make_key_subquery(drte, perminfos, d, dv, dconds)?,
        0,
    );
    node_set(16, arr, 2, (-1i64) as u64, 0);
    crate::plan::bridge::pg::make_saop_node(opno, inputcollid, copy_object(key)?, arr)
}

pub unsafe fn sift_agg_key_sublink(
    q: *mut c_void,
    drte: *mut c_void,
    d: u32,
    dv: *mut c_void,
    key: *mut c_void,
    eq: *mut c_void,
    dconds: *mut c_void,
) -> *mut c_void {
    // SAFETY: zero live Drop locals across `run_pg`.
    u2p(unsafe {
        run_pg(0u64, || {
            key_sublink_impl(
                p2u(q),
                p2u(drte),
                d,
                p2u(dv),
                p2u(key),
                p2u(eq),
                p2u(dconds),
            )
        })
    })
}

pub unsafe extern "C" fn sift_agg_key_push(q: *mut c_void) -> bool {
    // SAFETY: zero live Drop locals across `run_pg`.
    unsafe {
        run_pg(false, || {
            let host = PtRestHost::new(&|op, a, b, c, d, in_u64, _| {
                let mut out = [0u64; 4];
                if op == 1 {
                    out[0] = key_sublink_impl(
                        a, b, c as u32, in_u64[0], in_u64[1], in_u64[2], in_u64[3],
                    )?;
                } else if op == 2 {
                    let qp = node_get(1, a, 3)[2];
                    let perms = if d == 1 {
                        copy_object(qp)?
                    } else if node_get(2, b, 0)[3] == 0 {
                        0
                    } else {
                        list_make1(copy_object(pg_try(57, &[qp, b, 0, 8])?[0])?)?
                    };
                    out[0] = make_key_array_saop(
                        b,
                        perms,
                        c as u32,
                        in_u64[0],
                        in_u64[1],
                        in_u64[2] as u32,
                        in_u64[3] as u32,
                        in_u64[4],
                    )?;
                }
                Ok(out)
            });
            let mut out = [0u64; 2];
            run_plan_tail_entry(9, &host, &[p2u(q)], &mut out)?;
            Ok(out[0] != 0)
        })
    }
}
