//! Rust implementation of `tail_b` (`rows_out`, `placeholder`,
//! `having_filter_push`) and `tail_c` (`lineage`, `union_partials`), replacing
//! `src/host_pg/agg_plan_pl_tail_b.c` and `src/host_pg/agg_plan_pl_tail_c.c`.

#![cfg(feature = "host-pg")]

use core::ffi::{c_int, c_void};

use sift_cost::plan_tail::run_plan_tail_entry;
use sift_host::SiftError;

use crate::plan::abi::rewrite::{
    ANYOID, REWRITE_TAG_AGGREF as TAG_AGGREF, REWRITE_TAG_QUERY as TAG_QUERY,
    REWRITE_TAG_RTE as TAG_RTE, REWRITE_TAG_VAR as TAG_VAR,
};
use crate::plan::bridge::ast_helpers::{
    collect_union_arms_impl, group_exprs_ptr, is_pg_count_agg_impl, query_is_simple_arm_impl,
    tree_any, ungroup_expr_impl,
};
use crate::plan::bridge::pg::copy_object;
use crate::plan::bridge::pg::expr_kids;
use crate::plan::bridge::pg::expr_replace_kids;
use crate::plan::bridge::pg::expr_type_mod_coll;
use crate::plan::bridge::pg::lappend;
use crate::plan::bridge::pg::lappend_int;
use crate::plan::bridge::pg::lappend_oid;
use crate::plan::bridge::pg::list_copy;
use crate::plan::bridge::pg::list_len;
use crate::plan::bridge::pg::list_make1_oid;
use crate::plan::bridge::pg::list_member_int;
use crate::plan::bridge::pg::list_nth;
use crate::plan::bridge::pg::list_nth_oid;
use crate::plan::bridge::pg::list_to_vec;
use crate::plan::bridge::pg::make_and_qual;
use crate::plan::bridge::pg::make_arg_list;
use crate::plan::bridge::pg::make_string_node;
use crate::plan::bridge::pg::make_tlist_entry;
use crate::plan::bridge::pg::make_var;
use crate::plan::bridge::pg::pg_equal;
use crate::plan::bridge::pg::pstrdup_bytes;
use crate::plan::bridge::pg::rt_fetch;
use crate::plan::bridge::pg::run_pg;
use crate::plan::bridge::pg::tag_of;
use crate::plan::bridge::pt::PlanRestHost;
use crate::plan::bridge::pt::PtRestHost;
use crate::plan::bridge::rewrite::p2u;
use crate::plan::bridge::rewrite::u2p;
use crate::plan::host::rewrite::node_get;
use crate::plan::host::rewrite::node_set::node_set;
use crate::plan::host::rewrite::throwing::pg_try;

// ---- Union partials (tail_c) ----

fn has_cte_ref_walk(n: u64) -> Result<bool, SiftError> {
    tree_any(n, 0x10, &|nd, t| {
        t == TAG_RTE && (node_get(2, nd, 0)[0] & 0xFF) == 6
    })
}

fn to_arm_mut(n: u64, rti: u32, cols: u64) -> Result<u64, SiftError> {
    if n == 0 {
        return Ok(0);
    }
    if tag_of(n) == TAG_VAR {
        let v0 = node_get(11, n, 0);
        if (v0[2] as u32) == 0 && (v0[0] as u32) == rti {
            return copy_object(list_nth(cols, (v0[1] as i64 as i32) - 1)?);
        }
    }
    let kids = expr_kids(n, true)?;
    let mut nkids = Vec::with_capacity(kids.len());
    for k in kids {
        nkids.push(to_arm_mut(k, rti, cols)?);
    }
    expr_replace_kids(n, &nkids)
}

fn to_comb_mut(
    n: u64,
    rti: u32,
    keys: &[u64],
    aggs: &[u64],
    combs: &[u64],
    ok: &mut bool,
) -> Result<u64, SiftError> {
    if n == 0 {
        return Ok(0);
    }
    for (idx, &k) in keys.iter().enumerate() {
        if pg_equal(k, n)? {
            let (et, etm, ec) = expr_type_mod_coll(n)?;
            return make_var(rti, (idx + 1) as i16, et, etm, ec, 0);
        }
    }
    let t = tag_of(n);
    if t == TAG_AGGREF {
        for (idx, &a) in aggs.iter().enumerate() {
            if pg_equal(a, n)? {
                return copy_object(combs[idx]);
            }
        }
    }
    if t == TAG_VAR {
        let v0 = node_get(11, n, 0);
        if (v0[2] as u32) == 0 && (v0[0] as u32) == rti {
            *ok = false;
        }
    }
    let kids = expr_kids(n, true)?;
    let mut nkids = Vec::with_capacity(kids.len());
    for k in kids {
        nkids.push(to_comb_mut(k, rti, keys, aggs, combs, ok)?);
    }
    expr_replace_kids(n, &nkids)
}

fn collect_plain_arms(s: u64) -> Result<(bool, u64), SiftError> {
    let mut refs = 0u64;
    if !collect_union_arms_impl(s, node_get(1, s, 1)[3], true, true, 0, 0, 0, &mut refs)? {
        return Ok((false, 0));
    }
    let rt = node_get(1, s, 0)[1];
    for r in list_to_vec(refs)? {
        let sub = node_get(2, rt_fetch(node_get(25, r, 0)[0] as u32, rt)?, 1)[0];
        if !query_is_simple_arm_impl(sub, false, true) {
            return Ok((false, 0));
        }
    }
    Ok((true, refs))
}

#[allow(clippy::too_many_arguments)]
fn up_ext_dispatch(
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
        100 => {
            let q0 = node_get(1, a, 0);
            let q1 = node_get(1, a, 1);
            let q2 = node_get(1, a, 2);
            out = [(q0[0] >> 5) & 1, q2[0], q1[0], q1[1]];
        }
        101 => {
            let (ok, arms) = collect_plain_arms(a)?;
            out[0] = u64::from(ok);
            out[1] = arms;
        }
        102 => {
            let tl = node_get(1, a, 0)[3];
            let ge = pg_try(57, &[b, tl, 0, 0])?[0];
            out[0] = copy_object(ungroup_expr_impl(a, ge)?)?;
            out[1] = node_get(29, b, 0)[0];
        }
        103 => {
            let s0 = node_get(26, a, 0);
            let s1 = node_get(26, a, 1);
            out = [s0[3], s1[0], s1[1], list_len(s0[3]) as u64];
        }
        105 => {
            let q0 = node_get(1, a, 0);
            let gsets = node_get(1, a, 1)[1];
            let mut ok = true;
            if gsets != 0 {
                let exp = pg_try(57, &[gsets, (q0[0] >> 20) & 1, (-1i64) as u64, 6])?[0];
                for set in list_to_vec(exp)? {
                    if !list_member_int(set, b as i32)? {
                        ok = false;
                    }
                }
            }
            out[0] = u64::from(ok);
        }
        107 => {
            let a1 = node_get(20, a, 1);
            out[0] = list_len(a1[0]) as u64;
            out[1] = list_len(a1[1]) as u64;
        }
        110 => out[0] = u64::from(has_cte_ref_walk(a)?),
        111 => {
            let ct = node_get(30, a, 0);
            let mat = ct[2] & 0xFF;
            let rec = ((ct[2] >> 8) & 1) != 0;
            let rc = ct[3] as i64 as i32;
            out[0] = u64::from(!rec && rc == 1 && mat != 1 && tag_of(ct[1]) == TAG_QUERY);
            out[1] = ct[1];
        }
        112 => {
            let cp = copy_object(a)?;
            let argt = if c == 1 {
                ANYOID
            } else {
                list_nth_oid(node_get(20, a, 1)[0], 0)?
            };
            let fnm = if c == 0 {
                b"sum\0".as_slice()
            } else {
                b"count\0".as_slice()
            };
            let fnoid = pg_try(77, &[p2u(fnm.as_ptr()), u64::from(argt)])?[0] as u32;
            let rett = pg_try(69, &[u64::from(fnoid)])?[2] as u32;
            node_set(18, cp, 3, u64::from(fnoid), u64::from(rett));
            node_set(18, cp, 5, 0, node_get(20, cp, 0)[1] >> 32);
            out[0] = cp;
        }
        113 => {
            let cp = copy_object(a)?;
            let a0 = node_get(20, a, 0);
            let ag_type = (a0[0] >> 32) as u32;
            let ag_coll = a0[1] as u32;
            if c == 0 {
                let te = list_nth(node_get(20, cp, 0)[2], 0)?;
                node_set(22, te, 0, b, 0);
            } else {
                let att = if c > 0 { c } else { -c } as i16;
                let v = make_var(b as u32, att, ag_type, -1, ag_coll, 0)?;
                node_set(18, cp, 1, make_arg_list(v)?, 0);
                node_set(18, cp, 0, 0, 0);
                node_set(18, cp, 6, u64::MAX, 0);
                node_set(18, cp, 4, node_get(20, cp, 1)[0], 0);
                if c > 0 {
                    let fnoid =
                        pg_try(77, &[p2u(b"sum\0".as_ptr()), u64::from(ag_type)])?[0] as u32;
                    let rett = pg_try(69, &[u64::from(fnoid)])?[2] as u32;
                    node_set(18, cp, 3, u64::from(fnoid), u64::from(rett));
                    node_set(18, cp, 4, list_make1_oid(ag_type)?, 0);
                    node_set(18, cp, 5, 0, 0);
                }
            }
            out[0] = cp;
            out[1] = u64::from(is_pg_count_agg_impl(a)?);
        }
        114 => {
            let keys = list_to_vec(in_u64[0])?;
            let aggs = list_to_vec(in_u64[1])?;
            let combs = list_to_vec(in_u64[2])?;
            let mut ok = true;
            let q0 = node_get(1, a, 0);
            let q1 = node_get(1, a, 1);
            out[1] = to_comb_mut(q0[3], b as u32, &keys, &aggs, &combs, &mut ok)?;
            out[2] = to_comb_mut(q1[2], b as u32, &keys, &aggs, &combs, &mut ok)?;
            let gep = group_exprs_ptr(a)?;
            if gep != 0 {
                // SAFETY: `gep` points to `rte->groupexprs`.
                let ge = unsafe { *u2p::<u64>(gep) };
                out[3] = to_comb_mut(ge, b as u32, &keys, &aggs, &combs, &mut ok)?;
            }
            out[0] = u64::from(ok);
        }
        115 => {
            let rte = rt_fetch(c as u32, node_get(1, a, 0)[1])?;
            let ct = node_get(30, b, 0);
            let s = copy_object(ct[1])?;
            let (_, arms) = collect_plain_arms(s)?;
            node_set(17, b, 1, ((ct[3] as i64) - 1) as u64, 0);
            node_set(15, rte, 0, 2, 0);
            node_set(15, rte, 1, s, 0);
            node_set(15, rte, 3, 0, 0);
            node_set(15, rte, 4, 0, 0);
            out[0] = s;
            out[1] = arms;
        }
        116 => {
            let (mut ct, mut ctm, mut cc) = (0u64, 0u64, 0u64);
            for col in list_to_vec(b)? {
                let (et, etm, ec) = expr_type_mod_coll(col)?;
                ct = lappend_oid(ct, et)?;
                ctm = lappend_int(ctm, etm)?;
                cc = lappend_oid(cc, ec)?;
            }
            node_set(22, a, 10, ct, ctm);
            node_set(22, a, 11, cc, 0);
        }
        117 => {
            let (rti, arms, keys, de) = (in_u64[0] as u32, in_u64[1], in_u64[2], in_u64[3]);
            let q1 = node_get(1, a, 1);
            let q2 = node_get(1, a, 2);
            let clauses = if c != 0 { q2[0] } else { q1[0] };
            let lm = node_get(25, list_nth(arms, 0)?, 0)[0] as u32;
            let (mut stl, mut names) = (0u64, 0u64);
            let klen = list_len(keys);
            let nk = klen + i32::from(de != 0);
            for (i, col) in list_to_vec(in_u64[5])?.into_iter().enumerate() {
                let rn = (i + 1) as i16;
                let ch = if (i as i32) < klen {
                    'k'
                } else if (i as i32) < nk {
                    'd'
                } else {
                    'a'
                };
                let s = format!("{ch}{rn}");
                let (et, etm, ec) = expr_type_mod_coll(col)?;
                let v = make_var(lm, rn, et, etm, ec, 0)?;
                stl = lappend(
                    stl,
                    make_tlist_entry(v, rn, pstrdup_bytes(s.as_bytes())?, false)?,
                )?;
                names = lappend(names, make_string_node(s.as_bytes())?)?;
            }
            node_set(1, b, 2, stl, 0);
            let srt = node_get(1, b, 0)[1];
            let key_vec = list_to_vec(keys)?;
            let cl_vec = list_to_vec(clauses)?;
            let pt_vec = list_to_vec(in_u64[4])?;
            let q_qual = node_get(24, node_get(1, a, 0)[2], 0)[1];
            for rf in list_to_vec(arms)? {
                let arm = rt_fetch(node_get(25, rf, 0)[0] as u32, srt)?;
                let orig_sub = node_get(2, arm, 1)[0];
                let mut acols = 0u64;
                for te in list_to_vec(node_get(1, orig_sub, 0)[3])? {
                    let t = node_get(28, te, 0);
                    if (t[2] >> 32) == 0 {
                        acols = lappend(acols, t[0])?;
                    }
                }
                let aq = copy_object(orig_sub)?;
                let (mut atl, mut agc) = (0u64, 0u64);
                let mut rn = 0i16;
                for (ki, &key) in key_vec.iter().enumerate() {
                    rn += 1;
                    let nm = pstrdup_bytes(format!("k{rn}").as_bytes())?;
                    let te = make_tlist_entry(to_arm_mut(key, rti, acols)?, rn, nm, false)?;
                    node_set(22, te, 1, i64::from(rn) as u64, rn as u64);
                    let g = copy_object(cl_vec[ki])?;
                    let g0 = node_get(29, g, 0);
                    node_set(22, g, 13, rn as u64, (g0[1] & 0xFFFF_FFFF) | (g0[2] << 32));
                    atl = lappend(atl, te)?;
                    agc = lappend(agc, g)?;
                }
                if de != 0 {
                    rn += 1;
                    let dex = to_arm_mut(de, rti, acols)?;
                    let nm = pstrdup_bytes(format!("d{rn}").as_bytes())?;
                    let te = make_tlist_entry(dex, rn, nm, false)?;
                    node_set(22, te, 1, i64::from(rn) as u64, rn as u64);
                    let g = crate::plan::host::pg::make_or_copy(7, core::ptr::null_mut())? as u64;
                    let ops = pg_try(59, &[u64::from(expr_type_mod_coll(dex)?.0), 1, 1])?;
                    node_set(
                        22,
                        g,
                        13,
                        rn as u64,
                        (ops[1] & 0xFFFF_FFFF) | (ops[0] << 32),
                    );
                    node_set(22, g, 14, ops[2], 0);
                    atl = lappend(atl, te)?;
                    agc = lappend(agc, g)?;
                }
                for &pt in &pt_vec {
                    rn += 1;
                    let nm = pstrdup_bytes(format!("a{rn}").as_bytes())?;
                    atl = lappend(
                        atl,
                        make_tlist_entry(to_arm_mut(pt, rti, acols)?, rn, nm, false)?,
                    )?;
                }
                node_set(1, aq, 2, atl, 0);
                node_set(1, aq, 7, agc, 0);
                if q_qual != 0 {
                    let aq_q = node_get(24, node_get(1, aq, 0)[2], 0)[1];
                    node_set(
                        1,
                        aq,
                        0,
                        make_and_qual(aq_q, to_arm_mut(q_qual, rti, acols)?)?,
                        0,
                    );
                }
                node_set(1, aq, 5, 1, 1);
                node_set(15, arm, 1, aq, 0);
                node_set(15, arm, 9, list_copy(names)?, 0);
            }
            let qrte = rt_fetch(rti, node_get(1, a, 0)[1])?;
            node_set(15, qrte, 9, names, 0);
            node_set(1, a, 2, in_u64[6], 0);
            node_set(1, a, 1, in_u64[7], 0);
            node_set(1, a, 0, 0, 0);
            let gep = group_exprs_ptr(a)?;
            if gep != 0 {
                // SAFETY: writable `rte->groupexprs`.
                unsafe { *u2p::<u64>(gep) = in_u64[8] };
            }
            if c != 0 {
                node_set(1, a, 7, copy_object(q2[0])?, 0);
                node_set(1, a, 8, 0, 0);
                node_set(1, a, 5, 1, 1);
            }
        }
        _ => {}
    }
    Ok(out)
}

pub unsafe fn sift_agg_cte_drop_restated_at(
    sl: *mut c_void,
    ctes: *mut c_void,
    level: c_int,
) -> bool {
    // SAFETY: zero live Drop locals across `run_pg`.
    unsafe {
        run_pg(false, || {
            let host = PtRestHost::new(&|_, _, _, _, _, _, _| Ok([0; 4]));
            let mut out = [0u64; 2];
            run_plan_tail_entry(
                4,
                &host,
                &[p2u(sl), p2u(ctes), i64::from(level) as u64],
                &mut out,
            )?;
            Ok(out[0] != 0)
        })
    }
}

pub unsafe extern "C" fn sift_agg_cte_drop_restated(sl: *mut c_void, ctes: *mut c_void) -> bool {
    // SAFETY: delegates to `sift_agg_cte_drop_restated_at`.
    unsafe { sift_agg_cte_drop_restated_at(sl, ctes, 2) }
}

pub unsafe extern "C" fn sift_agg_cte_lineage_rewrite(q: *mut c_void) -> bool {
    // SAFETY: zero live Drop locals across `run_pg`.
    unsafe {
        run_pg(false, || {
            let host = PtRestHost::new(&|_, _, _, _, _, _, _| Ok([0; 4]));
            let mut out = [0u64; 2];
            run_plan_tail_entry(5, &host, &[p2u(q)], &mut out)?;
            Ok(out[0] != 0)
        })
    }
}

pub unsafe extern "C" fn sift_agg_union_partials(q: *mut c_void) -> bool {
    if q.is_null() || (node_get(1, p2u(q), 0)[0] & 1) == 0 {
        return false;
    }
    // SAFETY: zero live Drop locals across `run_pg`.
    unsafe {
        run_pg(false, || {
            PlanRestHost::run_query_entry(1, &up_ext_dispatch, p2u(q))
        })
    }
}
