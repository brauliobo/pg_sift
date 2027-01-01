#![cfg(feature = "host-pg")]
use crate::ile::safety;
use crate::ile::unique_key::unique_key_under;
use crate::pg::NodeOpt;
use crate::pg::borrow_node;
use crate::plan::abi::rewrite::{
    CSiftAggKey, RELKIND_PARTITIONED_TABLE, RELKIND_RELATION, REWRITE_TAG_AGGREF as TAG_AGGREF,
    REWRITE_TAG_QUERY as TAG_QUERY, REWRITE_TAG_VAR as TAG_VAR, TAG_OPER_EXPR, TYPECACHE_EQ_OPR,
};
use crate::plan::bridge::ast_helpers::{add_sort_clause_impl, group_entry, ungroup_expr_impl};
use crate::plan::bridge::pg::{
    bms_free, bms_is_member, copy_node, copy_object, cstr_eq, expr_type_mod_coll, lappend, lappend_int, list_concat,
    list_copy, list_copy_head, list_first, list_free, list_len, list_make1, list_make1_oid, list_member, list_nth,
    list_nth_oid, list_ptrs, make_ands_explicit, make_ands_implicit, make_arg_list, make_null_const, make_tlist_entry,
    pg_equal, pstrdup_bytes, rt_fetch, tag_of, tlist_add, vec_to_list,
};
use crate::plan::bridge::pg_ast::NodePtr;
use crate::plan::bridge::pt::PlanRestHost;
use crate::plan::bridge::rewrite::u2p;
use crate::plan::consts::PG_CATALOG_NAMESPACE;
use crate::plan::cte::exports::sift_cte_cols_read;
use crate::plan::host::client::read;
use crate::plan::host::rewrite::{catalog, set, throwing};
use crate::plan::host::{fields, rewrite as nodes};
use crate::plan::join::pg::u64_p;
use crate::plan::tail::key_push_filter::key_sublink_impl;
use core::ffi::{c_char, c_void};
use core::ptr;
use sift_abi::pg::NUMERICOID;
use sift_abi::{PgList, PgNode};
use sift_host::SiftError;
use sift_pg_base::pg::borrow::{PgIntList, PgListRef, PgOidList, PgRef};
use sift_pg_base::pg::planner::live;
use sift_pg_sys::pg::RTEKind;

fn pullable_sub(s: NodeOpt<'_>) -> Result<bool, SiftError> {
    if s.is_none() {
        return Ok(false);
    }
    let f = nodes::query(s.node())[0];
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
        && throwing::volatile(s.node())? == 0)
}
fn deep_mutator(n: NodeOpt<'_>, levels: &mut Vec<NodeOpt<'_>>, unsafe_flag: &mut bool) -> Result<u64, SiftError> {
    let _ = catalog::check_stack()?;
    if n.is_none() || tag_of(n.node()) == TAG_QUERY {
        return Ok(u64_p(n.node()));
    }
    if tag_of(n.node()) == TAG_VAR {
        let v0 = nodes::var(n.node());
        let lvl = v0[2] as u32 as usize;
        if lvl < levels.len() {
            let outer_idx = levels.len() - 1 - lvl;
            let outer_q = levels[outer_idx];
            let rte = rt_fetch(v0[0] as u32, read::query_rtable(outer_q.node()).cast())?.cast::<c_void>();
            let entry = unsafe { PgRef::from_raw(rte.cast()) };
            let r0 = nodes::rte(entry);
            let rk = r0[0] & 0xFF;
            let mut body = None;
            let mut new_levels: Vec<NodeOpt<'_>> = levels[..=outer_idx].to_vec();
            if rk == 2 {
                let sq = unsafe { borrow_node(crate::pg::node_ptr(nodes::rte_source(entry)[0])) };
                if pullable_sub(sq)? {
                    body = sq;
                }
            } else if rk == 6 && ((r0[0] >> 19) & 1) == 0 && (r0[2] as usize) < new_levels.len() {
                let cut = new_levels.len() - r0[2] as usize;
                new_levels.truncate(cut);
                if let Some(&top_q) = new_levels.last() {
                    let cname = crate::pg::node_ptr(nodes::rte_source(entry)[1]);
                    for cte in list_ptrs(read::query_cte_list(top_q.node()).cast()) {
                        let ct = nodes::cte(u64_p(cte));
                        let mat = ct[2] & 0xFF;
                        let rec = ((ct[2] >> 8) & 1) != 0;
                        let rc = ct[3] as i64 as i32;
                        let csub = unsafe { borrow_node(crate::pg::node_ptr(ct[1])) };
                        if cstr_eq(crate::pg::node_ptr(ct[0]), cname)
                            && !rec
                            && (mat == 2 || (rc == 1 && mat != 1))
                            && pullable_sub(csub)?
                        {
                            body = csub;
                            break;
                        }
                    }
                }
            }
            if rk == 3 || body.is_some() {
                let att = v0[1] as i64 as i16;
                let te = if body.is_some() && att > 0 {
                    throwing::tle_by_resno(read::query_target_list(body.node()).cast(), i64::from(att) as u64)?
                } else {
                    ptr::null_mut()
                };
                if att <= 0 || (body.is_some() && te.is_null()) {
                    *unsafe_flag = true;
                    return Ok(u64_p(n.node()));
                }
                let e = if body.is_some() {
                    unsafe { borrow_node(read::tle_expr(te)) }
                } else {
                    unsafe {
                        borrow_node(list_nth(crate::pg::node_ptr(nodes::rte_join(entry)[0]), i32::from(att) - 1)?)
                    }
                };
                if body.is_some() {
                    new_levels.push(body);
                }
                return deep_mutator(e, &mut new_levels, unsafe_flag);
            }
        }
    }
    super::replace_expr_kids(n, &mut |k| deep_mutator(k, levels, unsafe_flag))
}
fn lp_walk<'pg>(
    n: NodeOpt<'pg>,
    rti: u32,
    jrti: u32,
    mode: i32,
    from: NodeOpt<'pg>,
    aggs: &mut NodeOpt<'pg>,
) -> Result<bool, SiftError> {
    if n.is_none() {
        return Ok(false);
    }
    let _ = catalog::check_stack()?;
    if throwing::is_const_list(n.node()) {
        return Ok(false);
    }
    let t = tag_of(n.node());
    if mode == 3 {
        if t == TAG_AGGREF {
            *aggs = unsafe { borrow_node(lappend(aggs.node(), n.node() as usize as u64)?) };
            return Ok(false);
        }
        if list_member(from.node(), n.node())? {
            return Ok(false);
        }
        if t == TAG_VAR {
            let v0 = nodes::var(n.node());
            if (v0[2] as u32) == 0 && ((v0[0] as u32) == rti || (v0[0] as u32) == jrti) {
                return Ok(true);
            }
        }
        return super::any_expr_kid(n, &mut |k| lp_walk(k, rti, jrti, mode, from, aggs));
    }
    if t == TAG_VAR {
        let v0 = nodes::var(n.node());
        return Ok(match mode {
            2 => (v0[2] as u32) != 0,
            1 => (v0[2] as u32) == 0 && (v0[0] as u32) == rti,
            _ => (v0[2] as u32) == 0 && (v0[0] as u32) == rti && (v0[1] as i64 as i16) <= 0,
        });
    }
    super::any_expr_kid(n, &mut |k| lp_walk(k, rti, jrti, mode, from, aggs))
}
fn lp_mut(
    n: NodeOpt<'_>,
    rti: u32,
    mode: i32,
    from: &[NodeOpt<'_>],
    to: &[NodeOpt<'_>],
    sub: NodeOpt<'_>,
) -> Result<u64, SiftError> {
    if n.is_none() {
        return Ok(0);
    }
    let t = tag_of(n.node());
    if mode == 0 && t == TAG_VAR {
        let v0 = nodes::var(n.node());
        if (v0[2] as u32) == 0 && (v0[0] as u32) == rti {
            let te = throwing::tle_by_resno(read::query_target_list(sub.node()).cast(), v0[1])?;
            return copy_object((read::tle_expr(te)).cast());
        }
    }
    if mode == 1 && t == TAG_VAR {
        let v0 = nodes::var(n.node());
        let v1 = nodes::var_source(n.node());
        if (v0[2] as u32) == 0 && (v0[0] as u32) == rti {
            return make_null_const((v0[2] >> 32) as u32, v1[0] as i64 as i32, v0[3] as u32);
        }
    }
    if mode == 2 {
        if t == TAG_AGGREF {
            return Ok(n.node() as usize as u64);
        }
        for (i, &k) in from.iter().enumerate() {
            if pg_equal(n.node(), k.node())? {
                return copy_object(to[i].node());
            }
        }
    }
    if mode == 3 && t == TAG_AGGREF {
        for (i, &k) in from.iter().enumerate() {
            if k == n || pg_equal(k.node(), n.node())? {
                return copy_object(to[i].node());
            }
        }
    }
    super::replace_expr_kids(n, &mut |k| lp_mut(k, rti, mode, from, to, sub))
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
    let (ap, bp) = (crate::pg::node_ptr(a), crate::pg::node_ptr(b));
    match op {
        300 => out[0] = crate::plan::host::client::fd_get(ap, fields::FD_QUERY_GROUPCLAUSE),
        301 => {
            let ge = throwing::sort_expression(b, read::query_target_list(ap).cast())?;
            out[0] = ungroup_expr_impl(ap, ge)?;
        }
        302 => {
            let table = unsafe { PgListRef::from_raw(read::query_rtable(ap).cast()) };
            out[0] = crate::plan::host::join::complex::tail::table_entry(table, b)
                .map_or(0, |r| u64::from(r.joinmergedcols() as u32));
        }
        303 => {
            let inputs = crate::plan::host::pg::make_or_copy(1, bp)?;
            set::target_list(inputs, ptr::null_mut());
            // SAFETY: `ap` is a live `Query` node from the dispatch argument.
            let (read, all) = sift_cte_cols_read(unsafe { PgRef::from_raw(ap) }, (c as u32 as u64) as u32, true, None)?;
            let mut kept = ptr::null_mut::<PgNode>();
            let parents = list_make1(ap)?.cast::<PgList>();
            for te in list_ptrs(read::query_target_list(bp).cast()) {
                let te_u = u64_p(te);
                let t = nodes::target_entry(te_u);
                let rn = t[1] as i64 as i32;
                let kept_col = all
                    || (!read.is_null()
                        && bms_is_member(rn, unsafe { sift_pg_base::pg::borrow::PgSet::from_raw(read.cast()) })?);
                if (t[2] >> 32) != 0 || kept_col || throwing::sublink(crate::pg::node_ptr(t[0]))? != 0 {
                    kept = lappend(kept.cast(), te_u)?.cast();
                }
            }
            let r1 = safety::query_qual_may_raise_impl(ap, inputs)?;
            let r2 = safety::cte_body_expr_may_raise_stack_impl(parents, bp, kept.cast(), ptr::null_mut(), true)?;
            list_free(parents.cast())?;
            list_free(kept.cast())?;
            bms_free(read)?;
            out[0] = u64::from(r1 || r2);
        }
        304 => {
            let mut dummy = None;
            out[0] = u64::from(lp_walk(unsafe { borrow_node(ap) }, b as u32, 0, c, None, &mut dummy)?);
        }
        305 => {
            let mut levels = vec![unsafe { borrow_node(ap) }];
            let mut unsf = false;
            let e = deep_mutator(unsafe { borrow_node(bp) }, &mut levels, &mut unsf)?;
            out[0] = if unsf { 0 } else { e };
        }
        306 => {
            if tag_of(ap) == TAG_OPER_EXPR {
                let e = nodes::operator(ap);
                let e_args = crate::pg::node_ptr(e[3]);
                if list_len(e_args) == 2 {
                    let va = list_first(e_args)?.cast::<c_void>();
                    let vb = list_nth(e_args, 1)?.cast::<c_void>();
                    if tag_of(va.cast()) == TAG_VAR && tag_of(vb.cast()) == TAG_VAR {
                        let (rv, lv) = if read::var_no(va) == b { (va, vb) } else { (vb, va) };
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
            let from = unsafe { borrow_node(vec_to_list(in_u64)?) };
            let mut aggs = None;
            let (q0, q1) = (nodes::query(ap), nodes::grouping(ap));
            let jt_q = unsafe { borrow_node(read::from_quals(crate::pg::node_ptr(q0[2]))) };
            let ug_tl = unsafe { borrow_node(crate::pg::node_ptr(ungroup_expr_impl(ap, crate::pg::node_ptr(q0[3]))?)) };
            let ug_h = unsafe { borrow_node(crate::pg::node_ptr(ungroup_expr_impl(ap, crate::pg::node_ptr(q1[2]))?)) };
            if !lp_walk(jt_q, b as u32, c as u32, 3, from, &mut aggs)?
                && !lp_walk(ug_tl, b as u32, c as u32, 3, from, &mut aggs)?
                && !lp_walk(ug_h, b as u32, c as u32, 3, from, &mut aggs)?
            {
                out[0] = 1;
                out[1] = u64_p(aggs.node());
            }
        }
        308 => {
            let (a0, a1) = (nodes::aggregate(ap), nodes::aggregate_options(ap));
            let fnoid = a0[0] as u32;
            let fi = catalog::function_info(u64::from(fnoid))?;
            let t = if a1[0] != 0 { list_nth_oid(a1[0], 0)? } else { 0 };
            let ok = fi.0 != 0
                && (a1[3] as u16) == 0
                && ((a1[3] >> 16) & 1) == 0
                && a1[2] == 0
                && ((a1[3] >> 26) & 1) == 0
                && fi.1 as u32 == PG_CATALOG_NAMESPACE;
            out = [u64::from(fnoid) | (u64::from(t) << 32), u64::from(ok) | (u64::from(a1[1] != 0) << 1), a0[3], a0[2]];
            if fi.0 != 0 && io_u8.len() > 1 {
                let bs = unsafe { sift_pg_base::cstr::cstr_bytes(u2p::<c_char>(fi.0)) };
                let nl = bs.len().min(io_u8.len() - 1).min(255);
                io_u8[0] = nl as u8;
                io_u8[1..1 + nl].copy_from_slice(&bs[..nl]);
            }
        }
        309 => out[0] = u64::from(((nodes::rte(unsafe { PgRef::from_raw(ap.cast()) })[0] >> 20) & 1) == 0),
        310 => {
            if c == 1 {
                let icoll = nodes::operator(ap)[2] >> 32;
                let v0 = read::const_value(crate::pg::node_ptr(in_u64[0]));
                let v1 = read::const_value(crate::pg::node_ptr(in_u64[1]));
                out[0] = catalog::call_binary_bool(b, icoll, v0, v1)?;
            } else {
                let eo = nodes::operator(bp);
                let e_args = crate::pg::node_ptr(eo[3]);
                let a0 = list_first(e_args)?.cast::<c_void>();
                let a1 = list_nth(e_args, 1)?.cast::<c_void>();
                let lv = if read::var_no(a0) == c as u32 as u64 { a1 } else { a0 };
                let lno = read::var_no(lv) as u32;
                let lrte = rt_fetch(lno, read::query_rtable(ap).cast())?.cast::<c_void>();
                let r0 = nodes::rte(unsafe { PgRef::from_raw(lrte.cast()) });
                let rk = ((r0[0] >> 8) & 0xFF) as u8;
                let inh = ((r0[0] >> 16) & 1) != 0;
                let has_sub =
                    if rk == RELKIND_RELATION && inh { catalog::attribute_type(r0[1], 0)?.1 != 0 } else { false };
                if (rk == RELKIND_RELATION || rk == RELKIND_PARTITIONED_TABLE) && !has_sub {
                    let key = CSiftAggKey {
                        expr: lv.cast_const().cast(),
                        opno: eo[0] as u32,
                        collid: (eo[2] >> 32) as u32,
                        null_safe: false,
                    };
                    let q_quals = make_ands_implicit((read::from_quals(read::query_jointree(ap))).cast())?;
                    let all_q = list_concat(list_copy(crate::pg::node_ptr(in_u64[0]))?, q_quals)?;
                    out[0] = u64::from(unique_key_under(r0[1] as u32, lno, &[key], all_q.cast())?);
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
                let (et, _, ec) = expr_type_mod_coll(ap)?;
                set::agg_function(ag, in_u64[0], in_u64[1]);
                set::agg_collations(ag, u64::from(ec), u64::from(ec));
                set::agg_types(ag, list_make1_oid(et)?, 0);
                set::agg_args(ag, make_arg_list(a)?);
                set::agg_filter(ag, b);
                set::agg_location(ag, 0, (-1i64) as u64);
                set::agg_numbers(ag, (-1i64) as u64, (-1i64) as u64);
                out[0] = u64_p(ag);
            }
            3 => out[0] = lp_mut(unsafe { borrow_node(copy_node(ap)?) }, b as u32, 1, &[], &[], None)?,
            4 => {
                out[0] =
                    crate::plan::bridge::pg::make_named_binop(true, b"/\0", NUMERICOID, NUMERICOID, NUMERICOID, a, b)?;
            }
            5 => {
                let cp = copy_node(ap)?;
                set::agg_location(cp, nodes::aggregate_options(cp)[3] & 0xFFFF, (-1i64) as u64);
                out[0] = u64_p(cp);
            }
            _ => {
                let (join, rti, sub, cte) = (
                    crate::pg::node_ptr(in_u64[0]),
                    in_u64[1] as u32,
                    unsafe { borrow_node(crate::pg::node_ptr(in_u64[2])) },
                    crate::pg::node_ptr(in_u64[3]),
                );
                let (kvs, pushed, gclauses) = (
                    crate::pg::u64_ptr::<PgList>(in_u64[4]),
                    crate::pg::node_ptr(in_u64[6]),
                    crate::pg::node_ptr(in_u64[9]),
                );
                let gm_from: Vec<_> =
                    list_ptrs(crate::pg::u64_const::<PgNode>(in_u64[8])).map(|p| unsafe { borrow_node(p) }).collect();
                let gm_to: Vec<_> =
                    list_ptrs(crate::pg::u64_const::<PgNode>(in_u64[10])).map(|p| unsafe { borrow_node(p) }).collect();
                let am_from: Vec<_> =
                    list_ptrs(crate::pg::u64_const::<PgNode>(in_u64[11])).map(|p| unsafe { borrow_node(p) }).collect();
                let am_to: Vec<_> =
                    list_ptrs(crate::pg::u64_const::<PgNode>(in_u64[12])).map(|p| unsafe { borrow_node(p) }).collect();
                let rt = read::query_rtable(ap).cast::<c_void>();
                let rte = rt_fetch(rti, rt.cast())?.cast::<c_void>();
                let jrti = (nodes::join(join)[0] >> 32) as u32;
                let jrte = rt_fetch(jrti, rt.cast())?.cast::<c_void>();
                let (rte_entry, jrte_entry) = unsafe {
                    (live::<sift_pg_sys::RangeTblEntry, _>(rte)?, live::<sift_pg_sys::RangeTblEntry, _>(jrte)?)
                };
                if let Some((_, entry, expr)) = group_entry(unsafe { PgRef::from_raw(ap.cast()) }) {
                    let ge = crate::pg::opt_abi(expr);
                    set::group_exprs(entry, lp_mut(ge, 0, 2, &gm_from, &gm_to, None)?);
                }
                let none = None;
                let remap = |tree: NodeOpt<'_>| {
                    let grouped = lp_mut(tree, 0, 2, &gm_from, &gm_to, none)?;
                    lp_mut(unsafe { borrow_node(crate::pg::node_ptr(grouped)) }, 0, 3, &am_from, &am_to, none)
                };
                let ntl = crate::pg::node_ptr(remap(unsafe { borrow_node(read::query_target_list(ap)) })?);
                let nh = remap(unsafe { borrow_node(read::query_having_qual(ap)) })?;
                set::target_list(ap, ntl);
                set::having(a, nh);
                if c != 0 {
                    let tie = list_first(crate::pg::node_ptr(in_u64[5]))?.cast::<c_void>();
                    let eo = nodes::operator(tie.cast());
                    let e_args = crate::pg::node_ptr(eo[3]);
                    let a0 = list_first(e_args)?.cast::<c_void>();
                    let a1 = list_nth(e_args, 1)?.cast::<c_void>();
                    let lv = if read::var_no(a0) == u64::from(rti) { a1 } else { a0 };
                    let lno = read::var_no(lv) as u32;
                    let dc = list_concat(
                        list_copy(crate::pg::node_ptr(in_u64[7]))?,
                        make_ands_implicit((read::from_quals(read::query_jointree(ap))).cast())?,
                    )?;
                    let sl = key_sublink_impl(
                        a,
                        unsafe { borrow_node(rt_fetch(lno, rt.cast())?) },
                        lno,
                        unsafe { borrow_node(lv) },
                        unsafe {
                            borrow_node(crate::pg::node_ptr(lp_mut(
                                borrow_node(list_first(kvs.cast())?),
                                rti,
                                0,
                                &[],
                                &[],
                                sub,
                            )?))
                        },
                        unsafe { borrow_node(tie) },
                        unsafe { borrow_node(dc) },
                    )?;
                    let sq = read::from_quals(read::query_jointree(sub.node()));
                    set::query_quals(sub.node(), make_ands_explicit(lappend(make_ands_implicit(sq.cast())?, sl)?)?);
                    set::has_sublinks(sub.node(), 1);
                }
                let mut tl = ptr::null_mut::<PgList>();
                let mut resno = 0i16;
                let sub_orig_tl = read::query_target_list(sub.node()).cast::<c_void>();
                for rv in list_ptrs(kvs.cast()) {
                    let att = read::var_attno(rv);
                    let te_orig = throwing::tle_by_resno(sub_orig_tl.cast(), att)?;
                    resno += 1;
                    let te = tlist_add(
                        &mut tl,
                        copy_object((read::tle_expr(te_orig)).cast())?,
                        pstrdup_bytes(format!("k{resno}").as_bytes())?,
                        false,
                    )?;
                    let gc = lappend(
                        read::query_group_clause(sub.node()).cast(),
                        add_sort_clause_impl(te, tl.cast(), false)?,
                    )?;
                    set::group_clause(sub.node(), gc);
                    set::var_source(u64_p(rv), read::var_no(rv), i64::from(resno) as u64);
                }
                for (&e, gcl) in gm_from.iter().zip(list_ptrs(gclauses)) {
                    let g = copy_node(gcl)?;
                    resno += 1;
                    let te = make_tlist_entry(
                        lp_mut(e, rti, 0, &[], &[], sub)?,
                        resno,
                        pstrdup_bytes(format!("g{resno}").as_bytes())?,
                        false,
                    )?;
                    tl = lappend(tl.cast(), te)?.cast();
                    let sref = throwing::assign_group_ref(crate::pg::node_ptr(te), tl.cast())?;
                    let g0 = nodes::sort_group(u64_p(g));
                    set::sort_operators(g, sref, (g0[1] & 0xFFFF_FFFF) | (g0[2] << 32));
                    let gc = lappend(read::query_group_clause(sub.node()).cast(), u64_p(g))?;
                    set::group_clause(sub.node(), gc);
                }
                for pa in list_ptrs(crate::pg::u64_const::<PgNode>(in_u64[13])) {
                    resno += 1;
                    let te = make_tlist_entry(
                        lp_mut(unsafe { borrow_node(pa) }, rti, 0, &[], &[], sub)?,
                        resno,
                        pstrdup_bytes(format!("p{resno}").as_bytes())?,
                        false,
                    )?;
                    tl = lappend(tl.cast(), te)?.cast();
                }
                for pc in list_ptrs(pushed) {
                    let sq = read::from_quals(read::query_jointree(sub.node()));
                    let nq = make_ands_explicit(lappend(
                        make_ands_implicit(sq.cast())?,
                        lp_mut(unsafe { borrow_node(pc) }, rti, 0, &[], &[], sub)?,
                    )?)?;
                    set::query_quals(sub.node(), nq);
                }
                set::target_list(sub.node(), tl.cast());
                set::has_aggs(sub.node(), 1);
                let nleft = jrte_entry.joinleftcols().len() as i32;
                let mut aliases = list_copy_head(jrte_entry.joinaliasvars().as_ptr().cast(), nleft)?;
                let jnames = list_copy_head(nodes::column_names(Some(jrte_entry)).as_ptr().cast(), nleft)?;
                let (mut names, mut right) = (ptr::null_mut::<PgNode>(), ptr::null_mut::<PgNode>());
                for te in list_ptrs(tl.cast()) {
                    let t = nodes::target_entry(u64_p(te));
                    names = (lappend(names.cast(), throwing::make_string(crate::pg::node_ptr(t[3]))?)?).cast();
                    right = (lappend_int(right.cast(), t[1] as i64 as i32)?).cast();
                    aliases = lappend(aliases, throwing::var_from_entry(u64::from(rti), te)?)?;
                }
                if !cte.is_null() {
                    set::cte_list(
                        a,
                        crate::plan::host::pg::delete_ptr((read::query_cte_list(ap).cast::<c_void>()).cast(), cte)?,
                    );
                    set::rte_kind(rte_entry, RTEKind::RTE_SUBQUERY);
                    set::subquery(rte.cast(), sub.node());
                    set::cte_name(rte.cast(), ptr::null_mut());
                    set::column_types(rte_entry, PgOidList::NIL, PgIntList::NIL);
                    set::column_values(rte_entry, PgOidList::NIL, rte_entry.values_lists());
                }
                let r_aname = rte_entry
                    .eref()
                    .and_then(|e| e.aliasname())
                    .map_or(ptr::null_mut(), |n| n.as_ptr().cast_mut().cast());
                set::eref(rte.cast(), throwing::make_alias(r_aname, names.cast())?);
                set::clear_alias_columns(rte_entry);
                unsafe {
                    set::join_alias_vars(
                        jrte_entry,
                        PgListRef::from_raw(aliases.cast()),
                        Some(PgIntList::from_raw(right.cast())),
                    );
                }
                let j_aname = jrte_entry
                    .eref()
                    .and_then(|e| e.aliasname())
                    .map_or(ptr::null_mut(), |n| n.as_ptr().cast_mut().cast());
                set::eref(jrte.cast(), throwing::make_alias(j_aname, list_concat(jnames, names.cast())?)?);
                set::clear_alias_columns(jrte_entry);
                let jq = make_ands_implicit(read::join_quals(join).cast())?;
                let rem = crate::plan::host::pg::difference(jq, pushed)?;
                set::join_quals(join, make_ands_explicit(rem)?);
            }
        },
        _ => {}
    }
    Ok(out)
}
pub fn sift_agg_left_join_partials(q: *mut c_void) -> Result<bool, sift_host::SiftError> {
    if q.is_null() {
        return Ok(false);
    }
    PlanRestHost::run_query_entry(5, &lp_ext_dispatch, q.cast())
}
