//! Rust implementation of `tail_d` (`order_paths`, `order_push_paths`,
//! `order_pathlist`, `sift_shared_reduce_build_ext`), replacing
//! `src/host_pg/agg_plan_pl_tail_d.c`.

#![cfg(feature = "host-pg")]

use crate::plan::host::invoke;

use sift_abi::pg::{BOOLOID, FLOAT8OID, INT8OID, NUMERICOID};
use sift_host::SiftError;
use sift_planner::plan_tail::AvgNumCast;
use sift_planner::plan_tail::copies_cast_func_oid;
use sift_planner::plan_tail::plan_avg_outer_coercion;

use crate::plan::abi::rewrite::{
    F_COUNT_STAR, F_FLOAT8_FLOAT4, F_FLOAT8_NUMERIC, F_NUMERIC_INT4, TAG_SETOP,
};
use crate::plan::bridge::ast_helpers::make_simple_agg;
use crate::plan::bridge::pg::copy_object;
use crate::plan::bridge::pg::expr_type_mod_coll;
use crate::plan::bridge::pg::lappend;
use crate::plan::bridge::pg::lappend_int;
use crate::plan::bridge::pg::lappend_oid;
use crate::plan::bridge::pg::list_copy;
use crate::plan::bridge::pg::list_len;
use crate::plan::bridge::pg::list_make1;
use crate::plan::bridge::pg::list_nth;
use crate::plan::bridge::pg::list_nth_int;
use crate::plan::bridge::pg::list_nth_oid;
use crate::plan::bridge::pg::list_to_vec;
use crate::plan::bridge::pg::make_alias;
use crate::plan::bridge::pg::make_const;
use crate::plan::bridge::pg::make_from_expr;
use crate::plan::bridge::pg::make_int4_const;
use crate::plan::bridge::pg::make_int8_const;
use crate::plan::bridge::pg::make_null_const;
use crate::plan::bridge::pg::make_opclause;
use crate::plan::bridge::pg::make_rtr;
use crate::plan::bridge::pg::make_tlist_entry;
use crate::plan::bridge::pg::make_var;
use crate::plan::bridge::pg::pstrdup_bytes;
use crate::plan::bridge::pg::rt_fetch;
use crate::plan::bridge::pg::tag_of;
use crate::plan::bridge::rewrite::p2u;
use crate::plan::host::rewrite::node_get;
use crate::plan::host::rewrite::node_set::node_set;
use crate::plan::host::rewrite::throwing::pg_try;
use crate::plan::pb::exports::sift_shared_flatten_join_vars;

// ---- Shared reduce build ext ----

fn make_sgc(sref: u32, typid: u32) -> Result<u64, SiftError> {
    let ops = pg_try(59, &[u64::from(typid), 0, 1])?;
    if ops[1] == 0 {
        return Ok(0);
    }
    crate::plan::bridge::pg::make_sgc_node(sref, ops)
}

fn mul_by_copies(val: u64, val_type: u32, copies_var: u64) -> Result<u64, SiftError> {
    let mut rhs = copy_object(copies_var)?;
    let cast_fn = copies_cast_func_oid(val_type);
    if cast_fn != 0 {
        rhs = pg_try(
            28,
            &[
                u64::from(cast_fn),
                u64::from(val_type),
                list_make1(rhs)?,
                0,
                0,
            ],
        )?[0];
    }
    let rt = expr_type_mod_coll(rhs)?.0;
    crate::plan::bridge::pg::make_named_binop(false, b"*\0", val_type, rt, val_type, val, rhs)
}

fn sum_of_expr(e: u64) -> Result<u64, SiftError> {
    let t = expr_type_mod_coll(e)?.0;
    let sumfn = pg_try(77, &[p2u(b"sum\0".as_ptr()), u64::from(t)])?[0] as u32;
    make_simple_agg(sumfn, t, e, 0, false)
}

fn update_setop_cols(n: u64, cols: u64) -> Result<(), SiftError> {
    if tag_of(n) != TAG_SETOP {
        return Ok(());
    }
    let (mut ct, mut ctm, mut cc) = (0u64, 0u64, 0u64);
    for te in list_to_vec(cols)? {
        let (et, etm, ec) = expr_type_mod_coll(node_get(28, te, 0)[0])?;
        ct = lappend_oid(ct, et)?;
        ctm = lappend_int(ctm, etm)?;
        cc = lappend_oid(cc, ec)?;
    }
    node_set(22, n, 10, ct, ctm);
    node_set(22, n, 11, cc, 0);
    let s0 = node_get(26, n, 0);
    update_setop_cols(s0[1], cols)?;
    update_setop_cols(s0[2], cols)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn shared_reduce_build_impl(
    a: u64,
    b: u64,
    c: u64,
    d: i32,
    in_u64: &[u64],
    in_i32: &[i32],
) -> Result<[u64; 4], SiftError> {
    let mut out = [0u64; 4];
    match d {
        1 => {
            let sq = crate::plan::host::pg::make_or_copy(1, core::ptr::null_mut())? as u64;
            node_set(1, sq, 5, 5, 1);
            let rte = crate::plan::host::pg::make_or_copy(2, core::ptr::null_mut())? as u64;
            let ct0 = node_get(30, a, 0);
            node_set(15, rte, 0, 6, 0);
            node_set(
                15,
                rte,
                3,
                crate::plan::host::pg::duplicate(ct0[0] as *mut _)? as u64,
                0,
            );
            node_set(15, rte, 4, 1, 0);
            node_set(15, rte, 7, make_alias(b"_f", 0)?, 0);
            node_set(15, rte, 8, make_alias(b"_f", 0)?, 0);
            let (mut cn, mut ct, mut ctm, mut cc) = (0u64, 0u64, 0u64, 0u64);
            for te in list_to_vec(node_get(1, ct0[1], 0)[3])? {
                let t = node_get(28, te, 0);
                if (t[2] >> 32) != 0 {
                    continue;
                }
                let nm = if t[3] != 0 {
                    crate::plan::host::pg::duplicate(t[3] as *mut _)? as u64
                } else {
                    pstrdup_bytes(b"c\0")?
                };
                cn = lappend(cn, pg_try(28, &[nm, 0, 0, 0, 8])?[0])?;
                let (et, etm, ec) = expr_type_mod_coll(t[0])?;
                ct = lappend_oid(ct, et)?;
                ctm = lappend_int(ctm, etm)?;
                cc = lappend_oid(cc, ec)?;
            }
            node_set(15, rte, 9, cn, 0);
            node_set(15, rte, 10, ct, ctm);
            node_set(15, rte, 11, cc, 0);
            node_set(15, rte, 5, 0, 1);
            node_set(1, sq, 4, list_make1(rte)?, 0);
            node_set(1, sq, 10, make_from_expr(list_make1(make_rtr(1)?)?, 0)?, 0);
            let (mut tl, mut gc, mut resno) = (0u64, 0u64, 0i16);
            for &fatt in in_i32 {
                let typid = list_nth_oid(ct, fatt - 1)?;
                let v = make_var(
                    1,
                    fatt as i16,
                    typid,
                    list_nth_int(ctm, fatt - 1)?,
                    list_nth_oid(cc, fatt - 1)?,
                    0,
                )?;
                resno += 1;
                let te = make_tlist_entry(
                    v,
                    resno,
                    pstrdup_bytes(format!("_g{resno}").as_bytes())?,
                    false,
                )?;
                let sgc = make_sgc(resno as u32, typid)?;
                if sgc == 0 {
                    return Ok(out);
                }
                node_set(22, te, 1, i64::from(resno) as u64, resno as u64);
                tl = lappend(tl, te)?;
                gc = lappend(gc, sgc)?;
            }
            node_set(1, sq, 2, tl, 0);
            node_set(1, sq, 7, gc, 0);
            out = [sq, resno as u64, 0, 0];
        }
        2 => {
            let dq = crate::plan::host::pg::make_or_copy(1, core::ptr::null_mut())? as u64;
            node_set(1, dq, 5, 5, 1);
            node_set(1, dq, 5, 1, 1);
            let orig_rt = node_get(1, a, 0)[1];
            let rt = copy_object(orig_rt)?;
            node_set(1, dq, 4, rt, 0);
            node_set(1, dq, 11, copy_object(node_get(1, a, 3)[2])?, 0);
            for frte in list_to_vec(rt)? {
                if (node_get(2, frte, 0)[0] & 0xFF) == 4 {
                    for rtf in list_to_vec(node_get(2, frte, 2)[1])? {
                        let fe = node_get(45, rtf, 3)[0];
                        let nf =
                            invoke::call!(sift_shared_flatten_join_vars, ptr_ptr_ptr, fe, orig_rt)?;
                        node_set(22, rtf, 12, nf, 0);
                    }
                }
            }
            let dummy = crate::plan::host::pg::make_or_copy(2, core::ptr::null_mut())? as u64;
            node_set(15, dummy, 0, 99, 0);
            node_set(15, dummy, 8, make_alias(b"_unused", 0)?, 0);
            crate::plan::host::client::list_replace(
                rt as *mut _,
                (in_i32[0] - 1) as u64 as i64,
                dummy as *mut _,
            );
            for jrte in list_to_vec(rt)? {
                if (node_get(2, jrte, 0)[0] & 0xFF) == 3 {
                    node_set(15, jrte, 12, 0, 0);
                    node_set(15, jrte, 13, 0, 0);
                    if node_get(2, jrte, 3)[3] != 0 {
                        node_set(15, jrte, 9, 0, 0);
                    }
                }
            }
            node_set(
                1,
                dq,
                10,
                make_from_expr(list_make1(copy_object(b)?)?, copy_object(c)?)?,
                0,
            );
            let (mut tl, mut gc, mut resno) = (0u64, 0u64, 1i16);
            let te0 = make_tlist_entry(
                copy_object(in_u64[0])?,
                resno,
                pstrdup_bytes(b"_k\0")?,
                false,
            )?;
            let sgc0 = make_sgc(resno as u32, expr_type_mod_coll(in_u64[0])?.0)?;
            if sgc0 == 0 {
                return Ok(out);
            }
            node_set(22, te0, 1, 1, 1);
            tl = lappend(tl, te0)?;
            gc = lappend(gc, sgc0)?;
            for &dg in &in_i32[1..] {
                let e = copy_object(list_nth(in_u64[1], dg - 1)?)?;
                resno += 1;
                let te = make_tlist_entry(
                    e,
                    resno,
                    pstrdup_bytes(format!("_d{resno}").as_bytes())?,
                    false,
                )?;
                let sgc = make_sgc(resno as u32, expr_type_mod_coll(e)?.0)?;
                if sgc == 0 {
                    return Ok(out);
                }
                node_set(22, te, 1, i64::from(resno) as u64, resno as u64);
                tl = lappend(tl, te)?;
                gc = lappend(gc, sgc)?;
            }
            resno += 1;
            let cnt = make_simple_agg(F_COUNT_STAR, 0, 0, 0, true)?;
            tl = lappend(
                tl,
                make_tlist_entry(cnt, resno, pstrdup_bytes(b"_copies\0")?, false)?,
            )?;
            node_set(1, dq, 2, tl, 0);
            node_set(1, dq, 7, gc, 0);
            out[0] = dq;
        }
        3 => {
            let aq = crate::plan::host::pg::make_or_copy(1, core::ptr::null_mut())? as u64;
            node_set(1, aq, 5, 5, 1);
            let srte = crate::plan::host::pg::make_or_copy(2, core::ptr::null_mut())? as u64;
            node_set(15, srte, 0, 6, 0);
            node_set(15, srte, 3, pstrdup_bytes(b"_sift_sr\0")?, 0);
            node_set(15, srte, 4, 2, 0);
            node_set(15, srte, 7, make_alias(b"_s", 0)?, 0);
            node_set(15, srte, 8, make_alias(b"_s", 0)?, 0);
            let (mut cn, mut ct, mut ctm, mut cc) = (0u64, 0u64, 0u64, 0u64);
            let stl = node_get(1, a, 0)[3];
            for te in list_to_vec(stl)? {
                let t = node_get(28, te, 0);
                cn = lappend(
                    cn,
                    pg_try(
                        28,
                        &[
                            crate::plan::host::pg::duplicate(t[3] as *mut _)? as u64,
                            0,
                            0,
                            0,
                            8,
                        ],
                    )?[0],
                )?;
                let (et, etm, ec) = expr_type_mod_coll(t[0])?;
                ct = lappend_oid(ct, et)?;
                ctm = lappend_int(ctm, etm)?;
                cc = lappend_oid(cc, ec)?;
            }
            node_set(15, srte, 9, cn, 0);
            node_set(15, srte, 10, ct, ctm);
            node_set(15, srte, 11, cc, 0);
            node_set(15, srte, 5, 0, 1);
            let mut rt = list_make1(srte)?;
            let (mut tl, mut resno) = (0u64, 0i16);
            if b != 0 {
                let drte = crate::plan::host::pg::make_or_copy(2, core::ptr::null_mut())? as u64;
                node_set(15, drte, 0, 2, 0);
                node_set(15, drte, 1, b, 0);
                node_set(15, drte, 7, make_alias(b"_d", 0)?, 0);
                node_set(15, drte, 8, make_alias(b"_d", 0)?, 0);
                let mut dcn = 0u64;
                let dtl = node_get(1, b, 0)[3];
                for te in list_to_vec(dtl)? {
                    let nm =
                        crate::plan::host::pg::duplicate(node_get(28, te, 0)[3] as *mut _)? as u64;
                    dcn = lappend(dcn, pg_try(28, &[nm, 0, 0, 0, 8])?[0])?;
                }
                node_set(15, drte, 9, dcn, 0);
                node_set(15, drte, 5, 0, 1);
                rt = lappend(rt, drte)?;
                let dk_e = node_get(28, list_nth(dtl, 0)?, 0)[0];
                let (dkt, dktm, dkc) = expr_type_mod_coll(dk_e)?;
                let kcoll = list_nth_oid(cc, 0)?;
                let eq = make_opclause(
                    c as u32,
                    BOOLOID,
                    make_var(1, 1, list_nth_oid(ct, 0)?, list_nth_int(ctm, 0)?, kcoll, 0)?,
                    make_var(2, 1, dkt, dktm, dkc, 0)?,
                    kcoll,
                )?;
                node_set(22, eq, 6, pg_try(70, &[c])?[0], 0);
                let j = crate::plan::host::pg::make_or_copy(5, core::ptr::null_mut())? as u64;
                node_set(21, j, 4, 0, 0);
                node_set(21, j, 3, make_rtr(1)?, make_rtr(2)?);
                node_set(21, j, 2, eq, 0);
                node_set(1, aq, 10, make_from_expr(list_make1(j)?, 0)?, 0);
                for di in 0..in_i32.len() {
                    let dte = list_nth(dtl, di as i32 + 1)?;
                    let (et, etm, ec) = expr_type_mod_coll(node_get(28, dte, 0)[0])?;
                    resno += 1;
                    let v = make_var(2, (di + 2) as i16, et, etm, ec, 0)?;
                    tl = lappend(
                        tl,
                        make_tlist_entry(
                            v,
                            resno,
                            pstrdup_bytes(format!("c{resno}").as_bytes())?,
                            false,
                        )?,
                    )?;
                }
            } else {
                node_set(1, aq, 10, make_from_expr(list_make1(make_rtr(1)?)?, 0)?, 0);
                for &dg in in_i32 {
                    resno += 1;
                    let e = copy_object(list_nth(in_u64[0], dg - 1)?)?;
                    tl = lappend(
                        tl,
                        make_tlist_entry(
                            e,
                            resno,
                            pstrdup_bytes(format!("c{resno}").as_bytes())?,
                            false,
                        )?,
                    )?;
                }
            }
            node_set(1, aq, 4, rt, 0);
            for s in 1..=list_len(stl) {
                let v = make_var(
                    1,
                    s as i16,
                    list_nth_oid(ct, s - 1)?,
                    list_nth_int(ctm, s - 1)?,
                    list_nth_oid(cc, s - 1)?,
                    0,
                )?;
                resno += 1;
                tl = lappend(
                    tl,
                    make_tlist_entry(
                        v,
                        resno,
                        pstrdup_bytes(format!("c{resno}").as_bytes())?,
                        false,
                    )?,
                )?;
            }
            resno += 1;
            let cp_e = if b != 0 {
                make_var(2, (in_i32.len() + 2) as i16, INT8OID, -1, 0, 0)?
            } else {
                make_int8_const(1)?
            };
            tl = lappend(
                tl,
                make_tlist_entry(cp_e, resno, pstrdup_bytes(b"_copies\0")?, false)?,
            )?;
            node_set(1, aq, 2, tl, 0);
            out[0] = aq;
        }
        4 => out[0] = mul_by_copies(a, b as u32, c)?,
        5 => {
            let (st, out_t) = ((c & 0xFFFF_FFFF) as u32, (c >> 32) as u32);
            let num_agg = sum_of_expr(mul_by_copies(
                make_var(a as u32, in_i32[0] as i16, st, -1, 0, 0)?,
                st,
                b,
            )?)?;
            let den_agg = sum_of_expr(mul_by_copies(
                make_var(a as u32, in_i32[1] as i16, INT8OID, -1, 0, 0)?,
                INT8OID,
                b,
            )?)?;
            let nat = (node_get(20, num_agg, 0)[0] >> 32) as u32;
            let plan = plan_avg_outer_coercion(nat, out_t);
            let num_e = match plan.num_cast {
                AvgNumCast::Float4ToFloat8 => pg_try(
                    28,
                    &[
                        u64::from(F_FLOAT8_FLOAT4),
                        u64::from(FLOAT8OID),
                        list_make1(num_agg)?,
                        0,
                        0,
                    ],
                )?[0],
                AvgNumCast::CoerceToNumeric => pg_try(
                    43,
                    &[
                        num_agg,
                        u64::from(nat),
                        u64::from(NUMERICOID),
                        (-1i64) as u64,
                        1,
                    ],
                )?[0],
                AvgNumCast::None => num_agg,
            };
            let den_e = if plan.den_to_float8 {
                pg_try(
                    28,
                    &[
                        u64::from(F_FLOAT8_NUMERIC),
                        u64::from(FLOAT8OID),
                        list_make1(den_agg)?,
                        0,
                        0,
                    ],
                )?[0]
            } else {
                den_agg
            };
            let dt = expr_type_mod_coll(den_e)?.0;
            let eq_op = pg_try(
                73,
                &[0, p2u(b"=\0".as_ptr()), u64::from(dt), u64::from(dt), 3],
            )?[0] as u32;
            let zero = if plan.zero_is_float8 {
                make_const(FLOAT8OID, -1, 0, 8, 0.0f64.to_bits(), false, true)?
            } else {
                pg_try(
                    28,
                    &[
                        u64::from(F_NUMERIC_INT4),
                        u64::from(NUMERICOID),
                        list_make1(make_int4_const(0)?)?,
                        0,
                        0,
                    ],
                )?[0]
            };
            let eq0 = make_opclause(eq_op, BOOLOID, copy_object(den_e)?, zero, 0)?;
            node_set(22, eq0, 6, pg_try(70, &[u64::from(eq_op)])?[0], 0);
            let div_e = crate::plan::bridge::pg::make_named_binop(
                false, b"/\0", out_t, out_t, out_t, num_e, den_e,
            )?;
            let ce = crate::plan::bridge::pg::make_case_when_node(
                eq0,
                make_null_const(out_t, -1, 0)?,
                div_e,
                out_t,
                0,
            )?;
            out[0] = ce;
        }
        6 => {
            let scte = crate::plan::host::pg::make_or_copy(6, core::ptr::null_mut())? as u64;
            node_set(17, scte, 2, pstrdup_bytes(b"_sift_sr\0")?, (-1i64) as u64);
            node_set(17, scte, 3, 1, 0);
            node_set(17, scte, 0, c, 0);
            node_set(17, scte, 1, in_u64.len() as u64, 0);
            node_set(17, b, 1, 1, 0);
            node_set(17, b, 3, 0, 0);
            let ctes = crate::plan::host::pg::insert(
                node_get(1, a, 3)[0] as *mut _,
                (in_i32[0] + 1) as u64 as i64,
                scte as *mut _,
            )? as u64;
            node_set(1, a, 9, ctes, 0);
            let mut names = 0u64;
            for te in list_to_vec(node_get(1, in_u64[0], 0)[3])? {
                let nm = crate::plan::host::pg::duplicate(node_get(28, te, 0)[3] as *mut _)? as u64;
                names = lappend(names, pg_try(28, &[nm, 0, 0, 0, 8])?[0])?;
            }
            let setop_rte = rt_fetch(in_i32[1] as u32, node_get(1, a, 0)[1])?;
            let setop_q = node_get(2, setop_rte, 1)[0];
            let srt = node_get(1, setop_q, 0)[1];
            for (i, &arm_q) in in_u64.iter().enumerate() {
                let arte = rt_fetch(in_i32[2 + i] as u32, srt)?;
                node_set(15, arte, 1, arm_q, 0);
                node_set(15, arte, 9, list_copy(names)?, 0);
            }
            node_set(15, setop_rte, 9, names, 0);
        }
        7 => {
            let atl = node_get(1, b, 0)[3];
            update_setop_cols(node_get(1, a, 1)[3], atl)?;
            let mut ntl = 0u64;
            for (i, te) in list_to_vec(atl)?.into_iter().enumerate() {
                let rn = (i + 1) as i16;
                let t = node_get(28, te, 0);
                let (et, etm, ec) = expr_type_mod_coll(t[0])?;
                let v = make_var(c as u32, rn, et, etm, ec, 0)?;
                let nm = crate::plan::host::pg::duplicate(t[3] as *mut _)? as u64;
                ntl = lappend(ntl, make_tlist_entry(v, rn, nm, false)?)?;
            }
            node_set(1, a, 2, ntl, 0);
        }
        _ => {}
    }
    Ok(out)
}
