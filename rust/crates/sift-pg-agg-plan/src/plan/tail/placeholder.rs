#![cfg(feature = "host-pg")]
use crate::plan::abi::rewrite::{
    ANYOID, REWRITE_TAG_AGGREF as TAG_AGGREF, REWRITE_TAG_QUERY as TAG_QUERY,
    REWRITE_TAG_RTE as TAG_RTE, REWRITE_TAG_VAR as TAG_VAR,
};
use crate::plan::bridge::ast_helpers::{
    collect_union_arms_impl, group_exprs_ptr, is_pg_count_agg_impl, query_is_simple_arm_impl,
    tree_any, ungroup_expr_impl,
};
use crate::plan::bridge::pg::{
    copy_object, expr_kids, expr_replace_kids, expr_type_mod_coll, lappend, lappend_int,
    lappend_oid, list_copy, list_len, list_make1_oid, list_member_int, list_nth, list_nth_oid,
    list_to_vec, make_and_qual, make_arg_list, make_string_node, make_tlist_entry, make_var,
    pg_equal, pstrdup_bytes, rt_fetch, run_pg, tag_of,
};
use crate::plan::bridge::pt::{PlanRestHost, PtRestHost};
use crate::plan::bridge::rewrite::p2u;
use crate::plan::host::client::read;
use crate::plan::host::rewrite as nodes;
use crate::plan::host::rewrite::set;
use crate::plan::host::rewrite::throwing::pg_try;
use core::ffi::{c_int, c_void};
use sift_cost::plan_tail::run_plan_tail_entry;
use sift_host::SiftError;
fn has_cte_ref_walk(n: u64) -> Result<bool, SiftError> {
    tree_any(n, 0x10, &|nd, t| {
        t == TAG_RTE && (nodes::rte(nd)[0] & 0xFF) == 6
    })
}
fn to_arm_mut(n: u64, rti: u32, cols: u64) -> Result<u64, SiftError> {
    if n == 0 {
        return Ok(0);
    }
    if tag_of(n) == TAG_VAR {
        let v0 = nodes::var(n);
        if (v0[2] as u32) == 0 && (v0[0] as u32) == rti {
            return copy_object(list_nth(cols, (v0[1] as i64 as i32) - 1)?);
        }
    }
    let kids = expr_kids(n, true)?;
    let mut nkids = sift_host::StackVec::<u64, 16>::with_capacity(kids.len());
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
        let v0 = nodes::var(n);
        if (v0[2] as u32) == 0 && (v0[0] as u32) == rti {
            *ok = false;
        }
    }
    let kids = expr_kids(n, true)?;
    let mut nkids = sift_host::StackVec::<u64, 16>::with_capacity(kids.len());
    for k in kids {
        nkids.push(to_comb_mut(k, rti, keys, aggs, combs, ok)?);
    }
    expr_replace_kids(n, &nkids)
}
fn collect_plain_arms(s: u64) -> Result<(bool, u64), SiftError> {
    let mut refs = 0u64;
    if !collect_union_arms_impl(
        s,
        read::query_set_operations(s),
        true,
        true,
        0,
        0,
        0,
        &mut refs,
    )? {
        return Ok((false, 0));
    }
    let rt = read::query_rtable(s);
    for r in list_to_vec(refs)? {
        let sub = nodes::rte_source(rt_fetch(read::range_index(r) as u32, rt)?)[0];
        if !query_is_simple_arm_impl(sub, false, true) {
            return Ok((false, 0));
        }
    }
    Ok((true, refs))
}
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
            let q0 = nodes::query(a);
            let q1 = nodes::grouping(a);
            let q2 = nodes::ordering(a);
            out = [(q0[0] >> 5) & 1, q2[0], q1[0], q1[1]];
        }
        101 => {
            let (ok, arms) = collect_plain_arms(a)?;
            out[0] = u64::from(ok);
            out[1] = arms;
        }
        102 => {
            let tl = read::query_target_list(a);
            let ge = pg_try(57, &[b, tl, 0, 0])?[0];
            out[0] = copy_object(ungroup_expr_impl(a, ge)?)?;
            out[1] = nodes::sort_group(b)[0];
        }
        103 => {
            let s0 = nodes::set_operation(a);
            let s1 = nodes::set_columns(a);
            out = [s0[3], s1[0], s1[1], list_len(s0[3]) as u64];
        }
        105 => {
            let q0 = nodes::query(a);
            let gsets = read::query_grouping_sets(a);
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
            let a1 = nodes::aggregate_options(a);
            out[0] = list_len(a1[0]) as u64;
            out[1] = list_len(a1[1]) as u64;
        }
        110 => out[0] = u64::from(has_cte_ref_walk(a)?),
        111 => {
            let ct = nodes::cte(a);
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
                list_nth_oid(nodes::aggregate_options(a)[0], 0)?
            };
            let fnm = if c == 0 {
                b"sum\0".as_slice()
            } else {
                b"count\0".as_slice()
            };
            let fnoid = pg_try(77, &[p2u(fnm.as_ptr()), u64::from(argt)])?[0] as u32;
            let rett = pg_try(69, &[u64::from(fnoid)])?[2] as u32;
            set::agg_function(cp, u64::from(fnoid), u64::from(rett));
            set::agg_collations(cp, 0, nodes::aggregate(cp)[1] >> 32);
            out[0] = cp;
        }
        113 => {
            let cp = copy_object(a)?;
            let a0 = nodes::aggregate(a);
            let ag_type = (a0[0] >> 32) as u32;
            let ag_coll = a0[1] as u32;
            if c == 0 {
                let te = list_nth(read::agg_args(cp), 0)?;
                set::target_expr(te, b);
            } else {
                let att = if c > 0 { c } else { -c } as i16;
                let v = make_var(b as u32, att, ag_type, -1, ag_coll, 0)?;
                set::agg_args(cp, make_arg_list(v)?);
                set::agg_filter(cp, 0);
                set::agg_transition(cp, u64::MAX, 0);
                set::agg_types(cp, nodes::aggregate_options(cp)[0], 0);
                if c > 0 {
                    let fnoid =
                        pg_try(77, &[p2u(b"sum\0".as_ptr()), u64::from(ag_type)])?[0] as u32;
                    let rett = pg_try(69, &[u64::from(fnoid)])?[2] as u32;
                    set::agg_function(cp, u64::from(fnoid), u64::from(rett));
                    set::agg_types(cp, list_make1_oid(ag_type)?, 0);
                    set::agg_collations(cp, 0, 0);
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
            let q0 = nodes::query(a);
            let q1 = nodes::grouping(a);
            out[1] = to_comb_mut(q0[3], b as u32, &keys, &aggs, &combs, &mut ok)?;
            out[2] = to_comb_mut(q1[2], b as u32, &keys, &aggs, &combs, &mut ok)?;
            let gep = unsafe { group_exprs_ptr(a as *const sift_pg_sys::Query) };
            if !gep.is_null() {
                let ge = unsafe { *gep as u64 };
                out[3] = to_comb_mut(ge, b as u32, &keys, &aggs, &combs, &mut ok)?;
            }
            out[0] = u64::from(ok);
        }
        115 => {
            let rte = rt_fetch(c as u32, read::query_rtable(a))?;
            let ct = nodes::cte(b);
            let s = copy_object(ct[1])?;
            let (_, arms) = collect_plain_arms(s)?;
            set::cte_refs(b, ((ct[3] as i64) - 1) as u64);
            set::rte_kind(rte, 2);
            set::subquery(rte, s);
            set::cte_name(rte, 0);
            set::cte_reference(rte, 0, 0);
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
            set::set_types(a, ct, ctm);
            set::set_collations(a, cc);
        }
        117 => {
            let (rti, arms, keys, de) = (in_u64[0] as u32, in_u64[1], in_u64[2], in_u64[3]);
            let q1 = nodes::grouping(a);
            let q2 = nodes::ordering(a);
            let clauses = if c != 0 { q2[0] } else { q1[0] };
            let lm = read::range_index(list_nth(arms, 0)?) as u32;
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
            set::target_list(b, stl);
            let srt = read::query_rtable(b);
            let key_vec = list_to_vec(keys)?;
            let cl_vec = list_to_vec(clauses)?;
            let pt_vec = list_to_vec(in_u64[4])?;
            let q_qual = read::from_quals(read::query_jointree(a));
            for rf in list_to_vec(arms)? {
                let arm = rt_fetch(read::range_index(rf) as u32, srt)?;
                let orig_sub = nodes::rte_source(arm)[0];
                let mut acols = 0u64;
                for te in list_to_vec(read::query_target_list(orig_sub))? {
                    let t = nodes::target_entry(te);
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
                    set::target_position(te, i64::from(rn) as u64, rn as u64);
                    let g = copy_object(cl_vec[ki])?;
                    let g0 = nodes::sort_group(g);
                    set::sort_operators(g, rn as u64, (g0[1] & 0xFFFF_FFFF) | (g0[2] << 32));
                    atl = lappend(atl, te)?;
                    agc = lappend(agc, g)?;
                }
                if de != 0 {
                    rn += 1;
                    let dex = to_arm_mut(de, rti, acols)?;
                    let nm = pstrdup_bytes(format!("d{rn}").as_bytes())?;
                    let te = make_tlist_entry(dex, rn, nm, false)?;
                    set::target_position(te, i64::from(rn) as u64, rn as u64);
                    let g = crate::plan::host::pg::make_or_copy(7, core::ptr::null_mut())? as u64;
                    let ops = pg_try(59, &[u64::from(expr_type_mod_coll(dex)?.0), 1, 1])?;
                    set::sort_operators(g, rn as u64, (ops[1] & 0xFFFF_FFFF) | (ops[0] << 32));
                    set::hashable(g, ops[2]);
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
                set::target_list(aq, atl);
                set::group_clause(aq, agc);
                if q_qual != 0 {
                    let aq_q = read::from_quals(read::query_jointree(aq));
                    set::query_quals(aq, make_and_qual(aq_q, to_arm_mut(q_qual, rti, acols)?)?);
                }
                set::has_aggs(aq, 1);
                set::subquery(arm, aq);
                set::alias_columns(arm, list_copy(names)?, 0);
            }
            let qrte = rt_fetch(rti, read::query_rtable(a))?;
            set::alias_columns(qrte, names, 0);
            set::target_list(a, in_u64[6]);
            set::having(a, in_u64[7]);
            set::query_quals(a, 0);
            let gep = unsafe { group_exprs_ptr(a as *const sift_pg_sys::Query) };
            if !gep.is_null() {
                unsafe { *gep = in_u64[8] as *mut sift_pg_sys::List };
            }
            if c != 0 {
                set::group_clause(a, copy_object(q2[0])?);
                set::distinct_clause(a, 0);
                set::has_aggs(a, 1);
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
    unsafe { sift_agg_cte_drop_restated_at(sl, ctes, 2) }
}
pub unsafe extern "C" fn sift_agg_cte_lineage_rewrite(q: *mut c_void) -> bool {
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
    if q.is_null() || (nodes::query(p2u(q))[0] & 1) == 0 {
        return false;
    }
    unsafe {
        run_pg(false, || {
            PlanRestHost::run_query_entry(1, &up_ext_dispatch, p2u(q))
        })
    }
}
