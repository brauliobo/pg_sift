#![cfg(feature = "host-pg")]
use super::leaf::{child, node_list};
use crate::pg::NodeOpt;
use crate::pg::borrow_node;
use crate::plan::abi::join;
use crate::plan::bridge::ast_helpers;
use crate::plan::bridge::pg_ast::{NodePtr, pg_equal};
use crate::plan::consts::{F_INT2_JSONB, F_INT4_JSONB, F_INT8_JSONB, F_UNNEST_ANYARRAY};
use crate::plan::cte::leaf::{
    FD_AGG_FILTER, FD_AGG_LVLSUP, FD_ALIAS_COLNAMES, FD_CVIO_ARG, FD_FE_ARGS, FD_FROM_LIST, FD_FROM_QUALS,
    FD_JOIN_LARG, FD_JOIN_QUALS, FD_JOIN_RARG, FD_JOIN_RTI, FD_JOIN_TYPE, FD_NTEST_ARG, FD_NTEST_LOC, FD_NTEST_TYPE,
    FD_OPER_ARGS, FD_Q_HAVING, FD_Q_JOINTREE, FD_Q_LIMIT_CNT, FD_Q_TLIST, FD_RELABEL_ARG, FD_RTE_EREF, FD_RTE_JTYPE,
    FD_RTE_LATERAL, FD_RTE_SUBQUERY, FD_RTF_EXPR, FD_RTR_RTI, FD_SL_SUBSELECT, FD_SL_TESTEXPR, FD_TE_EXPR, FD_TE_RESNO,
    FD_VAR_LVLSUP, FD_VAR_NULLING, NK_AGGREF, NK_CONST, NK_CVIO, NK_FUNC, NK_OP, NK_QUERY, NK_RELABEL, NK_SUBLINK,
    NK_VAR, PG_JOIN_INNER, PG_JOIN_LEFT, PG_NTEST_IS_NOT_NULL, PL_DEFAULT_COLLATION_OID, QTW_IGNORE_CTE_SUBQUERIES,
    QTW_IGNORE_JOINALIASES, QTW_IGNORE_RANGE_TABLE, arr_get, arr_set, fd_addr, fd_get, fd_ptr, fd_set, fd_set_ptr,
    node_tags, p_bms_free, p_bms_member, p_bms_members, p_lappend, p_list_free, p_list_len, p_list_nth, p_list_slice,
    with_cstr,
};
use crate::plan::cte::tree::{WalkCtrl, make_null_const_like, make_tle, make_var, mutate, walk_children, walk_expr};
use crate::plan::host::client::read;
use crate::plan::host::cte::expressions;
use crate::plan::host::pg;
use crate::plan::host::scope::shape::checks;
use crate::plan::join::pg::u64_p;
use crate::plan::unnest::jsonb;
use core::ptr;
use sift_abi::PgNode;
use sift_abi::pg::{BOOLOID, INT8OID, TEXTOID};
use sift_host::SiftError;
use sift_pg_base::pg::borrow::PgRef;

use sift_vec::cte_plan::lateral_engine::{
    run_drop_level, run_inline_laterals, run_inline_mappings, run_lateral_raising_ok, run_place_dimension_unnests,
};
use sift_vec::cte_plan::pg::PgAstHost;

struct InlineSpec<'pg> {
    rti: u32,
    outer_oj: u32,
    elem_rti: u32,
    dim_rti: u32,
    cols: Vec<NodeOpt<'pg>>,
}

fn split_null_mut_rec<'pg>(
    node: NodeOpt<'pg>,
    elem_rti: u32,
    dim_rti: u32,
    elem_null: NodeOpt<'pg>,
    dim_null: NodeOpt<'pg>,
    depth: i32,
) -> Result<NodeOpt<'pg>, SiftError> {
    if node.is_none() {
        return Ok(None);
    }
    let (_, k, _) = node_tags(node.node());
    if k == NK_QUERY {
        return mutate(node, Some(0), |c| {
            split_null_mut_rec(c, elem_rti, dim_rti, elem_null, dim_null, depth + 1).map(Some)
        });
    }
    mutate(node, None, |current| {
        let n = current.node();
        let (_, nk, _) = node_tags(n);
        if nk == NK_VAR {
            let v = expressions::copy_node(current)?;
            if read::var_levelsup(v.node()) as i32 == depth {
                let vno = read::var_no(v.node()) as u32;
                let nr = super::leaf::child(v, FD_VAR_NULLING);
                if vno == dim_rti {
                    fd_set_ptr(v.node(), FD_VAR_NULLING, expressions::bitmap_union(nr, dim_null)?.node());
                } else if vno == elem_rti {
                    fd_set_ptr(v.node(), FD_VAR_NULLING, expressions::bitmap_union(nr, elem_null)?.node());
                }
            }
            return Ok(Some(v));
        }
        if nk == NK_QUERY {
            return Ok(Some(split_null_mut_rec(current, elem_rti, dim_rti, elem_null, dim_null, depth)?));
        }
        Ok(None)
    })
}

fn inline_mut_rec<'pg>(
    node: NodeOpt<'pg>,
    spec: &InlineSpec<'pg>,
    depth: i32,
    qtw_flags: u64,
) -> Result<NodeOpt<'pg>, SiftError> {
    if node.is_none() {
        return Ok(None);
    }
    let (_, k, _) = node_tags(node.node());
    if k == NK_QUERY {
        return mutate(node, Some(qtw_flags), |c| inline_mut_rec(c, spec, depth + 1, 0).map(Some));
    }
    mutate(node, None, |current| {
        let n = current.node();
        let (_, nk, _) = node_tags(n);
        if nk == NK_VAR && read::var_levelsup(n) as i32 == depth && read::var_no(n) as u32 == spec.rti {
            let att = read::var_attno(n) as i32;
            if att >= 1
                && let Some(&col_expr) = spec.cols.get((att - 1) as usize)
                && col_expr.is_some()
            {
                let col = expressions::copy_node(col_expr)?;
                let vnull = super::leaf::child(current, FD_VAR_NULLING);
                let r = if spec.dim_rti != 0 && spec.outer_oj != 0 {
                    let e_null = expressions::bitmap_delete(expressions::bitmap_copy(vnull)?, u64::from(spec.rti))?;
                    let d_null = expressions::bitmap_delete(
                        expressions::bitmap_delete(expressions::bitmap_copy(vnull)?, u64::from(spec.rti))?,
                        u64::from(spec.outer_oj),
                    )?;
                    split_null_mut_rec(col, spec.elem_rti, spec.dim_rti, e_null, d_null, 0)?
                } else {
                    let sing = expressions::bitmap_singleton(u64::from(spec.rti))?;
                    expressions::add_nulling(col, sing, vnull)?
                };
                pg::ast_increment_levels(r.node(), i64::from(depth), 0)?;
                return Ok(Some(r));
            }
        }
        if nk == NK_QUERY {
            return Ok(Some(inline_mut_rec(current, spec, depth, 0)?));
        }
        Ok(None)
    })
}

fn cols_walk_rec<'pg>(
    node: NodeOpt<'pg>,
    rti: u32,
    jrti: u32,
    raising: NodeOpt<'pg>,
    depth: i32,
    whole: &mut bool,
    read: &mut NodeOpt<'pg>,
) -> Result<(), SiftError> {
    if node.is_none() {
        return Ok(());
    }
    pg::ast_check_stack()?;
    if expressions::const_list(node)? != 0 {
        return Ok(());
    }
    let (_, k, _) = node_tags(node.node());
    if k == NK_VAR && read::var_levelsup(node.node()) as i32 == depth {
        let vno = read::var_no(node.node()) as u32;
        if jrti != 0 && vno == jrti {
            *whole = true;
        }
        if vno == rti {
            let att = read::var_attno(node.node()) as i32;
            if att <= 0 {
                *whole = true;
            } else if p_bms_member(raising.node(), att) {
                *read = expressions::bitmap_add(*read, att as u64)?;
            }
            return Ok(());
        }
    }
    if k == NK_QUERY {
        for c in walk_children(node, true, 0)? {
            cols_walk_rec(c, rti, jrti, raising, depth + 1, whole, read)?;
        }
        return Ok(());
    }
    for c in walk_children(node, false, 0)? {
        cols_walk_rec(c, rti, jrti, raising, depth, whole, read)?;
    }
    Ok(())
}

fn always_read_rec<'pg>(n: NodeOpt<'pg>, rti: u32, always: &mut NodeOpt<'pg>) -> Result<(), SiftError> {
    if n.is_none() {
        return Ok(());
    }
    let (_, k, _) = node_tags(n.node());
    if k == NK_VAR {
        if read::var_levelsup(n.node()) == 0 && read::var_no(n.node()) as u32 == rti {
            let att = read::var_attno(n.node()) as i32;
            if att > 0 {
                *always = expressions::bitmap_add(*always, att as u64)?;
            }
        }
    } else if k == NK_FUNC || k == NK_OP {
        let args = child(n, if k == NK_FUNC { FD_FE_ARGS } else { FD_OPER_ARGS });
        for a in node_list(args).iter() {
            always_read_rec(a, rti, always)?;
        }
    } else if k == NK_RELABEL {
        always_read_rec(crate::plan::cte::leaf::child(n, FD_RELABEL_ARG), rti, always)?;
    } else if k == NK_CVIO {
        always_read_rec(crate::plan::cte::leaf::child(n, FD_CVIO_ARG), rti, always)?;
    }
    Ok(())
}

fn agg_args_walk<'pg>(node: NodeOpt<'pg>, rti: u32, always: &mut NodeOpt<'pg>) -> Result<(), SiftError> {
    super::tree::visit_nodes(node, None, |agg, k| {
        let n = agg.node();
        if k == NK_QUERY {
            return Ok(WalkCtrl::Skip);
        }
        if k == NK_AGGREF && fd_get(n, FD_AGG_LVLSUP) == 0 {
            if fd_ptr(n, FD_AGG_FILTER).is_null() {
                for te in node_list(child(agg, sift_plan_ir::field_ids::FD_AGGREF_ARGS)).iter() {
                    always_read_rec(super::leaf::child(te, super::leaf::FD_TE_EXPR), rti, always)?;
                }
            }
            return Ok(WalkCtrl::Skip);
        }
        Ok(WalkCtrl::Recurse)
    })?;
    Ok(())
}

fn lifted_expr<'pg>(e: NodeOpt<'pg>) -> Result<NodeOpt<'pg>, SiftError> {
    let cp = expressions::copy_node(e)?;
    pg::ast_increment_levels(cp.node(), -1, 1)?;
    Ok(cp)
}

fn output_of(s: NodeOpt<'_>, rte: NodeOpt<'_>, e: NodeOpt<'_>, name: &str) -> Result<i16, SiftError> {
    let mut at = 0usize;
    let tlist = super::leaf::child(s, FD_Q_TLIST);
    for o_node in super::leaf::node_list(super::leaf::child(s, super::leaf::FD_Q_TLIST)).iter() {
        let o = o_node.node();
        let rj = read::tle_resjunk(o) != 0;
        if !rj && pg_equal(super::leaf::child(o_node, super::leaf::FD_TE_EXPR), e)? {
            return Ok(read::tle_resno(o) as i16);
        }
        if !rj {
            at += 1;
        }
    }
    let te = make_tle(expressions::copy_node(e)?, (at + 1) as i16, Some(name), false)?;
    let new_tl = expressions::insert(tlist, at as u64, te)?.node();
    fd_set_ptr(s.node(), FD_Q_TLIST, new_tl);
    let eref = fd_ptr(rte.node(), FD_RTE_EREF);
    let sn = with_cstr(name, |sp| expressions::make_string(sp).map(|p: NodeOpt<'_>| p.node()))?;
    fd_set_ptr(eref, FD_ALIAS_COLNAMES, p_lappend(fd_ptr(eref, FD_ALIAS_COLNAMES), sn)?);
    for (idx, &o) in p_list_slice(new_tl).iter().enumerate() {
        fd_set(o, FD_TE_RESNO, (idx + 1) as u64);
    }
    Ok(read::tle_resno(te.node()) as i16)
}

fn hoist_mut<'pg>(node: NodeOpt<'pg>, rti: u32, s: NodeOpt<'pg>, rte: NodeOpt<'pg>) -> Result<NodeOpt<'pg>, SiftError> {
    mutate(node, None, |current| {
        let n = current.node();
        if node_tags(n).1 == NK_VAR {
            let lvl = read::var_levelsup(n);
            if lvl == 0 {
                let att = output_of(s, rte, current, "sift_col")?;
                let v = make_var(
                    rti,
                    att,
                    read::var_type(n) as u32,
                    expressions::expression_info(current)?[1] as i32,
                    read::var_collid(n) as u32,
                    0,
                )?;
                return Ok(Some(v));
            }
            let cp = expressions::copy_node(current)?;
            fd_set(cp.node(), FD_VAR_LVLSUP, lvl - 1);
            return Ok(Some(cp));
        }
        Ok(None)
    })
}

fn gate_each_expr<'pg>(elem_rti: u32, dim_rti: u32, e: NodeOpt<'pg>) -> Result<NodeOpt<'pg>, SiftError> {
    let null_without = if node_tags(e.node()).1 == NK_VAR {
        let vno = read::var_no(e.node()) as u32;
        read::var_levelsup(e.node()) == 0 && (vno == elem_rti || vno == dim_rti)
    } else if checks::nonstrict(e)? != 0 {
        false
    } else {
        let rels = expressions::varnos(e)?.node();
        p_bms_member(rels, elem_rti as i32) || p_bms_member(rels, dim_rti as i32)
    };
    if null_without {
        return Ok(e);
    }
    let nt = expressions::new_null_test()?.node();
    fd_set_ptr(nt, FD_NTEST_ARG, make_var(elem_rti, 1, TEXTOID, -1, PL_DEFAULT_COLLATION_OID, 0)?.node());
    fd_set(nt, FD_NTEST_TYPE, PG_NTEST_IS_NOT_NULL);
    fd_set(nt, FD_NTEST_LOC, (-1i32) as i64 as u64);
    checks::case_when(u64_p(nt), e)
}

fn reads_walk_rec(node: NodeOpt<'_>, rti: u32, jrti: u32, around: NodeOpt<'_>, level: i32) -> Result<bool, SiftError> {
    crate::plan::cte::tree::walk_with_depth(node, level, QTW_IGNORE_JOINALIASES, &mut |current, d| {
        let n = current.as_ptr();
        if node_tags(n).1 == NK_VAR {
            let vno = read::var_no(n) as u32;
            let hit = read::var_levelsup(n) as i32 == d
                && (vno == rti || (jrti != 0 && vno == jrti) || p_bms_member(around.node(), vno as i32));
            return Ok(if hit { WalkCtrl::Stop } else { WalkCtrl::Skip });
        }
        Ok(WalkCtrl::Recurse)
    })
}

fn slot_op(c: i32, node: NodeOpt<'_>, value: u64) -> Result<[u64; 4], SiftError> {
    let mut out = [0u64; 4];
    let slot = node.map_or(ptr::null_mut(), PgRef::as_ptr);
    match c {
        0 => out[0] = arr_get(slot, 8, 0, false),
        1 => {
            out[0] = u64_p(fd_addr(slot, FD_JOIN_LARG));
            out[1] = u64_p(fd_addr(slot, FD_JOIN_RARG));
        }
        -1 => arr_set(slot, 8, 0, value)?,
        k if k >= 2 => out[0] = u64_p(expressions::list_slot(node, (k - 2) as u64)?),
        _ => {}
    }
    Ok(out)
}

struct LatHost;
impl PgAstHost for LatHost {
    type Error = SiftError;
    fn ast(&self) -> &impl sift_vec::cte_plan::pg::CteRead<Error = SiftError> {
        &crate::plan::bridge::pg_ast::PgCteHost(core::marker::PhantomData)
    }
    fn ext(
        &self,
        op: u32,
        a: u64,
        b: u64,
        c: i32,
        in_u64: &[u64],
        in_i32: &[i32],
        _io_u8: &mut [u8],
    ) -> Result<[u64; 4], SiftError> {
        let mut out = [0u64; 4];
        let a_ptr = crate::pg::node_ptr(a);
        let b_ptr = crate::pg::node_ptr(b);
        let arg = |idx: usize| crate::pg::node_ptr(in_u64.get(idx).copied().unwrap_or(0));
        if op == 400 {
            // SAFETY: slot operations receive a live join or list node as `a`.
            return slot_op(c, unsafe { borrow_node(a_ptr) }, b);
        }
        // SAFETY: every other operation passes the query it is rewriting as `a`, then its nodes.
        let (query, first, second) = unsafe { (borrow_node(a_ptr), borrow_node(arg(0)), borrow_node(arg(1))) };
        match op {
            401 => {
                let ev = pg::evaluate_node(0, fd_ptr(a_ptr, FD_Q_LIMIT_CNT))?;
                if ev.ok != 0 && !ev.node.is_null() && node_tags(ev.node).1 == NK_CONST {
                    let ci = pg::constant_value(ev.node, 0)?;
                    out[0] = u64::from(ci.is_null == 0 && ci.ty as u32 == INT8OID && ci.value == 1);
                }
            }
            402 | 411 => {
                let mut whole = false;
                let mut read_cols = None;
                if op == 411 {
                    for ch in walk_children(query, true, QTW_IGNORE_JOINALIASES)? {
                        cols_walk_rec(ch, c as u32, b as u32, None, 0, &mut whole, &mut read_cols)?;
                    }
                    out[0] = u64::from(whole);
                } else {
                    let raising = super::leaf::p_i32s_to_bms(in_i32)?;
                    let tl = super::leaf::child(query, FD_Q_TLIST);
                    let hv = super::leaf::child(query, FD_Q_HAVING);
                    for input in [tl, hv] {
                        cols_walk_rec(input, c as u32, b as u32, raising, 0, &mut whole, &mut read_cols)?;
                    }
                    let mut always = None;
                    let groups = super::leaf::node_list(super::leaf::child(query, super::leaf::FD_Q_GCLAUSE));
                    for sgc in groups.iter() {
                        let e = expressions::sort_expression(sgc, tl)?;
                        let ug = checks::ungroup_expr(query, e)?;
                        always_read_rec(ug, c as u32, &mut always)?;
                    }
                    for input in [tl, hv] {
                        agg_args_walk(input, c as u32, &mut always)?;
                    }
                    out[0] = expressions::bitmap_subset(read_cols, always)?;
                    for set in [raising, read_cols, always] {
                        p_bms_free(set.node());
                    }
                }
            }
            403 => {
                let (j, rte) = (arg(0), second);
                let mode = in_u64.get(2).copied().unwrap_or(0);
                let sub = super::leaf::child(rte, FD_RTE_SUBQUERY);
                let jrti = fd_get(j, FD_JOIN_RTI) as u32;
                let mut cols: Vec<NodeOpt<'_>> = Vec::new();
                if mode == 0 {
                    let found_att = output_of(sub, rte, expressions::bool_const(1)?, "sift_found")?;
                    let found = make_var(c as u32, found_att, BOOLOID, -1, 0, 0)?;
                    let targets = super::leaf::node_list(super::leaf::child(sub, super::leaf::FD_Q_TLIST));
                    cols.resize(targets.len(), None);
                    for &idx in in_i32 {
                        let index = (idx - 1) as usize;
                        let te = targets.get(index);
                        let orig = super::leaf::child(te, FD_TE_EXPR);
                        let hoisted = hoist_mut(orig, c as u32, sub, rte)?;
                        cols[index] = checks::case_when(u64_p(found.node()), hoisted)?;
                        fd_set_ptr(te.node(), FD_TE_EXPR, make_null_const_like(orig)?);
                    }
                } else {
                    let sub_quals = super::leaf::child(super::leaf::child(sub, FD_Q_JOINTREE), FD_FROM_QUALS);
                    let jtype = fd_get(j, FD_JOIN_TYPE);
                    let targets = super::leaf::node_list(super::leaf::child(sub, super::leaf::FD_Q_TLIST));
                    for te in targets.iter() {
                        let e = lifted_expr(super::leaf::child(te, FD_TE_EXPR))?;
                        let col = if sub_quals.is_some() && jtype == PG_JOIN_LEFT {
                            checks::case_when(u64_p(lifted_expr(sub_quals)?.node()), e)?
                        } else {
                            e
                        };
                        cols.push(col);
                    }
                    if jtype == PG_JOIN_INNER {
                        let qjt = super::leaf::child(query, FD_Q_JOINTREE);
                        let mut conds = expressions::implicit_and_list(super::leaf::child(qjt, FD_FROM_QUALS))?;
                        let jq = super::leaf::child(first, FD_JOIN_QUALS);
                        if jq.is_some() {
                            conds = expressions::append(conds, jq)?;
                        }
                        if sub_quals.is_some() {
                            conds = expressions::append(conds, lifted_expr(sub_quals)?)?;
                        }
                        fd_set_ptr(
                            qjt.node(),
                            FD_FROM_QUALS,
                            if conds.is_none() { ptr::null_mut() } else { expressions::explicit_ands(conds)?.node() },
                        );
                    }
                    if jrti != 0 {
                        let jrte = p_list_nth(read::query_rtable(a_ptr).cast(), (jrti - 1) as usize);
                        fd_set(jrte, FD_RTE_JTYPE, PG_JOIN_INNER);
                    }
                    arr_set(b_ptr, 8, 0, fd_get(j, FD_JOIN_LARG))?;
                }
                let spec = InlineSpec { rti: c as u32, outer_oj: 0, elem_rti: 0, dim_rti: 0, cols };
                let new_q = inline_mut_rec(query, &spec, -1, 0)?.node();
                let q_sz = (expressions::plan_sizes()? >> 32) & 0xffff;
                expressions::copy_bytes(a_ptr, new_q, q_sz)?;
            }
            404 => {
                let rls = checks::rte_has_rls(unsafe { borrow_node(b_ptr) }, first)? != 0;
                if !rls {
                    let mut ur = join::CSiftAggElemRte::default();
                    // SAFETY: the lateral pass supplies a live range function and its input.
                    let valid = unsafe {
                        jsonb::unnest_rte_function_inner(
                            sift_pg_base::pg::planner::live(arg(1))?,
                            PgRef::from_raw(arg(2).cast()),
                            &mut ur,
                        )?
                    };
                    if valid {
                        let l2 = crate::plan::bridge::pg_ast::pg_list_from([
                            super::leaf::child(query, FD_Q_TLIST),
                            super::leaf::child(query, FD_Q_HAVING),
                        ])?;
                        let cast = walk_expr(l2.node(), false, &mut |n| {
                            if node_tags(n).1 == NK_FUNC {
                                let fid = read::func_id(n) as u32;
                                if matches!(fid, F_INT2_JSONB | F_INT4_JSONB | F_INT8_JSONB) {
                                    let a0 = p_list_nth(read::func_args(n).cast(), 0);
                                    if node_tags(a0).1 == NK_VAR
                                        && read::var_levelsup(a0) == 0
                                        && read::var_no(a0) as i32 == c
                                    {
                                        return Ok(WalkCtrl::Stop);
                                    }
                                }
                            }
                            Ok(WalkCtrl::Recurse)
                        })?;
                        p_list_free(l2.node());
                        out[0] = u64::from(!cast);
                        out[1] = u64::from(
                            !cast
                                && matches!(
                                    ur.r#fn,
                                    crate::plan::consts::SAGG_E_EACH | crate::plan::consts::SAGG_E_EACH_TEXT
                                ),
                        );
                    }
                }
            }
            405 => {
                let outer = arg(0);
                let subquery = expressions::copy_node(second)?;
                let s = subquery.node();
                let nrt = p_list_len(read::query_rtable(a_ptr).cast()) as i32;
                pg::ast_offset_vars(s, i64::from(nrt), 0)?;
                pg::ast_increment_levels(s, -1, 1)?;
                let map = p_list_nth(fd_ptr(fd_ptr(s, FD_Q_JOINTREE), FD_FROM_LIST), 0);
                let elem_rti = fd_get(fd_ptr(map, FD_JOIN_LARG), FD_RTR_RTI) as u32;
                let dim_rti = fd_get(fd_ptr(map, FD_JOIN_RARG), FD_RTR_RTI) as u32;
                let is_left = fd_get(outer, FD_JOIN_TYPE) == PG_JOIN_LEFT;
                let mut cols = Vec::new();
                for te in node_list(child(subquery, FD_Q_TLIST)).iter() {
                    let e = super::leaf::child(te, super::leaf::FD_TE_EXPR);
                    cols.push(if is_left { gate_each_expr(elem_rti, dim_rti, e)? } else { e });
                }
                fd_set_ptr(outer, FD_JOIN_RARG, fd_ptr(map, FD_JOIN_LARG));
                fd_set_ptr(map, FD_JOIN_LARG, outer);
                arr_set(b_ptr, 8, 0, u64_p(map))?;
                pg::ast_combine_tables(a_ptr, s)?;
                let erte = p_list_nth(read::query_rtable(a_ptr).cast(), (elem_rti - 1) as usize);
                fd_set(erte, FD_RTE_LATERAL, 1);
                let spec = InlineSpec {
                    rti: c as u32,
                    outer_oj: if is_left { fd_get(outer, FD_JOIN_RTI) as u32 } else { 0 },
                    elem_rti: if is_left { elem_rti } else { 0 },
                    dim_rti: if is_left { dim_rti } else { 0 },
                    cols,
                };
                let new_q = inline_mut_rec(query, &spec, -1, QTW_IGNORE_CTE_SUBQUERIES)?.node();
                let q_sz = (expressions::plan_sizes()? >> 32) & 0xffff;
                expressions::copy_bytes(a_ptr, new_q, q_sz)?;
            }
            406 => {
                let f = fd_ptr(a_ptr, FD_RTF_EXPR);
                if node_tags(f).1 == NK_FUNC && read::func_id(f) as u32 == F_UNNEST_ANYARRAY {
                    out[0] = 1;
                    out[1] = u64_p(p_list_nth(read::func_args(f).cast(), 0));
                }
            }
            407 => {
                let j = arg(0);
                let member = arg(1);
                let arr = arg(2);
                let crossed = crate::plan::cte::leaf::p_i32s_to_bms(in_i32)?;
                let nr = read::var_nulling(arr).cast::<PgNode>();
                fd_set_ptr(
                    arr,
                    FD_VAR_NULLING,
                    expressions::bitmap_remove(expressions::bitmap_copy(unsafe { borrow_node(nr) })?, crossed)?.node(),
                );
                arr_set(b_ptr, 8, 0, fd_get(j, FD_JOIN_LARG))?;
                fd_set_ptr(j, FD_JOIN_LARG, crate::pg::node_ptr(arr_get(member, 8, 0, false)));
                arr_set(member, 8, 0, u64_p(j))?;
                if crossed.is_some() {
                    ast_helpers::add_nulling_relids_impl(a_ptr, c as u32, crossed.node())?;
                }
            }
            408 => {
                let around = crate::plan::cte::leaf::p_i32s_to_bms(in_i32)?;
                let l2 = crate::plan::bridge::pg_ast::pg_list_from([first, second])?;
                let mut bad = checks::dropped_raises(query, l2)? != 0;
                p_list_free(l2.node());
                if !bad {
                    let quals = fd_get(b_ptr, FD_JOIN_QUALS);
                    fd_set(b_ptr, FD_JOIN_QUALS, 0);
                    let jrti = fd_get(b_ptr, FD_JOIN_RTI) as u32;
                    let found = (|| -> Result<bool, SiftError> {
                        for ch in walk_children(query, true, QTW_IGNORE_JOINALIASES)? {
                            if reads_walk_rec(ch, c as u32, jrti, around, 0)? {
                                return Ok(true);
                            }
                        }
                        Ok(false)
                    })();
                    fd_set(b_ptr, FD_JOIN_QUALS, quals);
                    bad = found?;
                }
                p_bms_free(around.node());
                out[0] = u64::from(bad);
            }
            409 => {
                let rte = p_list_nth(read::query_rtable(a_ptr).cast(), (c as usize).saturating_sub(1));
                fd_set(rte, FD_RTE_JTYPE, PG_JOIN_INNER);
            }
            410 => {
                let mut qs = None;
                let drop_sl = c != 0;
                fn collect_q<'pg>(n: NodeOpt<'pg>, drop_sl: bool, qs: &mut NodeOpt<'pg>) -> Result<(), SiftError> {
                    super::tree::visit_nodes(n, None, |x, k| {
                        if k == NK_SUBLINK {
                            let sub = super::leaf::child(x, FD_SL_SUBSELECT);
                            if sub.is_some() && node_tags(sub.node()).1 == NK_QUERY {
                                *qs = expressions::append(*qs, sub)?;
                            }
                            if drop_sl {
                                collect_q(super::leaf::child(x, FD_SL_TESTEXPR), drop_sl, qs)?;
                                return Ok(WalkCtrl::Skip);
                            }
                        }
                        if k == NK_QUERY {
                            *qs = expressions::append(*qs, x)?;
                            return Ok(WalkCtrl::Skip);
                        }
                        Ok(WalkCtrl::Recurse)
                    })?;
                    Ok(())
                }
                super::tree::visit_nodes(query, Some(QTW_IGNORE_RANGE_TABLE | QTW_IGNORE_CTE_SUBQUERIES), |x, _| {
                    collect_q(x, drop_sl, &mut qs)?;
                    Ok(WalkCtrl::Skip)
                })?;
                out[0] = u64_p(qs.node());
            }
            _ => {}
        }
        Ok(out)
    }
}

pub fn lateral_inline_laterals_rs(q: u64) -> Result<bool, SiftError> {
    if q == 0 {
        return Ok(false);
    }
    let mut h = LatHost;
    run_inline_laterals(&mut h, q)
}
pub fn lateral_raising_ok_rs(q: u64, rti: u32, raising_bms: Option<PgRef<'_, PgNode>>) -> Result<bool, SiftError> {
    if q == 0 {
        return Ok(false);
    }
    let rs: Vec<i32> = p_bms_members(raising_bms).into_iter().map(|x| x as i32).collect();
    let mut h = LatHost;
    run_lateral_raising_ok(&mut h, q, rti as i32, &rs)
}
pub fn lateral_inline_mappings_rs(q: u64) -> Result<bool, SiftError> {
    if q == 0 {
        return Ok(false);
    }
    let mut h = LatHost;
    run_inline_mappings(&mut h, q)
}
pub fn lateral_place_dimension_unnests_rs(q: u64) -> Result<bool, SiftError> {
    if q == 0 {
        return Ok(false);
    }
    let mut h = LatHost;
    run_place_dimension_unnests(&mut h, q)
}
pub fn lateral_drop_unused_rs(q: u64) -> Result<(), SiftError> {
    if q != 0 {
        let mut h = LatHost;
        run_drop_level(&mut h, q)?;
    }
    Ok(())
}
