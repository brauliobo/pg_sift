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
        match op {
            100 => {
                if c != 0 {
                    out[0] = u64::from(run_target_series_nonempty_ex_rs(a, in_u64, b as u8, in_i32)?);
                } else {
                    let oq = p_u64s_to_list(in_u64)?;
                    let tr = crate::plan::cte::leaf::p_i32s_to_bms(in_i32)?;
                    let mut host = PgCteHost::default();
                    let ok = run_series_nonempty_ex(
                        &mut host,
                        unsafe { borrow_node(a_ptr) },
                        unsafe { borrow_node(oq) },
                        b as u8,
                        unsafe { borrow_node(tr) },
                    )?;
                    p_bms_free(tr);
                    p_list_free(oq);
                    out[0] = u64::from(ok);
                }
            }
            103 => {
                let mut host = PgCteHost::default();
                let ok = run_series_nonempty_direct(&mut host, unsafe { borrow_node(a_ptr) }, in_u64)?
                    || (run_target_series_nonempty_direct(a, in_u64)? && run_values_query_quiet_direct(a, in_u64)?)
                    || (b == 0 && fd_get(a_ptr, FD_Q_HAS_SRFS) != 0);
                out[0] = u64::from(ok);
            }
            101 => {
                if let Some(cx) = self.cx {
                    out[0] = u64_p(folded_query_cached_rs(cx.folded_cache, unsafe { borrow_node(a_ptr) })?.node());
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

pub fn run_quals_ec_safe_seen_rs(
    quals: NodeOpt<'_>,
    flags: u8,
    seen_in: NodeOpt<'_>,
) -> Result<(bool, u64), SiftError> {
    let mut host = LeftHost { cx: None };
    run_quals_ec_safe(&mut host, u64_p(quals.node()), flags, u64_p(seen_in.node()))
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
