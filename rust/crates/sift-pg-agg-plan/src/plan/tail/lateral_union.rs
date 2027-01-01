#![cfg(feature = "host-pg")]
use crate::ile::safety;
use crate::ile::unique_key::{UniqueIndexKey, unique_key_under};
use crate::pg::{
    NodeOpt, borrow_node, node_ptr, opt_abi, planner_list, planner_node, planner_operator, required_node, tagged,
};
use crate::plan::abi::rewrite::{
    RELKIND_PARTITIONED_TABLE, RELKIND_RELATION, REWRITE_TAG_AGGREF as TAG_AGGREF, REWRITE_TAG_QUERY as TAG_QUERY,
    REWRITE_TAG_VAR as TAG_VAR, TAG_OPER_EXPR, TYPECACHE_EQ_OPR,
};
use crate::plan::bridge::ast_helpers::{add_sort_clause_impl, group_entry, ungroup_expr_impl};
use crate::plan::bridge::pg::{
    bms_free, bms_is_member, copy_node, copy_object, cstr_eq, expr_type_mod_coll, lappend, lappend_int, list_concat,
    list_copy, list_copy_head, list_first, list_free, list_len, list_make1, list_make1_oid, list_member, list_nth,
    list_nth_oid, list_ptrs, make_ands_explicit, make_ands_implicit, make_arg_list, pg_equal, pstrdup_bytes, rt_fetch,
    tag_of, tlist_add, vec_to_list,
};
use crate::plan::fields::{Child, list_node, required, typed};
use sift_pg_base::pg::borrow::{PgIntList, PgListRef, PgOidList, PgRef, PgRefOpt, PgSet};

use crate::plan::bridge::pt::PlanRestHost;
use crate::plan::bridge::rewrite::u2p;
use crate::plan::consts::PG_CATALOG_NAMESPACE;
use crate::plan::cte::exports::sift_cte_cols_read;
use crate::plan::cte::leaf::{self, node_list};
use crate::plan::host::client::read;
use crate::plan::host::cte::expressions;
use crate::plan::host::rewrite as nodes;
use crate::plan::host::rewrite::{catalog, set, throwing};
use crate::plan::join::pg::u64_p;
use crate::plan::tail::key_push_filter::key_sublink_impl;
use core::ffi::{c_char, c_void};
use core::ptr;
use sift_abi::pg::NUMERICOID;
use sift_abi::{PgList, PgNode};
use sift_host::SiftError;
use sift_pg_base::pg::planner::live;
use sift_pg_sys::pg as sys;
use sift_pg_sys::pg::RTEKind;

fn pullable_sub(s: NodeOpt<'_>) -> Result<bool, SiftError> {
    let Some(q) = tagged(s).and_then(PgRef::cast::<sys::Query>) else { return Ok(false) };
    Ok(crate::plan::bridge::ast_helpers::simple_select(q) && !q.has_aggs() && throwing::volatile(s.as_ptr())? == 0)
}
fn deep_mutator<'pg>(
    n: NodeOpt<'pg>,
    levels: &mut Vec<NodeOpt<'pg>>,
    unsafe_flag: &mut bool,
) -> Result<NodeOpt<'pg>, SiftError> {
    let _ = crate::plan::host::pg::ast_check_stack()?;
    if n.is_none() || tag_of(typed(n)) == TAG_QUERY {
        return Ok(n);
    }
    if tag_of(typed(n)) == TAG_VAR {
        let v0 = nodes::var(typed(n));
        let lvl = v0[2] as u32 as usize;
        if lvl < levels.len() {
            let outer_idx = levels.len() - 1 - lvl;
            let outer_q = levels[outer_idx];
            let rte = rt_fetch(v0[0] as u32, planner_list(&read::query_rtable(typed(outer_q)).cast()))
                .as_ptr()
                .cast::<PgList>()
                .cast::<c_void>();
            let entry = unsafe { PgRef::from_raw(rte.cast()) };
            let r0 = nodes::rte(entry);
            let rk = r0[0] & 0xFF;
            let mut body = None;
            let mut new_levels: Vec<NodeOpt<'pg>> = levels[..=outer_idx].to_vec();
            if rk == 2 {
                let sq = crate::plan::fields::child!(opt_abi(entry), RangeTblEntry, subquery);
                if pullable_sub(sq)? {
                    body = sq;
                }
            } else if rk == 6 && ((r0[0] >> 19) & 1) == 0 && (r0[2] as usize) < new_levels.len() {
                let cut = new_levels.len() - r0[2] as usize;
                new_levels.truncate(cut);
                if let Some(&top_q) = new_levels.last() {
                    let cname = node_ptr(nodes::rte_source(entry)[1]);
                    for cte in node_list(crate::plan::fields::child!(top_q, Query, cte_list)).iter() {
                        let ct = nodes::cte(u64_p(cte.as_ptr()));
                        let mat = ct[2] & 0xFF;
                        let rec = ((ct[2] >> 8) & 1) != 0;
                        let rc = ct[3] as i64 as i32;
                        let csub = crate::plan::fields::child!(cte, CommonTableExpr, ctequery);
                        if cstr_eq(unsafe { PgRef::from_raw(node_ptr(ct[0])) }, unsafe { PgRef::from_raw(cname) })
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
                    expressions::target_by_resno(crate::plan::fields::child!(body, Query, target_list), att as u64)?
                } else {
                    None
                };
                if att <= 0 || (body.is_some() && te.is_none()) {
                    *unsafe_flag = true;
                    return Ok(n);
                }
                let e = if body.is_some() {
                    crate::plan::fields::child!(te, TargetEntry, expr)
                } else {
                    node_list(crate::plan::fields::child!(opt_abi(entry), RangeTblEntry, joinaliasvars))
                        .get(att as usize - 1)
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
    let _ = crate::plan::host::pg::ast_check_stack()?;
    if throwing::is_const_list(planner_node(&n.as_ptr().cast())) {
        return Ok(false);
    }
    let t = tag_of(typed(n));
    if mode == 3 {
        if t == TAG_AGGREF {
            *aggs = expressions::append(*aggs, n)?;
            return Ok(false);
        }
        if list_member(from, n)? {
            return Ok(false);
        }
        if t == TAG_VAR {
            let v0 = nodes::var(typed(n));
            if (v0[2] as u32) == 0 && ((v0[0] as u32) == rti || (v0[0] as u32) == jrti) {
                return Ok(true);
            }
        }
        return super::any_expr_kid(n, &mut |k| lp_walk(k, rti, jrti, mode, from, aggs));
    }
    if t == TAG_VAR {
        let v0 = nodes::var(typed(n));
        return Ok(match mode {
            2 => (v0[2] as u32) != 0,
            1 => (v0[2] as u32) == 0 && (v0[0] as u32) == rti,
            _ => (v0[2] as u32) == 0 && (v0[0] as u32) == rti && (v0[1] as i64 as i16) <= 0,
        });
    }
    super::any_expr_kid(n, &mut |k| lp_walk(k, rti, jrti, mode, from, aggs))
}
fn lp_mut<'pg>(
    n: NodeOpt<'pg>,
    rti: u32,
    mode: i32,
    from: &[NodeOpt<'pg>],
    to: &[NodeOpt<'pg>],
    sub: NodeOpt<'pg>,
) -> Result<NodeOpt<'pg>, SiftError> {
    if n.is_none() {
        return Ok(None);
    }
    let t = tag_of(typed(n));
    if mode == 0 && t == TAG_VAR {
        let v0 = nodes::var(typed(n));
        if (v0[2] as u32) == 0 && (v0[0] as u32) == rti {
            let te = expressions::target_by_resno(crate::plan::fields::child!(sub, Query, target_list), v0[1])?;
            return expressions::copy_node(crate::plan::fields::child!(te, TargetEntry, expr));
        }
    }
    if mode == 1 && t == TAG_VAR {
        let v0 = nodes::var(typed(n));
        let v1 = nodes::var_source(typed(n));
        if (v0[2] as u32) == 0 && (v0[0] as u32) == rti {
            return expressions::null_const(v0[2] >> 32, v1[0], v0[3]);
        }
    }
    if mode == 2 {
        if t == TAG_AGGREF {
            return Ok(n);
        }
        for (i, &k) in from.iter().enumerate() {
            if pg_equal(typed(n), typed(k))? {
                return expressions::copy_node(to[i]);
            }
        }
    }
    if mode == 3 && t == TAG_AGGREF {
        for (i, &k) in from.iter().enumerate() {
            if k == n || pg_equal(typed(k), typed(n))? {
                return expressions::copy_node(to[i]);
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
    let (ap, bp) = (node_ptr(a), node_ptr(b));
    // SAFETY: every operation receives the query or expression it rewrites as `a`, or null.
    let node = unsafe { borrow_node(ap) };
    match op {
        300 => out[0] = crate::plan::fields::child!(&ap, Query, group_clause).as_ptr() as u64,
        301 => {
            let ge =
                crate::plan::host::pg::sort_expression(node_ptr(b), read::query_target_list(planner_node(&ap)).cast())?;
            out[0] = u64_p(ungroup_expr_impl(node, unsafe { PgRef::from_raw(ge) })?.as_ptr());
        }
        302 => {
            let table = planner_node(&ap).map(|q: PgRef<'_, sift_pg_sys::pg::Query>| q.rtable()).unwrap_or_default();
            out[0] = crate::plan::host::join::complex::tail::table_entry(table, b)
                .map_or(0, |r| u64::from(r.joinmergedcols() as u32));
        }
        303 => {
            let inputs = crate::plan::host::pg::make_or_copy(1, bp)?;
            set::target_list(required_node(&inputs)?, ptr::null_mut());
            // SAFETY: `ap` is a live `Query` node from the dispatch argument.
            let (read, all) = sift_cte_cols_read(node, c as u32, true, None)?;
            let mut kept = ptr::null_mut::<PgNode>();
            let parents = list_make1(ap)?.cast::<PgList>();
            for te in list_ptrs(read::query_target_list(planner_node(&bp)).cast()) {
                let te_u = u64_p(te);
                let t = nodes::target_entry(te_u);
                let rn = t[1] as i64 as i32;
                let kept_col =
                    all || (read.is_some() && bms_is_member(rn, unsafe { PgSet::from_raw(read.as_ptr().cast()) })?);
                if (t[2] >> 32) != 0 || kept_col || throwing::sublink(node_ptr(t[0]))? != 0 {
                    kept = lappend(planner_list(&kept.cast()), te_u)?.as_ptr().cast();
                }
            }
            let r1 = safety::query_qual_may_raise_impl(required_node(&ap)?, planner_node(&inputs))?;
            let r2 = safety::cte_body_expr_may_raise_stack_impl(
                planner_list(&parents.cast()),
                planner_node(&bp),
                planner_node(&kept.cast()),
                PgListRef::NIL,
                true,
            )?;
            list_free(unsafe { PgRef::from_raw(parents.cast()) })?;
            list_free(unsafe { PgRef::from_raw(kept.cast()) })?;
            bms_free(read)?;
            out[0] = u64::from(r1 || r2);
        }
        304 => {
            let mut dummy = None;
            out[0] = u64::from(lp_walk(node, b as u32, 0, c, None, &mut dummy)?);
        }
        305 => {
            let mut levels = vec![node];
            let mut unsf = false;
            let e = deep_mutator(unsafe { borrow_node(bp) }, &mut levels, &mut unsf)?;
            out[0] = if unsf { 0 } else { u64_p(e.as_ptr()) };
        }
        306 => {
            if tag_of(planner_node(&ap)) == TAG_OPER_EXPR {
                let e = nodes::operator(planner_operator(&ap));
                let e_args = node_ptr(e[3]);
                if list_len(planner_node(&e_args)) == 2 {
                    let va = list_first(planner_list(&e_args)).as_ptr().cast::<c_void>();
                    let vb = list_nth(planner_list(&e_args), 1).as_ptr().cast::<c_void>();
                    if tag_of(planner_node(&va.cast())) == TAG_VAR && tag_of(planner_node(&vb.cast())) == TAG_VAR {
                        let (rv, lv) = if read::var_no(va) == b { (va, vb) } else { (vb, va) };
                        let r0 = nodes::var(planner_node(&rv.cast()));
                        let l0 = nodes::var(planner_node(&lv.cast()));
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
            let mut aggs = None;
            let query = required_node::<sift_pg_sys::pg::Query>(&ap)?;
            let jt_q = opt_abi(query.jointree().and_then(|jt| jt.quals()));
            let ug_tl = ungroup_expr_impl(node, opt_abi(query.target_list().node()))?;
            let ug_h = ungroup_expr_impl(node, opt_abi(query.having_qual()))?;
            if !lp_walk(jt_q, b as u32, c as u32, 3, from, &mut aggs)?
                && !lp_walk(ug_tl, b as u32, c as u32, 3, from, &mut aggs)?
                && !lp_walk(ug_h, b as u32, c as u32, 3, from, &mut aggs)?
            {
                out[0] = 1;
                out[1] = u64_p(aggs.as_ptr());
            }
        }
        308 => {
            let (a0, a1) = (nodes::aggregate(planner_node(&ap)), nodes::aggregate_options(planner_node(&ap)));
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
        309 => out[0] = u64::from(((nodes::rte(typed(node))[0] >> 20) & 1) == 0),
        310 => {
            if c == 1 {
                let icoll = nodes::operator(planner_operator(&ap))[2] >> 32;
                let v0 = read::const_value(planner_node(&node_ptr(in_u64[0])));
                let v1 = read::const_value(planner_node(&node_ptr(in_u64[1])));
                out[0] = catalog::call_binary_bool(b, icoll, v0, v1)?;
            } else {
                let eo = nodes::operator(planner_operator(&bp));
                let e_args = node_ptr(eo[3]);
                let a0 = list_first(planner_list(&e_args)).as_ptr().cast::<c_void>();
                let a1 = list_nth(planner_list(&e_args), 1).as_ptr().cast::<c_void>();
                let lv = if read::var_no(a0) == c as u32 as u64 { a1 } else { a0 };
                let lno = read::var_no(lv) as u32;
                let lrte = rt_fetch(lno, planner_list(&read::query_rtable(planner_node(&ap)).cast()))
                    .as_ptr()
                    .cast::<c_void>();
                let r0 = nodes::rte(unsafe { PgRef::from_raw(lrte.cast()) });
                let rk = ((r0[0] >> 8) & 0xFF) as u8;
                let inh = ((r0[0] >> 16) & 1) != 0;
                let has_sub =
                    if rk == RELKIND_RELATION && inh { catalog::attribute_type(r0[1], 0)?.1 != 0 } else { false };
                if (rk == RELKIND_RELATION || rk == RELKIND_PARTITIONED_TABLE) && !has_sub {
                    let key = UniqueIndexKey {
                        expr: unsafe { PgRef::from_raw(lv.cast_const().cast()) },
                        opno: eo[0] as u32,
                        collid: (eo[2] >> 32) as u32,
                        null_safe: false,
                    };
                    let q_quals = make_ands_implicit(
                        (read::from_quals(planner_node(&read::query_jointree(planner_node(&ap)).cast()))).cast(),
                    )?;
                    let all_q = list_concat(list_copy(node_ptr(in_u64[0]))?, q_quals)?;
                    out[0] = u64::from(unique_key_under(r0[1] as u32, lno, &[key], planner_list(&all_q.cast()))?);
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
                let (et, _, ec) = expr_type_mod_coll(node)?;
                let agg = required_node(&ag)?;
                set::agg_function(agg, in_u64[0], in_u64[1]);
                set::agg_collations(agg, u64::from(ec), u64::from(ec));
                set::agg_types(agg, list_make1_oid(et)?, 0);
                set::agg_args(agg, crate::plan::pb::node_list(make_arg_list(a)?));
                set::agg_filter(agg, b);
                set::agg_location(agg, 0, (-1i64) as u64);
                set::agg_numbers(agg, (-1i64) as u64, (-1i64) as u64);
                out[0] = u64_p(ag);
            }
            3 => {
                out[0] = u64_p(
                    lp_mut(
                        unsafe { borrow_node((copy_node(PgRef::from_raw(ap))?).as_ptr()) },
                        b as u32,
                        1,
                        &[],
                        &[],
                        None,
                    )?
                    .as_ptr(),
                )
            }
            4 => {
                out[0] =
                    crate::plan::bridge::pg::make_named_binop(true, b"/\0", NUMERICOID, NUMERICOID, NUMERICOID, a, b)?;
            }
            5 => {
                let cp = copy_node(node)?;
                set::agg_location(required(cp)?, nodes::aggregate_options(typed(cp))[3] & 0xFFFF, (-1i64) as u64);
                out[0] = u64_p((cp).as_ptr());
            }
            _ => {
                let &[
                    join,
                    rti,
                    sub,
                    cte,
                    kvs,
                    ties,
                    pushed,
                    restrictions,
                    group_src,
                    gclauses,
                    group_dst,
                    agg_src,
                    agg_dst,
                    partials,
                ] = in_u64
                else {
                    return Err(SiftError::invalid("invalid lateral aggregation inputs"));
                };
                let rti = rti as u32;
                let join = node_ptr(join);
                let cte = node_ptr(cte);
                let query = unsafe { live::<sift_pg_sys::pg::Query, _>(ap)? };
                let q = opt_abi(Some(query));
                let entry = |index| {
                    crate::plan::host::join::complex::tail::table_entry(query.rtable(), u64::from(index))
                        .ok_or_else(|| SiftError::invalid("invalid lateral range table index"))
                };
                let [sub, kvs, ties, pushed, restrictions, group_src, gclauses, group_dst, agg_src, agg_dst, partials] = unsafe {
                    [sub, kvs, ties, pushed, restrictions, group_src, gclauses, group_dst, agg_src, agg_dst, partials]
                        .map(|word| borrow_node(node_ptr(word)))
                };
                let [gm_from, gm_to, am_from, am_to] = [group_src, group_dst, agg_src, agg_dst].map(leaf::p_list_vec);
                let jrti = (nodes::join(planner_node(&join))[0] >> 32) as u32;
                let rte_entry = entry(rti)?;
                let jrte_entry = entry(jrti)?;
                let rte = rte_entry.as_ptr().cast::<c_void>();
                let jrte = jrte_entry.as_ptr().cast::<c_void>();
                if let Some((_, entry, expr)) = group_entry(Some(query)) {
                    let ge = opt_abi(expr);
                    set::group_exprs(entry, u64_p(lp_mut(ge, 0, 2, &gm_from, &gm_to, None)?.as_ptr()));
                }
                let none = None;
                let remap = |tree: NodeOpt<'_>| {
                    let grouped = lp_mut(tree, 0, 2, &gm_from, &gm_to, none)?;
                    lp_mut(grouped, 0, 3, &am_from, &am_to, none).map(|v| u64_p(v.as_ptr()))
                };
                let q_query = typed::<pg_type::Query>(q);
                let ntl = node_ptr(remap(q_query.and_then(|v| Child::node_opt(v.target_list())))?);
                let nh = remap(q_query.and_then(|v| Child::node_opt(v.having_qual())))?;
                set::target_list(required_node(&ap)?, ntl);
                set::having(a, nh);
                if c != 0 {
                    let tie = node_list(ties).get(0);
                    let args = node_list(
                        tagged(tie).and_then(|n| n.operator()).map(|(_, op)| op).and_then(|v| list_node(v.args())),
                    );
                    let a0 = args.get(0);
                    let lv = if read::var_no(a0.as_ptr()) == u64::from(rti) { args.get(1) } else { a0 };
                    let lno = read::var_no(lv.as_ptr()) as u32;
                    let quals =
                        crate::plan::fields::child!(crate::plan::fields::child!(q, Query, jointree), FromExpr, quals);
                    let dc = expressions::concat(
                        expressions::copy_list(restrictions)?,
                        expressions::implicit_and_list(quals)?,
                    )?;
                    let key = lp_mut(node_list(kvs).get(0), rti, 0, &[], &[], sub)?;
                    let rte = entry(lno)?;
                    let sl = key_sublink_impl(query, rte, lno, lv, key, tie, dc)?;
                    let sq = read::from_quals(planner_node(&read::query_jointree(typed(sub)).cast()));
                    set::query_quals(
                        required(sub)?,
                        make_ands_explicit(lappend(
                            unsafe { PgListRef::from_raw((make_ands_implicit(sq.cast())?).cast()) },
                            sl,
                        )?)?,
                    );
                    set::has_sublinks(required(sub)?, 1);
                }
                let mut tl = PgListRef::NIL;
                let mut resno = 0i16;
                let sub_orig_tl = read::query_target_list(typed(sub)).cast::<c_void>();
                for rv in list_ptrs(kvs.as_ptr().cast()) {
                    let att = read::var_attno(rv);
                    let te_orig = crate::plan::host::pg::ast_tle_by_resno(sub_orig_tl.cast(), att as i64);
                    resno += 1;

                    let te = tlist_add(
                        &mut tl,
                        copy_object(opt_abi(planner_node::<sift_pg_sys::Node>(
                            &(read::tle_expr(planner_node(&te_orig))).cast(),
                        )))?,
                        pstrdup_bytes(format!("k{resno}").as_bytes())?,
                        false,
                    )?;

                    let gc = lappend(
                        typed(sub).map(|q: PgRef<'_, sift_pg_sys::pg::Query>| q.group_clause()).unwrap_or_default(),
                        add_sort_clause_impl(te, tl, false)?,
                    )?;
                    set::group_clause(required(sub)?, (gc).as_ptr());
                    set::var_source(u64_p(rv), read::var_no(rv), i64::from(resno) as u64);
                }
                for (&e, gcl) in gm_from.iter().zip(list_ptrs(gclauses.as_ptr())) {
                    let g = copy_node(unsafe { PgRef::from_raw(gcl) })?;
                    resno += 1;
                    let te = tlist_add(
                        &mut tl,
                        u64_p(lp_mut(e, rti, 0, &[], &[], sub)?.as_ptr()),
                        pstrdup_bytes(format!("g{resno}").as_bytes())?,
                        false,
                    )?;
                    let sref = throwing::assign_group_ref(te.as_ptr(), tl.as_ptr().cast())?;
                    let g0 = nodes::sort_group(u64_p((g).as_ptr()));
                    set::sort_operators(required(g)?, sref, (g0[1] & 0xFFFF_FFFF) | (g0[2] << 32));
                    let gc = lappend(
                        typed(sub).map(|q: PgRef<'_, sift_pg_sys::pg::Query>| q.group_clause()).unwrap_or_default(),
                        u64_p((g).as_ptr()),
                    )?;
                    set::group_clause(required(sub)?, (gc).as_ptr());
                }
                for pa in node_list(partials).iter() {
                    resno += 1;
                    tlist_add(
                        &mut tl,
                        u64_p(lp_mut(pa, rti, 0, &[], &[], sub)?.as_ptr()),
                        pstrdup_bytes(format!("p{resno}").as_bytes())?,
                        false,
                    )?;
                }
                for pc in node_list(pushed).iter() {
                    let sq = read::from_quals(planner_node(&read::query_jointree(typed(sub)).cast()));
                    let nq = make_ands_explicit(lappend(
                        unsafe { PgListRef::from_raw((make_ands_implicit(sq.cast())?).cast()) },
                        u64_p(lp_mut(pc, rti, 0, &[], &[], sub)?.as_ptr()),
                    )?)?;
                    set::query_quals(required(sub)?, nq);
                }
                set::target_list(required(sub)?, tl.as_ptr().cast());
                set::has_aggs(required(sub)?, 1);
                let nleft = jrte_entry.joinleftcols().len() as i32;
                let mut aliases =
                    list_copy_head(unsafe { PgRef::from_raw(jrte_entry.joinaliasvars().as_ptr().cast()) }, nleft)?;
                let jnames = list_copy_head(
                    unsafe { PgRef::from_raw(nodes::column_names(Some(jrte_entry)).as_ptr().cast()) },
                    nleft,
                )?;
                let (mut names, mut right) = (ptr::null_mut::<PgNode>(), PgIntList::NIL);
                for te in list_ptrs(tl.as_ptr().cast()) {
                    let t = nodes::target_entry(u64_p(te));
                    names = (lappend(
                        planner_list(&names.cast()),
                        throwing::make_string(unsafe { PgRef::from_raw((node_ptr(t[3])).cast()) })?,
                    )?)
                    .as_ptr()
                    .cast();
                    right = lappend_int(right, t[1] as i32)?;
                    aliases = lappend(
                        crate::plan::pb::node_list(aliases),
                        throwing::var_from_entry(u64::from(rti), planner_node(&te.cast()))?,
                    )?;
                }
                if !cte.is_null() {
                    set::cte_list(
                        required_node(&node_ptr(a))?,
                        planner_list(&crate::plan::host::pg::delete_ptr(
                            (read::query_cte_list(planner_node(&ap)).cast::<c_void>()).cast(),
                            cte,
                        )?),
                    );
                    set::rte_kind(rte_entry, RTEKind::RTE_SUBQUERY);
                    set::subquery(required_node(&rte.cast())?, sub.as_ptr());
                    set::cte_name(required_node(&rte.cast())?, ptr::null_mut());
                    set::column_types(rte_entry, PgOidList::NIL, PgIntList::NIL);
                    set::column_values(rte_entry, PgOidList::NIL, rte_entry.values_lists());
                }
                let r_aname: *mut PgNode = rte_entry
                    .eref()
                    .and_then(|e| e.aliasname())
                    .map_or(ptr::null_mut(), |n| n.as_ptr().cast_mut().cast());
                set::eref(
                    required_node(&rte.cast())?,
                    throwing::make_alias(unsafe { PgRef::from_raw(r_aname.cast()) }, planner_list(&names.cast()))?,
                );
                set::clear_alias_columns(rte_entry);
                unsafe {
                    set::join_alias_vars(jrte_entry, PgListRef::from_raw(aliases.as_ptr().cast()), Some(right));
                }
                let j_aname: *mut PgNode = jrte_entry
                    .eref()
                    .and_then(|e| e.aliasname())
                    .map_or(ptr::null_mut(), |n| n.as_ptr().cast_mut().cast());
                set::eref(
                    required_node(&jrte.cast())?,
                    throwing::make_alias(
                        unsafe { PgRef::from_raw(j_aname.cast()) },
                        planner_list(&(list_concat((jnames).as_ptr(), names.cast())?).cast()),
                    )?,
                );
                set::clear_alias_columns(jrte_entry);
                let jq = make_ands_implicit(read::join_quals(planner_node(&join)).cast())?;
                let rem = crate::plan::host::pg::difference(jq, pushed.as_ptr())?;
                set::join_quals(required_node(&join)?, make_ands_explicit(unsafe { PgRef::from_raw(rem) })?);
            }
        },
        _ => {}
    }
    Ok(out)
}
pub fn sift_agg_left_join_partials(q: Option<PgRef<'_, sys::Query>>) -> Result<bool, sift_host::SiftError> {
    let Some(q) = q else { return Ok(false) };
    PlanRestHost::run_query_entry(5, &lp_ext_dispatch, q)
}

use sift_pg_sys::pg as pg_type;
