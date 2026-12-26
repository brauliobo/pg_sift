//! `cat` dispatcher for `agg::plan::scope::pg`.

#[cfg(feature = "host-pg")]
pub mod tail;
use super::cat_ops;
use super::cat_walk::{
    ReadsRelCtx, SublinkIdCtx, VarMutCtx, match_lax_jsonpath_filter, reads_rel_cb, sublink_id_cb,
    var_mut_cb,
};
use super::{p2u, u2p};
use crate::plan::host::client as ap_host;
use crate::plan::host::client::{
    SiftApArgs, ap_op, ap_q, fd_get, fd_set, fd_set_batch, make_node_op, mem_op,
};
use crate::plan::host::fields::*;
use crate::plan::host::inlines::{
    copy_string, host_op, new_node, pack, pointer_call, pointer_op, unary_ast,
};
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

pub fn cat_ap(op: u32, a: u64, b: u64, c: i32, in_u64: &[u64; 9]) -> Result<[u64; 4], SiftError> {
    let mut out = [0u64; 4];
    let mut ap = SiftApArgs::default();
    let code = op * 8 + c as u32;
    let g = |i: usize| in_u64[i];
    match code {
        8 => match b {
            0 => {
                pack!(
                    ap,
                    u = [1, a, g(0), g(2)],
                    i = [g(4) as i64, i64::from(g(1) as i32)]
                );
                let v = make_node_op(&mut ap)?;
                if g(3) != 0 {
                    fd_set_batch(v, [(FD_VAR_VARNOSYN, a), (FD_VAR_VARATTNOSYN, g(4))]);
                }
                out[0] = p2u(v);
            }
            1 => {
                ap.u[0] = 2;
                ap.u[1] = a;
                ap.i[0] = i64::from(g(5) as i32);
                ap.u[2] = g(0);
                ap.i[1] = g(1) as i64;
                ap.u[3] = g(2);
                ap.u[4] = u64::from(g(3) != 0);
                ap.u[5] = u64::from(g(4) != 0);
                out[0] = p2u(make_node_op(&mut ap)?);
            }
            2 => {
                ap.u[0] = 6;
                ap.u[1] = a;
                ap.i[0] = i64::from(g(0) as i32);
                ap.u[2] = g(1);
                out[0] = p2u(make_node_op(&mut ap)?);
            }
            3 => {
                ap.u[0] = 12;
                ap.p[0] = u2p(a);
                ap.u[1] = 1;
                out[0] = p2u(make_node_op(&mut ap)?);
            }
            4 => {
                ap.u[0] = 13;
                ap.i[0] = a as i64;
                out[0] = p2u(make_node_op(&mut ap)?);
            }
            5 | 6 => {
                host_op!(
                    ap,
                    200,
                    u = [28, u64::from(b == 6), u64::from(a != 0)],
                    d = [f64::from_bits(a)]
                )?;
                out[0] = p2u(ap.p[0]);
            }
            7 => {
                ap.u[0] = 10;
                ap.p[0] = u2p(a);
                ap.u[1] = g(0);
                ap.i[0] = i64::from(g(1) as i32);
                ap.u[2] = g(2);
                ap.i[1] = 2; // COERCE_IMPLICIT_CAST
                out[0] = p2u(make_node_op(&mut ap)?);
            }
            8 => {
                ap.u[0] = 8;
                ap.p[0] = u2p(a);
                ap.i[0] = g(0) as i64;
                out[0] = p2u(make_node_op(&mut ap)?);
            }
            9 => out[0] = p2u(copy_string(u2p(a))?),
            10 => {
                host_op!(ap, 301, u = [140], p = [u2p(a), u2p(g(0)), u2p(g(1))])?;
                out[0] = ap.u[0];
            }
            11 => {
                let nt = new_node(
                    9,
                    [
                        (FD_NULLTEST_ARG, a),
                        (FD_NULLTEST_NULLTESTTYPE, u64::from(g(0) != 0)),
                    ],
                )?;
                out[0] = p2u(nt);
            }
            _ => {
                mem_op(3, u2p(a), ptr::null_mut(), ptr::null_mut(), 0, 0, 0)?;
            }
        },
        9 => match b {
            0 => out[0] = pointer_op(200, 10, &[])?,
            1 => out[0] = pointer_op(200, 23, &[a])?,
            2 => out[0] = pointer_op(200, 11, &[a])?,
            3 => out[0] = pointer_op(201, 1, &[a, g(0)])?,
            4 => out[0] = pointer_op(200, 6, &[a, g(0), g(1), g(2)])?,
            5 => out[0] = pointer_call(200, 4, &[a, g(0), g(1), g(2)], &[-1.0])?,
            6 => {
                out[0] = pointer_call(
                    200,
                    24,
                    &[a, g(3), g(4), g(5), g(6)],
                    &[
                        f64::from_bits(g(0)),
                        f64::from_bits(g(1)),
                        f64::from_bits(g(2)),
                    ],
                )?
            }
            7 => {
                out[0] = pointer_call(
                    200,
                    25,
                    &[a, g(0), g(1), g(2), g(3)],
                    &[f64::from_bits(g(4))],
                )?
            }
            8 => out[0] = pointer_op(200, 27, &[a])?,
            9 => {
                let cs = new_node(
                    22,
                    [
                        (FD_PLAN_TARGETLIST, g(0)),
                        (FD_SCAN_SCANRELID, 0),
                        (FD_CUSTOMSCAN_FLAGS, a & 0xFFFF_FFFF),
                        (FD_PLAN_PARALLEL_SAFE, u64::from(g(8) != 0)),
                    ],
                )?;
                fd_set_batch(
                    cs,
                    [
                        (FD_CUSTOMSCAN_CUSTOM_PLANS, g(1)),
                        (FD_CUSTOMSCAN_CUSTOM_PRIVATE, g(2)),
                        (FD_CUSTOMSCAN_CUSTOM_SCAN_TLIST, g(3)),
                        (FD_PLAN_QUAL, g(4)),
                    ],
                );
                fd_set_batch(
                    cs,
                    [
                        (FD_CUSTOMSCAN_CUSTOM_EXPRS, g(5)),
                        (FD_PLAN_LEFTTREE, g(6)),
                        (FD_CUSTOMSCAN_METHODS, g(7)),
                    ],
                );
                out[0] = p2u(cs);
            }
            10 => out[0] = pointer_op(200, 26, &[a, g(0), g(1), g(2)])?,
            20 => {
                host_op!(ap, 200, u = [12], p = [u2p(a), u2p(g(0))])?;
            }
            21 => {
                host_op!(ap, 200, u = [13], p = [u2p(a), u2p(g(0))])?;
            }
            22 => {
                host_op!(ap, 200, u = [0], p = [u2p(a), u2p(g(0))])?;
            }
            23 => {
                let glob = u2p(fd_get(u2p(a), FD_PLANNERINFO_GLOB));
                let cur = u2p(fd_get(glob, FD_PLANNERGLOBAL_RELATIONOIDS));
                let nw = ap_host::list_op(2, cur, ptr::null_mut(), 0, g(0))?.p[0];
                fd_set(glob, FD_PLANNERGLOBAL_RELATIONOIDS, p2u(nw));
            }
            24 => fd_set_batch(
                u2p(a),
                [
                    (FD_PATH_STARTUP_COST, g(0)),
                    (FD_PATH_TOTAL_COST, g(1)),
                    (FD_PATH_PARALLEL_SAFE, u64::from(g(2) != 0)),
                ],
            ),
            25 => {
                fd_set_batch(
                    u2p(a),
                    [
                        (FD_PATH_PATHKEYS, g(0)),
                        (FD_CUSTOMPATH_CUSTOM_PATHS, g(1)),
                        (FD_CUSTOMPATH_CUSTOM_PRIVATE, g(2)),
                    ],
                );
                if g(3) != 0 {
                    fd_set(u2p(a), FD_PATH_PATHTARGET, g(3));
                }
            }
            26 => fd_set(u2p(a), FD_RELOPTINFO_PATHLIST, g(0)),
            _ => fd_set(u2p(a), FD_RELOPTINFO_ROWS, g(0)),
        },
        16 => match g(7) {
            1 => {
                ap_host::ast_op(28, u2p(a), ptr::null_mut(), ptr::null_mut(), b, g(0), 0, 0)?;
            }
            2 => out[0] = pointer_op(5, 2, &[a])?,
            3 => {
                let mut rcx = ReadsRelCtx { rel: b as u32 };
                let mut st = SiftStatus::Ok;
                let mut eb = SiftErrBuf::default();
                // SAFETY: `reads_rel_cb` runs inside `ap_op(5)`'s `SIFT_HOST_TRY`.
                let hit = unsafe { reads_rel_cb(u2p(a), (&raw mut rcx).cast(), &mut st, &mut eb) };
                if st != SiftStatus::Ok {
                    return Err(SiftError::from_err_buf(st, &eb));
                }
                out[0] = u64::from(hit);
            }
            4 => {
                let mut scx = SublinkIdCtx {
                    target_id: b as i32,
                    found_type: -1,
                };
                let mut st = SiftStatus::Ok;
                let mut eb = SiftErrBuf::default();
                // SAFETY: `sublink_id_cb` runs inside `ap_op(5)`'s `SIFT_HOST_TRY`.
                let hit = unsafe { sublink_id_cb(u2p(a), (&raw mut scx).cast(), &mut st, &mut eb) };
                if st != SiftStatus::Ok {
                    return Err(SiftError::from_err_buf(st, &eb));
                }
                out[0] = if hit {
                    i64::from(scx.found_type) as u64
                } else {
                    (-1i64) as u64
                };
            }
            5 => out[0] = pointer_op(201, 12, &[a, b])?,
            6 => out[0] = p2u(unary_ast(50, u2p(a), b as i64)?.p[0]),
            7 => {
                host_op!(
                    ap,
                    201,
                    u = [19, if b != 0 { b } else { g(0) }, u64::from(g(1) != 0)],
                    p = [u2p(a)]
                )?;
                out[0] = p2u(ap.p[0]);
            }
            9 => {
                let mut mcx = VarMutCtx {
                    mode: b as i32,
                    varno: g(0) as u32,
                    attno: g(1) as i16,
                    repl: u2p(g(2)),
                    row: u2p(g(3)),
                    origs: u2p(g(4)).cast(),
                    vals: u2p(g(5)).cast(),
                    npairs: g(6) as i32,
                    ok: true,
                };
                let mut st = SiftStatus::Ok;
                let mut eb = SiftErrBuf::default();
                // SAFETY: `var_mut_cb` runs inside `ap_op(5)`'s `SIFT_HOST_TRY`.
                let res = unsafe { var_mut_cb(u2p(a), (&raw mut mcx).cast(), &mut st, &mut eb) };
                if st != SiftStatus::Ok {
                    return Err(SiftError::from_err_buf(st, &eb));
                }
                out[0] = p2u(res);
                out[1] = u64::from(mcx.ok);
            }
            10 => out[0] = cat_ops::eval_const(a, b)?,
            _ => {
                ap.u[0] = 6;
                ap.i[0] = 5;
                ap.u[2] = 23;
                ap.p[0] = u2p(a);
                ap.p[1] = u2p(b);
                ap.p[2] = in_u64.as_ptr().cast_mut().cast();
                ap_op(304, &mut ap)?;
                out[0] = ap.u[0];
            }
        },
        24 => match b {
            0 => {
                host_op!(ap, 103, u = [18, a], i = [g(0) as i64])?;
                out[0] = p2u(ap.p[0]);
            }
            1 => {
                host_op!(ap, 103, u = [20, a], i = [g(0) as i64])?;
                out[0] = p2u(ap.p[0]);
            }
            2 => out = cat_ops::rel_misc(6, a, g(0), 0)?,
            3 | 4 => {
                host_op!(ap, 103, u = [19, a, u64::from(b == 4)], i = [g(0) as i64])?;
                out[0] = p2u(ap.p[0]);
            }
            5 => {
                host_op!(ap, 300, u = [12, 15, a], i = [i64::from(g(0) != 0)])?;
                out[0] = p2u(ap.p[0]);
            }
            6..=8 => {
                let sub = [10, 12, 11][(b - 6) as usize];
                host_op!(ap, 103, u = [sub], p = [u2p(a)], i = [g(0) as i64])?;
            }
            9 => {
                host_op!(ap, 300, u = [4], p = [u2p(a)], i = [i64::from(g(0) != 0)])?;
            }
            _ => {
                cat_ops::rel_misc(7, a, g(0), g(1))?;
            }
        },
        _ => return tail::cat_ap_part(op, a, b, c, in_u64),
    }
    Ok(out)
}
