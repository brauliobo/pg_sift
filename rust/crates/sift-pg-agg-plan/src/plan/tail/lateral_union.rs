#![cfg(feature = "host-pg")]
use crate::ile::safety_pred;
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
use crate::plan::bridge::rewrite::u2p;
use crate::plan::consts::PG_CATALOG_NAMESPACE;
use crate::plan::cte::exports::sift_cte_cols_read;
use crate::plan::host::client::read;
use crate::plan::host::fields;
use crate::plan::host::invoke;
use crate::plan::host::rewrite as nodes;
use crate::plan::host::rewrite::catalog;
use crate::plan::host::rewrite::set;
use crate::plan::host::rewrite::throwing;
use crate::plan::join::pg::u64_p;
use crate::plan::tail::key_push_filter::key_sublink_impl;
use core::ffi::{c_char, c_void};
use core::ptr;
use sift_abi::PgList;
use sift_abi::PgNode;
use sift_abi::pg::NUMERICOID;
use sift_host::SiftError;
fn pullable_sub(s: *mut PgNode) -> Result<bool, SiftError> {
    if s.is_null() {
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
        && throwing::volatile(s)? == 0)
}
fn deep_mutator(
    n: u64,
    levels: &mut Vec<*mut PgNode>,
    unsafe_flag: &mut bool,
) -> Result<u64, SiftError> {
    let _ = catalog::check_stack()?;
    if n == 0 || tag_of(n as usize as *mut PgNode) == TAG_QUERY {
        return Ok(n);
    }
    if tag_of(n as usize as *mut PgNode) == TAG_VAR {
        let v0 = nodes::var(n as usize as *mut PgNode);
        let lvl = v0[2] as u32 as usize;
        if lvl < levels.len() {
            let outer_idx = levels.len() - 1 - lvl;
            let outer_q = levels[outer_idx];
            let rte = rt_fetch(v0[0] as u32, read::query_rtable(outer_q).cast())?.cast::<c_void>();
            let r0 = nodes::rte(rte.cast());
            let rk = r0[0] & 0xFF;
            let mut body = ptr::null_mut::<PgNode>();
            let mut new_levels: Vec<*mut PgNode> = levels[..=outer_idx].to_vec();
            if rk == 2 {
                let sq = nodes::rte_source(rte.cast())[0] as usize as *mut PgNode;
                if pullable_sub(sq)? {
                    body = sq.cast();
                }
            } else if rk == 6 && ((r0[0] >> 19) & 1) == 0 && (r0[2] as usize) < new_levels.len() {
                let cut = new_levels.len() - r0[2] as usize;
                new_levels.truncate(cut);
                let top_q = *new_levels.last().unwrap();
                let cname = nodes::rte_source(rte.cast())[1] as usize as *mut PgNode;
                for cte in list_to_vec(read::query_cte_list(top_q))? {
                    let ct = nodes::cte(cte);
                    let mat = ct[2] & 0xFF;
                    let rec = ((ct[2] >> 8) & 1) != 0;
                    let rc = ct[3] as i64 as i32;
                    if cstr_eq(ct[0] as usize as *mut PgNode, cname)
                        && !rec
                        && (mat == 2 || (rc == 1 && mat != 1))
                        && pullable_sub(ct[1] as usize as *mut PgNode)?
                    {
                        body = (ct[1] as usize as *mut PgNode).cast();
                        break;
                    }
                }
            }
            if rk == 3 || !body.is_null() {
                let att = v0[1] as i64 as i16;
                let te = if !body.is_null() && att > 0 {
                    throwing::tle_by_resno(
                        read::query_target_list(body).cast(),
                        i64::from(att) as u64,
                    )?
                } else {
                    ptr::null_mut::<PgNode>().cast()
                };
                if att <= 0 || (!body.is_null() && te.is_null()) {
                    *unsafe_flag = true;
                    return Ok(n);
                }
                let e = if !body.is_null() {
                    (read::tle_expr(te)).cast::<c_void>()
                } else {
                    list_nth(
                        nodes::rte_join(rte.cast())[0] as usize as *mut PgNode,
                        i32::from(att) - 1,
                    )?
                    .cast::<c_void>()
                };
                if !body.is_null() {
                    new_levels.push(body.cast());
                }
                return deep_mutator(e as usize as u64, &mut new_levels, unsafe_flag);
            }
        }
    }
    let kids = expr_kids(n as usize as *mut PgNode, true)?;
    let mut nkids = sift_host::StackVec::<u64, 16>::with_capacity(kids.len());
    for k in kids {
        nkids.push(deep_mutator(k, levels, unsafe_flag)?);
    }
    expr_replace_kids(n as usize as *mut PgNode, &nkids)
}
fn lp_walk(
    n: *mut PgNode,
    rti: u32,
    jrti: u32,
    mode: i32,
    from: *mut PgNode,
    aggs: &mut *mut PgNode,
) -> Result<bool, SiftError> {
    if n.is_null() {
        return Ok(false);
    }
    let _ = catalog::check_stack()?;
    if throwing::is_const_list(n) {
        return Ok(false);
    }
    let t = tag_of(n);
    if mode == 3 {
        if t == TAG_AGGREF {
            *aggs = lappend(*aggs, n as usize as u64)?;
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
            if lp_walk(k as usize as *mut PgNode, rti, jrti, mode, from, aggs)? {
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
        if lp_walk(k as usize as *mut PgNode, rti, jrti, mode, from, aggs)? {
            return Ok(true);
        }
    }
    Ok(false)
}
fn lp_mut(
    n: *mut PgNode,
    rti: u32,
    mode: i32,
    from: &[u64],
    to: &[u64],
    sub: *mut PgNode,
) -> Result<u64, SiftError> {
    if n.is_null() {
        return Ok(0);
    }
    let t = tag_of(n);
    if mode == 0 && t == TAG_VAR {
        let v0 = nodes::var(n);
        if (v0[2] as u32) == 0 && (v0[0] as u32) == rti {
            let te = throwing::tle_by_resno(read::query_target_list(sub).cast(), v0[1])?;
            return copy_object((read::tle_expr(te)).cast());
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
            return Ok(n as usize as u64);
        }
        for (i, &k) in from.iter().enumerate() {
            if pg_equal(n, k as usize as *mut PgNode)? {
                return copy_object(to[i] as usize as *mut PgNode);
            }
        }
    }
    if mode == 3 && t == TAG_AGGREF {
        for (i, &k) in from.iter().enumerate() {
            if k as usize as *mut PgNode == n || pg_equal(k as usize as *mut PgNode, n)? {
                return copy_object(to[i] as usize as *mut PgNode);
            }
        }
    }
    let kids = expr_kids(n, true)?;
    let mut nkids = sift_host::StackVec::<u64, 16>::with_capacity(kids.len());
    for k in kids {
        nkids.push(lp_mut(k as usize as *mut PgNode, rti, mode, from, to, sub)?);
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
        300 => {
            out[0] = crate::plan::host::client::fd_get(
                a as usize as *mut PgNode,
                fields::FD_QUERY_GROUPCLAUSE,
            )
        }
        301 => {
            let ge = throwing::sort_expression(
                b,
                read::query_target_list(a as usize as *mut PgNode).cast(),
            )?;
            out[0] = ungroup_expr_impl(a as usize as *mut PgNode, ge)?;
        }
        302 => {
            out[0] = nodes::rte_alias(
                rt_fetch(
                    b as u32,
                    read::query_rtable(a as usize as *mut PgNode).cast(),
                )?
                .cast(),
            )[0] & 0xFFFF_FFFF
        }
        303 => {
            let inputs = crate::plan::host::pg::make_or_copy(1, b as *mut _)?;
            set::target_list(inputs, ptr::null_mut());
            let mut all = false;
            let read = unsafe {
                sift_cte_cols_read(
                    (a as usize as *mut PgNode).cast(),
                    (c as u32 as u64) as u32,
                    (1) != 0,
                    core::ptr::null_mut(),
                    (&raw mut all).cast(),
                )
            }
            .map(|p| p.cast::<sift_abi::PgNode>())?;
            let mut kept = ptr::null_mut::<PgNode>();
            let parents = list_make1(a as usize as *mut PgNode)?.cast::<PgList>();
            for te in list_to_vec(read::query_target_list(b as usize as *mut PgNode))? {
                let t = nodes::target_entry(te);
                let rn = t[1] as i64 as i32;
                let kept_col = all || (!read.is_null() && bms_is_member(rn, read.cast())?);
                if (t[2] >> 32) != 0
                    || kept_col
                    || throwing::sublink(t[0] as usize as *mut PgNode)? != 0
                {
                    kept = lappend(kept.cast(), te)?.cast();
                }
            }
            let r1 = safety_pred::query_qual_may_raise_impl(a as *mut _, inputs)?;
            let r2 = safety_pred::cte_body_expr_may_raise_stack_impl(
                parents,
                b as *mut _,
                kept.cast(),
                ptr::null_mut(),
                true,
            )?;
            list_free(parents.cast())?;
            list_free(kept.cast())?;
            bms_free(read)?;
            out[0] = u64::from(r1 || r2);
        }
        304 => {
            let mut dummy = ptr::null_mut::<PgNode>();
            out[0] = u64::from(lp_walk(
                a as usize as *mut PgNode,
                b as u32,
                0,
                c,
                ptr::null_mut(),
                unsafe { &mut *(&raw mut dummy).cast() },
            )?);
        }
        305 => {
            let mut levels = vec![a as usize as *mut PgNode];
            let mut unsf = false;
            let e = deep_mutator(b, &mut levels, &mut unsf)?;
            out[0] = if unsf { 0 } else { e };
        }
        306 => {
            if tag_of(a as usize as *mut PgNode) == TAG_OPER_EXPR {
                let e = nodes::operator(a as usize as *mut PgNode);
                if list_len(e[3] as usize as *mut PgNode) == 2 {
                    let va = list_nth(e[3] as usize as *mut PgNode, 0)?.cast::<c_void>();
                    let vb = list_nth(e[3] as usize as *mut PgNode, 1)?.cast::<c_void>();
                    if tag_of(va.cast()) == TAG_VAR && tag_of(vb.cast()) == TAG_VAR {
                        let (rv, lv) = if read::var_no(va) == b {
                            (va, vb)
                        } else {
                            (vb, va)
                        };
                        let r0 = nodes::var(rv.cast());
                        let l0 = nodes::var(lv.cast());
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
                            && catalog::type_cache(r0[2] >> 32, TYPECACHE_EQ_OPR as u64)?.0 == e[0]
                        {
                            out = [1, rv as usize as u64, lv as usize as u64, 0];
                        }
                    }
                }
            }
        }
        307 => {
            let from = vec_to_list(in_u64)?;
            let mut aggs = ptr::null_mut::<PgNode>();
            let q0 = nodes::query(a as usize as *mut PgNode);
            let q1 = nodes::grouping(a as usize as *mut PgNode);
            let jt_q = read::from_quals(q0[2] as usize as *mut PgNode);
            let ug_tl = ungroup_expr_impl(a as usize as *mut PgNode, q0[3] as usize as *mut PgNode)?
                as usize as *mut PgNode;
            let ug_h = ungroup_expr_impl(a as usize as *mut PgNode, q1[2] as usize as *mut PgNode)?
                as usize as *mut PgNode;
            if !lp_walk(jt_q.cast(), b as u32, c as u32, 3, from, unsafe {
                &mut *(&raw mut aggs).cast()
            })? && !lp_walk(ug_tl, b as u32, c as u32, 3, from, unsafe {
                &mut *(&raw mut aggs).cast()
            })? && !lp_walk(ug_h, b as u32, c as u32, 3, from, unsafe {
                &mut *(&raw mut aggs).cast()
            })? {
                out[0] = 1;
                out[1] = u64_p(aggs);
            }
        }
        308 => {
            let a0 = nodes::aggregate(a as usize as *mut PgNode);
            let a1 = nodes::aggregate_options(a as usize as *mut PgNode);
            let fnoid = a0[0] as u32;
            let fi = catalog::function_info(u64::from(fnoid))?;
            let t = if a1[0] != 0 {
                list_nth_oid(a1[0], 0)?
            } else {
                0
            };
            let ok = fi.0 != 0
                && (a1[3] as u16) == 0
                && ((a1[3] >> 16) & 1) == 0
                && a1[2] == 0
                && ((a1[3] >> 26) & 1) == 0
                && fi.1 as u32 == PG_CATALOG_NAMESPACE;
            out = [
                u64::from(fnoid) | (u64::from(t) << 32),
                u64::from(ok) | (u64::from(a1[1] != 0) << 1),
                a0[3],
                a0[2],
            ];
            if fi.0 != 0 && io_u8.len() > 1 {
                let bs = unsafe { core::ffi::CStr::from_ptr(u2p::<c_char>(fi.0)) }.to_bytes();
                let nl = bs.len().min(io_u8.len() - 1).min(255);
                io_u8[0] = nl as u8;
                io_u8[1..1 + nl].copy_from_slice(&bs[..nl]);
            }
        }
        309 => out[0] = u64::from(((nodes::rte(a as usize as *mut PgNode)[0] >> 20) & 1) == 0),
        310 => {
            if c == 1 {
                let icoll = nodes::operator(a as usize as *mut PgNode)[2] >> 32;
                let v0 = read::const_value(in_u64[0] as usize as *mut PgNode);
                let v1 = read::const_value(in_u64[1] as usize as *mut PgNode);
                out[0] = catalog::call_binary_bool(b, icoll, v0, v1)?;
            } else {
                let eo = nodes::operator(b as usize as *mut PgNode);
                let a0 = list_nth(eo[3] as usize as *mut PgNode, 0)?.cast::<c_void>();
                let a1 = list_nth(eo[3] as usize as *mut PgNode, 1)?.cast::<c_void>();
                let lv = if read::var_no(a0) == c as u32 as u64 {
                    a1
                } else {
                    a0
                };
                let lno = read::var_no(lv) as u32;
                let lrte = rt_fetch(lno, read::query_rtable(a as usize as *mut PgNode).cast())?
                    .cast::<c_void>();
                let r0 = nodes::rte(lrte.cast());
                let rk = ((r0[0] >> 8) & 0xFF) as u8;
                let inh = ((r0[0] >> 16) & 1) != 0;
                let has_sub = if rk == RELKIND_RELATION && inh {
                    catalog::attribute_type(r0[1], 0)?.1 != 0
                } else {
                    false
                };
                if (rk == RELKIND_RELATION || rk == RELKIND_PARTITIONED_TABLE) && !has_sub {
                    let key = CSiftAggKey {
                        expr: lv.cast_const().cast(),
                        opno: eo[0] as u32,
                        collid: (eo[2] >> 32) as u32,
                        null_safe: false,
                    };
                    let q_quals = make_ands_implicit(
                        (read::from_quals(read::query_jointree(a as usize as *mut PgNode))).cast(),
                    )?;
                    let all_q =
                        list_concat(list_copy(in_u64[0] as usize as *mut PgNode)?, q_quals)?;
                    out[0] = invoke::bool_u32_u32_int_ptr_ptr(
                        sift_agg_unique_key_under as *mut PgNode,
                        r0[1],
                        u64::from(lno),
                        1,
                        (&raw const key).cast_mut().cast(),
                        all_q,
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
                let ag = crate::plan::host::pg::make_or_copy(20, ptr::null_mut())?;
                let (et, _, ec) = expr_type_mod_coll(a as usize as *mut PgNode)?;
                set::agg_function(ag, in_u64[0], in_u64[1]);
                set::agg_collations(ag, u64::from(ec), u64::from(ec));
                set::agg_types(ag, list_make1_oid(et)?, 0);
                set::agg_args(ag, make_arg_list(a)?);
                set::agg_filter(ag, b);
                set::agg_location(ag, 0, (-1i64) as u64);
                set::agg_numbers(ag, (-1i64) as u64, (-1i64) as u64);
                out[0] = u64_p(ag);
            }
            3 => {
                out[0] = lp_mut(
                    copy_object(a as usize as *mut PgNode)? as usize as *mut PgNode,
                    b as u32,
                    1,
                    &[],
                    &[],
                    ptr::null_mut(),
                )?
            }
            4 => {
                out[0] = crate::plan::bridge::pg::make_named_binop(
                    true, b"/\0", NUMERICOID, NUMERICOID, NUMERICOID, a, b,
                )?;
            }
            5 => {
                let cp = copy_object(a as usize as *mut PgNode)?;
                set::agg_location(
                    cp as usize as *mut PgNode,
                    nodes::aggregate_options(cp as usize as *mut PgNode)[3] & 0xFFFF,
                    (-1i64) as u64,
                );
                out[0] = cp;
            }
            _ => {
                let (join, rti, sub, cte) = (
                    in_u64[0] as usize as *mut PgNode,
                    in_u64[1] as u32,
                    in_u64[2] as usize as *mut PgNode,
                    in_u64[3] as usize as *mut PgNode,
                );
                let (kvs, pushed, gclauses) = (
                    in_u64[4] as usize as *mut sift_abi::PgList,
                    in_u64[6] as usize as *mut PgNode,
                    in_u64[9] as usize as *mut PgNode,
                );
                let gm_from = list_to_vec(in_u64[8] as usize as *mut PgList)?;
                let gm_to = list_to_vec(in_u64[10] as usize as *mut PgList)?;
                let am_from = list_to_vec(in_u64[11] as usize as *mut PgList)?;
                let am_to = list_to_vec(in_u64[12] as usize as *mut PgList)?;
                let rt = read::query_rtable(a as usize as *mut PgNode).cast::<c_void>();
                let rte = rt_fetch(rti, rt.cast())?.cast::<c_void>();
                let jrti = (nodes::join(join)[0] >> 32) as u32;
                let jrte = rt_fetch(jrti, rt.cast())?.cast::<c_void>();
                let gep = unsafe { group_exprs_ptr(a as *const sift_pg_sys::Query) };
                if !gep.is_null() {
                    let ge = unsafe { (*gep).cast::<c_void>() };
                    let nge = lp_mut(ge.cast(), 0, 2, &gm_from, &gm_to, ptr::null_mut())? as usize
                        as *mut PgNode;
                    unsafe { *gep = nge.cast() };
                }
                let none = ptr::null_mut();
                let remap = |tree: *mut PgNode| {
                    let grouped = lp_mut(tree, 0, 2, &gm_from, &gm_to, none)?;
                    lp_mut(
                        grouped as usize as *mut PgNode,
                        0,
                        3,
                        &am_from,
                        &am_to,
                        none,
                    )
                };
                let query = a as usize as *mut PgNode;
                let ntl = remap(read::query_target_list(query).cast())? as usize as *mut PgNode;
                let nh = remap(read::query_having_qual(query).cast())?;
                set::target_list(a as usize as *mut PgNode, ntl);
                set::having(a, nh);
                if c != 0 {
                    let tie = list_nth(in_u64[5] as usize as *mut PgNode, 0)?.cast::<c_void>();
                    let eo = nodes::operator(tie.cast());
                    let a0 = list_nth(eo[3] as usize as *mut PgNode, 0)?.cast::<c_void>();
                    let a1 = list_nth(eo[3] as usize as *mut PgNode, 1)?.cast::<c_void>();
                    let lv = if read::var_no(a0) == u64::from(rti) {
                        a1
                    } else {
                        a0
                    };
                    let lno = read::var_no(lv) as u32;
                    let dc = list_concat(
                        list_copy(in_u64[7] as usize as *mut PgNode)?,
                        make_ands_implicit(
                            (read::from_quals(read::query_jointree(a as usize as *mut PgNode)))
                                .cast(),
                        )?,
                    )?;
                    let sl = key_sublink_impl(
                        a,
                        rt_fetch(lno, rt.cast())?.cast(),
                        lno,
                        lv.cast(),
                        lp_mut(list_nth(kvs.cast(), 0)?.cast(), rti, 0, &[], &[], sub)? as usize
                            as *mut PgNode,
                        tie.cast(),
                        dc,
                    )?;
                    let sq = read::from_quals(read::query_jointree(sub));
                    set::query_quals(
                        sub,
                        make_ands_explicit(lappend(make_ands_implicit(sq.cast())?, sl)?)?,
                    );
                    set::has_sublinks(sub, 1);
                }
                let mut tl = ptr::null_mut::<PgList>();
                let mut resno = 0i16;
                let sub_orig_tl = read::query_target_list(sub).cast::<c_void>();
                for rv in list_to_vec(kvs)? {
                    let att = read::var_attno(rv as usize as *mut PgNode);
                    let te_orig = throwing::tle_by_resno(sub_orig_tl.cast(), att)?;
                    resno += 1;
                    let te = tlist_add(
                        &mut tl,
                        copy_object((read::tle_expr(te_orig)).cast())?,
                        pstrdup_bytes(format!("k{resno}").as_bytes())?,
                        false,
                    )?;
                    let gc = lappend(
                        read::query_group_clause(sub).cast(),
                        add_sort_clause_impl(te, tl.cast(), false)?,
                    )?;
                    set::group_clause(sub, gc);
                    set::var_source(
                        rv,
                        read::var_no(rv as usize as *mut PgNode),
                        i64::from(resno) as u64,
                    );
                }
                let gcl_vec = list_to_vec(gclauses.cast())?;
                for (gi, &e) in gm_from.iter().enumerate() {
                    let g = copy_object(gcl_vec[gi] as usize as *mut PgNode)?;
                    resno += 1;
                    let te = make_tlist_entry(
                        lp_mut(e as usize as *mut PgNode, rti, 0, &[], &[], sub)?,
                        resno,
                        pstrdup_bytes(format!("g{resno}").as_bytes())?,
                        false,
                    )?;
                    tl = lappend(tl.cast(), te)?.cast();
                    let sref = throwing::assign_group_ref(te as usize as *mut PgNode, tl.cast())?;
                    let g0 = nodes::sort_group(g);
                    set::sort_operators(
                        g as usize as *mut PgNode,
                        sref,
                        (g0[1] & 0xFFFF_FFFF) | (g0[2] << 32),
                    );
                    let gc = lappend(read::query_group_clause(sub).cast(), g)?;
                    set::group_clause(sub, gc);
                }
                for pa in list_to_vec(in_u64[13] as usize as *mut PgList)? {
                    resno += 1;
                    let te = make_tlist_entry(
                        lp_mut(pa as usize as *mut PgNode, rti, 0, &[], &[], sub)?,
                        resno,
                        pstrdup_bytes(format!("p{resno}").as_bytes())?,
                        false,
                    )?;
                    tl = lappend(tl.cast(), te)?.cast();
                }
                for pc in list_to_vec(pushed.cast())? {
                    let sq = read::from_quals(read::query_jointree(sub));
                    let nq = make_ands_explicit(lappend(
                        make_ands_implicit(sq.cast())?,
                        lp_mut(pc as usize as *mut PgNode, rti, 0, &[], &[], sub)?,
                    )?)?;
                    set::query_quals(sub, nq);
                }
                set::target_list(sub, tl.cast());
                set::has_aggs(sub, 1);
                let nleft = list_len(nodes::rte_alias(jrte.cast())[1] as usize as *mut PgNode);
                let mut aliases = list_copy_head(
                    nodes::rte_join(jrte.cast())[0] as usize as *mut PgNode,
                    nleft,
                )?;
                let jnames = list_copy_head(
                    nodes::rte_alias(jrte.cast())[2] as usize as *mut PgNode,
                    nleft,
                )?;
                let (mut names, mut right) = (ptr::null_mut::<PgNode>(), ptr::null_mut::<PgNode>());
                for te in list_to_vec(tl)? {
                    let t = nodes::target_entry(te);
                    names = (lappend(
                        names.cast(),
                        throwing::make_string(t[3] as usize as *mut PgNode)?,
                    )?)
                    .cast();
                    right = (lappend_int(right.cast(), t[1] as i64 as i32)?).cast();
                    aliases = lappend(
                        aliases,
                        throwing::var_from_entry(u64::from(rti), te as usize as *mut PgNode)?,
                    )?;
                }
                if !cte.is_null() {
                    set::cte_list(
                        a,
                        crate::plan::host::pg::delete_ptr(
                            (read::query_cte_list(a as usize as *mut PgNode).cast::<c_void>())
                                .cast(),
                            cte,
                        )?,
                    );
                    set::rte_kind(rte.cast(), 2);
                    set::subquery(rte.cast(), sub);
                    set::cte_name(rte.cast(), ptr::null_mut());
                    set::column_types(rte.cast(), 0, ptr::null_mut());
                    set::column_values(
                        rte.cast(),
                        0,
                        nodes::rte_source(rte.cast())[3] as usize as *mut PgNode,
                    );
                }
                let r_aname = nodes::rte_alias(rte.cast())[3] as usize as *mut PgNode;
                set::eref(rte.cast(), throwing::make_alias(r_aname, names.cast())?);
                set::alias_columns(rte.cast(), ptr::null_mut(), 1);
                set::join_alias_vars(jrte.cast(), u64_p(aliases), u64_p(right));
                let j_aname = nodes::rte_alias(jrte.cast())[3] as usize as *mut PgNode;
                set::eref(
                    jrte.cast(),
                    throwing::make_alias(j_aname, list_concat(jnames, names.cast())?)?,
                );
                set::alias_columns(jrte.cast(), ptr::null_mut(), 1);
                let jq = make_ands_implicit(read::join_quals(join).cast())?;
                let rem = crate::plan::host::pg::difference(jq, pushed)?;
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
            PlanRestHost::run_query_entry(5, &lp_ext_dispatch, q.cast())
        })
    }
}
