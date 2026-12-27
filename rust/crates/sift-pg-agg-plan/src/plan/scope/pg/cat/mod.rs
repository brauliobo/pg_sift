//! `cat` dispatcher for `agg::plan::scope::pg`.

#[cfg(feature = "host-pg")]
pub mod tail;
use super::cat_ops;
use super::cat_walk::{
    ReadsRelCtx, SublinkIdCtx, VarMutCtx, match_lax_jsonpath_filter, reads_rel_cb, sublink_id_cb,
    var_mut_cb,
};
use super::{p2u, u2p};
use crate::plan::host::client::{SiftApArgs, fd_get, fd_set, fd_set_batch};
use crate::plan::host::fields::*;
use crate::plan::host::inlines::{copy_string, host_op, new_node};
use crate::plan::host::operations;
use crate::plan::host::pg_leaf;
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
                let v = pg_leaf::make_var(a, g(4) as i64, g(0), i64::from(g(1) as i32), g(2), 0)?;
                if g(3) != 0 {
                    fd_set_batch(v, [(FD_VAR_VARNOSYN, a), (FD_VAR_VARATTNOSYN, g(4))]);
                }
                out[0] = p2u(v);
            }
            1 => {
                out[0] = p2u(pg_leaf::make_const(
                    a,
                    i64::from(g(5) as i32),
                    g(0),
                    g(1) as i64,
                    g(2),
                    u64::from(g(3) != 0),
                    u64::from(g(4) != 0),
                )?);
            }
            2 => {
                out[0] = p2u(pg_leaf::null_const(a, i64::from(g(0) as i32), g(1))?);
            }
            3 => {
                out[0] = p2u(pg_leaf::make_string(u2p(a), 1)?);
            }
            4 => {
                out[0] = p2u(pg_leaf::make_integer(a as i64)?);
            }
            5 => out[0] = p2u(pg_leaf::boolean_node(a)?),
            6 => out[0] = p2u(pg_leaf::float_node(f64::from_bits(a))?),
            7 => {
                out[0] = p2u(pg_leaf::relabel(
                    u2p(a),
                    g(0),
                    i64::from(g(1) as i32),
                    g(2),
                    2,
                )?);
            }
            8 => {
                out[0] = p2u(pg_leaf::target_entry(
                    u2p(a),
                    g(0) as i64,
                    core::ptr::null_mut(),
                    0,
                    0,
                )?);
            }
            9 => out[0] = p2u(copy_string(u2p(a))?),
            10 => {
                host_op!(
                    ap,
                    cte_predicate,
                    u = [140],
                    p = [u2p(a), u2p(g(0)), u2p(g(1))]
                )?;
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
                pg_leaf::free(u2p(a))?;
            }
        },
        9 => match b {
            0 => out[0] = pg_leaf::empty_target()? as u64,
            1 => out[0] = pg_leaf::target_from_list(u2p(a))? as u64,
            2 => out[0] = pg_leaf::copy_target(u2p(a))? as u64,
            3 => out[0] = pg_leaf::join_rel(u2p(a), u2p(g(0)))? as u64,
            4 => out[0] = pg_leaf::project_path(u2p(a), u2p(g(0)), u2p(g(1)), u2p(g(2)))? as u64,
            5 => out[0] = pg_leaf::sort_path(u2p(a), u2p(g(0)), u2p(g(1)), u2p(g(2)), -1.0)? as u64,
            6 => {
                out[0] = pg_leaf::custom_path(
                    u2p(a),
                    u2p(g(3)),
                    u2p(g(4)),
                    u2p(g(5)),
                    u2p(g(6)),
                    f64::from_bits(g(0)),
                    f64::from_bits(g(1)),
                    f64::from_bits(g(2)),
                )? as u64
            }
            7 => {
                out[0] = pg_leaf::postgres_path(
                    u2p(a),
                    u2p(g(0)),
                    u2p(g(1)),
                    u2p(g(2)),
                    u2p(g(3)),
                    f64::from_bits(g(4)),
                )? as u64
            }
            8 => out[0] = pg_leaf::copy_path(u2p(a))? as u64,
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
            10 => out[0] = pg_leaf::unique_path(u2p(a), u2p(g(0)), u2p(g(1)), u2p(g(2)))? as u64,
            20 => {
                pg_leaf::add_column(u2p(a), u2p(g(0)), 0)?;
            }
            21 => {
                pg_leaf::cost_target(u2p(a), u2p(g(0)))?;
            }
            22 => {
                pg_leaf::add_path(u2p(a), u2p(g(0)))?;
            }
            23 => {
                let glob = u2p(fd_get(u2p(a), FD_PLANNERINFO_GLOB));
                let cur = u2p(fd_get(glob, FD_PLANNERGLOBAL_RELATIONOIDS));
                let nw = pg_leaf::append_oid(cur, g(0))?;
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
                pg_leaf::ast_change_vars(u2p(a), b, g(0), 0)?;
            }
            2 => out[0] = pg_leaf::walk_expr_children(u2p(a))? as u64,
            3 => {
                let mut rcx = ReadsRelCtx { rel: b as u32 };
                let mut st = SiftStatus::Ok;
                let mut eb = SiftErrBuf::default();
                // SAFETY: the callback receives live node, context and error pointers.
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
                // SAFETY: the callback receives live node, context and error pointers.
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
            5 => out[0] = pg_leaf::sort_expression(u2p(a), u2p(b))? as u64,
            6 => out[0] = p2u(pg_leaf::ast_tle_by_resno(u2p(a), b as i64)),
            7 => {
                let ap = pg_leaf::deparse(
                    u2p(a),
                    if b != 0 { b } else { g(0) },
                    u64::from(g(1) != 0),
                    0,
                )?;
                out[0] = p2u(ap);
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
                // SAFETY: the callback receives live node, context and error pointers.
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
                operations::scope_catalog(&mut ap)?;
                out[0] = ap.u[0];
            }
        },
        24 => match b {
            0 => {
                let ap = pg_leaf::table_open(a, g(0) as i64)?;
                out[0] = p2u(ap);
            }
            1 => {
                let ap = pg_leaf::index_open(a, g(0) as i64)?;
                out[0] = p2u(ap);
            }
            2 => out = cat_ops::rel_misc(6, a, g(0), 0)?,
            3 | 4 => {
                let ap = pg_leaf::relation_open(a, g(0) as i64, u64::from(b == 4))?;
                out[0] = p2u(ap);
            }
            5 => {
                host_op!(ap, unnest_plan, u = [12, 15, a], i = [i64::from(g(0) != 0)])?;
                out[0] = p2u(ap.p[0]);
            }
            6..=8 => {
                (match b - 6 {
                    0 => pg_leaf::table_close,
                    1 => pg_leaf::index_close,
                    _ => pg_leaf::relation_close,
                })(u2p(a), g(0) as i64)?;
            }
            9 => {
                host_op!(
                    ap,
                    unnest_plan,
                    u = [4],
                    p = [u2p(a)],
                    i = [i64::from(g(0) != 0)]
                )?;
            }
            _ => {
                cat_ops::rel_misc(7, a, g(0), g(1))?;
            }
        },
        _ => return tail::cat_ap_part(op, a, b, c, in_u64),
    }
    Ok(out)
}
