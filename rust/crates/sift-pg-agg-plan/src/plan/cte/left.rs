#![cfg(feature = "host-pg")]
use crate::plan::bridge::ir::pg_ptr;
use crate::plan::bridge::pg_ast::PgCteHost;
use crate::plan::cte::engines::{
    run_series_nonempty_direct, run_target_series_nonempty_direct,
    run_target_series_nonempty_ex_rs, run_values_query_quiet_direct,
};
use crate::plan::cte::fold::folded_query_cached_rs;
use crate::plan::cte::hoist::is_jsonb_srf_oid_rs;
use crate::plan::cte::leaf::{
    FD_Q_HAS_SRFS, FD_Q_JOINTREE, FD_Q_SETOPS, FD_RTR_RTI, NK_PARAM, NK_QUERY, NK_RTR, NK_SUBLINK,
    NK_SUBPLAN, NK_VAR, cstr_u64, fd_get, node_tags, p_bms_add, p_bms_empty, p_bms_free,
    p_bms_member, p_list_free, p_ptrs_to_list,
};
use crate::plan::cte::tree::{WalkCtrl, walk_expr};
use crate::plan::host::client::read;
use crate::plan::host::fields;
use crate::plan::host::scope::shape::checks;
use crate::plan::join::pg::u64_p;
use core::cell::RefCell;
use core::ptr;
use sift_abi::PgNode;
use sift_host::SiftError;
use sift_plan_ir::cte::body_driver::{ColReachParams, run_col_reaches_rel};
use sift_plan_ir::cte::props_driver::run_series_nonempty_ex;
use sift_plan_ir::pg_ast::PgPtr;
use sift_vec::cte_plan::left_engine::{
    run_grouped_barrier, run_grouped_setop, run_lat_fn_after_body, run_lat_join_after_uncond,
    run_lat_subq_after_body, run_left_nonempty_walk, run_projection_source, run_quals_ec_safe,
    run_rte_subquery,
};
use sift_vec::cte_plan::pg::PgAstHost;
#[derive(Default, Debug)]
pub struct LeftLatCx {
    folded_cache: u64,
    lat_q: u64,
    owner: u64,
    body: u64,
    uncond_reach_rtis: u64,
    stack_list: u64,
    parents_top_first: u64,
    safe_queries: u64,
    name_str: String,
    where_raises: bool,
    is_jsonb_srf: RefCell<bool>,
}
#[derive(Debug)]
pub struct LeftHost<'a> {
    pub cx: Option<&'a LeftLatCx>,
}
impl PgAstHost for LeftHost<'_> {
    type Error = SiftError;
    fn ast(&self) -> &impl sift_vec::cte_plan::pg::CteRead<Error = SiftError> {
        &crate::plan::bridge::pg_ast::PgCteHost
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
        match op {
            100 => {
                if c != 0 {
                    out[0] = u64::from(run_target_series_nonempty_ex_rs(
                        a, in_u64, b as u8, in_i32,
                    )?);
                } else {
                    let oq = p_ptrs_to_list(in_u64)? as usize as *mut PgNode;
                    let mut tr = ptr::null_mut::<PgNode>();
                    for &x in in_i32 {
                        tr = p_bms_add(tr, x)? as usize as *mut PgNode;
                    }
                    let mut host = PgCteHost;
                    let ok = run_series_nonempty_ex(
                        &mut host,
                        pg_ptr(a),
                        PgPtr::new(oq),
                        b as u8,
                        PgPtr::new(tr),
                    )?;
                    p_bms_free(tr.cast());
                    p_list_free(oq.cast());
                    out[0] = u64::from(ok);
                }
            }
            103 => {
                let mut host = PgCteHost;
                let ok = run_series_nonempty_direct(&mut host, a as usize as *mut PgNode, in_u64)?
                    || (run_target_series_nonempty_direct(a, in_u64)?
                        && run_values_query_quiet_direct(a, in_u64)?)
                    || (b == 0 && fd_get(a as usize as *mut sift_abi::PgNode, FD_Q_HAS_SRFS) != 0);
                out[0] = u64::from(ok);
            }
            101 => {
                if let Some(cx) = self.cx {
                    out[0] = (folded_query_cached_rs(
                        cx.folded_cache as usize as *mut PgNode,
                        a as usize as *mut PgNode,
                    )?) as usize as u64;
                }
            }
            102 => {
                if let Some(cx) = self.cx
                    && a != 0
                {
                    let mut has_uncond = false;
                    let mut bad = false;
                    let mut host = PgCteHost;
                    walk_expr(
                        crate::plan::host::client::fd_get(
                            a as usize as *mut sift_abi::PgNode,
                            fields::FD_FUNCEXPR_ARGS,
                        ),
                        true,
                        &mut |n| {
                            if bad {
                                return Ok(WalkCtrl::Stop);
                            }
                            let (_, k, _) = node_tags(n as usize as *mut sift_abi::PgNode);
                            if k == NK_VAR {
                                if read::var_levelsup(n as usize as *mut sift_abi::PgNode) as i32
                                    != c
                                {
                                    bad = true;
                                    return Ok(WalkCtrl::Stop);
                                }
                                let vno = read::var_no(n as usize as *mut sift_abi::PgNode) as u32;
                                if p_bms_member(
                                    cx.uncond_reach_rtis as usize as *mut PgNode,
                                    vno as i32,
                                ) {
                                    let params = ColReachParams {
                                        parents_top_first: pg_ptr(cx.parents_top_first),
                                        owner: pg_ptr(cx.owner),
                                        body: pg_ptr(cx.body),
                                        name: cx.name_str.clone(),
                                        safe_queries: pg_ptr(cx.safe_queries),
                                        reader_varno: vno,
                                        fn_rte: pg_ptr(b),
                                        depth: c,
                                        where_raises: cx.where_raises,
                                        require_body: true,
                                    };
                                    if run_col_reaches_rel(
                                        &mut host,
                                        pg_ptr(cx.lat_q),
                                        pg_ptr(cx.stack_list),
                                        vno,
                                        read::var_attno(n as usize as *mut sift_abi::PgNode) as i16,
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
                        },
                    )?;
                    *cx.is_jsonb_srf.borrow_mut() = is_jsonb_srf_oid_rs(read::func_id(
                        a as usize as *mut sift_abi::PgNode,
                    )
                        as u32)?;
                    out[0] = u64::from(!bad && has_uncond);
                }
            }
            _ => {}
        }
        Ok(out)
    }
}
pub fn run_rte_subquery_rs(
    q: *mut sift_abi::PgNode,
    stack: &[u64],
    rti: i32,
    inline_only: bool,
) -> Result<Option<(u64, Vec<u64>)>, SiftError> {
    let mut host = LeftHost { cx: None };
    run_rte_subquery(&mut host, (q) as usize as u64, stack, rti, inline_only)
}
pub fn run_right_grouped_barrier_rs(
    q: *mut sift_abi::PgNode,
    stack: &[u64],
    node: *mut sift_abi::PgNode,
) -> Result<bool, SiftError> {
    if node.is_null() || node_tags(node).1 != NK_RTR {
        return Ok(false);
    }
    let Some((sub, sub_stack)) =
        run_rte_subquery_rs(q, stack, fd_get(node, FD_RTR_RTI) as i32, true)?
    else {
        return Ok(false);
    };
    let mut host = LeftHost { cx: None };
    let so = fd_get(sub as usize as *mut sift_abi::PgNode, FD_Q_SETOPS);
    if so != 0 && !run_grouped_setop(&mut host, sub, &sub_stack, so, 0)? {
        return Ok(false);
    }
    run_grouped_barrier(&mut host, sub, &sub_stack, 0)
}
pub fn run_projection_source_rs(
    q: u64,
    stack: &[u64],
    rti: u32,
    cross: bool,
) -> Result<bool, SiftError> {
    let mut host = LeftHost { cx: None };
    run_projection_source(&mut host, q, stack, rti as i32, cross)
}
pub fn run_left_column_nonconstant_rs(
    q: u64,
    stack: &[u64],
    var: *mut sift_abi::PgNode,
) -> Result<bool, SiftError> {
    let leaf_rtr = checks::range_ref(read::var_no(var))?;
    let tracked = [read::var_attno(var) as i32];
    let mut host = LeftHost { cx: None };
    run_left_nonempty_walk(&mut host, q, stack, leaf_rtr, 2, &tracked)
}
pub fn run_quals_ec_safe_seen_rs(
    quals: *mut sift_abi::PgNode,
    flags: u8,
    seen_in: *mut sift_abi::PgNode,
) -> Result<(bool, u64), SiftError> {
    let mut host = LeftHost { cx: None };
    run_quals_ec_safe(&mut host, u64_p(quals), flags, u64_p(seen_in))
}
#[derive(Debug)]
pub struct RunLateralFnAfterBodyOkRsArgs {
    pub q: u64,
    pub rte: u64,
    pub uncond_reach_rtis: *mut sift_abi::PgNode,
    pub stack_list: *mut sift_abi::PgNode,
    pub parents_top_first: *mut sift_abi::PgNode,
    pub owner: *mut sift_abi::PgNode,
    pub body: *mut sift_abi::PgNode,
    pub name_ptr: *mut sift_abi::PgNode,
    pub safe_queries: *mut sift_abi::PgNode,
    pub where_raises: bool,
}
pub fn run_lateral_fn_after_body_ok_rs(
    RunLateralFnAfterBodyOkRsArgs {
        q,
        rte,
        uncond_reach_rtis,
        stack_list,
        parents_top_first,
        owner,
        body,
        name_ptr,
        safe_queries,
        where_raises,
    }: RunLateralFnAfterBodyOkRsArgs,
) -> Result<(bool, bool), SiftError> {
    if q == 0 || rte == 0 {
        return Ok((false, false));
    }
    let cx = LeftLatCx {
        folded_cache: 0,
        lat_q: q,
        owner: u64_p(owner),
        body: u64_p(body),
        uncond_reach_rtis: u64_p(uncond_reach_rtis),
        stack_list: u64_p(stack_list),
        parents_top_first: u64_p(parents_top_first),
        safe_queries: u64_p(safe_queries),
        name_str: cstr_u64(u64_p(name_ptr)),
        where_raises,
        is_jsonb_srf: RefCell::new(false),
    };
    let mut host = LeftHost { cx: Some(&cx) };
    let ok = run_lat_fn_after_body(&mut host, q, rte, !p_bms_empty(uncond_reach_rtis))?;
    let is_j = *cx.is_jsonb_srf.borrow();
    Ok((ok, is_j))
}
#[derive(Debug)]
pub struct RunLateralSubqAfterBodyOkRsArgs<'a0> {
    pub q: u64,
    pub lat_rti: u32,
    pub uncond_reach_rtis: u64,
    pub folded_cache: *mut sift_abi::PgNode,
    pub stack_list: u64,
    pub parents_top_first: *mut sift_abi::PgNode,
    pub owner: *mut sift_abi::PgNode,
    pub body: *mut sift_abi::PgNode,
    pub name_str: &'a0 str,
    pub safe_queries: *mut sift_abi::PgNode,
    pub where_raises: bool,
}
pub fn run_lateral_subq_after_body_ok_rs(
    RunLateralSubqAfterBodyOkRsArgs {
        q,
        lat_rti,
        uncond_reach_rtis,
        folded_cache,
        stack_list,
        parents_top_first,
        owner,
        body,
        name_str,
        safe_queries,
        where_raises,
    }: RunLateralSubqAfterBodyOkRsArgs<'_>,
) -> Result<(bool, bool), SiftError> {
    if q == 0 {
        return Ok((false, false));
    }
    let mut host0 = LeftHost { cx: None };
    let jt = fd_get(q as usize as *mut sift_abi::PgNode, FD_Q_JOINTREE);
    if !sift_vec::cte_plan::left_engine::run_from_contains_rti(&mut host0, jt, lat_rti)?
        || !run_lat_join_after_uncond(&mut host0, jt, lat_rti, true)?
    {
        return Ok((false, false));
    }
    let cx = LeftLatCx {
        folded_cache: u64_p(folded_cache),
        lat_q: q,
        owner: u64_p(owner),
        body: u64_p(body),
        uncond_reach_rtis,
        stack_list,
        parents_top_first: u64_p(parents_top_first),
        safe_queries: u64_p(safe_queries),
        name_str: name_str.to_owned(),
        where_raises,
        is_jsonb_srf: RefCell::new(false),
    };
    let mut host = LeftHost { cx: Some(&cx) };
    let ok = run_lat_subq_after_body(
        &mut host,
        q,
        lat_rti as i32,
        !p_bms_empty(uncond_reach_rtis as usize as *mut sift_abi::PgNode),
    )?;
    let is_j = *cx.is_jsonb_srf.borrow();
    Ok((ok, is_j))
}
