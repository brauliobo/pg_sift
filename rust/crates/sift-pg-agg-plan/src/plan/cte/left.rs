#![cfg(feature = "host-pg")]
use crate::pg::NodeOpt;
use crate::plan::bridge::pg_ast::{PgCteHost, pg_list_from};
use crate::plan::cte::engines::{
    run_series_nonempty_direct, run_target_series_nonempty_direct, run_target_series_nonempty_ex_rs,
    run_values_query_quiet_direct,
};
use crate::plan::cte::fold::folded_query_cached_rs;
use crate::plan::cte::hoist::is_jsonb_srf_oid_rs;
use crate::plan::cte::leaf::{
    NK_PARAM, NK_QUERY, NK_RTR, NK_SUBLINK, NK_SUBPLAN, NK_VAR, node_tags, p_bms_empty, p_bms_free, p_bms_member,
    p_list_free,
};
use crate::plan::cte::tree::{WalkCtrl, visit_nodes};
use crate::plan::fields::{child, field, list_node};
use crate::plan::host::client::read;
use crate::plan::host::scope::shape::checks;
use core::cell::RefCell;
use sift_host::SiftError;
use sift_plan_ir::cte::body_driver::{ColReachParams, run_col_reaches_rel};
use sift_plan_ir::cte::props_driver::run_series_nonempty_ex;
use sift_vec::cte_plan::left_engine::{
    LeftExt, run_grouped_barrier, run_grouped_setop, run_lat_fn_after_body, run_lat_join_after_uncond,
    run_lat_subq_after_body, run_left_nonempty_walk, run_projection_source, run_quals_ec_safe, run_rte_subquery,
};
use sift_vec::cte_plan::pg::PgAstHost;

#[derive(Debug)]
pub struct LeftLatCx<'pg> {
    pub(super) folded_cache: NodeOpt<'pg>,
    pub(super) lat_q: NodeOpt<'pg>,
    pub(super) owner: NodeOpt<'pg>,
    pub(super) body: NodeOpt<'pg>,
    pub(super) uncond_reach_rtis: NodeOpt<'pg>,
    pub(super) stack_list: NodeOpt<'pg>,
    pub(super) parents_top_first: NodeOpt<'pg>,
    pub(super) safe_queries: NodeOpt<'pg>,
    pub(super) name_str: String,
    pub(super) where_raises: bool,
    pub(super) is_jsonb_srf: RefCell<bool>,
}

#[derive(Debug, Default)]
pub struct LeftHost<'a, 'pg> {
    pub cx: Option<&'a LeftLatCx<'pg>>,
    cte: PgCteHost<'pg>,
}

impl<'pg> PgAstHost for LeftHost<'_, 'pg> {
    type Error = SiftError;
    type Node = NodeOpt<'pg>;
    fn ast(&self) -> &impl sift_plan_ir::query::reader::NodeReader<Error = SiftError, Node = NodeOpt<'pg>> {
        &self.cte
    }
}

impl<'pg> LeftExt for LeftHost<'_, 'pg> {
    fn series_nonempty(
        &self,
        q: NodeOpt<'pg>,
        proof: u8,
        target_series: bool,
        outer: &[NodeOpt<'pg>],
        tracked: &[i32],
    ) -> Result<bool, SiftError> {
        if target_series {
            return run_target_series_nonempty_ex_rs(q, outer, proof, tracked);
        }
        let outer = pg_list_from(outer.iter().copied())?;
        let tracked = crate::plan::cte::leaf::p_i32s_to_bms(tracked)?;
        let mut host = PgCteHost::default();
        let ok = run_series_nonempty_ex(&mut host, q, outer, proof, tracked)?;
        p_bms_free(tracked.as_ptr());
        p_list_free(outer.as_ptr());
        Ok(ok)
    }

    fn folded_query(&self, q: NodeOpt<'pg>) -> Result<NodeOpt<'pg>, SiftError> {
        self.cx.map_or(Ok(None), |cx| folded_query_cached_rs(cx.folded_cache, q))
    }

    fn lateral_function_ok(&self, func: NodeOpt<'pg>, fn_rte: NodeOpt<'pg>, depth: i32) -> Result<bool, SiftError> {
        let Some(cx) = self.cx.filter(|_| func.is_some()) else {
            return Ok(false);
        };
        let mut has_uncond = false;
        let mut bad = false;
        let mut host = PgCteHost::default();
        visit_nodes(child!(func, FuncExpr, args), None, |n, k| {
            if bad {
                return Ok(WalkCtrl::Stop);
            }
            let a = n.as_ptr();
            if k == NK_VAR {
                if read::var_levelsup(a) as i32 != depth {
                    bad = true;
                    return Ok(WalkCtrl::Stop);
                }
                let vno = read::var_no(a) as u32;
                if p_bms_member(cx.uncond_reach_rtis.as_ptr(), vno as i32) {
                    let params = ColReachParams {
                        parents_top_first: cx.parents_top_first,
                        owner: cx.owner,
                        body: cx.body,
                        name: cx.name_str.clone(),
                        safe_queries: cx.safe_queries,
                        reader_varno: vno,
                        fn_rte,
                        depth,
                        where_raises: cx.where_raises,
                        require_body: true,
                    };
                    let attno = read::var_attno(a) as i16;
                    if run_col_reaches_rel(&mut host, cx.lat_q, cx.stack_list, vno, attno, &params, 0)? {
                        has_uncond = true;
                    }
                }
                return Ok(WalkCtrl::Skip);
            }
            if matches!(k, NK_QUERY | NK_PARAM | NK_SUBLINK | NK_SUBPLAN) {
                bad = true;
                return Ok(WalkCtrl::Stop);
            }
            Ok(WalkCtrl::Recurse)
        })?;
        *cx.is_jsonb_srf.borrow_mut() =
            is_jsonb_srf_oid_rs(read::func_id(crate::pg::tagged(func).and_then(|node| node.cast())) as u32)?;
        Ok(!bad && has_uncond)
    }

    fn projection_source_sub(&self, sub: NodeOpt<'pg>, cross: bool, outer: &[NodeOpt<'pg>]) -> Result<bool, SiftError> {
        let mut host = PgCteHost::default();
        Ok(run_series_nonempty_direct(&mut host, sub, outer)?
            || (run_target_series_nonempty_direct(sub, outer)? && run_values_query_quiet_direct(sub, outer)?)
            || (!cross && field!(sub, Query, has_target_srfs)))
    }
}

pub fn run_rte_subquery_rs<'pg>(
    q: NodeOpt<'pg>,
    stack: &[NodeOpt<'pg>],
    rti: i32,
    inline_only: bool,
) -> Result<Option<(NodeOpt<'pg>, Vec<NodeOpt<'pg>>)>, SiftError> {
    run_rte_subquery(&mut LeftHost::default(), q, stack, rti, inline_only)
}

pub fn run_right_grouped_barrier_rs<'pg>(
    q: NodeOpt<'pg>,
    stack: &[NodeOpt<'pg>],
    node: NodeOpt<'pg>,
) -> Result<bool, SiftError> {
    if node.is_none() || node_tags(node.as_ptr()).1 != NK_RTR {
        return Ok(false);
    }
    let Some((sub, sub_stack)) = run_rte_subquery_rs(q, stack, field!(node, RangeTblRef, rtindex) as i32, true)? else {
        return Ok(false);
    };
    let mut host = LeftHost::default();
    let so = child!(sub, Query, set_operations);
    if so.is_some() && !run_grouped_setop(&mut host, sub, &sub_stack, so, 0)? {
        return Ok(false);
    }
    run_grouped_barrier(&mut host, sub, &sub_stack, 0)
}

pub fn run_projection_source_rs<'pg>(
    q: NodeOpt<'pg>,
    stack: &[NodeOpt<'pg>],
    rti: u32,
    cross: bool,
) -> Result<bool, SiftError> {
    run_projection_source(&mut LeftHost::default(), q, stack, rti as i32, cross)
}

pub fn run_left_column_nonconstant_rs<'pg>(
    q: NodeOpt<'pg>,
    stack: &[NodeOpt<'pg>],
    var: NodeOpt<'pg>,
) -> Result<bool, SiftError> {
    let leaf_rtr = crate::plan::host::cte::expressions::range_ref(read::var_no(var.as_ptr()) as u32)?;
    let tracked = [read::var_attno(var.as_ptr()) as i32];
    run_left_nonempty_walk(&mut LeftHost::default(), q, stack, leaf_rtr, 2, &tracked)
}

fn ec_clause(node: NodeOpt<'_>) -> Result<sift_vec::cte_plan::left_lat_engine::EcClause<NodeOpt<'_>>, SiftError> {
    use super::leaf::{NK_CONST, NK_NULLTEST, NK_OP, PG_NTEST_IS_NOT_NULL, PG_NTEST_IS_NULL, node_list};
    use super::tree::unwrap_relabel;
    use crate::plan::host::cte::expressions;
    use sift_vec::cte_plan::left_lat_engine::EcClause;
    let kind = node_tags(node.as_ptr()).1;
    if kind == NK_CONST {
        let info = super::engines::rewrite_const(node);
        return Ok(EcClause::Constant { null: info.is_null, truth: info.is_true });
    }
    let level_zero = expressions::vars_at_level(node, 0)? != 0;
    if kind == NK_NULLTEST {
        let test = read::null_test(crate::pg::tagged(node).and_then(|node| node.cast()));
        return Ok(EcClause::NullTest {
            level_zero,
            not_null: test == PG_NTEST_IS_NOT_NULL,
            is_null: test == PG_NTEST_IS_NULL,
            row: read::null_row(crate::pg::tagged(node).and_then(|node| node.cast())) != 0,
            arg: unwrap_relabel(child!(node, NullTest, arg)),
        });
    }
    if kind != NK_OP {
        return Ok(EcClause::Unsupported);
    }
    let args = node_list(
        crate::pg::tagged(node).and_then(|n| n.operator()).map(|(_, op)| op).and_then(|v| list_node(v.args())),
    );
    if args.len() != 2 {
        return Ok(EcClause::Unsupported);
    }
    let a = unwrap_relabel(args.get(0));
    let b = unwrap_relabel(args.get(1));
    let (lhs, constant) = if node_tags(b.as_ptr()).1 == NK_CONST {
        (a, b)
    } else if node_tags(a.as_ptr()).1 == NK_CONST {
        (b, a)
    } else {
        return Ok(EcClause::Unsupported);
    };
    if lhs.is_none() {
        return Ok(EcClause::Unsupported);
    }
    let info = super::engines::rewrite_operator(node)?;
    Ok(EcClause::Operator {
        level_zero,
        builtin: info.builtin,
        hashable: info.hashjoin,
        raises: checks::may_raise(node)? != 0,
        lhs,
        null_constant: read::const_isnull(crate::pg::tagged(constant).and_then(|node| node.cast())) != 0,
    })
}

pub fn run_quals_ec_safe_seen_rs<'pg>(
    quals: NodeOpt<'pg>,
    flags: u8,
    seen: &mut Vec<NodeOpt<'pg>>,
) -> Result<bool, SiftError> {
    use crate::plan::host::cte::expressions;
    run_quals_ec_safe(
        expressions::implicit_ands(quals)?.iter().map(ec_clause),
        flags,
        seen,
        |node| {
            Ok((node_tags(node.as_ptr()).1 == NK_VAR)
                .then(|| (read::var_levelsup(node.as_ptr()) as i32, read::var_attno(node.as_ptr()) as i32)))
        },
        |node| Ok(expressions::has_vars(node)? != 0),
        |a, b| Ok(expressions::equal(a, b)? != 0),
    )
}

impl<'pg> LeftLatCx<'pg> {
    pub(super) fn function_after_body(self, rte: NodeOpt<'pg>) -> Result<(bool, bool), SiftError> {
        let mut host = LeftHost { cx: Some(&self), cte: PgCteHost::default() };
        let nonempty = !p_bms_empty(self.uncond_reach_rtis.as_ptr());
        let ok = run_lat_fn_after_body(&mut host, self.lat_q, rte, nonempty)?;
        Ok((ok, self.is_jsonb_srf.into_inner()))
    }

    pub(super) fn subquery_after_body(self, lat_rti: u32) -> Result<(bool, bool), SiftError> {
        if self.lat_q.is_none() {
            return Ok((false, false));
        }
        let mut host = LeftHost::default();
        let jt = child!(self.lat_q, Query, jointree);
        if !sift_vec::cte_plan::left_engine::run_from_contains_rti(&mut host, jt, lat_rti)?
            || !run_lat_join_after_uncond(&mut host, jt, lat_rti, true)?
        {
            return Ok((false, false));
        }
        host.cx = Some(&self);
        let nonempty = !p_bms_empty(self.uncond_reach_rtis.as_ptr());
        let ok = run_lat_subq_after_body(&mut host, self.lat_q, lat_rti as i32, nonempty)?;
        Ok((ok, self.is_jsonb_srf.into_inner()))
    }
}

use sift_pg_base::pg::borrow::PgRefOpt;
