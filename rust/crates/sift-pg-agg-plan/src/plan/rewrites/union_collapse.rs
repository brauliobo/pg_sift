#![cfg(feature = "host-pg")]
use crate::ile::jsonb_exact::rel_exact_bounded_impl;
use crate::ile::keys_src;
use crate::ile::safety::query_aggregates_raise;
use crate::pg::NodeOpt;
use crate::pg::borrow_node;
use crate::plan::abi::rewrite::{
    F_DATE_TIMESTAMP, RELKIND_PARTITIONED_TABLE, REWRITE_TAG_CONST as TAG_CONST, REWRITE_TAG_PARAM as TAG_PARAM,
    REWRITE_TAG_QUERY as TAG_QUERY, REWRITE_TAG_SUBLINK as TAG_SUBLINK, REWRITE_TAG_VAR as TAG_VAR, TAG_FUNC_EXPR,
    TAG_NULL_TEST, TAG_OPER_EXPR, TYPECACHE_BTREE_OPFAMILY, TYPECACHE_EQ_OPR, TYPECACHE_GT_OPR, TYPECACHE_LT_OPR,
    TYPECACHE_RANGE_INFO,
};
use crate::plan::bridge::ast_helpers::{
    coll_det, collect_union_arms_impl, has_outer_vars_impl, plain_var_impl, query_is_simple_arm_impl,
};
use crate::plan::bridge::pg::{
    bms_equal, bms_free, bms_is_empty, bms_is_member, bms_membership, bms_singleton_member, copy_object, expr_kids,
    expr_type_mod_coll, list_first, list_free, list_len, list_make2, list_member_oid, list_nth, list_nth_int,
    list_nth_oid, list_to_vec, make_const, palloc0, pg_equal, rt_fetch, run_pg, tag_of,
};

use crate::plan::bridge::pg_ast::PgCteHost;
use crate::plan::consts::{F_DATE_PL_INTERVAL, F_ELEM_CONTAINED_BY_RANGE};
use crate::plan::host::client::read;
use crate::plan::host::rewrite as nodes;
use crate::plan::host::rewrite::{catalog, set, throwing};
use crate::plan::pb::misc_plan::union_day_shifts;
use crate::plan::qual::filter::conjuncts_impl;
use core::ffi::c_void;
use core::{mem, ptr};
use sift_abi::pg::{DATEOID, INTERVALOID};
use sift_abi::{PgList, PgNode};
use sift_host::SiftError;
use sift_pg_base::pg::borrow::PgRefOpt;
use sift_pg_base::pg::borrow::{PgListRef, PgOidList, PgRef};
use sift_pg_sys::pg as sys;

use sift_plan_ir::union_collapse::{
    BranchQualInput, CollapseMode, CommonQualFlags, MergeArmColFlags, MergeColStrategy, ParsedArmBranch,
    union_scan_is_unsafe,
};
use sift_plan_ir::union_collapse_driver::{UcKeyInfo, UnionCollapseHost, run_union_cte_collapse};
pub fn date_shift_op<'pg>(expr_r: PgRef<'pg, sys::Node>) -> Result<crate::pg::NodeOpt<'pg>, SiftError> {
    let expr: *mut sift_abi::PgNode = expr_r.as_ptr().cast();
    if tag_of(Some(expr_r)) != TAG_FUNC_EXPR {
        return Ok(None);
    }
    let f = nodes::function(crate::pg::planner_node(&expr));
    if f[0] as u32 != F_DATE_TIMESTAMP || list_len(crate::pg::planner_node(&crate::pg::node_ptr(f[3]))) != 1 {
        return Ok(None);
    }
    let a0 = list_first(unsafe { sift_pg_base::pg::borrow::PgListRef::from_raw(crate::pg::node_ptr(f[3]).cast()) });
    if tag_of(a0) != TAG_OPER_EXPR {
        return Ok(None);
    }
    let eo = nodes::operator(a0.and_then(|node| node.cast()));
    if catalog::operator_info(eo[0])?[0] as u32 != F_DATE_PL_INTERVAL
        || list_len(crate::pg::planner_node(&crate::pg::node_ptr(eo[3]))) != 2
    {
        return Ok(None);
    }
    if tag_of(list_nth(crate::pg::planner_list(&crate::pg::node_ptr(eo[3])), 1)) != TAG_CONST {
        return Ok(None);
    }
    Ok(crate::pg::opt_abi(a0))
}
pub fn with_shift<'pg>(
    wrapper: PgRef<'pg, sys::Node>,
    base: PgRef<'pg, sys::Node>,
    shift: u64,
) -> Result<crate::pg::NodeOpt<'pg>, SiftError> {
    let cast = crate::pg::node_ptr(copy_object(crate::pg::opt_abi(Some(wrapper)))?);
    let op = list_first(crate::pg::planner_list(&(read::func_args(crate::pg::planner_node(&cast))).cast()))
        .as_ptr()
        .cast::<c_void>();
    set::operator_args(op as usize as u64, list_make2(base.as_ptr() as usize as u64, shift)?.as_ptr(), 0);
    Ok(unsafe { crate::pg::borrow_node(cast) })
}
pub fn column_type_matches(e: PgRef<'_, sys::Node>, setop: PgRef<'_, sys::Node>, col: i32) -> Result<bool, SiftError> {
    let (et, etm, ec) = expr_type_mod_coll(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(e.as_ptr().cast()) })?;
    let s0 = nodes::set_operation(crate::pg::planner_node(&setop.as_ptr().cast()));
    let s1 = nodes::set_columns(crate::pg::planner_node(&setop.as_ptr().cast()));
    Ok(et == list_nth_oid(s0[3], col)?
        && etm == list_nth_int(crate::pg::planner_ints(&crate::pg::node_ptr(s1[0])), col)
        && ec == list_nth_oid(s1[1], col)?)
}
use super::union_emit::{build_const_range_node, emit_collapsed_body_impl};
fn jt_has_var(n_r: Option<PgRef<'_, sys::Node>>, rti: u32, attno: i16) -> Result<bool, SiftError> {
    let Some(n_r) = n_r else {
        return Ok(false);
    };
    let n: *mut PgNode = n_r.as_ptr().cast();
    let t = tag_of(crate::pg::planner_node(&n));
    if t == TAG_VAR {
        let v = nodes::var(crate::pg::planner_node(&n));
        return Ok((v[0] as u32) == rti && (v[1] as i64 as i16) == attno && (v[2] as u32) == 0);
    }
    if t == TAG_QUERY {
        return Ok(false);
    }
    for k in super::children(n_r, false, None)? {
        if jt_has_var(k, rti, attno)? {
            return Ok(true);
        }
    }
    Ok(false)
}
impl<'pg> UnionCollapseHost for PgCteHost<'pg> {
    fn collect_union_arms(&mut self, q: NodeOpt<'pg>, nrtes: i32) -> Result<Vec<NodeOpt<'pg>>, SiftError> {
        let qu = q.as_ptr().cast::<c_void>();
        let setops = read::query_set_operations(crate::pg::planner_node(&qu.cast())).cast::<c_void>();
        let mut refs = sift_pg_base::pg::borrow::PgListRef::NIL;
        if !collect_union_arms_impl(
            unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(qu.cast()) },
            unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(setops.cast()) },
            true,
            nrtes,
            &mut refs,
        )? {
            return Ok(Vec::new());
        }
        let rtable = read::query_rtable(crate::pg::planner_node(&qu.cast())).cast::<c_void>();
        let mut arms = Vec::new();
        for r in list_to_vec(refs)? {
            let rti = read::range_index(crate::pg::planner_node(&crate::pg::node_ptr(r))) as u32;
            let sub = crate::pg::node_ptr(nodes::rte_source(rt_fetch(rti, crate::pg::planner_list(&rtable.cast())))[0]);
            if read::query_jointree(crate::pg::planner_node(&sub)).is_null()
                || !query_is_simple_arm_impl(
                    unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(sub.cast()) },
                    false,
                    true,
                )
                || has_outer_vars_impl(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(sub.cast()) }, 0)?
                || throwing::volatile(sub.cast())? != 0
            {
                return Ok(Vec::new());
            }
            arms.push(unsafe { borrow_node(sub) });
        }
        Ok(arms)
    }
    fn arm_conjuncts(&mut self, arm_q: NodeOpt<'pg>) -> Result<Vec<NodeOpt<'pg>>, SiftError> {
        let query = crate::pg::tagged(arm_q).and_then(|node| node.cast::<sift_pg_sys::pg::Query>());
        let ql = conjuncts_impl(query.and_then(|q| q.jointree()).and_then(|jt| jt.quals()))?;
        Ok(ql.iter().map(crate::pg::opt_abi).collect())
    }
    fn first_input_quiet(
        &mut self,
        first_arm: NodeOpt<'pg>,
        parents_with_q: &[NodeOpt<'pg>],
    ) -> Result<bool, SiftError> {
        let first = first_arm.as_ptr().cast::<c_void>();
        let input = crate::plan::host::pg::make_or_copy(1, first.cast())?;
        let sources = crate::plan::host::pg::make_or_copy(
            4,
            read::query_jointree(crate::pg::planner_node(&first.cast())).cast(),
        )?;
        set::target_list(crate::pg::required_node(&input)?, ptr::null_mut());
        set::from_quals(crate::pg::required_node(&sources)?, 0);
        set::jointree(crate::pg::required_node(&input)?, sources);
        let plist = crate::plan::bridge::pg_ast::pg_list_from(parents_with_q.iter().copied())?;
        let raises = crate::ile::safety::cte_body_expr_may_raise_stack_impl(
            crate::pg::planner_list(&plist.as_ptr().cast()),
            None,
            crate::pg::planner_node(&input),
            sift_pg_base::pg::borrow::PgListRef::NIL,
            false,
        )?;
        list_free(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(plist.as_ptr().cast()) })?;
        Ok(!raises)
    }
    fn setop_col_is_date(&self, setop: NodeOpt<'pg>, col: usize) -> bool {
        let ct = nodes::set_operation(crate::pg::planner_node(&(setop.as_ptr()).cast()))[3];
        col < list_len(crate::pg::planner_node(&crate::pg::node_ptr(ct))).max(0) as usize
            && list_nth_oid(ct, col as i32).unwrap_or(0) == DATEOID
    }
    fn inspect_branch_qual(
        &mut self,
        arm_q: NodeOpt<'pg>,
        qual: NodeOpt<'pg>,
        key: &mut UcKeyInfo<NodeOpt<'pg>>,
    ) -> Result<(BranchQualInput, NodeOpt<'pg>), SiftError> {
        let mut out_q = BranchQualInput::default();
        let mut out_rhs = ptr::null_mut::<PgNode>();
        let q = (qual.as_ptr()).cast::<c_void>();
        if tag_of(crate::pg::planner_node(&q.cast())) != TAG_OPER_EXPR {
            return Ok((out_q, None));
        }
        let eo = nodes::operator(crate::pg::planner_operator(&q.cast()));
        if list_len(crate::pg::planner_node(&crate::pg::node_ptr(eo[3]))) != 2 || !coll_det((eo[2] >> 32) as u32)? {
            return Ok((out_q, None));
        }
        let mut left = list_first(crate::pg::planner_list(&crate::pg::node_ptr(eo[3]))).as_ptr().cast::<PgNode>();
        let mut right = list_nth(crate::pg::planner_list(&crate::pg::node_ptr(eo[3])), 1).as_ptr().cast::<PgNode>();
        let mut opno = eo[0] as u32;
        if matches!(tag_of(crate::pg::planner_node(&left.cast())), TAG_CONST | TAG_PARAM) {
            mem::swap(&mut left, &mut right);
            opno = catalog::operator_info(u64::from(opno))?[2] as u32;
            if opno == 0 {
                return Ok((out_q, None));
            }
        }
        out_q.is_valid_op = true;
        let mut key_ok = false;
        if tag_of(crate::pg::planner_node(&left.cast())) == TAG_VAR {
            let v0 = nodes::var(crate::pg::planner_node(&left));
            if (v0[2] as u32) == 0 && (v0[1] as i64 as i16) > 0 {
                if key.key_var.is_some() {
                    key_ok = pg_equal(
                        crate::pg::planner_node(&(key.key_var.as_ptr()).cast()),
                        crate::pg::planner_node(&left.cast()),
                    )?;
                } else {
                    let query = crate::pg::tagged(arm_q).and_then(PgRef::cast::<sift_pg_sys::pg::Query>);
                    let r0 = nodes::rte(query.and_then(|q| rt_fetch(v0[0] as u32, q.rtable())));
                    let vcoll = v0[3] as u32;
                    if (r0[0] & 0xFF) == 1 && keys_src::rel_scannable_impl(r0[1] as u32)? && coll_det(vcoll)? {
                        let vt = (v0[2] >> 32) as u32;
                        let tc = catalog::type_cache(
                            u64::from(vt),
                            (TYPECACHE_BTREE_OPFAMILY | TYPECACHE_EQ_OPR | TYPECACHE_LT_OPR | TYPECACHE_GT_OPR) as u64,
                        )?;
                        if tc.0 != 0 {
                            let opf = tc.3 as u32;
                            let le = if opf != 0 {
                                crate::plan::host::pg::family_member(u64::from(opf), u64::from(vt), u64::from(vt), 2)?
                                    as u32
                            } else {
                                0
                            };
                            let ge = if opf != 0 {
                                crate::plan::host::pg::family_member(u64::from(opf), u64::from(vt), u64::from(vt), 4)?
                                    as u32
                            } else {
                                0
                            };
                            *key = UcKeyInfo {
                                key_var: unsafe { borrow_node(left) },
                                key_varno: v0[0] as u32,
                                key_type: vt,
                                key_coll: vcoll,
                                btree_opf: opf,
                                eq_op: tc.0 as u32,
                                lt_op: tc.1 as u32,
                                le_op: le,
                                gt_op: tc.2 as u32,
                                ge_op: ge,
                                range_type: 0,
                            };
                            key_ok = true;
                        }
                    }
                }
            }
        }
        out_q.key_ok = key_ok;
        if key_ok {
            out_rhs = right;
            out_q.is_range_contained = catalog::operator_info(u64::from(opno))?[0] as u32 == F_ELEM_CONTAINED_BY_RANGE;
            let rt = tag_of(crate::pg::planner_node(&right.cast()));
            if rt == TAG_CONST {
                let k = nodes::constant(crate::pg::planner_node(&right));
                if ((k[2] >> 32) & 1) == 0 {
                    out_q.rhs_kind = 1;
                    out_q.rhs_type = k[0] as u32;
                }
            } else if rt == TAG_PARAM {
                let pm = nodes::parameter(crate::pg::planner_node(&right));
                if pm[0] == 0 {
                    out_q.rhs_kind = 2;
                    out_q.rhs_type = pm[2] as u32;
                }
            }
            out_q.btree_strat = if key.btree_opf != 0 {
                catalog::operator_strategy(u64::from(opno), u64::from(key.btree_opf), 0)?.0 as u16
            } else {
                0
            };
            out_q.eq_op_match = opno == key.eq_op;
        }
        Ok((out_q, unsafe { borrow_node(out_rhs) }))
    }
    fn build_range_val(
        &mut self,
        key: &UcKeyInfo<NodeOpt<'pg>>,
        branch: &ParsedArmBranch,
        rhs0: NodeOpt<'pg>,
        rhs1: NodeOpt<'pg>,
    ) -> Result<(NodeOpt<'pg>, bool), SiftError> {
        if branch.has_param {
            return Ok((None, true));
        }
        let tc = crate::pg::node_ptr(
            catalog::pg_try_cat_type_cache(u64::from(key.range_type), TYPECACHE_RANGE_INFO as u64)?.1,
        );
        let (rhs0_r, rhs1_r, tc_r) = unsafe {
            (PgRef::from_raw(rhs0.as_ptr().cast()), PgRef::from_raw(rhs1.as_ptr().cast()), PgRef::from_raw(tc.cast()))
        };
        let Some(tc_r) = tc_r else {
            return Ok((None, false));
        };
        let r = crate::pg::node_ptr(build_const_range_node(key, branch, rhs0_r, rhs1_r, tc_r)?);
        let val = read::const_value(crate::pg::planner_node(&r));
        let non_empty = catalog::range_empty(val)? == 0;
        Ok((None, non_empty))
    }
    fn inspect_common_qual(
        &mut self,
        parents_with_q: &[NodeOpt<'pg>],
        first_arm: NodeOpt<'pg>,
        qual: NodeOpt<'pg>,
        fact_rti: u32,
        inner_sources_all: bool,
    ) -> Result<CommonQualFlags, SiftError> {
        let mut cq = CommonQualFlags::default();
        let plist = crate::plan::bridge::pg_ast::pg_list_from(parents_with_q.iter().copied())?;
        let (arm, q) = (first_arm.as_ptr().cast::<c_void>(), qual.as_ptr().cast::<c_void>());
        cq.may_raise = crate::ile::safety::cte_body_expr_may_raise_stack_impl(
            crate::pg::planner_list(&plist.as_ptr().cast()),
            crate::pg::planner_node(&arm.cast()),
            crate::pg::planner_node(&q.cast()),
            sift_pg_base::pg::borrow::PgListRef::NIL,
            false,
        )?;
        if cq.may_raise {
            let relids = crate::plan::host::pg::ast_varnos_at_level(q.cast(), core::ptr::null_mut(), 0)?;
            let relids_set = unsafe { sift_pg_base::pg::borrow::PgSet::from_raw(relids.cast()) };
            cq.at_join = bms_membership(relids_set) == 2;
            cq.has_fact_rel = bms_is_member(fact_rti as i32, relids_set)?;
            if !cq.at_join {
                cq.raises_at_join_ok = true;
            } else if inner_sources_all {
                let sources = crate::plan::host::pg::ast_jointree_relids(
                    read::query_jointree(crate::pg::planner_node(&arm.cast())).cast(),
                    0,
                    0,
                )?;
                cq.raises_at_join_ok = bms_equal((relids) as usize as u64, (sources) as usize as u64)?;
                bms_free(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(sources) })?;
            }
            bms_free(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(relids) })?;
        } else {
            let nt = if tag_of(crate::pg::planner_node(&q.cast())) == TAG_NULL_TEST
                && read::null_row(crate::pg::planner_node(&q.cast())) == 0
            {
                read::null_arg(crate::pg::planner_node(&q.cast()))
            } else {
                q
            };
            let v = plain_var_impl(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(nt.cast()) }).as_ptr();
            cq.is_fact_plain_or_nulltest = !v.is_null() && (read::var_no(v) as u32) == fact_rti;
            if !cq.is_fact_plain_or_nulltest
                && tag_of(crate::pg::planner_node(&q.cast())) == TAG_SUBLINK
                && nodes::sublink(crate::pg::planner_node(&q.cast()))[0] == 2
                && throwing::volatile(q.cast())? == 0
                && !crate::ile::safety::cte_body_expr_may_raise_stack_impl(
                    crate::pg::planner_list(&plist.as_ptr().cast()),
                    crate::pg::planner_node(&arm.cast()),
                    crate::pg::planner_node(&q.cast()),
                    sift_pg_base::pg::borrow::PgListRef::NIL,
                    false,
                )?
            {
                let r = crate::plan::host::pg::ast_varnos_at_level(
                    read::sublink_test(crate::pg::planner_node(&q.cast())).cast(),
                    core::ptr::null_mut(),
                    0,
                )?;
                cq.is_fact_membership_sublink = {
                    let r_set = unsafe { sift_pg_base::pg::borrow::PgSet::from_raw(r.cast()) };
                    bms_membership(r_set) == 1 && bms_singleton_member(r_set)? == fact_rti as i32
                };
                bms_free(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(r) })?;
            }
        }
        list_free(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(plist.as_ptr().cast()) })?;
        Ok(cq)
    }
    fn fact_rel_info(&mut self, arm: NodeOpt<'pg>, fact_rti: u32) -> Result<(u32, bool), SiftError> {
        let query = crate::pg::tagged(arm).and_then(PgRef::cast::<sift_pg_sys::pg::Query>);
        let r0 = nodes::rte(query.and_then(|q| rt_fetch(fact_rti, q.rtable())));
        let relid = r0[1] as u32;
        let rk = ((r0[0] >> 8) & 0xFF) as u8;
        let inh = ((r0[0] >> 16) & 1) != 0;
        let part_or_inh =
            rk == RELKIND_PARTITIONED_TABLE || (inh && catalog::attribute_type(u64::from(relid), 0)?.1 != 0);
        Ok((relid, part_or_inh))
    }
    fn rel_exact_bounded(
        &mut self,
        raising_rel: u32,
        fact_rti: u32,
        first_arm: NodeOpt<'pg>,
        top: NodeOpt<'pg>,
    ) -> Result<bool, SiftError> {
        let arm = first_arm.as_ptr().cast::<c_void>();
        let jt = read::query_jointree(crate::pg::planner_node(&arm.cast()));
        let quals = if !jt.is_null() { read::from_quals(crate::pg::planner_node(&jt.cast())) } else { ptr::null_mut() };
        rel_exact_bounded_impl(
            raising_rel as u32,
            fact_rti as u32,
            first_arm,
            unsafe { PgRef::from_raw(quals.cast()) },
            top,
        )
    }
    fn jointree_has_var(&mut self, jt: NodeOpt<'pg>, rti: u32, attno: i16) -> Result<bool, SiftError> {
        unsafe {
            for k in expr_kids(sift_pg_base::pg::borrow::PgRef::from_raw((jt.as_ptr()).cast()), false)? {
                if jt_has_var(PgRef::from_raw(k.cast()), rti, attno)? {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }
    fn inspect_merge_col(
        &mut self,
        arms: &[NodeOpt<'pg>],
        setop: NodeOpt<'pg>,
        col: usize,
        parents_with_q: &[NodeOpt<'pg>],
        is_date: bool,
    ) -> Result<(Vec<MergeArmColFlags>, bool, bool), SiftError> {
        let plist = crate::plan::bridge::pg_ast::pg_list_from(parents_with_q.iter().copied())?;
        let mut raw = vec![MergeArmColFlags::default(); arms.len()];
        let mut exprs = vec![ptr::null_mut::<PgNode>(); arms.len()];
        let (mut all_eq, mut ok) = (true, true);
        let su = setop.as_ptr().cast::<c_void>();
        unsafe {
            let Some(su_r) = PgRef::from_raw(su.cast()) else {
                list_free(sift_pg_base::pg::borrow::PgRef::from_raw(plist.as_ptr().cast()))?;
                return Ok((raw, false, false));
            };
            for (i, &arm) in arms.iter().enumerate() {
                let te = list_nth(
                    crate::pg::planner_list(
                        &(read::query_target_list(crate::pg::tagged(arm).and_then(|node| node.cast()))).cast(),
                    ),
                    col as i32,
                )
                .as_ptr()
                .cast::<sift_abi::PgList>()
                .cast::<c_void>();
                let t = nodes::target_entry(te as usize as u64);
                let mut e = crate::pg::node_ptr(t[0]);
                raw[i].resjunk = (t[2] >> 32) != 0;
                raw[i].type_ok = !raw[i].resjunk
                    && PgRef::from_raw(e.cast()).map_or(Ok(false), |er| column_type_matches(er, su_r, col as i32))?;
                exprs[i] = e.cast();
                if !raw[i].type_ok {
                    ok = false;
                    break;
                }
                raw[i].eq_to_arm0 = pg_equal(crate::pg::planner_node(&e), crate::pg::planner_node(&exprs[0].cast()))?;
                all_eq &= raw[i].eq_to_arm0;
                let et = tag_of(crate::pg::planner_node(&e));
                if et != TAG_CONST
                    && et != TAG_PARAM
                    && throwing::has_vars(e)? == 0
                    && throwing::sublink(e)? == 0
                    && throwing::mutable(PgRef::from_raw(e))? == 0
                    && !crate::ile::safety::query_qual_may_raise_impl(
                        crate::pg::required_node(&arm.as_ptr().cast())?,
                        crate::pg::planner_node(&e),
                    )?
                {
                    e = crate::plan::host::pg::ast_eval_const(e, ptr::null_mut())?;
                }
                let et2 = tag_of(crate::pg::planner_node(&e));
                raw[i].uniform_val_ok = (et2 == TAG_CONST
                    || (et2 == TAG_PARAM
                        && nodes::parameter(sift_pg_base::pg::borrow::PgRef::from_raw(e.cast()))[0] == 0))
                    && PgRef::from_raw(e.cast()).map_or(Ok(false), |er| column_type_matches(er, su_r, col as i32))?;
            }
            let mut arm0_raises = false;
            let mut day_shift = false;
            if ok && all_eq {
                arm0_raises = crate::ile::safety::cte_body_expr_may_raise_stack_impl(
                    crate::pg::planner_list(&plist.as_ptr().cast()),
                    crate::pg::planner_node(&arms[0].as_ptr().cast()),
                    crate::pg::planner_node(&exprs[0].cast()),
                    sift_pg_base::pg::borrow::PgListRef::NIL,
                    false,
                )?;
            } else if ok {
                for (i, &arm) in arms.iter().enumerate() {
                    raw[i].may_raise_strict = crate::ile::safety::cte_body_expr_may_raise_stack_impl(
                        crate::pg::planner_list(&plist.as_ptr().cast()),
                        crate::pg::planner_node(&arm.as_ptr().cast()),
                        crate::pg::planner_node(&exprs[i].cast()),
                        sift_pg_base::pg::borrow::PgListRef::NIL,
                        true,
                    )?;
                }
                if is_date {
                    let arm_exprs: Vec<_> = exprs.iter().map(|&e| PgRef::from_raw(e.cast())).collect();
                    day_shift = union_day_shifts(&arm_exprs)?.is_some();
                    let (mut wrap, mut base) = (ptr::null_mut::<PgNode>(), ptr::null_mut::<PgNode>());
                    if !day_shift {
                        for (i, &e) in exprs.iter().enumerate() {
                            let op = PgRef::from_raw(e.cast()).map_or(Ok(None), date_shift_op)?.as_ptr();
                            raw[i].is_date_shift = !op.is_null();
                            if !op.is_null() && wrap.is_null() {
                                wrap = e;
                                base = list_first(crate::pg::planner_list(&(read::op_args(op)).cast())).as_ptr().cast();
                            }
                        }
                        if let (Some(wrap_r), Some(base_r)) =
                            (PgRef::from_raw(wrap.cast()), PgRef::from_raw(base.cast()))
                        {
                            for (i, &e) in exprs.iter().enumerate() {
                                let op = PgRef::from_raw(e.cast()).map_or(Ok(None), date_shift_op)?.as_ptr();
                                if pg_equal(crate::pg::planner_node(&e.cast()), Some(base_r))? {
                                    let zc = make_const(INTERVALOID, -1, 0, 16, palloc0(16)?, false, false)?;
                                    raw[i].expr_eq_shift_base = true;
                                    raw[i].zero_shift_raises = crate::ile::safety::query_expr_may_raise_impl(
                                        crate::pg::required_node(&arms[i].as_ptr().cast())?,
                                        crate::pg::planner_node(&with_shift(wrap_r, base_r, zc)?.as_ptr()),
                                    )?;
                                } else if !op.is_null()
                                    && pg_equal(
                                        list_first(crate::pg::planner_list(&(read::op_args(op)).cast())),
                                        crate::pg::planner_node(&base.cast()),
                                    )?
                                {
                                    raw[i].shift_base_eq_first = true;
                                }
                            }
                        }
                    }
                }
            }
            list_free(sift_pg_base::pg::borrow::PgRef::from_raw(plist.as_ptr().cast()))?;
            Ok((raw, arm0_raises, day_shift))
        }
    }
    #[allow(clippy::too_many_arguments)]
    fn emit_collapsed_body(
        &mut self,
        q: NodeOpt<'pg>,
        setop: NodeOpt<'pg>,
        arms: &[NodeOpt<'pg>],
        arm_quals: &[Vec<NodeOpt<'pg>>],
        arm_rhs: &[(NodeOpt<'pg>, NodeOpt<'pg>)],
        branches: &[ParsedArmBranch],
        mode: CollapseMode,
        key: &UcKeyInfo<NodeOpt<'pg>>,
        common_quals: &[NodeOpt<'pg>],
        quiet_indices: &[u32],
        guard_indices: &[u32],
        has_raising: bool,
        raising_idx: u32,
        col_strategies: &[(MergeColStrategy, u32)],
        has_sublinks: bool,
    ) -> Result<NodeOpt<'pg>, SiftError> {
        emit_collapsed_body_impl(
            q,
            setop,
            arms,
            arm_quals,
            arm_rhs,
            branches,
            mode,
            key,
            common_quals,
            quiet_indices,
            guard_indices,
            has_raising,
            raising_idx,
            col_strategies,
            has_sublinks,
        )
    }
    fn set_cte_query(&mut self, cte: NodeOpt<'pg>, body: NodeOpt<'pg>) {
        if let Some(cte) = crate::pg::tagged(cte).and_then(|n| n.cast()) {
            set::cte_query(cte, (body.as_ptr()) as usize as u64);
        }
    }
    fn add_cte_refcount(&mut self, cte: NodeOpt<'pg>, delta: i32) {
        let cur = nodes::cte((cte.as_ptr()) as usize as u64)[3] as i64 as i32;
        if let Some(cte) = crate::pg::tagged(cte).and_then(|n| n.cast()) {
            set::cte_refs(cte, (cur + delta) as i64 as u64);
        }
    }
    fn setop_ncols(&self, setop: NodeOpt<'pg>) -> usize {
        list_len(crate::pg::planner_node(&crate::pg::node_ptr(
            nodes::set_operation(crate::pg::planner_node(&(setop.as_ptr()).cast()))[3],
        )))
        .max(0) as usize
    }
    fn list_append_unique_oid(&mut self, list: NodeOpt<'pg>, oid: u32) -> Result<NodeOpt<'pg>, SiftError> {
        Ok(unsafe { borrow_node(crate::plan::host::pg::unique_oid(list.as_ptr().cast(), u64::from(oid))?) })
    }
    fn arm_perminfos_equal(&mut self, a: NodeOpt<'pg>, b: NodeOpt<'pg>) -> Result<bool, SiftError> {
        pg_equal(
            crate::pg::planner_node(
                &(read::query_rteperminfos(crate::pg::tagged(a).and_then(|node| node.cast()))).cast(),
            ),
            crate::pg::planner_node(
                &(read::query_rteperminfos(crate::pg::tagged(b).and_then(|node| node.cast()))).cast(),
            ),
        )
    }
    fn query_own_aggs_may_raise(&mut self, q: NodeOpt<'pg>) -> Result<bool, SiftError> {
        query_aggregates_raise(crate::pg::required_node(&q.as_ptr().cast())?)
    }
}
fn check_unsafe_union_scan(
    p_r: Option<PgRef<'_, sys::Node>>,
    rtable: PgListRef<'_, sys::Node>,
    relations: PgOidList<'_>,
    baseline: bool,
) -> Result<bool, SiftError> {
    let Some(p_r) = p_r else {
        return Ok(false);
    };
    let p: *mut PgNode = p_r.as_ptr().cast();
    let _ = crate::plan::host::pg::ast_check_stack()?;
    let t = tag_of(crate::pg::planner_node(&p));
    let is_scan = matches!(t, 37 | 81..=88);
    if is_scan {
        let node = unsafe { PgRef::<sys::Node>::from_raw(p.cast()) };
        let excl = !baseline && crate::plan::pb::misc_plan::is_agg_scan_excl_join_filter_rs(node);
        let scanrelid = nodes::scan(crate::pg::planner_node(&p))[0] as u32;
        let in_rels = !excl
            && scanrelid > 0
            && list_member_oid(
                relations,
                crate::plan::host::join::complex::tail::table_entry(rtable, u64::from(scanrelid))
                    .map_or(0, |r| r.relid()),
            );
        let p0 = nodes::plan(crate::pg::planner_node(&p));
        let has_ext = !bms_is_empty(p0[3]);
        let mut qr = Vec::new();
        if in_rels && baseline && !has_ext {
            for q in list_to_vec(unsafe {
                sift_pg_base::pg::borrow::PgListRef::from_raw((crate::pg::u64_ptr::<PgList>(p0[2])).cast())
            })? {
                qr.push(crate::ile::safety::node_may_raise_impl(crate::pg::planner_node(&crate::pg::node_ptr(q)))?);
            }
        }
        if union_scan_is_unsafe(true, excl, in_rels, baseline, has_ext, &qr) {
            return Ok(true);
        }
    }
    let p1 = nodes::scan(crate::pg::planner_node(&p));
    let p0 = nodes::plan(crate::pg::planner_node(&p));
    unsafe {
        for c in
            list_to_vec(sift_pg_base::pg::borrow::PgListRef::from_raw((crate::pg::u64_ptr::<PgList>(p1[1])).cast()))?
        {
            if check_unsafe_union_scan(PgRef::from_raw(crate::pg::node_ptr(c).cast()), rtable, relations, baseline)? {
                return Ok(true);
            }
        }
        if t == crate::plan::abi::rewrite::REWRITE_TAG_SUBQUERY_SCAN
            && check_unsafe_union_scan(PgRef::from_raw(crate::pg::node_ptr(p1[2]).cast()), rtable, relations, baseline)?
        {
            return Ok(true);
        }
        Ok(check_unsafe_union_scan(PgRef::from_raw(crate::pg::node_ptr(p0[0]).cast()), rtable, relations, baseline)?
            || check_unsafe_union_scan(
                PgRef::from_raw(crate::pg::node_ptr(p0[1]).cast()),
                rtable,
                relations,
                baseline,
            )?)
    }
}
/// Whether `parse` changed, the relations whose conditions may raise, and whether every bound is exact.
pub fn union_cte_collapse(
    parse: NodeOpt<'_>,
) -> Result<(bool, sift_pg_base::pg::borrow::PgOidList<'_>, bool), SiftError> {
    let (changed, rels, exact) = run_union_cte_collapse(&mut PgCteHost::default(), unsafe {
        borrow_node(parse.as_ptr().cast::<sift_abi::PgNode>())
    })?;
    // The driver collects relation OIDs in the query context.
    Ok((changed, unsafe { sift_pg_base::pg::borrow::PgOidList::from_raw(rels.as_ptr().cast()) }, exact))
}
pub fn sift_agg_union_scans_safe(stmt: Option<PgRef<'_, sys::Node>>, relations: PgOidList<'_>, baseline: bool) -> bool {
    let Some(stmt) = stmt else {
        return true;
    };
    if relations.is_empty() {
        return true;
    }
    unsafe {
        run_pg(false, || {
            let s = nodes::planned_statement(sift_pg_base::pg::borrow::PgRef::from_raw(stmt.as_ptr().cast()));
            let rtable = PgListRef::from_raw(s[2].cast());
            if check_unsafe_union_scan(PgRef::from_raw(s[0].cast()), rtable, relations, baseline)? {
                return Ok(false);
            }
            for sp in list_to_vec(sift_pg_base::pg::borrow::PgListRef::from_raw((s[1]).cast()))? {
                if check_unsafe_union_scan(
                    PgRef::from_raw(crate::pg::node_ptr(sp).cast()),
                    rtable,
                    relations,
                    baseline,
                )? {
                    return Ok(false);
                }
            }
            Ok(true)
        })
    }
}
