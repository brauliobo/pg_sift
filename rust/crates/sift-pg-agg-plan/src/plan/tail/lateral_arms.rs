//! Rust implementation of `tail_e` (`lateral_union`, `is_lateral_arm_case`,
//! `short_mutator`, `left_join_partials`), replacing
//! `src/host_pg/agg_plan_pl_tail_e.c`.

#![cfg(feature = "host-pg")]

use crate::plan::host::invoke;
use core::ffi::{c_int, c_void};

use sift_abi::pg::{FIRST_NORMAL_OID, INT4OID};
use sift_host::SiftError;
use sift_planner::plan_rewrites::dispatch_entry;

use crate::ile::safety_pred::agg_op_strategy;
use crate::plan::abi::rewrite::{
    AGG_CMP_NE, REWRITE_TAG_AGGREF as TAG_AGGREF, REWRITE_TAG_ARRAY_EXPR as TAG_ARRAY_EXPR,
    REWRITE_TAG_BOOL_TEST as TAG_BOOL_TEST, REWRITE_TAG_CASE_EXPR as TAG_CASE_EXPR,
    REWRITE_TAG_COALESCE as TAG_COALESCE, REWRITE_TAG_DISTINCT_EXPR as TAG_DISTINCT_EXPR,
    REWRITE_TAG_JSON_EXPR as TAG_JSON_EXPR, REWRITE_TAG_LIST as TAG_LIST,
    REWRITE_TAG_PARAM as TAG_PARAM, REWRITE_TAG_PHV as TAG_PHV, REWRITE_TAG_RELABEL as TAG_RELABEL,
    REWRITE_TAG_ROW_CMP as TAG_ROW_CMP, REWRITE_TAG_SUBLINK as TAG_SUBLINK,
    REWRITE_TAG_SUBPLAN as TAG_SUBPLAN, REWRITE_TAG_VAR as TAG_VAR,
    REWRITE_TAG_WINDOW_FUNC as TAG_WINDOW_FUNC, TAG_BOOL_EXPR, TAG_CASE_WHEN, TAG_COERCE_IO,
    TAG_FUNC_EXPR, TAG_MINMAX_EXPR, TAG_NULL_TEST, TAG_OPER_EXPR,
};
use crate::plan::bridge::ast_helpers::{
    collect_union_arms_impl, query_is_simple_arm_impl, single_rel_query_impl,
};
use crate::plan::bridge::pg::bms_add_member;
use crate::plan::bridge::pg::bms_free;
use crate::plan::bridge::pg::bms_is_member;
use crate::plan::bridge::pg::copy_object;
use crate::plan::bridge::pg::cstr_eq;
use crate::plan::bridge::pg::expr_kids;
use crate::plan::bridge::pg::expr_replace_kids;
use crate::plan::bridge::pg::expr_type_mod_coll;
use crate::plan::bridge::pg::lappend;
use crate::plan::bridge::pg::list_free;
use crate::plan::bridge::pg::list_len;
use crate::plan::bridge::pg::list_make1;
use crate::plan::bridge::pg::list_make1_int;
use crate::plan::bridge::pg::list_make1_oid;
use crate::plan::bridge::pg::list_member;
use crate::plan::bridge::pg::list_nth;
use crate::plan::bridge::pg::list_nth_int;
use crate::plan::bridge::pg::list_nth_oid;
use crate::plan::bridge::pg::list_to_vec;
use crate::plan::bridge::pg::make_alias;
use crate::plan::bridge::pg::make_andclause;
use crate::plan::bridge::pg::make_int4_const;
use crate::plan::bridge::pg::make_orclause;
use crate::plan::bridge::pg::make_string_node;
use crate::plan::bridge::pg::make_tlist_entry;
use crate::plan::bridge::pg::make_var;
use crate::plan::bridge::pg::rt_fetch;
use crate::plan::bridge::pg::run_pg;
use crate::plan::bridge::pg::tag_of;
use crate::plan::bridge::pg::vec_to_list;
use crate::plan::bridge::pt::PlanRestHost;
use crate::plan::bridge::rewrite::p2u;
use crate::plan::bridge::rewrite::u2p;
use crate::plan::consts::F_UNNEST_ANYARRAY;
use crate::plan::cte::exports::sift_agg_lateral_raising_ok;
use crate::plan::host::rewrite::node_get;
use crate::plan::host::rewrite::node_set::node_set;
use crate::plan::host::rewrite::throwing::pg_try;

fn mask_uncond_mut(n: u64, uncond: u64) -> Result<u64, SiftError> {
    if n == 0 {
        return Ok(0);
    }
    if list_member(uncond, n)? {
        return make_var(1, 1, expr_type_mod_coll(n)?.0, -1, 0, 0);
    }
    let kids = expr_kids(n, true)?;
    let mut nkids = Vec::with_capacity(kids.len());
    for k in kids {
        nkids.push(mask_uncond_mut(k, uncond)?);
    }
    expr_replace_kids(n, &nkids)
}

#[allow(clippy::too_many_arguments)]
fn lu_tag_info(a: u64) -> Result<[u64; 4], SiftError> {
    if a == 0 {
        return Ok([0; 4]);
    }
    const TBL: &[(u64, u32, u64, u64, usize, usize)] = &[
        (TAG_OPER_EXPR, 14, 0, 3, 0, 3),
        (TAG_DISTINCT_EXPR, 36, 0, 4, 0, 2),
        (TAG_FUNC_EXPR, 15, 0, 5, 0, 3),
        (TAG_BOOL_EXPR, 16, 0, 6, 0, 1),
        (TAG_COERCE_IO, 32, 1, 7, 1, 0),
        (TAG_RELABEL, 32, 0, 8, 1, 0),
        (TAG_NULL_TEST, 18, 0, 9, 0, 1),
    ];
    let t = tag_of(a);
    for &(tag, op, sub, code, i1, i2) in TBL {
        if t == tag {
            let v = node_get(op, a, sub);
            return Ok([code, v[i1], v[i2], 0]);
        }
    }
    Ok(match t {
        TAG_VAR => [12, node_get(11, a, 0)[2] >> 32, 0, 0],
        TAG_CASE_EXPR => [1, u64::from(expr_type_mod_coll(a)?.0), 0, 0],
        TAG_CASE_WHEN => {
            let w = node_get(34, a, 0);
            [2, 0, w[0], w[1]]
        }
        TAG_LIST => [10, 0, 0, 0],
        TAG_BOOL_TEST => [11, 0, node_get(17, a, 0)[1], 0],
        _ => [0; 4],
    })
}

fn lu_rebuild_node(c: i32, a: u64, b: u64, in_u64: &[u64]) -> Result<u64, SiftError> {
    let copy_set = |kind: u64, sub: u64, v1: u64, v2: u64| -> Result<u64, SiftError> {
        let nd = crate::plan::host::pg::make_or_copy(kind, a as *mut _)? as u64;
        node_set(22, nd, sub, v1, v2);
        Ok(nd)
    };
    match c {
        2 => {
            let cx = copy_set(11, 3, in_u64[0], in_u64[1])?;
            let mut args = 0u64;
            for (idx, w) in list_to_vec(node_get(33, cx, 0)[1])?.into_iter().enumerate() {
                let nw = crate::plan::host::pg::make_or_copy(12, w as *mut _)? as u64;
                node_set(22, nw, 4, in_u64[2 + idx * 2], in_u64[3 + idx * 2]);
                args = lappend(args, nw)?;
            }
            node_set(22, cx, 23, args, 0);
            Ok(cx)
        }
        3 => copy_set(13, 15, b, 0),
        5 => copy_set(14, 16, b, 0),
        6 => copy_set(15, 17, in_u64[0], in_u64[1]),
        7 => {
            let je = copy_set(16, 18, in_u64[0], in_u64[1])?;
            let jb = node_get(45, a, 2);
            let oe = if jb[0] != 0 {
                let n = crate::plan::host::pg::make_or_copy(17, core::ptr::null_mut())? as u64;
                node_set(22, n, 21, in_u64[3], 0);
                n
            } else {
                0
            };
            node_set(22, je, 19, in_u64[2], oe);
            if jb[2] != 0 {
                let n = crate::plan::host::pg::make_or_copy(17, core::ptr::null_mut())? as u64;
                node_set(22, n, 21, in_u64[4], 0);
                node_set(22, je, 20, n, 0);
            }
            Ok(je)
        }
        _ => Ok(0),
    }
}

fn lu_ext_dispatch(
    short_fn: u64,
    short_ctx: u64,
    in_short: *mut c_int,
    op: u32,
    a: u64,
    b: u64,
    c: i32,
    in_u64: &[u64],
    in_i32: &[i32],
) -> Result<[u64; 4], SiftError> {
    let mut out = [0u64; 4];
    match op {
        200 => {
            let l = node_get(55, 0, 3);
            out[0] = l[2];
            out[1] = l[3];
        }
        201 => {
            let s0 = node_get(26, b, 0);
            let s1 = node_get(26, b, 1);
            let want_all = ((s0[0] >> 8) & 1) != 0;
            let mut refs = 0u64;
            let mut ok = collect_union_arms_impl(
                a,
                node_get(1, a, 1)[3],
                want_all,
                true,
                c,
                0,
                0,
                &mut refs,
            )?;
            if ok {
                let rt = node_get(1, a, 0)[1];
                for rf in list_to_vec(refs)? {
                    let sub = node_get(2, rt_fetch(node_get(25, rf, 0)[0] as u32, rt)?, 1)[0];
                    let jt = node_get(24, node_get(1, sub, 0)[2], 0);
                    if !query_is_simple_arm_impl(sub, false, false)
                        || jt[0] != 0
                        || jt[1] != 0
                        || pg_try(55, &[node_get(1, sub, 0)[3], 0, 0])?[0] != 0
                    {
                        ok = false;
                        break;
                    }
                }
            }
            out = [
                u64::from(ok),
                refs,
                u64::from(want_all) | ((list_len(s0[3]) as u64) << 32),
                list_len(s1[2]) as u64,
            ];
        }
        203 => {
            let s0 = node_get(26, b, 0);
            let s1 = node_get(26, b, 1);
            let nty = list_len(s0[3]);
            let mut ti = 0i32;
            let mut cols = 0u64;
            let mut failed = false;
            for te in list_to_vec(node_get(1, a, 0)[3])? {
                let t = node_get(28, te, 0);
                if (t[2] >> 32) != 0 {
                    continue;
                }
                if ti >= nty {
                    failed = true;
                    break;
                }
                let e = copy_object(t[0])?;
                let _ = pg_try(47, &[e, (-1i64) as u64, 1, 0, 0])?;
                let et = expr_type_mod_coll(e)?.0;
                let tty = list_nth_oid(s0[3], ti)?;
                let ttm = list_nth_int(s1[0], ti)?;
                let ce = pg_try(
                    43,
                    &[e, u64::from(et), u64::from(tty), ttm as i64 as u64, 0],
                )?[0];
                if ce == 0 {
                    failed = true;
                    break;
                }
                cols = lappend(cols, ce)?;
                ti += 1;
            }
            out[0] = if !failed && ti == nty { cols } else { 0 };
        }
        204 => match c {
            0 => {
                let s1 = node_get(26, a, 1);
                out[0] = s1[1];
                out[1] = s1[2];
            }
            4 => {
                out[0] = node_get(26, a, 0)[3];
                out[1] = node_get(26, a, 1)[1];
            }
            1 => out[0] = node_get(29, a, 0)[1],
            _ => {
                let l = vec_to_list(in_u64)?;
                out[0] = if c == 2 {
                    make_orclause(l)?
                } else {
                    make_andclause(l)?
                };
            }
        },
        205 => {
            let vals = crate::plan::host::pg::make_or_copy(2, core::ptr::null_mut())? as u64;
            node_set(15, vals, 0, 5, 0);
            let mut vlists = 0u64;
            for k in 1..=in_u64[1] as i32 {
                vlists = lappend(vlists, list_make1(make_int4_const(k)?)?)?;
            }
            node_set(15, vals, 10, list_make1_oid(INT4OID)?, list_make1_int(-1)?);
            node_set(15, vals, 11, list_make1_oid(0)?, vlists);
            node_set(
                15,
                vals,
                8,
                make_alias(b"arms", list_make1(make_string_node(b"i")?)?)?,
                0,
            );
            node_set(15, vals, 5, 0, 1);
            let mut names = Vec::new();
            if c == 1 {
                let cn = node_get(2, b, 4)[2];
                names.push(node_get(45, list_nth(cn, 0)?, 6)[0]);
            } else {
                for te in list_to_vec(node_get(1, a, 0)[3])? {
                    let t = node_get(28, te, 0);
                    if (t[2] >> 32) == 0 {
                        names.push(t[3]);
                    }
                }
            }
            let mut tl = 0u64;
            for (col, &nm) in names.iter().enumerate() {
                tl = lappend(
                    tl,
                    make_tlist_entry(in_u64[2 + col], (col + 1) as i16, nm, false)?,
                )?;
            }
            let nq = single_rel_query_impl(vals, 0, in_u64[0], tl)?;
            if c == 0 {
                node_set(1, nq, 13, node_get(1, a, 4)[0], 0);
            }
            out[0] = nq;
        }
        206 => {
            let r0 = node_get(2, a, 0)[0];
            let funcs = node_get(2, a, 2)[1];
            let cn = node_get(2, a, 4)[2];
            let fe = if list_len(funcs) == 1 {
                node_get(45, list_nth(funcs, 0)?, 3)[0]
            } else {
                0
            };
            let ar = if fe != 0
                && tag_of(fe) == TAG_FUNC_EXPR
                && node_get(15, fe, 0)[0] as u32 == F_UNNEST_ANYARRAY
            {
                let a0 = list_nth(node_get(15, fe, 0)[3], 0)?;
                if tag_of(a0) == TAG_ARRAY_EXPR { a0 } else { 0 }
            } else {
                0
            };
            if ((r0 >> 23) & 1) == 0 && list_len(cn) == 1 && ar != 0 {
                let a3 = node_get(35, ar, 0);
                if a3[2] == 0
                    && a3[0] != 0
                    && list_len(a3[0]) <= c
                    && pg_try(55, &[ar, 2, 0])?[0] != 0
                    && pg_try(55, &[ar, 0, 0])?[0] == 0
                    && pg_try(55, &[ar, 6, 0])?[0] == 0
                    && pg_try(55, &[ar, 5, 0])?[0] == 0
                {
                    out = [1, a3[0], a3[1], u64::from(expr_type_mod_coll(fe)?.2)];
                }
            }
        }
        207 => {
            let mut r = 0u64;
            for &m in in_i32 {
                r = bms_add_member(r, m)?;
            }
            out[0] = invoke::call!(
                sift_agg_lateral_raising_ok,
                bool_ptr_u32_ptr,
                a,
                c as u32 as u64,
                r
            )?;
            bms_free(r)?;
        }
        208 => {
            node_set(15, a, 0, 2, 0);
            node_set(15, a, 1, b, 0);
            node_set(15, a, 14, 0, node_get(2, a, 0)[3]);
        }
        212 => {
            if c == 1 {
                out[0] = node_get(44, list_nth(a, 0)?, 0)[0];
            } else {
                let rel = node_get(47, a, 1000 + b)[0];
                if rel != 0 {
                    let r0 = node_get(48, rel, 0);
                    let ji = node_get(48, rel, 1)[1];
                    if r0[3] == 0 && list_len(ji) <= 1 {
                        let rte = pg_try(116, &[b, a, 0, 0, 8])?[0];
                        let rt4 = node_get(2, rte, 4);
                        let no_alias = (rt4[0] >> 32) == 0;
                        let is_arms = no_alias && cstr_eq(rt4[3], p2u(b"arms\0".as_ptr()));
                        out = [1, rte, ji, u64::from(is_arms)];
                    }
                }
            }
        }
        213 => {
            for ec in list_to_vec(node_get(47, a, 1)[0])? {
                if bms_is_member(b as i32, node_get(46, ec, 1)[0])? {
                    for em in list_to_vec(node_get(46, ec, 0)[3])? {
                        let e = node_get(46, em, 2)[0];
                        if tag_of(e) == TAG_VAR && node_get(11, e, 0)[0] == b {
                            out[0] = 1;
                        }
                    }
                }
            }
        }
        214 => out = lu_tag_info(a)?,
        215 => {
            let e = node_get(14, a, 0);
            let opno = e[0] as u32;
            if list_len(e[3]) == 2 && opno < FIRST_NORMAL_OID {
                let neg = pg_try(70, &[u64::from(opno)])?[3] as u32;
                if neg != 0 {
                    let lt = expr_type_mod_coll(list_nth(e[3], 0)?)?.0;
                    let hj = pg_try(72, &[u64::from(neg), 0, u64::from(lt)])?[3] != 0;
                    let ne = invoke::call!(
                        agg_op_strategy,
                        int_u32_u32,
                        u64::from(opno),
                        u64::from(lt)
                    )? as i64 as i32
                        == AGG_CMP_NE;
                    out[0] = u64::from(hj || ne);
                }
            }
        }
        216 => {
            if c == 2 {
                out = node_get(45, a, 2);
            } else {
                match tag_of(a) {
                    TAG_SUBPLAN | TAG_SUBLINK | TAG_AGGREF | TAG_WINDOW_FUNC | TAG_PHV => {
                        out[0] = 1
                    }
                    TAG_CASE_EXPR => {
                        let ce = node_get(33, a, 0);
                        out = [2, ce[0], ce[1], ce[2]];
                    }
                    TAG_COALESCE => out = [3, node_get(35, a, 0)[0], 0, 0],
                    TAG_MINMAX_EXPR => out[0] = 4,
                    TAG_BOOL_EXPR => {
                        let be = node_get(16, a, 0);
                        if be[0] == 0 || be[0] == 1 {
                            out = [5, be[1], 0, 0];
                        }
                    }
                    TAG_ROW_CMP => {
                        let rc = node_get(37, a, 0);
                        out = [6, rc[2], rc[3], 0];
                    }
                    TAG_JSON_EXPR => {
                        let j = node_get(45, a, 1);
                        out = [7, j[0], j[1], j[2]];
                    }
                    TAG_PARAM => out[0] = 8,
                    _ => {}
                }
            }
        }
        217 => {
            let uc = vec_to_list(in_u64)?;
            let masked = mask_uncond_mut(copy_object(a)?, uc)?;
            out[0] = u64::from(crate::ile::safety_pred::node_may_raise_impl(
                masked as *mut _,
            )?);
            list_free(uc)?;
        }
        218 => {
            if c != 0 && !in_short.is_null() {
                // SAFETY: caller provides writable `in_short`.
                unsafe { *in_short += 1 };
            }
            let r = if b != 0 {
                invoke::mutate_expression(u2p(short_fn), a, short_ctx)
            } else {
                invoke::ptr_ptr_ptr(u2p(short_fn), a, short_ctx)
            };
            if c != 0 && !in_short.is_null() {
                // SAFETY: restore `in_short` even on error.
                unsafe { *in_short -= 1 };
            }
            out[0] = r?;
        }
        219 => out[0] = lu_rebuild_node(c, a, b, in_u64)?,
        _ => {}
    }
    Ok(out)
}

// ---- Exported C-ABI entrypoints ----

pub unsafe extern "C" fn sift_agg_lateral_union(q: *mut c_void) -> bool {
    if q.is_null() || (node_get(1, p2u(q), 0)[0] & 1) == 0 {
        return false;
    }
    // SAFETY: zero live Drop locals across `run_pg`.
    unsafe {
        run_pg(false, || {
            let host = PlanRestHost::new(&|op, a, b, c, u, i, _| {
                lu_ext_dispatch(0, 0, core::ptr::null_mut(), op, a, b, c, u, i)
            });
            let mut out = [0u64; 1];
            dispatch_entry(2, &host, &[p2u(q)], &mut out)?;
            Ok(out[0] != 0)
        })
    }
}

pub unsafe extern "C" fn sift_agg_is_lateral_arm_case(
    root: *const sift_abi::HostPlannerInfo,
    cx: *const c_void,
) -> bool {
    if root.is_null() || cx.is_null() {
        return false;
    }
    // SAFETY: zero live Drop locals across `run_pg`.
    unsafe {
        run_pg(false, || {
            let host = PlanRestHost::new(&|op, a, b, c, u, i, _| {
                lu_ext_dispatch(0, 0, core::ptr::null_mut(), op, a, b, c, u, i)
            });
            let mut out = [0u64; 1];
            dispatch_entry(3, &host, &[p2u(root), p2u(cx)], &mut out)?;
            Ok(out[0] != 0)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_short_mutator(
    n: *mut c_void,
    fn_ptr: *mut c_void,
    ctx: *mut c_void,
    root: *const sift_abi::HostPlannerInfo,
    in_short: *mut c_int,
) -> *mut c_void {
    // SAFETY: zero live Drop locals across `run_pg`.
    u2p(unsafe {
        run_pg(0u64, || {
            let init_s = if in_short.is_null() {
                0
            } else {
                *in_short as u32 as u64
            };
            let _ext = PlanRestHost::bind(|op, a, b, c, u, i, _| {
                lu_ext_dispatch(p2u(fn_ptr), p2u(ctx), in_short, op, a, b, c, u, i)
            });
            let host = PlanRestHost::new(&_ext);
            let mut out = [0u64; 1];
            dispatch_entry(4, &host, &[p2u(n), p2u(root), init_s], &mut out)?;
            Ok(out[0])
        })
    })
}
