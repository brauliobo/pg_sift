#![cfg(feature = "host-pg")]
use crate::ile::unique_key::sift_agg_unique_key_under;
use crate::plan::abi::rewrite::{
    CSiftAggKey, RELKIND_PARTITIONED_TABLE, RELKIND_RELATION, REWRITE_TAG_AGGREF as TAG_AGGREF,
    REWRITE_TAG_QUERY as TAG_QUERY, REWRITE_TAG_VAR as TAG_VAR, TAG_OPER_EXPR, TYPECACHE_EQ_OPR,
};
use crate::plan::bridge::ast_helpers::{add_sort_clause_impl, group_exprs_ptr, ungroup_expr_impl};
use crate::plan::bridge::pg::{
    bms_free, bms_is_member, copy_object, cstr_eq, expr_kids, expr_replace_kids,
    expr_type_mod_coll, lappend, lappend_int, list_concat, list_copy, list_copy_head, list_free,
    list_len, list_make1, list_make1_oid, list_member, list_nth, list_nth_oid, list_to_vec,
    make_ands_explicit, make_ands_implicit, make_arg_list, make_null_const, make_tlist_entry,
    pg_equal, pstrdup_bytes, rt_fetch, run_pg, tag_of, tlist_add, vec_to_list,
};
use crate::plan::bridge::pt::PlanRestHost;
use crate::plan::bridge::rewrite::{p2u, u2p};
use crate::plan::consts::PG_CATALOG_NAMESPACE;
use crate::plan::cte::exports::sift_cte_cols_read;
use crate::plan::host::client::read;
use crate::plan::host::invoke;
use crate::plan::host::rewrite as nodes;
use crate::plan::host::rewrite::set;
use crate::plan::host::rewrite::throwing::pg_try;
use crate::plan::tail::key_push_filter::key_sublink_impl;
use core::ffi::{c_char, c_void};
use sift_abi::pg::NUMERICOID;
use sift_host::SiftError;
fn pullable_sub(s: u64) -> Result<bool, SiftError> {
    if s == 0 {
        return Ok(false);
    }
    let f = nodes::query(s)[0];
    let b = |bit: u32| ((f >> bit) & 1) != 0;
    Ok(b(0)
        && !b(1)
        && !b(9)
        && !b(10)
        && !b(11)
        && !b(3)
        && !b(4)
        && !b(12)
        && !b(14)
        && !b(15)
        && !b(8)
        && !b(17)
        && !b(6)
        && pg_try(55, &[s, 0, 0])?[0] == 0)
}
fn deep_mutator(n: u64, levels: &mut Vec<u64>, unsafe_flag: &mut bool) -> Result<u64, SiftError> {
    let _ = pg_try(96, &[])?;
    if n == 0 || tag_of(n) == TAG_QUERY {
        return Ok(n);
    }
    if tag_of(n) == TAG_VAR {
        let v0 = nodes::var(n);
        let lvl = v0[2] as u32 as usize;
        if lvl < levels.len() {
            let outer_idx = levels.len() - 1 - lvl;
            let outer_q = levels[outer_idx];
            let rte = rt_fetch(v0[0] as u32, read::query_rtable(outer_q))?;
            let r0 = nodes::rte(rte);
            let rk = r0[0] & 0xFF;
            let mut body = 0u64;
            let mut new_levels: Vec<u64> = levels[..=outer_idx].to_vec();
            if rk == 2 {
                let sq = nodes::rte_source(rte)[0];
                if pullable_sub(sq)? {
                    body = sq;
                }
            } else if rk == 6 && ((r0[0] >> 19) & 1) == 0 && (r0[2] as usize) < new_levels.len() {
                let cut = new_levels.len() - r0[2] as usize;
                new_levels.truncate(cut);
                let top_q = *new_levels.last().unwrap();
                let cname = nodes::rte_source(rte)[1];
                for cte in list_to_vec(read::query_cte_list(top_q))? {
                    let ct = nodes::cte(cte);
                    let mat = ct[2] & 0xFF;
                    let rec = ((ct[2] >> 8) & 1) != 0;
                    let rc = ct[3] as i64 as i32;
                    if cstr_eq(ct[0], cname)
                        && !rec
                        && (mat == 2 || (rc == 1 && mat != 1))
                        && pullable_sub(ct[1])?
                    {
                        body = ct[1];
                        break;
                    }
                }
            }
            if rk == 3 || body != 0 {
                let att = v0[1] as i64 as i16;
                let te = if body != 0 && att > 0 {
                    pg_try(
                        57,
                        &[read::query_target_list(body), i64::from(att) as u64, 0, 3],
                    )?[0]
                } else {
                    0
                };
                if att <= 0 || (body != 0 && te == 0) {
                    *unsafe_flag = true;
                    return Ok(n);
                }
                let e = if body != 0 {
                    read::tle_expr(te)
                } else {
                    list_nth(nodes::rte_join(rte)[0], i32::from(att) - 1)?
                };
                if body != 0 {
                    new_levels.push(body);
                }
                return deep_mutator(e, &mut new_levels, unsafe_flag);
            }
        }
    }
    let kids = expr_kids(n, true)?;
    let mut nkids = sift_host::StackVec::<u64, 16>::with_capacity(kids.len());
    for k in kids {
        nkids.push(deep_mutator(k, levels, unsafe_flag)?);
    }
    expr_replace_kids(n, &nkids)
}
fn lp_walk(
    n: u64,
    rti: u32,
    jrti: u32,
    mode: i32,
    from: u64,
    aggs: &mut u64,
) -> Result<bool, SiftError> {
    if n == 0 {
        return Ok(false);
    }
    let _ = pg_try(96, &[])?;
    if crate::plan::host::rewrite::throwing::is_const_list(n) {
        return Ok(false);
    }
    let t = tag_of(n);
    if mode == 3 {
        if t == TAG_AGGREF {
            *aggs = lappend(*aggs, n)?;
            return Ok(false);
        }
        if list_member(from, n)? {
            return Ok(false);
        }
        if t == TAG_VAR {
            let v0 = nodes::var(n);
            if (v0[2] as u32) == 0 && ((v0[0] as u32) == rti || (v0[0] as u32) == jrti) {
                return Ok(true);
            }
        }
        for k in expr_kids(n, false)? {
            if lp_walk(k, rti, jrti, mode, from, aggs)? {
                return Ok(true);
            }
        }
        return Ok(false);
    }
    if t == TAG_VAR {
        let v0 = nodes::var(n);
        return Ok(match mode {
            2 => (v0[2] as u32) != 0,
            1 => (v0[2] as u32) == 0 && (v0[0] as u32) == rti,
            _ => (v0[2] as u32) == 0 && (v0[0] as u32) == rti && (v0[1] as i64 as i16) <= 0,
        });
    }
    for k in expr_kids(n, false)? {
        if lp_walk(k, rti, jrti, mode, from, aggs)? {
            return Ok(true);
        }
    }
    Ok(false)
}
fn lp_mut(
    n: u64,
    rti: u32,
    mode: i32,
    from: &[u64],
    to: &[u64],
    sub: u64,
) -> Result<u64, SiftError> {
    if n == 0 {
        return Ok(0);
    }
    let t = tag_of(n);
    if mode == 0 && t == TAG_VAR {
        let v0 = nodes::var(n);
        if (v0[2] as u32) == 0 && (v0[0] as u32) == rti {
            let te = pg_try(57, &[read::query_target_list(sub), v0[1], 0, 3])?[0];
            return copy_object(read::tle_expr(te));
        }
    }
    if mode == 1 && t == TAG_VAR {
        let v0 = nodes::var(n);
        let v1 = nodes::var_source(n);
        if (v0[2] as u32) == 0 && (v0[0] as u32) == rti {
            return make_null_const((v0[2] >> 32) as u32, v1[0] as i64 as i32, v0[3] as u32);
        }
    }
    if mode == 2 {
        if t == TAG_AGGREF {
            return Ok(n);
        }
        for (i, &k) in from.iter().enumerate() {
            if pg_equal(n, k)? {
                return copy_object(to[i]);
            }
        }
    }
    if mode == 3 && t == TAG_AGGREF {
        for (i, &k) in from.iter().enumerate() {
            if k == n || pg_equal(k, n)? {
                return copy_object(to[i]);
            }
        }
    }
    let kids = expr_kids(n, true)?;
    let mut nkids = sift_host::StackVec::<u64, 16>::with_capacity(kids.len());
    for k in kids {
        nkids.push(lp_mut(k, rti, mode, from, to, sub)?);
    }
    expr_replace_kids(n, &nkids)
}
fn lp_ext_dispatch(
    op: u32,
    a: u64,
    b: u64,
    c: i32,
    in_u64: &[u64],
    _in_i32: &[i32],
    io_u8: &mut [u8],
) -> Result<[u64; 4], SiftError> {
    let mut out = [0u64; 4];
    match op {
        300 => out[0] = read::query_group_clause(a),
        301 => {
            let ge = pg_try(57, &[b, read::query_target_list(a), 0, 0])?[0];
            out[0] = ungroup_expr_impl(a, ge)?;
        }
        302 => {
            out[0] = nodes::rte_alias(rt_fetch(b as u32, read::query_rtable(a))?)[0] & 0xFFFF_FFFF
        }
        303 => {
            let inputs = crate::plan::host::pg::make_or_copy(1, b as *mut _)? as u64;
            set::target_list(inputs, 0);
            let mut all = false;
            let read = invoke::call!(
                sift_cte_cols_read,
                ptr_ptr_u32_bool_ptr_ptr,
                a,
                c as u32 as u64,
                1,
                0,
                p2u(&raw mut all)
            )?;
            let mut kept = 0u64;
            let parents = list_make1(a)?;
            for te in list_to_vec(read::query_target_list(b))? {
                let t = nodes::target_entry(te);
                let rn = t[1] as i64 as i32;
                let kept_col = all || (read != 0 && bms_is_member(rn, read)?);
                if (t[2] >> 32) != 0 || kept_col || pg_try(55, &[t[0], 5, 0])?[0] != 0 {
                    kept = lappend(kept, te)?;
                }
            }
            let r1 =
                crate::ile::safety_pred::query_qual_may_raise_impl(a as *mut _, inputs as *mut _)?;
            let r2 = crate::ile::safety_pred::cte_body_expr_may_raise_stack_impl(
                parents as *mut _,
                b as *mut _,
                kept as *mut _,
                core::ptr::null_mut(),
                true,
            )?;
            list_free(parents)?;
            list_free(kept)?;
            bms_free(read)?;
            out[0] = u64::from(r1 || r2);
        }
        304 => {
            let mut dummy = 0u64;
            out[0] = u64::from(lp_walk(a, b as u32, 0, c, 0, &mut dummy)?);
        }
        305 => {
            let mut levels = vec![a];
            let mut unsf = false;
            let e = deep_mutator(b, &mut levels, &mut unsf)?;
            out[0] = if unsf { 0 } else { e };
        }
        306 => {
            if tag_of(a) == TAG_OPER_EXPR {
                let e = nodes::operator(a);
                if list_len(e[3]) == 2 {
                    let va = list_nth(e[3], 0)?;
                    let vb = list_nth(e[3], 1)?;
                    if tag_of(va) == TAG_VAR && tag_of(vb) == TAG_VAR {
                        let (rv, lv) = if read::var_no(va) == b {
                            (va, vb)
                        } else {
                            (vb, va)
                        };
                        let r0 = nodes::var(rv);
                        let l0 = nodes::var(lv);
                        let icoll = (e[2] >> 32) as u32;
                        if r0[0] == b
                            && l0[0] != b
                            && l0[0] != c as u32 as u64
                            && (r0[2] as u32) == 0
                            && (l0[2] as u32) == 0
                            && (r0[1] as i64 as i16) > 0
                            && (l0[1] as i64 as i16) > 0
                            && (r0[2] >> 32) == (l0[2] >> 32)
                            && icoll == r0[3] as u32
                            && icoll == l0[3] as u32
                            && pg_try(83, &[r0[2] >> 32, TYPECACHE_EQ_OPR as u64, 1])?[0] == e[0]
                        {
                            out = [1, rv, lv, 0];
                        }
                    }
                }
            }
        }
        307 => {
            let from = vec_to_list(in_u64)?;
            let mut aggs = 0u64;
            let q0 = nodes::query(a);
            let q1 = nodes::grouping(a);
            let jt_q = read::from_quals(q0[2]);
            let ug_tl = ungroup_expr_impl(a, q0[3])?;
            let ug_h = ungroup_expr_impl(a, q1[2])?;
            if !lp_walk(jt_q, b as u32, c as u32, 3, from, &mut aggs)?
                && !lp_walk(ug_tl, b as u32, c as u32, 3, from, &mut aggs)?
                && !lp_walk(ug_h, b as u32, c as u32, 3, from, &mut aggs)?
            {
                out[0] = 1;
                out[1] = aggs;
            }
        }
        308 => {
            let a0 = nodes::aggregate(a);
            let a1 = nodes::aggregate_options(a);
            let fnoid = a0[0] as u32;
            let fi = pg_try(69, &[u64::from(fnoid)])?;
            let t = if a1[0] != 0 {
                list_nth_oid(a1[0], 0)?
            } else {
                0
            };
            let ok = fi[0] != 0
                && (a1[3] as u16) == 0
                && ((a1[3] >> 16) & 1) == 0
                && a1[2] == 0
                && ((a1[3] >> 26) & 1) == 0
                && fi[1] as u32 == PG_CATALOG_NAMESPACE;
            out = [
                u64::from(fnoid) | (u64::from(t) << 32),
                u64::from(ok) | (u64::from(a1[1] != 0) << 1),
                a0[3],
                a0[2],
            ];
            if fi[0] != 0 && io_u8.len() > 1 {
                let bs = unsafe { core::ffi::CStr::from_ptr(u2p::<c_char>(fi[0])) }.to_bytes();
                let nl = bs.len().min(io_u8.len() - 1).min(255);
                io_u8[0] = nl as u8;
                io_u8[1..1 + nl].copy_from_slice(&bs[..nl]);
            }
        }
        309 => out[0] = u64::from(((nodes::rte(a)[0] >> 20) & 1) == 0),
        310 => {
            if c == 1 {
                let icoll = nodes::operator(a)[2] >> 32;
                let v0 = read::const_value(in_u64[0]);
                let v1 = read::const_value(in_u64[1]);
                out[0] = pg_try(86, &[1, b, icoll, v0, v1])?[0];
            } else {
                let eo = nodes::operator(b);
                let a0 = list_nth(eo[3], 0)?;
                let a1 = list_nth(eo[3], 1)?;
                let lv = if read::var_no(a0) == c as u32 as u64 {
                    a1
                } else {
                    a0
                };
                let lno = read::var_no(lv) as u32;
                let lrte = rt_fetch(lno, read::query_rtable(a))?;
                let r0 = nodes::rte(lrte);
                let rk = ((r0[0] >> 8) & 0xFF) as u8;
                let inh = ((r0[0] >> 16) & 1) != 0;
                let has_sub = if rk == RELKIND_RELATION && inh {
                    pg_try(78, &[r0[1], 0, 0, 0, 1])?[3] != 0
                } else {
                    false
                };
                if (rk == RELKIND_RELATION || rk == RELKIND_PARTITIONED_TABLE) && !has_sub {
                    let key = CSiftAggKey {
                        expr: u2p(lv),
                        opno: eo[0] as u32,
                        collid: (eo[2] >> 32) as u32,
                        null_safe: false,
                    };
                    let q_quals = make_ands_implicit(read::from_quals(read::query_jointree(a)))?;
                    let all_q = list_concat(list_copy(in_u64[0])?, q_quals)?;
                    out[0] = invoke::call!(
                        sift_agg_unique_key_under,
                        bool_u32_u32_int_ptr_ptr,
                        r0[1],
                        u64::from(lno),
                        1,
                        p2u(&raw const key),
                        all_q
                    )?;
                }
            }
        }
        311 => {
            let ct = nodes::cte(a);
            let mat = ct[2] & 0xFF;
            let rec = ((ct[2] >> 8) & 1) != 0;
            let rc = ct[3] as i64 as i32;
            out = [u64::from(!rec && rc == 1 && mat != 1), ct[1], 0, 0];
        }
        312 => match c {
            2 => {
                let ag = crate::plan::host::pg::make_or_copy(20, core::ptr::null_mut())? as u64;
                let (et, _, ec) = expr_type_mod_coll(a)?;
                set::agg_function(ag, in_u64[0], in_u64[1]);
                set::agg_collations(ag, u64::from(ec), u64::from(ec));
                set::agg_types(ag, list_make1_oid(et)?, 0);
                set::agg_args(ag, make_arg_list(a)?);
                set::agg_filter(ag, b);
                set::agg_location(ag, 0, (-1i64) as u64);
                set::agg_numbers(ag, (-1i64) as u64, (-1i64) as u64);
                out[0] = ag;
            }
            3 => out[0] = lp_mut(copy_object(a)?, b as u32, 1, &[], &[], 0)?,
            4 => {
                out[0] = crate::plan::bridge::pg::make_named_binop(
                    true, b"/\0", NUMERICOID, NUMERICOID, NUMERICOID, a, b,
                )?;
            }
            5 => {
                let cp = copy_object(a)?;
                set::agg_location(cp, nodes::aggregate_options(cp)[3] & 0xFFFF, (-1i64) as u64);
                out[0] = cp;
            }
            _ => {
                let (join, rti, sub, cte) = (in_u64[0], in_u64[1] as u32, in_u64[2], in_u64[3]);
                let (kvs, pushed, gclauses) = (in_u64[4], in_u64[6], in_u64[9]);
                let gm_from = list_to_vec(in_u64[8])?;
                let gm_to = list_to_vec(in_u64[10])?;
                let am_from = list_to_vec(in_u64[11])?;
                let am_to = list_to_vec(in_u64[12])?;
                let rt = read::query_rtable(a);
                let rte = rt_fetch(rti, rt)?;
                let jrti = (nodes::join(join)[0] >> 32) as u32;
                let jrte = rt_fetch(jrti, rt)?;
                let gep = unsafe { group_exprs_ptr(a as *const sift_pg_sys::Query) };
                if !gep.is_null() {
                    let ge = unsafe { *gep as u64 };
                    let nge = lp_mut(ge, 0, 2, &gm_from, &gm_to, 0)?;
                    unsafe { *gep = nge as *mut sift_pg_sys::List };
                }
                let ntl = lp_mut(
                    lp_mut(read::query_target_list(a), 0, 2, &gm_from, &gm_to, 0)?,
                    0,
                    3,
                    &am_from,
                    &am_to,
                    0,
                )?;
                let nh = lp_mut(
                    lp_mut(read::query_having_qual(a), 0, 2, &gm_from, &gm_to, 0)?,
                    0,
                    3,
                    &am_from,
                    &am_to,
                    0,
                )?;
                set::target_list(a, ntl);
                set::having(a, nh);
                if c != 0 {
                    let tie = list_nth(in_u64[5], 0)?;
                    let eo = nodes::operator(tie);
                    let a0 = list_nth(eo[3], 0)?;
                    let a1 = list_nth(eo[3], 1)?;
                    let lv = if read::var_no(a0) == u64::from(rti) {
                        a1
                    } else {
                        a0
                    };
                    let lno = read::var_no(lv) as u32;
                    let dc = list_concat(
                        list_copy(in_u64[7])?,
                        make_ands_implicit(read::from_quals(read::query_jointree(a)))?,
                    )?;
                    let sl = key_sublink_impl(
                        a,
                        rt_fetch(lno, rt)?,
                        lno,
                        lv,
                        lp_mut(list_nth(kvs, 0)?, rti, 0, &[], &[], sub)?,
                        tie,
                        dc,
                    )?;
                    let sq = read::from_quals(read::query_jointree(sub));
                    set::query_quals(
                        sub,
                        make_ands_explicit(lappend(make_ands_implicit(sq)?, sl)?)?,
                    );
                    set::has_sublinks(sub, 1);
                }
                let mut tl = 0u64;
                let mut resno = 0i16;
                let sub_orig_tl = read::query_target_list(sub);
                for rv in list_to_vec(kvs)? {
                    let att = read::var_attno(rv);
                    let te_orig = pg_try(57, &[sub_orig_tl, att, 0, 3])?[0];
                    resno += 1;
                    let te = tlist_add(
                        &mut tl,
                        copy_object(read::tle_expr(te_orig))?,
                        pstrdup_bytes(format!("k{resno}").as_bytes())?,
                        false,
                    )?;
                    let gc = lappend(
                        read::query_group_clause(sub),
                        add_sort_clause_impl(te, tl, false)?,
                    )?;
                    set::group_clause(sub, gc);
                    set::var_source(rv, read::var_no(rv), i64::from(resno) as u64);
                }
                let gcl_vec = list_to_vec(gclauses)?;
                for (gi, &e) in gm_from.iter().enumerate() {
                    let g = copy_object(gcl_vec[gi])?;
                    resno += 1;
                    let te = make_tlist_entry(
                        lp_mut(e, rti, 0, &[], &[], sub)?,
                        resno,
                        pstrdup_bytes(format!("g{resno}").as_bytes())?,
                        false,
                    )?;
                    tl = lappend(tl, te)?;
                    let sref = pg_try(57, &[te, tl, 0, 2])?[0];
                    let g0 = nodes::sort_group(g);
                    set::sort_operators(g, sref, (g0[1] & 0xFFFF_FFFF) | (g0[2] << 32));
                    let gc = lappend(read::query_group_clause(sub), g)?;
                    set::group_clause(sub, gc);
                }
                for pa in list_to_vec(in_u64[13])? {
                    resno += 1;
                    let te = make_tlist_entry(
                        lp_mut(pa, rti, 0, &[], &[], sub)?,
                        resno,
                        pstrdup_bytes(format!("p{resno}").as_bytes())?,
                        false,
                    )?;
                    tl = lappend(tl, te)?;
                }
                for pc in list_to_vec(pushed)? {
                    let sq = read::from_quals(read::query_jointree(sub));
                    let nq = make_ands_explicit(lappend(
                        make_ands_implicit(sq)?,
                        lp_mut(pc, rti, 0, &[], &[], sub)?,
                    )?)?;
                    set::query_quals(sub, nq);
                }
                set::target_list(sub, tl);
                set::has_aggs(sub, 1);
                let nleft = list_len(nodes::rte_alias(jrte)[1]);
                let mut aliases = list_copy_head(nodes::rte_join(jrte)[0], nleft)?;
                let jnames = list_copy_head(nodes::rte_alias(jrte)[2], nleft)?;
                let (mut names, mut right) = (0u64, 0u64);
                for te in list_to_vec(tl)? {
                    let t = nodes::target_entry(te);
                    names = lappend(names, pg_try(28, &[t[3], 0, 0, 0, 8])?[0])?;
                    right = lappend_int(right, t[1] as i64 as i32)?;
                    aliases = lappend(aliases, pg_try(28, &[u64::from(rti), te, 0, 0, 5])?[0])?;
                }
                if cte != 0 {
                    set::cte_list(
                        a,
                        crate::plan::host::pg::delete_ptr(
                            read::query_cte_list(a) as *mut _,
                            cte as *mut _,
                        )? as u64,
                    );
                    set::rte_kind(rte, 2);
                    set::subquery(rte, sub);
                    set::cte_name(rte, 0);
                    set::column_types(rte, 0, 0);
                    set::column_values(rte, 0, nodes::rte_source(rte)[3]);
                }
                let r_aname = nodes::rte_alias(rte)[3];
                set::eref(rte, pg_try(28, &[r_aname, names, 0, 0, 6])?[0]);
                set::alias_columns(rte, 0, 1);
                set::join_alias_vars(jrte, aliases, right);
                let j_aname = nodes::rte_alias(jrte)[3];
                set::eref(
                    jrte,
                    pg_try(28, &[j_aname, list_concat(jnames, names)?, 0, 0, 6])?[0],
                );
                set::alias_columns(jrte, 0, 1);
                let jq = make_ands_implicit(read::join_quals(join))?;
                let rem = crate::plan::host::pg::difference(jq as *mut _, pushed as *mut _)? as u64;
                set::join_quals(join, make_ands_explicit(rem)?);
            }
        },
        _ => {}
    }
    Ok(out)
}
pub unsafe extern "C" fn sift_agg_left_join_partials(q: *mut c_void) -> bool {
    if q.is_null() {
        return false;
    }
    unsafe {
        run_pg(false, || {
            PlanRestHost::run_query_entry(5, &lp_ext_dispatch, p2u(q))
        })
    }
}
