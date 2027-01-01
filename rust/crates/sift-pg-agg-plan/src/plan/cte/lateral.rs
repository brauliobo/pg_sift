#![cfg(feature = "host-pg")]
use super::leaf::{child, node_list};
use crate::pg::NodeOpt;
use crate::plan::abi::join;
use crate::plan::bridge::ast_helpers;
use crate::plan::bridge::pg_ast::pg_equal;
use crate::plan::consts::{F_INT2_JSONB, F_INT4_JSONB, F_INT8_JSONB, F_UNNEST_ANYARRAY};
use crate::plan::cte::leaf::{
    FD_AGG_FILTER, FD_AGG_LVLSUP, FD_ALIAS_COLNAMES, FD_CVIO_ARG, FD_FE_ARGS, FD_FROM_LIST, FD_FROM_QUALS,
    FD_JOIN_LARG, FD_JOIN_QUALS, FD_JOIN_RARG, FD_JOIN_RTI, FD_JOIN_TYPE, FD_NTEST_ARG, FD_NTEST_LOC, FD_NTEST_TYPE,
    FD_OPER_ARGS, FD_Q_HAVING, FD_Q_JOINTREE, FD_Q_LIMIT_CNT, FD_Q_RTABLE, FD_Q_TLIST, FD_RELABEL_ARG, FD_RTE_EREF,
    FD_RTE_JTYPE, FD_RTE_LATERAL, FD_RTE_SUBQUERY, FD_RTF_EXPR, FD_RTR_RTI, FD_SL_SUBSELECT, FD_SL_TESTEXPR,
    FD_TE_EXPR, FD_TE_RESNO, FD_VAR_LVLSUP, FD_VAR_NULLING, NK_AGGREF, NK_CONST, NK_CVIO, NK_FUNC, NK_OP, NK_QUERY,
    NK_RELABEL, NK_SUBLINK, NK_VAR, PG_JOIN_INNER, PG_JOIN_LEFT, PG_NTEST_IS_NOT_NULL, PL_DEFAULT_COLLATION_OID,
    QTW_IGNORE_CTE_SUBQUERIES, QTW_IGNORE_JOINALIASES, QTW_IGNORE_RANGE_TABLE, fd_get, fd_ptr, fd_set, fd_set_ptr,
    node_tags, p_bms_free, p_bms_member, p_bms_members, p_lappend, p_list_free, p_list_nth, p_list_slice, with_cstr,
};
use crate::plan::cte::tree::{WalkCtrl, make_null_const_like, make_tle, make_var, mutate, walk_children, walk_expr};
use crate::plan::host::client::read;
use crate::plan::host::cte::expressions;
use crate::plan::host::pg;
use crate::plan::host::scope::shape::checks;
use crate::plan::join::pg::u64_p;
use crate::plan::unnest::jsonb;
use sift_abi::pg::{BOOLOID, INT8OID, TEXTOID};
use sift_host::SiftError;
use sift_pg_base::pg::borrow::PgRef;

use crate::plan::bridge::pg_ast::PgCteHost;
use crate::plan::unnest::host::list_set_nth;
use sift_vec::cte_plan::lateral_engine::{
    InlineSite, LateralExt, UnnestMove, run_drop_level, run_inline_laterals, run_inline_mappings,
    run_lateral_raising_ok, run_place_dimension_unnests,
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
    let (_, k, _) = node_tags(node.as_ptr());
    if k == NK_QUERY {
        return mutate(node, Some(0), |c| {
            split_null_mut_rec(c, elem_rti, dim_rti, elem_null, dim_null, depth + 1).map(Some)
        });
    }
    mutate(node, None, |current| {
        let n = current.as_ptr();
        let (_, nk, _) = node_tags(n);
        if nk == NK_VAR {
            let v = expressions::copy_node(current)?;
            if read::var_levelsup(v.as_ptr()) as i32 == depth {
                let vno = read::var_no(v.as_ptr()) as u32;
                let nr = super::leaf::child(v, FD_VAR_NULLING);
                if vno == dim_rti {
                    fd_set_ptr(v.as_ptr(), FD_VAR_NULLING, expressions::bitmap_union(nr, dim_null)?.as_ptr());
                } else if vno == elem_rti {
                    fd_set_ptr(v.as_ptr(), FD_VAR_NULLING, expressions::bitmap_union(nr, elem_null)?.as_ptr());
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
    let (_, k, _) = node_tags(node.as_ptr());
    if k == NK_QUERY {
        return mutate(node, Some(qtw_flags), |c| inline_mut_rec(c, spec, depth + 1, 0).map(Some));
    }
    mutate(node, None, |current| {
        let n = current.as_ptr();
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
                pg::ast_increment_levels(r.as_ptr(), i64::from(depth), 0)?;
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
    let (_, k, _) = node_tags(node.as_ptr());
    if k == NK_VAR && read::var_levelsup(node.as_ptr()) as i32 == depth {
        let vno = read::var_no(node.as_ptr()) as u32;
        if jrti != 0 && vno == jrti {
            *whole = true;
        }
        if vno == rti {
            let att = read::var_attno(node.as_ptr()) as i32;
            if att <= 0 {
                *whole = true;
            } else if p_bms_member(raising.as_ptr(), att) {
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
    let (_, k, _) = node_tags(n.as_ptr());
    if k == NK_VAR {
        if read::var_levelsup(n.as_ptr()) == 0 && read::var_no(n.as_ptr()) as u32 == rti {
            let att = read::var_attno(n.as_ptr()) as i32;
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
        let n = agg.as_ptr();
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
    pg::ast_increment_levels(cp.as_ptr(), -1, 1)?;
    Ok(cp)
}

fn output_of(s: NodeOpt<'_>, rte: NodeOpt<'_>, e: NodeOpt<'_>, name: &str) -> Result<i16, SiftError> {
    let mut at = 0usize;
    let tlist = super::leaf::child(s, FD_Q_TLIST);
    for o_node in super::leaf::node_list(super::leaf::child(s, super::leaf::FD_Q_TLIST)).iter() {
        let o = o_node.as_ptr();
        let rj = read::tle_resjunk(crate::pg::planner_node(&o)) != 0;
        if !rj && pg_equal(super::leaf::child(o_node, super::leaf::FD_TE_EXPR), e)? {
            return Ok(read::tle_resno(crate::pg::planner_node(&o)) as i16);
        }
        if !rj {
            at += 1;
        }
    }
    let te = make_tle(expressions::copy_node(e)?, (at + 1) as i16, Some(name), false)?;
    let new_tl = expressions::insert(tlist, at as u64, te)?.as_ptr();
    fd_set_ptr(s.as_ptr(), FD_Q_TLIST, new_tl);
    let eref = fd_ptr(rte.as_ptr(), FD_RTE_EREF);
    let sn = with_cstr(name, |sp| expressions::make_string(sp).map(|p: NodeOpt<'_>| p.as_ptr()))?;
    fd_set_ptr(eref, FD_ALIAS_COLNAMES, p_lappend(fd_ptr(eref, FD_ALIAS_COLNAMES), sn)?);
    for (idx, &o) in p_list_slice(new_tl).iter().enumerate() {
        fd_set(o, FD_TE_RESNO, (idx + 1) as u64);
    }
    Ok(read::tle_resno(crate::pg::tagged(te).and_then(|node| node.cast())) as i16)
}

fn hoist_mut<'pg>(node: NodeOpt<'pg>, rti: u32, s: NodeOpt<'pg>, rte: NodeOpt<'pg>) -> Result<NodeOpt<'pg>, SiftError> {
    mutate(node, None, |current| {
        let n = current.as_ptr();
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
            fd_set(cp.as_ptr(), FD_VAR_LVLSUP, lvl - 1);
            return Ok(Some(cp));
        }
        Ok(None)
    })
}

fn gate_each_expr<'pg>(elem_rti: u32, dim_rti: u32, e: NodeOpt<'pg>) -> Result<NodeOpt<'pg>, SiftError> {
    let null_without = if node_tags(e.as_ptr()).1 == NK_VAR {
        let vno = read::var_no(e.as_ptr()) as u32;
        read::var_levelsup(e.as_ptr()) == 0 && (vno == elem_rti || vno == dim_rti)
    } else if checks::nonstrict(e)? != 0 {
        false
    } else {
        let rels = expressions::varnos(e)?.as_ptr();
        p_bms_member(rels, elem_rti as i32) || p_bms_member(rels, dim_rti as i32)
    };
    if null_without {
        return Ok(e);
    }
    let nt = expressions::new_null_test()?.as_ptr();
    fd_set_ptr(nt, FD_NTEST_ARG, make_var(elem_rti, 1, TEXTOID, -1, PL_DEFAULT_COLLATION_OID, 0)?.as_ptr());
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
                && (vno == rti || (jrti != 0 && vno == jrti) || p_bms_member(around.as_ptr(), vno as i32));
            return Ok(if hit { WalkCtrl::Stop } else { WalkCtrl::Skip });
        }
        Ok(WalkCtrl::Recurse)
    })
}

/// A place in the join tree: a field of a join, or an item of a list.
#[derive(Clone, Copy, Debug)]
enum Slot<'pg> {
    Field(NodeOpt<'pg>, u16),
    Item(NodeOpt<'pg>, i32),
}

#[derive(Default)]
struct LatHost<'pg> {
    cte: PgCteHost<'pg>,
}
impl<'pg> PgAstHost for LatHost<'pg> {
    type Error = SiftError;
    type Node = NodeOpt<'pg>;
    fn ast(&self) -> &impl sift_plan_ir::query::reader::NodeReader<Error = SiftError, Node = NodeOpt<'pg>> {
        &self.cte
    }
}

fn range_entry(query: NodeOpt<'_>, rti: u32) -> NodeOpt<'_> {
    node_list(child(query, FD_Q_RTABLE)).get((rti as usize).saturating_sub(1))
}

/// Replaces `query` in place with its rewrite under `spec`.
fn inline_into<'pg>(query: NodeOpt<'pg>, spec: &InlineSpec<'pg>, qtw_flags: u64) -> Result<(), SiftError> {
    let rewritten = inline_mut_rec(query, spec, -1, qtw_flags)?;
    let size = (expressions::plan_sizes()? >> 32) & 0xffff;
    expressions::copy_bytes(query.as_ptr(), rewritten.as_ptr(), size)?;
    Ok(())
}

fn casts_unnested_jsonb(list: NodeOpt<'_>, rti: i32) -> Result<bool, SiftError> {
    walk_expr(list.as_ptr(), false, &mut |n| {
        if node_tags(n).1 == NK_FUNC
            && matches!(read::func_id(crate::pg::planner_node(&n)) as u32, F_INT2_JSONB | F_INT4_JSONB | F_INT8_JSONB)
        {
            let a0 = p_list_nth(read::func_args(crate::pg::planner_node(&n)).cast(), 0);
            if node_tags(a0).1 == NK_VAR && read::var_levelsup(a0) == 0 && read::var_no(a0) as i32 == rti {
                return Ok(WalkCtrl::Stop);
            }
        }
        Ok(WalkCtrl::Recurse)
    })
}

fn collect_sublinks_into<'pg>(n: NodeOpt<'pg>, drop_level: bool, out: &mut NodeOpt<'pg>) -> Result<(), SiftError> {
    super::tree::visit_nodes(n, None, |x, k| {
        if k == NK_SUBLINK {
            let sub = child(x, FD_SL_SUBSELECT);
            if sub.is_some() && node_tags(sub.as_ptr()).1 == NK_QUERY {
                *out = expressions::append(*out, sub)?;
            }
            if drop_level {
                collect_sublinks_into(child(x, FD_SL_TESTEXPR), drop_level, out)?;
                return Ok(WalkCtrl::Skip);
            }
        }
        if k == NK_QUERY {
            *out = expressions::append(*out, x)?;
            return Ok(WalkCtrl::Skip);
        }
        Ok(WalkCtrl::Recurse)
    })?;
    Ok(())
}

impl<'pg> LateralExt for LatHost<'pg> {
    type Slot = Slot<'pg>;
    fn slot_node(&self, at: Slot<'pg>) -> Result<NodeOpt<'pg>, SiftError> {
        Ok(match at {
            Slot::Field(node, field) => child(node, field),
            Slot::Item(list, index) => node_list(list).get(index as usize),
        })
    }
    fn join_slots(&self, join: NodeOpt<'pg>) -> Result<(Slot<'pg>, Slot<'pg>), SiftError> {
        Ok((Slot::Field(join, FD_JOIN_LARG), Slot::Field(join, FD_JOIN_RARG)))
    }
    fn item_slot(&self, list: NodeOpt<'pg>, index: i32) -> Result<Slot<'pg>, SiftError> {
        Ok(Slot::Item(list, index))
    }
    fn write_slot(&self, at: Slot<'pg>, node: NodeOpt<'pg>) -> Result<(), SiftError> {
        match at {
            Slot::Field(join, field) => fd_set_ptr(join.as_ptr(), field, node.as_ptr()),
            Slot::Item(list, index) => list_set_nth(list, index, node)?,
        }
        Ok(())
    }
    fn limit_is_one(&self, query: NodeOpt<'pg>) -> Result<bool, SiftError> {
        let ev = pg::evaluate_node(0, child(query, FD_Q_LIMIT_CNT).as_ptr())?;
        if ev.ok == 0 || ev.node.is_null() || node_tags(ev.node).1 != NK_CONST {
            return Ok(false);
        }
        let ci = pg::constant_value(ev.node, 0)?;
        Ok(ci.is_null == 0 && ci.ty as u32 == INT8OID && ci.value == 1)
    }
    fn raising_walk(&self, query: NodeOpt<'pg>, jrti: i32, rti: i32, raising: &[i32]) -> Result<bool, SiftError> {
        let (rti, jrti) = (rti as u32, jrti as u32);
        let (mut whole, mut read_cols, mut always) = (false, None, None);
        let raising = super::leaf::p_i32s_to_bms(raising)?;
        let tl = child(query, FD_Q_TLIST);
        let hv = child(query, FD_Q_HAVING);
        for input in [tl, hv] {
            cols_walk_rec(input, rti, jrti, raising, 0, &mut whole, &mut read_cols)?;
        }
        for sgc in node_list(child(query, super::leaf::FD_Q_GCLAUSE)).iter() {
            let e = expressions::sort_expression(sgc, tl)?;
            let ug = checks::ungroup_expr(query, e)?;
            always_read_rec(ug, rti, &mut always)?;
        }
        for input in [tl, hv] {
            agg_args_walk(input, rti, &mut always)?;
        }
        let covered = expressions::bitmap_subset(read_cols, always)? != 0;
        for set in [raising, read_cols, always] {
            p_bms_free(set.as_ptr());
        }
        Ok(covered)
    }
    fn columns_read_whole(&self, query: NodeOpt<'pg>, jrti: i32, rti: i32) -> Result<bool, SiftError> {
        let (mut whole, mut read_cols) = (false, None);
        for ch in walk_children(query, true, QTW_IGNORE_JOINALIASES)? {
            cols_walk_rec(ch, rti as u32, jrti as u32, None, 0, &mut whole, &mut read_cols)?;
        }
        Ok(whole)
    }
    fn apply_inline(&self, site: InlineSite<NodeOpt<'pg>, Slot<'pg>>, raising: &[i32]) -> Result<(), SiftError> {
        let InlineSite { query, at, rti, join, rte, fromless } = site;
        let sub = child(rte, FD_RTE_SUBQUERY);
        let jrti = fd_get(join.as_ptr(), FD_JOIN_RTI) as u32;
        let targets = node_list(child(sub, FD_Q_TLIST));
        let mut cols: Vec<NodeOpt<'pg>> = Vec::new();
        if !fromless {
            let found_att = output_of(sub, rte, expressions::bool_const(1)?, "sift_found")?;
            let found = make_var(rti as u32, found_att, BOOLOID, -1, 0, 0)?;
            cols.resize(targets.len(), None);
            for &idx in raising {
                let index = (idx - 1) as usize;
                let te = targets.get(index);
                let orig = child(te, FD_TE_EXPR);
                let hoisted = hoist_mut(orig, rti as u32, sub, rte)?;
                cols[index] = checks::case_when(u64_p(found.as_ptr()), hoisted)?;
                fd_set_ptr(te.as_ptr(), FD_TE_EXPR, make_null_const_like(orig)?);
            }
        } else {
            let sub_quals = child(child(sub, FD_Q_JOINTREE), FD_FROM_QUALS);
            let jtype = fd_get(join.as_ptr(), FD_JOIN_TYPE);
            for te in targets.iter() {
                let e = lifted_expr(child(te, FD_TE_EXPR))?;
                let col = if sub_quals.is_some() && jtype == PG_JOIN_LEFT {
                    checks::case_when(u64_p(lifted_expr(sub_quals)?.as_ptr()), e)?
                } else {
                    e
                };
                cols.push(col);
            }
            if jtype == PG_JOIN_INNER {
                let qjt = child(query, FD_Q_JOINTREE);
                let mut conds = expressions::implicit_and_list(child(qjt, FD_FROM_QUALS))?;
                let jq = child(join, FD_JOIN_QUALS);
                if jq.is_some() {
                    conds = expressions::append(conds, jq)?;
                }
                if sub_quals.is_some() {
                    conds = expressions::append(conds, lifted_expr(sub_quals)?)?;
                }
                let conds = if conds.is_none() { None } else { expressions::explicit_ands(conds)? };
                fd_set_ptr(qjt.as_ptr(), FD_FROM_QUALS, conds.as_ptr());
            }
            if jrti != 0 {
                fd_set(range_entry(query, jrti).as_ptr(), FD_RTE_JTYPE, PG_JOIN_INNER);
            }
            self.write_slot(at, child(join, FD_JOIN_LARG))?;
        }
        inline_into(query, &InlineSpec { rti: rti as u32, outer_oj: 0, elem_rti: 0, dim_rti: 0, cols }, 0)
    }
    fn mapping_check(
        &self,
        query: NodeOpt<'pg>,
        sub: NodeOpt<'pg>,
        rti: i32,
        dim_rte: NodeOpt<'pg>,
        function: NodeOpt<'pg>,
        argument: NodeOpt<'pg>,
    ) -> Result<Option<bool>, SiftError> {
        if checks::rte_has_rls(sub, dim_rte)? != 0 {
            return Ok(None);
        }
        let mut ur = join::CSiftAggElemRte::default();
        // SAFETY: the engine passes the range function of the mapping and the argument it read from it.
        let (function, argument) =
            unsafe { (sift_pg_base::pg::planner::live(function.as_ptr())?, PgRef::from_raw(argument.as_ptr().cast())) };
        if !jsonb::unnest_rte_function_inner(function, argument, &mut ur)? {
            return Ok(None);
        }
        let read = crate::plan::bridge::pg_ast::pg_list_from([child(query, FD_Q_TLIST), child(query, FD_Q_HAVING)])?;
        let cast = casts_unnested_jsonb(read, rti)?;
        p_list_free(read.as_ptr());
        let each = matches!(ur.r#fn, crate::plan::consts::SAGG_E_EACH | crate::plan::consts::SAGG_E_EACH_TEXT);
        Ok((!cast).then_some(each))
    }
    fn apply_mapping(
        &self,
        query: NodeOpt<'pg>,
        at: Slot<'pg>,
        rti: i32,
        outer: NodeOpt<'pg>,
        sub: NodeOpt<'pg>,
    ) -> Result<(), SiftError> {
        let subquery = expressions::copy_node(sub)?;
        let s = subquery.as_ptr();
        let nrt = node_list(child(query, FD_Q_RTABLE)).len() as i32;
        pg::ast_offset_vars(s, i64::from(nrt), 0)?;
        pg::ast_increment_levels(s, -1, 1)?;
        let map = node_list(child(child(subquery, FD_Q_JOINTREE), FD_FROM_LIST)).get(0);
        let elem = child(map, FD_JOIN_LARG);
        let elem_rti = fd_get(elem.as_ptr(), FD_RTR_RTI) as u32;
        let dim_rti = fd_get(child(map, FD_JOIN_RARG).as_ptr(), FD_RTR_RTI) as u32;
        let is_left = fd_get(outer.as_ptr(), FD_JOIN_TYPE) == PG_JOIN_LEFT;
        let mut cols = Vec::new();
        for te in node_list(child(subquery, FD_Q_TLIST)).iter() {
            let e = child(te, FD_TE_EXPR);
            cols.push(if is_left { gate_each_expr(elem_rti, dim_rti, e)? } else { e });
        }
        fd_set_ptr(outer.as_ptr(), FD_JOIN_RARG, elem.as_ptr());
        fd_set_ptr(map.as_ptr(), FD_JOIN_LARG, outer.as_ptr());
        self.write_slot(at, map)?;
        pg::ast_combine_tables(query.as_ptr(), s)?;
        fd_set(range_entry(query, elem_rti).as_ptr(), FD_RTE_LATERAL, 1);
        let spec = InlineSpec {
            rti: rti as u32,
            outer_oj: if is_left { fd_get(outer.as_ptr(), FD_JOIN_RTI) as u32 } else { 0 },
            elem_rti: if is_left { elem_rti } else { 0 },
            dim_rti: if is_left { dim_rti } else { 0 },
            cols,
        };
        inline_into(query, &spec, QTW_IGNORE_CTE_SUBQUERIES)
    }
    fn unnest_argument(&self, function: NodeOpt<'pg>) -> Result<Option<NodeOpt<'pg>>, SiftError> {
        let f = child(function, FD_RTF_EXPR);
        let unnest = node_tags(f.as_ptr()).1 == NK_FUNC
            && read::func_id(crate::pg::tagged(f).and_then(|node| node.cast())) as u32 == F_UNNEST_ANYARRAY;
        Ok(unnest.then(|| node_list(child(f, FD_FE_ARGS)).get(0)))
    }
    fn apply_place_dimension(
        &self,
        site: UnnestMove<NodeOpt<'pg>, Slot<'pg>>,
        crossed: &[i32],
    ) -> Result<(), SiftError> {
        let UnnestMove { query, at, urti, join, member, array } = site;
        let crossed = super::leaf::p_i32s_to_bms(crossed)?;
        let nulling = expressions::bitmap_copy(child(array, FD_VAR_NULLING))?;
        fd_set_ptr(array.as_ptr(), FD_VAR_NULLING, expressions::bitmap_remove(nulling, crossed)?.as_ptr());
        self.write_slot(at, child(join, FD_JOIN_LARG))?;
        fd_set_ptr(join.as_ptr(), FD_JOIN_LARG, self.slot_node(member)?.as_ptr());
        self.write_slot(member, join)?;
        if crossed.is_some() {
            ast_helpers::add_nulling_relids_impl(query, urti as u32, crossed)?;
        }
        Ok(())
    }
    fn prune_blocked(
        &self,
        query: NodeOpt<'pg>,
        join: NodeOpt<'pg>,
        rti: i32,
        quals: NodeOpt<'pg>,
        sub: NodeOpt<'pg>,
        around: &[i32],
    ) -> Result<bool, SiftError> {
        let around = super::leaf::p_i32s_to_bms(around)?;
        let l2 = crate::plan::bridge::pg_ast::pg_list_from([quals, sub])?;
        let mut bad = checks::dropped_raises(query, l2)? != 0;
        p_list_free(l2.as_ptr());
        if !bad {
            let own = child(join, FD_JOIN_QUALS);
            fd_set(join.as_ptr(), FD_JOIN_QUALS, 0);
            let jrti = fd_get(join.as_ptr(), FD_JOIN_RTI) as u32;
            let found = (|| -> Result<bool, SiftError> {
                for ch in walk_children(query, true, QTW_IGNORE_JOINALIASES)? {
                    if reads_walk_rec(ch, rti as u32, jrti, around, 0)? {
                        return Ok(true);
                    }
                }
                Ok(false)
            })();
            fd_set_ptr(join.as_ptr(), FD_JOIN_QUALS, own.as_ptr());
            bad = found?;
        }
        p_bms_free(around.as_ptr());
        Ok(bad)
    }
    fn set_join_inner(&self, query: NodeOpt<'pg>, jrti: i32) -> Result<(), SiftError> {
        fd_set(range_entry(query, jrti as u32).as_ptr(), FD_RTE_JTYPE, PG_JOIN_INNER);
        Ok(())
    }
    fn collect_sublinks(&self, query: NodeOpt<'pg>, drop_level: bool) -> Result<NodeOpt<'pg>, SiftError> {
        let mut out = None;
        let flags = QTW_IGNORE_RANGE_TABLE | QTW_IGNORE_CTE_SUBQUERIES;
        super::tree::visit_nodes(query, Some(flags), |x, _| {
            collect_sublinks_into(x, drop_level, &mut out)?;
            Ok(WalkCtrl::Skip)
        })?;
        Ok(out)
    }
}

pub fn lateral_inline_laterals_rs(q: NodeOpt<'_>) -> Result<bool, SiftError> {
    if q.is_none() {
        return Ok(false);
    }
    run_inline_laterals(&mut LatHost::default(), q)
}
pub fn lateral_raising_ok_rs<'pg>(q: NodeOpt<'pg>, rti: u32, raising_bms: NodeOpt<'pg>) -> Result<bool, SiftError> {
    if q.is_none() {
        return Ok(false);
    }
    let rs: Vec<i32> = p_bms_members(raising_bms).into_iter().map(|x| x as i32).collect();
    run_lateral_raising_ok(&mut LatHost::default(), q, rti as i32, &rs)
}
pub fn lateral_inline_mappings_rs(q: NodeOpt<'_>) -> Result<bool, SiftError> {
    if q.is_none() {
        return Ok(false);
    }
    run_inline_mappings(&mut LatHost::default(), q)
}
pub fn lateral_place_dimension_unnests_rs(q: NodeOpt<'_>) -> Result<bool, SiftError> {
    if q.is_none() {
        return Ok(false);
    }
    run_place_dimension_unnests(&mut LatHost::default(), q)
}
pub fn lateral_drop_unused_rs(q: NodeOpt<'_>) -> Result<(), SiftError> {
    if q.is_some() {
        run_drop_level(&mut LatHost::default(), q)?;
    }
    Ok(())
}

use sift_pg_base::pg::borrow::PgRefOpt;
