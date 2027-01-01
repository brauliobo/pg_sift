#![cfg(feature = "host-pg")]
use crate::pg::NodeOpt;
use crate::pg::borrow_node;
use crate::plan::bridge::pg_ast::NodePtr;
use crate::plan::bridge::pg_ast::PgCteHost;
use crate::plan::cte::engines::{
    run_series_nonempty_direct, run_target_series_nonempty_direct, run_target_series_nonempty_ex_rs,
    run_values_query_quiet_direct,
};
use crate::plan::cte::fold::folded_query_cached_rs;
use crate::plan::cte::hoist::is_jsonb_srf_oid_rs;
use crate::plan::cte::leaf::{
    FD_Q_HAS_SRFS, FD_Q_JOINTREE, FD_Q_SETOPS, FD_RTR_RTI, NK_PARAM, NK_QUERY, NK_RTR, NK_SUBLINK, NK_SUBPLAN, NK_VAR,
    fd_get, fd_ptr, node_tags, p_bms_empty, p_bms_free, p_bms_member, p_list_free, p_u64s_to_list,
};
use crate::plan::cte::tree::{WalkCtrl, walk_expr};
use crate::plan::host::client::read;
use crate::plan::host::fields;
use crate::plan::host::scope::shape::checks;
use crate::plan::join::pg::u64_p;
use core::cell::RefCell;

use sift_host::SiftError;
use sift_plan_ir::cte::body_driver::{ColReachParams, run_col_reaches_rel};
use sift_plan_ir::cte::props_driver::run_series_nonempty_ex;

use sift_vec::cte_plan::left_engine::{
    run_grouped_barrier, run_grouped_setop, run_lat_fn_after_body, run_lat_join_after_uncond, run_lat_subq_after_body,
    run_left_nonempty_walk, run_projection_source, run_quals_ec_safe, run_rte_subquery,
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

#[derive(Debug)]
pub struct LeftHost<'a> {
    pub cx: Option<&'a LeftLatCx<'a>>,
}

impl PgAstHost for LeftHost<'_> {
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
        // SAFETY: the engine passes back the node it is reading as `a`, or null.
        let node = unsafe { borrow_node(a_ptr) };
        match op {
            100 => {
                if c != 0 {
                    out[0] = u64::from(run_target_series_nonempty_ex_rs(a, in_u64, b as u8, in_i32)?);
                } else {
                    let oq = p_u64s_to_list(in_u64)?;
                    let tr = crate::plan::cte::leaf::p_i32s_to_bms(in_i32)?;
                    let mut host = PgCteHost::default();
                    let ok = run_series_nonempty_ex(&mut host, node, unsafe { borrow_node(oq) }, b as u8, tr)?;
                    p_bms_free(tr.node());
                    p_list_free(oq);
                    out[0] = u64::from(ok);
                }
            }
            103 => {
                let mut host = PgCteHost::default();
                let ok = run_series_nonempty_direct(&mut host, node, in_u64)?
                    || (run_target_series_nonempty_direct(a, in_u64)? && run_values_query_quiet_direct(a, in_u64)?)
                    || (b == 0 && fd_get(a_ptr, FD_Q_HAS_SRFS) != 0);
                out[0] = u64::from(ok);
            }
            101 => {
                if let Some(cx) = self.cx {
                    out[0] = u64_p(folded_query_cached_rs(cx.folded_cache, node)?.node());
                }
            }
            102 => {
                if let Some(cx) = self.cx
                    && !a_ptr.is_null()
                {
                    let mut has_uncond = false;
                    let mut bad = false;
                    let mut host = PgCteHost::default();
                    walk_expr(crate::plan::host::client::fd_ptr(a_ptr, fields::FD_FUNCEXPR_ARGS), true, &mut |n| {
                        if bad {
                            return Ok(WalkCtrl::Stop);
                        }
                        let (_, k, _) = node_tags(n);
                        if k == NK_VAR {
                            if read::var_levelsup(n) as i32 != c {
                                bad = true;
                                return Ok(WalkCtrl::Stop);
                            }
                            let vno = read::var_no(n) as u32;
                            if p_bms_member(cx.uncond_reach_rtis.node(), vno as i32) {
                                let params = ColReachParams {
                                    parents_top_first: cx.parents_top_first,
                                    owner: cx.owner,
                                    body: cx.body,
                                    name: cx.name_str.clone(),
                                    safe_queries: cx.safe_queries,
                                    reader_varno: vno,
                                    fn_rte: unsafe { borrow_node(b_ptr) },
                                    depth: c,
                                    where_raises: cx.where_raises,
                                    require_body: true,
                                };
                                if run_col_reaches_rel(
                                    &mut host,
                                    cx.lat_q,
                                    cx.stack_list,
                                    vno,
                                    read::var_attno(n) as i16,
                                    &params,
                                    0,
                                )? {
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
                    *cx.is_jsonb_srf.borrow_mut() = is_jsonb_srf_oid_rs(read::func_id(a_ptr) as u32)?;
                    out[0] = u64::from(!bad && has_uncond);
                }
            }
            _ => {}
        }
        Ok(out)
    }
}

pub fn run_rte_subquery_rs(
    q: NodeOpt<'_>,
    stack: &[u64],
    rti: i32,
    inline_only: bool,
) -> Result<Option<(u64, Vec<u64>)>, SiftError> {
    let mut host = LeftHost { cx: None };
    run_rte_subquery(&mut host, u64_p(q.node()), stack, rti, inline_only)
}

pub fn run_right_grouped_barrier_rs(q: NodeOpt<'_>, stack: &[u64], node: NodeOpt<'_>) -> Result<bool, SiftError> {
    if node.is_none() || node_tags(node.node()).1 != NK_RTR {
        return Ok(false);
    }
    let Some((sub, sub_stack)) = run_rte_subquery_rs(q, stack, fd_get(node.node(), FD_RTR_RTI) as i32, true)? else {
        return Ok(false);
    };
    let mut host = LeftHost { cx: None };
    let so = fd_get(crate::pg::node_ptr(sub), FD_Q_SETOPS);
    if so != 0 && !run_grouped_setop(&mut host, sub, &sub_stack, so, 0)? {
        return Ok(false);
    }
    run_grouped_barrier(&mut host, sub, &sub_stack, 0)
}

pub fn run_projection_source_rs(q: u64, stack: &[u64], rti: u32, cross: bool) -> Result<bool, SiftError> {
    let mut host = LeftHost { cx: None };
    run_projection_source(&mut host, q, stack, rti as i32, cross)
}

pub fn run_left_column_nonconstant_rs(q: u64, stack: &[u64], var: NodeOpt<'_>) -> Result<bool, SiftError> {
    let leaf_rtr = checks::range_ref(read::var_no(var.node()))?;
    let tracked = [read::var_attno(var.node()) as i32];
    let mut host = LeftHost { cx: None };
    run_left_nonempty_walk(&mut host, q, stack, leaf_rtr, 2, &tracked)
}

fn ec_clause(node: NodeOpt<'_>) -> Result<sift_vec::cte_plan::left_lat_engine::EcClause<NodeOpt<'_>>, SiftError> {
    use super::leaf::{
        FD_NTEST_ARG, FD_OPER_ARGS, NK_CONST, NK_NULLTEST, NK_OP, PG_NTEST_IS_NOT_NULL, PG_NTEST_IS_NULL, child,
        node_list,
    };
    use super::tree::unwrap_relabel;
    use crate::plan::host::cte::expressions;
    use sift_vec::cte_plan::left_lat_engine::EcClause;
    let kind = node_tags(node.node()).1;
    if kind == NK_CONST {
        let info = super::engines::rewrite_const(node)?;
        return Ok(EcClause::Constant { null: info[0] != 0, truth: info[3] != 0 });
    }
    let level_zero = expressions::vars_at_level(node, 0)? != 0;
    if kind == NK_NULLTEST {
        let test = read::null_test(node.node());
        return Ok(EcClause::NullTest {
            level_zero,
            not_null: test == PG_NTEST_IS_NOT_NULL,
            is_null: test == PG_NTEST_IS_NULL,
            row: read::null_row(node.node()) != 0,
            arg: unwrap_relabel(child(node, FD_NTEST_ARG)),
        });
    }
    if kind != NK_OP {
        return Ok(EcClause::Unsupported);
    }
    let args = node_list(child(node, FD_OPER_ARGS));
    if args.len() != 2 {
        return Ok(EcClause::Unsupported);
    }
    let a = unwrap_relabel(args.get(0));
    let b = unwrap_relabel(args.get(1));
    let (lhs, constant) = if node_tags(b.node()).1 == NK_CONST {
        (a, b)
    } else if node_tags(a.node()).1 == NK_CONST {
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
        builtin: info[2] != 0,
        hashable: info[3] != 0,
        raises: checks::may_raise(node)? != 0,
        lhs,
        null_constant: read::const_isnull(constant.node()) != 0,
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
            Ok((node_tags(node.node()).1 == NK_VAR)
                .then(|| (read::var_levelsup(node.node()) as i32, read::var_attno(node.node()) as i32)))
        },
        |node| Ok(expressions::has_vars(node)? != 0),
        |a, b| Ok(expressions::equal(a, b)? != 0),
    )
}

impl LeftLatCx<'_> {
    pub(super) fn function_after_body(self, rte: NodeOpt<'_>) -> Result<(bool, bool), SiftError> {
        let mut host = LeftHost { cx: Some(&self) };
        let ok = run_lat_fn_after_body(
            &mut host,
            u64_p(self.lat_q.node()),
            u64_p(rte.node()),
            !p_bms_empty(self.uncond_reach_rtis.node()),
        )?;
        Ok((ok, self.is_jsonb_srf.into_inner()))
    }

    pub(super) fn subquery_after_body(self, lat_rti: u32) -> Result<(bool, bool), SiftError> {
        if self.lat_q.is_none() {
            return Ok((false, false));
        }
        let mut host = LeftHost { cx: None };
        let jt = u64_p(fd_ptr(self.lat_q.node(), FD_Q_JOINTREE));
        if !sift_vec::cte_plan::left_engine::run_from_contains_rti(&mut host, jt, lat_rti)?
            || !run_lat_join_after_uncond(&mut host, jt, lat_rti, true)?
        {
            return Ok((false, false));
        }
        host.cx = Some(&self);
        let ok = run_lat_subq_after_body(
            &mut host,
            u64_p(self.lat_q.node()),
            lat_rti as i32,
            !p_bms_empty(self.uncond_reach_rtis.node()),
        )?;
        Ok((ok, self.is_jsonb_srf.into_inner()))
    }
}
