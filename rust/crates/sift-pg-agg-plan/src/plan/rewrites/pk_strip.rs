//! Rust implementation of `pk_strip` (`sift_agg_pk_strip`), replacing
//! `src/host_pg/agg_plan_pl_pk_strip.c`.

#![cfg(feature = "host-pg")]

use core::ffi::c_void;

use sift_abi::pg::BTEQUAL_STRATEGY_NUMBER;
use sift_host::SiftError;
use sift_planner::plan_rewrites::dispatch_entry;

use crate::ile::safety::agg_relid_has_rls;
use crate::ile::safety_pred::agg_type_equal_image;
use crate::ile::unique_key::sift_agg_att_not_null;
use crate::plan::abi::rewrite::{
    QTW_DONT_COPY_QUERY, QTW_IGNORE_JOINALIASES, RELKIND_PARTITIONED_TABLE, RELKIND_RELATION,
    TAG_QUERY, TAG_RTE, TAG_VAR,
};
use crate::plan::bridge::ast_helpers::group_exprs_ptr;
use crate::plan::bridge::pg_ops::{
    bms_add_member, bms_is_empty, copy_object, cstr_eq, expr_kids, expr_type_mod_coll, lappend,
    list_len, list_nth, list_to_vec, make_ands_explicit, make_ands_implicit, make_null_const,
    make_null_test, query_kids, query_replace_kids, rt_fetch, run_pg, tag_of,
};
use crate::plan::bridge::pt_bridge::PlanRestHost;
use crate::plan::bridge::rewrite_host::{p2u, try_fn, u2p};
use crate::plan::consts::QTW_EXAMINE_RTES_BEFORE;
use crate::plan::cte::tree::{WalkCtrl, walk_expr, walk_query};
use crate::plan::host::rewrite::node_get;
use crate::plan::host::rewrite::node_set::node_set;
use crate::plan::host::rewrite::throwing::pg_try;

fn var_at_qstack(n: u64, qstack: &[u64]) -> (u32, i16, i32, u64) {
    let v0 = node_get(11, n, 0);
    let lvl = v0[2] as u32 as i32;
    let varno = v0[0] as u32;
    let vatt = v0[1] as i64 as i16;
    let tq = if (lvl as usize) < qstack.len() {
        qstack[qstack.len() - 1 - lvl as usize]
    } else {
        0
    };
    (varno, vatt, lvl, tq)
}

fn col_use_walk(
    n: u64,
    qstack: &mut Vec<u64>,
    rti: u32,
    depth: &mut i32,
    attno: &mut i16,
    ok: &mut bool,
) -> Result<bool, SiftError> {
    if n == 0 || !*ok {
        return Ok(false);
    }
    if pg_try(55, &[n, 10, 0])?[0] != 0 {
        return Ok(false);
    }
    let t = tag_of(n);
    if t == TAG_VAR {
        let v1 = node_get(11, n, 1);
        let (varno, vatt, lvl, tq) = var_at_qstack(n, qstack);
        if lvl == *depth && varno == rti {
            if vatt <= 0 || !bms_is_empty(v1[1]) || (*attno != 0 && vatt != *attno) {
                *ok = false;
                return Ok(true);
            }
            *attno = vatt;
        } else if tq != 0 {
            let rt = node_get(1, tq, 0)[1];
            if varno >= 1 && (varno as i32) <= list_len(rt) {
                let jr = rt_fetch(varno, rt)?;
                if (node_get(2, jr, 0)[0] & 0xFF) == 3 {
                    let jvars = node_get(2, jr, 2)[0];
                    if vatt <= 0 || i32::from(vatt) > list_len(jvars) {
                        *ok = false;
                        return Ok(true);
                    }
                    let sd = *depth;
                    let saved_len = qstack.len();
                    let removed: Vec<u64> = qstack.drain(saved_len - lvl as usize..).collect();
                    *depth -= lvl;
                    let r = col_use_walk(
                        list_nth(jvars, i32::from(vatt) - 1)?,
                        qstack,
                        rti,
                        depth,
                        attno,
                        ok,
                    )?;
                    qstack.extend(removed);
                    *depth = sd;
                    return Ok(r);
                }
            }
        }
        return Ok(false);
    }
    if t != TAG_QUERY {
        for k in expr_kids(n, false)? {
            if col_use_walk(k, qstack, rti, depth, attno, ok)? {
                return Ok(true);
            }
        }
        return Ok(false);
    }
    *depth += 1;
    qstack.push(n);
    let mut r = false;
    for k in query_kids(n, false, QTW_IGNORE_JOINALIASES)? {
        if col_use_walk(k, qstack, rti, depth, attno, ok)? {
            r = true;
            break;
        }
    }
    qstack.pop();
    *depth -= 1;
    Ok(r)
}

fn replace_var_mut(
    n: u64,
    top_q: u64,
    e_rti: u32,
    collapsed_jrti: u32,
    e_att: i16,
    rep: u64,
    depth: &mut i32,
) -> Result<u64, SiftError> {
    if n == 0 {
        return Ok(0);
    }
    if pg_try(55, &[n, 10, 0])?[0] != 0 {
        return Ok(n);
    }
    crate::plan::bridge::ast_helpers::mut_tree_with_depth(n, depth, &|nd, d| {
        let v0 = node_get(11, nd, 0);
        let v1 = node_get(11, nd, 1);
        let lvl = v0[2] as u32 as i32;
        let varno = v0[0] as u32;
        let vatt = v0[1] as i64 as i16;
        if lvl == d && varno == e_rti && vatt == e_att {
            let r = copy_object(rep)?;
            node_set(19, r, 3, d as u64, v1[3]);
            return Ok(Some(r));
        }
        if lvl == d && collapsed_jrti != 0 && varno == collapsed_jrti && vatt > 0 {
            let jr = rt_fetch(collapsed_jrti, node_get(1, top_q, 0)[1])?;
            let jvars = node_get(2, jr, 2)[0];
            let r = copy_object(list_nth(jvars, i32::from(vatt) - 1)?)?;
            let _ = pg_try(47, &[r, d as i64 as u64, 0, 0, 0])?;
            let mut sub_d = d;
            return Ok(Some(replace_var_mut(
                r,
                top_q,
                e_rti,
                collapsed_jrti,
                e_att,
                rep,
                &mut sub_d,
            )?));
        }
        Ok(Some(copy_object(nd)?))
    })
}

/// Adds to `read` the columns of the CTE `name` that the tree reads (`all` for a whole-row read).
fn cte_read_walk(
    n: u64,
    name: u64,
    qstack: &mut Vec<u64>,
    read: &mut u64,
    all: &mut bool,
) -> Result<(), SiftError> {
    walk_expr(n, true, &mut |x| cte_read_visit(x, name, qstack, read, all))?;
    Ok(())
}

fn cte_read_visit(
    n: u64,
    name: u64,
    qstack: &mut Vec<u64>,
    read: &mut u64,
    all: &mut bool,
) -> Result<WalkCtrl, SiftError> {
    if *all {
        return Ok(WalkCtrl::Stop);
    }
    let t = tag_of(n);
    if t == TAG_VAR {
        let (varno, vatt, lvl_i, vq) = var_at_qstack(n, qstack);
        let lvl = lvl_i as usize;
        if vq == 0 {
            return Ok(WalkCtrl::Skip);
        }
        let rt = node_get(1, vq, 0)[1];
        if varno < 1 || (varno as i32) > list_len(rt) {
            return Ok(WalkCtrl::Skip);
        }
        let rte = rt_fetch(varno, rt)?;
        let r0 = node_get(2, rte, 0);
        let rk = r0[0] & 0xFF;
        if rk == 3 {
            *all |= vatt <= 0 || lvl > 0;
            if !*all {
                let jvars = node_get(2, rte, 2)[0];
                let target = list_nth(jvars, i32::from(vatt) - 1)?;
                cte_read_walk(target, name, qstack, read, all)?;
            }
        } else if rk == 6
            && (r0[2] as i32) == (qstack.len() as i32 - 1 - lvl as i32)
            && cstr_eq(node_get(2, rte, 1)[1], name)
        {
            *all |= vatt <= 0;
            *read = bms_add_member(*read, i32::from(vatt).max(0))?;
        }
        return Ok(WalkCtrl::Skip);
    }
    if t == TAG_QUERY {
        qstack.push(n);
        walk_query(n, QTW_IGNORE_JOINALIASES as u64, true, &mut |x| {
            cte_read_visit(x, name, qstack, read, all)
        })?;
        qstack.pop();
        return Ok(WalkCtrl::Skip);
    }
    Ok(if t == TAG_RTE {
        WalkCtrl::Skip
    } else {
        WalkCtrl::Recurse
    })
}

fn cte_rte_walk(n: u64, depth: &mut u32, pairs: &mut u64) -> Result<bool, SiftError> {
    if n == 0 {
        return Ok(false);
    }
    if pg_try(55, &[n, 10, 0])?[0] != 0 {
        return Ok(false);
    }
    let t = tag_of(n);
    if t == TAG_RTE {
        if (node_get(2, n, 0)[0] & 0xFF) == 6 {
            *pairs = lappend(*pairs, n)?;
            *pairs = lappend(*pairs, u64::from(*depth))?;
        }
        return Ok(false);
    }
    if t != TAG_QUERY {
        for k in expr_kids(n, false)? {
            if cte_rte_walk(k, depth, pairs)? {
                return Ok(true);
            }
        }
        return Ok(false);
    }
    *depth += 1;
    let mut r = false;
    for k in query_kids(n, false, QTW_EXAMINE_RTES_BEFORE)? {
        if cte_rte_walk(k, depth, pairs)? {
            r = true;
            break;
        }
    }
    *depth -= 1;
    Ok(r)
}

#[allow(clippy::too_many_arguments)]
fn check_constraint_rs(
    is_fk: bool,
    relid: u32,
    att: i16,
    confrel: u32,
    confatt: i16,
    eqop: u32,
    eqcoll: u32,
    opf: &mut u32,
    coll: &mut u32,
) -> Result<bool, SiftError> {
    if !is_fk
        && try_fn(
            8,
            sift_agg_att_not_null as *mut c_void,
            &[u64::from(relid), i64::from(att) as u64],
        )?[0]
            == 0
    {
        return Ok(false);
    }
    if is_fk {
        let at = pg_try(78, &[u64::from(relid), i64::from(att) as u64, 0, 0, 1])?[0] as u32;
        let strat = pg_try(72, &[u64::from(eqop), u64::from(*opf), 0])?[0] as i32;
        let eq_img = try_fn(
            6,
            agg_type_equal_image as *mut c_void,
            &[u64::from(at), u64::from(*coll)],
        )?[0]
            != 0;
        if strat != BTEQUAL_STRATEGY_NUMBER || !eq_img {
            return Ok(false);
        }
        if pg_try(78, &[0, 0, u64::from(at), 0, 1])?[1] != 0 {
            let c1 = pg_try(80, &[u64::from(relid), i64::from(att) as u64])?[2] as u32;
            let c2 = pg_try(80, &[u64::from(confrel), i64::from(confatt) as u64])?[2] as u32;
            let det = pg_try(78, &[0, 0, 0, u64::from(c2), 1])?[2] != 0;
            if c1 != c2 || c2 != *coll || !det || (eqcoll != 0 && eqcoll != c2) {
                return Ok(false);
            }
        }
    }
    let o = pg_try(
        85,
        &[
            u64::from(is_fk),
            u64::from(relid),
            i64::from(att) as u64,
            u64::from(confrel),
            i64::from(confatt) as u64,
            u64::from(eqop),
            u64::from(*opf),
            u64::from(*coll),
        ],
    )?;
    *opf = o[1] as u32;
    *coll = o[2] as u32;
    Ok(o[0] != 0)
}

#[allow(clippy::too_many_arguments)]
fn pk_ext_dispatch(
    op: u32,
    a: u64,
    b: u64,
    c: i32,
    in_u64: &[u64],
    _in_i32: &[i32],
    _io_u8: &mut [u8],
) -> Result<[u64; 4], SiftError> {
    let mut out = [0u64; 4];
    match op {
        400 => {
            let mut qstack = vec![a];
            let mut depth = 0i32;
            let mut attno = 0i16;
            let mut ok = true;
            let gep = group_exprs_ptr(a)?;
            let ge = if gep != 0 {
                // SAFETY: points to `rte->groupexprs`.
                unsafe { *u2p::<u64>(gep) }
            } else {
                0
            };
            if ge != 0 && col_use_walk(ge, &mut qstack, b as u32, &mut depth, &mut attno, &mut ok)?
            {
                ok = false;
            } else {
                for k in query_kids(a, false, QTW_IGNORE_JOINALIASES)? {
                    if col_use_walk(k, &mut qstack, b as u32, &mut depth, &mut attno, &mut ok)? {
                        break;
                    }
                }
            }
            out[0] = u64::from(ok && attno != 0);
            out[1] = u64::from(attno as u16);
        }
        401 => {
            let r0 = node_get(2, a, 0);
            let ts_null = ((r0[0] >> 20) & 1) == 0;
            let rk = ((r0[0] >> 8) & 0xFF) as u8;
            let inh = ((r0[0] >> 16) & 1) != 0;
            let relid = r0[1] as u32;
            let has_sub = if inh {
                pg_try(78, &[u64::from(relid), 0, 0, 0, 1])?[3] != 0
            } else {
                false
            };
            let ok = ts_null
                && if c == 0 {
                    rk == RELKIND_RELATION
                        && !(inh && has_sub)
                        && try_fn(5, agg_relid_has_rls as *mut c_void, &[u64::from(relid)])?[0] == 0
                } else {
                    (rk == RELKIND_RELATION || rk == RELKIND_PARTITIONED_TABLE)
                        && !(rk == RELKIND_RELATION && inh && has_sub)
                };
            out[0] = u64::from(ok);
            out[1] = u64::from(relid);
        }
        402 => {
            let eo = node_get(14, a, 0);
            let l = list_nth(eo[3], 0)?;
            let r = list_nth(eo[3], 1)?;
            let lv0 = node_get(11, l, 0);
            let lv1 = node_get(11, l, 1);
            let rv0 = node_get(11, r, 0);
            let rv1 = node_get(11, r, 1);
            let strict = pg_try(70, &[eo[0]])?[1] != 0;
            out[0] = u64::from(
                strict
                    && (lv0[2] >> 32) == (rv0[2] >> 32)
                    && lv1[0] == rv1[0]
                    && (lv0[3] as u32) == (rv0[3] as u32),
            );
            out[1] = eo[2] >> 32;
        }
        403 => {
            let (mut opf, mut coll) = (0u32, 0u32);
            let ok =
                check_constraint_rs(false, a as u32, b as i16, 0, 0, 0, 0, &mut opf, &mut coll)?;
            out = [u64::from(ok), u64::from(opf), u64::from(coll), 0];
        }
        404 => {
            let (mut opf, mut coll) = (in_u64[4] as u32, in_u64[5] as u32);
            let ok = check_constraint_rs(
                true,
                a as u32,
                in_u64[0] as i16,
                b as u32,
                in_u64[1] as i16,
                in_u64[2] as u32,
                in_u64[3] as u32,
                &mut opf,
                &mut coll,
            )?;
            let nn = ok
                && try_fn(
                    8,
                    sift_agg_att_not_null as *mut c_void,
                    &[a, i64::from(in_u64[0] as i16) as u64],
                )?[0]
                    != 0;
            out[0] = u64::from(ok);
            out[1] = u64::from(nn);
        }
        405 => {
            let (mut nl, mut nq) = (0u64, 0u64);
            let nb = b as usize;
            for i in 0..nb {
                nl = lappend(nl, in_u64[i])?;
            }
            for i in 0..c as usize {
                nq = lappend(nq, in_u64[nb + i])?;
            }
            node_set(21, a, 1, nl, 0);
            node_set(
                21,
                a,
                0,
                if nq != 0 { make_ands_explicit(nq)? } else { 0 },
                0,
            );
        }
        406 => {
            if c == 0 {
                node_set(21, a, 3, b, in_u64[0]);
            } else if c == 1 {
                let mut rem = 0u64;
                for &x in in_u64 {
                    rem = lappend(rem, x)?;
                }
                node_set(
                    21,
                    a,
                    2,
                    if rem != 0 {
                        make_ands_explicit(rem)?
                    } else {
                        0
                    },
                    0,
                );
            } else {
                let rarg = node_get(23, a, 0)[2];
                node_set(21, a, 3, b, rarg);
            }
        }
        407 => {
            let (e_rti, e_att, cjrti, av) = (
                in_u64[0] as u32,
                in_u64[1] as i16,
                in_u64[2] as u32,
                in_u64[3],
            );
            node_set(1, a, 10, b, 0);
            let flags = QTW_DONT_COPY_QUERY | QTW_IGNORE_JOINALIASES;
            let mut depth = 0i32;
            let kids = query_kids(a, true, flags)?;
            let mut nkids = Vec::with_capacity(kids.len());
            for k in kids {
                nkids.push(replace_var_mut(k, a, e_rti, cjrti, e_att, av, &mut depth)?);
            }
            let _ = query_replace_kids(a, &nkids, flags)?;
            for rte in list_to_vec(node_get(1, a, 0)[1])? {
                if (node_get(2, rte, 0)[0] & 0xFF) == 3 {
                    let jv = node_get(2, rte, 2)[0];
                    if jv != 0 {
                        let njv = replace_var_mut(jv, a, e_rti, cjrti, e_att, av, &mut depth)?;
                        node_set(15, rte, 12, njv, u64::MAX);
                    }
                }
            }
            let gep = group_exprs_ptr(a)?;
            if gep != 0 {
                // SAFETY: points to `rte->groupexprs`.
                let ge = unsafe { *u2p::<u64>(gep) };
                if ge != 0 {
                    let nge = replace_var_mut(ge, a, e_rti, cjrti, e_att, av, &mut depth)?;
                    // SAFETY: writable `List *` field on `RTE_GROUP`.
                    unsafe { *u2p::<u64>(gep) = nge };
                }
            }
            if c != 0 {
                let nt = make_null_test(copy_object(av)?, true, -1)?;
                let jt = node_get(1, a, 0)[2];
                let q0 = node_get(24, jt, 0)[1];
                let nq = make_ands_explicit(lappend(make_ands_implicit(q0)?, nt)?)?;
                node_set(1, a, 0, nq, 0);
            }
        }
        408 => {
            let name = node_get(30, b, 0)[0];
            let mut qstack = Vec::new();
            let (mut read, mut all) = (0u64, false);
            cte_read_walk(a, name, &mut qstack, &mut read, &mut all)?;
            out[0] = u64::from(all);
            out[1] = read;
        }
        409 => {
            let ct = node_get(30, a, 0);
            let mat = ct[2] & 0xFF;
            let rec = ((ct[2] >> 8) & 1) != 0;
            let rc = ct[3] as i64 as i32;
            out[0] = u64::from(!rec && (mat == 2 || (mat == 0 && rc == 1)));
            out[1] = ct[1];
            out[2] = ct[3];
        }
        410 => {
            let mut depth = b as u32;
            let mut pairs = 0u64;
            let _ = cte_rte_walk(a, &mut depth, &mut pairs)?;
            out[0] = pairs;
        }
        411 => {
            let expr = node_get(28, a, 0)[0];
            if c == 0 {
                out[0] = u64::from(pg_try(55, &[expr, 6, 0])?[0] == 0);
            } else {
                let (et, etm, ec) = expr_type_mod_coll(expr)?;
                node_set(22, a, 0, make_null_const(et, etm, ec)?, 0);
            }
        }
        _ => {}
    }
    Ok(out)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_pk_strip(q: *mut c_void) -> bool {
    if q.is_null() || (node_get(1, p2u(q), 0)[0] & 1) == 0 {
        return false;
    }
    // SAFETY: zero live Drop locals across `run_pg`.
    unsafe {
        run_pg(false, || {
            let host = PlanRestHost::new(pk_ext_dispatch);
            let mut out = [0u64; 1];
            dispatch_entry(6, &host, &[p2u(q)], &mut out)?;
            Ok(out[0] != 0)
        })
    }
}
