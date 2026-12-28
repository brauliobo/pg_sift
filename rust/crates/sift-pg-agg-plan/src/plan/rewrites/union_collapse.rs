#![cfg(feature = "host-pg")]
use crate::ile::jsonb_exact::sift_agg_rel_exact_bounded;
use crate::ile::keys_src;
use crate::ile::safety_pred::agg_query_aggs_may_raise;
use crate::plan::abi::rewrite::{
    F_DATE_TIMESTAMP, RELKIND_PARTITIONED_TABLE, REWRITE_TAG_CONST as TAG_CONST,
    REWRITE_TAG_PARAM as TAG_PARAM, REWRITE_TAG_QUERY as TAG_QUERY,
    REWRITE_TAG_SUBLINK as TAG_SUBLINK, REWRITE_TAG_VAR as TAG_VAR, TAG_FUNC_EXPR, TAG_NULL_TEST,
    TAG_OPER_EXPR, TYPECACHE_BTREE_OPFAMILY, TYPECACHE_EQ_OPR, TYPECACHE_GT_OPR, TYPECACHE_LT_OPR,
    TYPECACHE_RANGE_INFO,
};
use crate::plan::bridge::ast_helpers::{
    CollectUnionArmsImplArgs, coll_det, collect_union_arms_impl, has_outer_vars_impl,
    plain_var_impl, query_is_simple_arm_impl,
};
use crate::plan::bridge::ir::{PlIrHost, pg_ptr};
use crate::plan::bridge::pg::{
    bms_equal, bms_free, bms_is_empty, bms_is_member, bms_membership, bms_singleton_member,
    copy_object, expr_kids, expr_type_mod_coll, list_free, list_len, list_make2, list_member_oid,
    list_nth, list_nth_int, list_nth_oid, list_to_vec, make_const, palloc0, pg_equal, rt_fetch,
    run_pg, tag_of,
};
use crate::plan::consts::{F_DATE_PL_INTERVAL, F_ELEM_CONTAINED_BY_RANGE};
use crate::plan::host::client::read;
use crate::plan::host::invoke;
use crate::plan::host::rewrite as nodes;
use crate::plan::host::rewrite::catalog;
use crate::plan::host::rewrite::set;
use crate::plan::host::rewrite::throwing;
use crate::plan::pb::exports::sift_agg_union_day_shifts;
use crate::plan::pb::misc_plan::sift_is_agg_scan_excl_join_filter;
use crate::plan::qual::filter::conjuncts_impl;
use core::ffi::c_void;
use core::mem;
use core::ptr;
use sift_abi::PgList;
use sift_abi::PgNode;
use sift_abi::pg::{DATEOID, INTERVALOID};
use sift_host::SiftError;
use sift_pg_base::guard;
use sift_plan_ir::pg_ast::PgPtr;
use sift_plan_ir::union_collapse::{
    BranchQualInput, CollapseMode, CommonQualFlags, MergeArmColFlags, MergeColStrategy,
    ParsedArmBranch, union_scan_is_unsafe,
};
use sift_plan_ir::union_collapse_driver::{
    UcKeyInfo, UcPlanScan, UnionCollapseHost, run_union_cte_collapse,
};
pub fn date_shift_op(expr: *mut sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    if tag_of(expr) != TAG_FUNC_EXPR {
        return Ok(ptr::null_mut());
    }
    let f = nodes::function(expr);
    if f[0] as u32 != F_DATE_TIMESTAMP || list_len(f[3] as usize as *mut sift_abi::PgNode) != 1 {
        return Ok(ptr::null_mut());
    }
    let a0 = list_nth(f[3] as usize as *mut sift_abi::PgNode, 0)?.cast::<c_void>();
    if tag_of(a0.cast()) != TAG_OPER_EXPR {
        return Ok(ptr::null_mut());
    }
    let eo = nodes::operator(a0.cast());
    if catalog::operator_info(eo[0])?[0] as u32 != F_DATE_PL_INTERVAL
        || list_len(eo[3] as usize as *mut sift_abi::PgNode) != 2
    {
        return Ok(ptr::null_mut());
    }
    if tag_of(list_nth(eo[3] as usize as *mut sift_abi::PgNode, 1)?.cast()) != TAG_CONST {
        return Ok(ptr::null_mut());
    }
    Ok(a0.cast())
}
pub fn with_shift(
    wrapper: *mut sift_abi::PgNode,
    base: *mut sift_abi::PgNode,
    shift: u64,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let cast = copy_object(wrapper)? as usize as *mut sift_abi::PgNode;
    let op = list_nth((read::func_args(cast)).cast(), 0)?.cast::<c_void>();
    set::operator_args(
        op as usize as u64,
        list_make2(base as usize as u64, shift)?,
        0,
    );
    Ok(cast)
}
pub fn column_type_matches(
    e: *mut sift_abi::PgNode,
    setop: *mut sift_abi::PgNode,
    col: i32,
) -> Result<bool, SiftError> {
    let (et, etm, ec) = expr_type_mod_coll(e)?;
    let s0 = nodes::set_operation(setop);
    let s1 = nodes::set_columns(setop);
    Ok(et == list_nth_oid(s0[3], col)?
        && etm == list_nth_int(s1[0] as usize as *mut sift_abi::PgNode, col)?
        && ec == list_nth_oid(s1[1], col)?)
}
use super::union_emit::{
    EmitCollapsedBodyImplArgs, build_const_range_node, emit_collapsed_body_impl,
};
fn jt_has_var(n: *mut sift_abi::PgNode, rti: u32, attno: i16) -> Result<bool, SiftError> {
    if n.is_null() {
        return Ok(false);
    }
    let t = tag_of(n);
    if t == TAG_VAR {
        let v = nodes::var(n);
        return Ok((v[0] as u32) == rti && (v[1] as i64 as i16) == attno && (v[2] as u32) == 0);
    }
    if t == TAG_QUERY {
        return Ok(false);
    }
    for k in expr_kids(n, false)? {
        if jt_has_var(k as usize as *mut sift_abi::PgNode, rti, attno)? {
            return Ok(true);
        }
    }
    Ok(false)
}
impl UnionCollapseHost for PlIrHost {
    fn list_append_unique_oid(&mut self, list: PgPtr, oid: u32) -> Result<PgPtr, SiftError> {
        Ok(PgPtr::new(
            crate::plan::host::pg::unique_oid(list.raw.cast::<c_void>().cast(), u64::from(oid))?
                .cast(),
        ))
    }
    fn collect_union_arms(&mut self, q: PgPtr, nrtes: i32) -> Result<Vec<PgPtr>, SiftError> {
        let qu = q.raw.cast::<c_void>();
        let setops = read::query_set_operations(qu).cast::<c_void>();
        let mut refs = ptr::null_mut::<sift_abi::PgNode>();
        if !collect_union_arms_impl(CollectUnionArmsImplArgs {
            sq: qu.cast(),
            node: setops.cast(),
            want_all: true,
            rej_sb: true,
            max_arms: nrtes,
            arm_ok_fn: ptr::null_mut(),
            arm_ok_arg: ptr::null_mut(),
            refs: unsafe { &mut *(&raw mut refs).cast() },
        })? {
            return Ok(Vec::new());
        }
        let rtable = read::query_rtable(qu).cast::<c_void>();
        let mut arms = Vec::new();
        for r in list_to_vec(refs.cast())? {
            let rti = read::range_index(r as usize as *mut sift_abi::PgNode) as u32;
            let sub =
                nodes::rte_source(rt_fetch(rti, rtable.cast())?.cast())[0] as usize as *mut PgNode;
            if read::query_jointree(sub).is_null()
                || !query_is_simple_arm_impl(sub.cast(), false, true)
                || has_outer_vars_impl(sub.cast(), 0)?
                || throwing::volatile(sub.cast())? != 0
            {
                return Ok(Vec::new());
            }
            arms.push(PgPtr::new(sub));
        }
        Ok(arms)
    }
    fn arm_conjuncts(&mut self, arm_q: PgPtr) -> Result<Vec<PgPtr>, SiftError> {
        let jt = read::query_jointree(arm_q.raw);
        let ql = conjuncts_impl(read::from_quals(jt).cast())?;
        Ok(list_to_vec(ql.cast())?.into_iter().map(pg_ptr).collect())
    }
    fn first_input_quiet(
        &mut self,
        first_arm: PgPtr,
        parents_with_q: &[PgPtr],
    ) -> Result<bool, SiftError> {
        let first = first_arm.raw.cast::<c_void>();
        let input = crate::plan::host::pg::make_or_copy(1, first.cast())?;
        let sources = crate::plan::host::pg::make_or_copy(4, read::query_jointree(first).cast())?;
        set::target_list(input, ptr::null_mut());
        set::from_quals(sources, 0);
        set::jointree(input, sources);
        let plist = self.list_from_ptrs(parents_with_q)?;
        let raises = crate::ile::safety_pred::cte_body_expr_may_raise_stack_impl(
            plist.raw.cast(),
            ptr::null_mut(),
            input,
            ptr::null_mut(),
            false,
        )?;
        list_free(plist.raw.cast())?;
        Ok(!raises)
    }
    fn arm_perminfos_equal(&mut self, a: PgPtr, b: PgPtr) -> Result<bool, SiftError> {
        pg_equal(
            (read::query_rteperminfos(a.raw)).cast(),
            (read::query_rteperminfos(b.raw)).cast(),
        )
    }
    fn setop_ncols(&self, setop: PgPtr) -> usize {
        list_len(nodes::set_operation((setop.raw).cast())[3] as usize as *mut sift_abi::PgNode)
            .max(0) as usize
    }
    fn setop_col_is_date(&self, setop: PgPtr, col: usize) -> bool {
        let ct = nodes::set_operation((setop.raw).cast())[3];
        col < list_len(ct as usize as *mut sift_abi::PgNode).max(0) as usize
            && list_nth_oid(ct, col as i32).unwrap_or(0) == DATEOID
    }
    fn inspect_branch_qual(
        &mut self,
        arm_q: PgPtr,
        qual: PgPtr,
        key: &mut UcKeyInfo,
    ) -> Result<(BranchQualInput, PgPtr), SiftError> {
        let mut out_q = BranchQualInput::default();
        let mut out_rhs = ptr::null_mut::<PgNode>();
        let q = (qual.raw).cast::<c_void>();
        if tag_of(q.cast()) != TAG_OPER_EXPR {
            return Ok((out_q, PgPtr::default()));
        }
        let eo = nodes::operator(q.cast());
        if list_len(eo[3] as usize as *mut sift_abi::PgNode) != 2
            || !coll_det((eo[2] >> 32) as u32)?
        {
            return Ok((out_q, PgPtr::default()));
        }
        let mut left =
            list_nth(eo[3] as usize as *mut sift_abi::PgNode, 0)?.cast::<sift_abi::PgNode>();
        let mut right =
            list_nth(eo[3] as usize as *mut sift_abi::PgNode, 1)?.cast::<sift_abi::PgNode>();
        let mut opno = eo[0] as u32;
        if matches!(tag_of(left.cast()), TAG_CONST | TAG_PARAM) {
            mem::swap(&mut left, &mut right);
            opno = catalog::operator_info(u64::from(opno))?[2] as u32;
            if opno == 0 {
                return Ok((out_q, PgPtr::default()));
            }
        }
        out_q.is_valid_op = true;
        let mut key_ok = false;
        if tag_of(left.cast()) == TAG_VAR {
            let v0 = nodes::var(left.cast());
            if (v0[2] as u32) == 0 && (v0[1] as i64 as i16) > 0 {
                if !key.key_var.raw.is_null() {
                    key_ok = pg_equal((key.key_var.raw).cast(), left.cast())?;
                } else {
                    let rte = rt_fetch(v0[0] as u32, read::query_rtable(arm_q.raw).cast())?
                        .cast::<c_void>();
                    let r0 = nodes::rte(rte.cast());
                    let vcoll = v0[3] as u32;
                    if (r0[0] & 0xFF) == 1
                        && keys_src::rel_scannable_impl(r0[1] as u32)?
                        && coll_det(vcoll)?
                    {
                        let vt = (v0[2] >> 32) as u32;
                        let tc = catalog::type_cache(
                            u64::from(vt),
                            (TYPECACHE_BTREE_OPFAMILY
                                | TYPECACHE_EQ_OPR
                                | TYPECACHE_LT_OPR
                                | TYPECACHE_GT_OPR) as u64,
                        )?;
                        if tc.0 != 0 {
                            let opf = tc.3 as u32;
                            let le = if opf != 0 {
                                catalog::family_member(
                                    u64::from(opf),
                                    u64::from(vt),
                                    u64::from(vt),
                                    2,
                                )? as u32
                            } else {
                                0
                            };
                            let ge = if opf != 0 {
                                catalog::family_member(
                                    u64::from(opf),
                                    u64::from(vt),
                                    u64::from(vt),
                                    4,
                                )? as u32
                            } else {
                                0
                            };
                            *key = UcKeyInfo {
                                key_var: PgPtr::new(left),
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
            out_q.is_range_contained =
                catalog::operator_info(u64::from(opno))?[0] as u32 == F_ELEM_CONTAINED_BY_RANGE;
            let rt = tag_of(right.cast());
            if rt == TAG_CONST {
                let k = nodes::constant(right.cast());
                if ((k[2] >> 32) & 1) == 0 {
                    out_q.rhs_kind = 1;
                    out_q.rhs_type = k[0] as u32;
                }
            } else if rt == TAG_PARAM {
                let pm = nodes::parameter(right.cast());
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
        Ok((out_q, PgPtr::new(out_rhs)))
    }
    fn build_range_val(
        &mut self,
        key: &UcKeyInfo,
        branch: &ParsedArmBranch,
        rhs0: PgPtr,
        rhs1: PgPtr,
    ) -> Result<(PgPtr, bool), SiftError> {
        if branch.has_param {
            return Ok((PgPtr::default(), true));
        }
        let tc =
            catalog::pg_try_cat_type_cache(u64::from(key.range_type), TYPECACHE_RANGE_INFO as u64)?
                .1 as usize as *mut sift_abi::PgNode;
        let r = build_const_range_node(key, branch, rhs0.raw.cast(), rhs1.raw.cast(), tc)? as usize
            as *mut sift_abi::PgNode;
        let val = read::const_value(r);
        let non_empty = catalog::range_empty(val)? == 0;
        Ok((PgPtr::default(), non_empty))
    }
    fn inspect_common_qual(
        &mut self,
        parents_with_q: &[PgPtr],
        first_arm: PgPtr,
        qual: PgPtr,
        fact_rti: u32,
        inner_sources_all: bool,
    ) -> Result<CommonQualFlags, SiftError> {
        let mut cq = CommonQualFlags::default();
        let plist = self.list_from_ptrs(parents_with_q)?;
        let (arm, q) = (first_arm.raw.cast::<c_void>(), qual.raw.cast::<c_void>());
        cq.may_raise = crate::ile::safety_pred::cte_body_expr_may_raise_stack_impl(
            plist.raw.cast(),
            arm.cast(),
            q.cast(),
            ptr::null_mut(),
            false,
        )?;
        if cq.may_raise {
            let relids = throwing::local_varnos(q.cast())?;
            cq.at_join = bms_membership(relids.cast()) == 2;
            cq.has_fact_rel = bms_is_member(fact_rti as i32, relids.cast())?;
            if !cq.at_join {
                cq.raises_at_join_ok = true;
            } else if inner_sources_all {
                let sources = throwing::jointree_relids(read::query_jointree(arm).cast())?;
                cq.raises_at_join_ok =
                    bms_equal((relids) as usize as u64, (sources) as usize as u64)?;
                bms_free(sources)?;
            }
            bms_free(relids)?;
        } else {
            let nt = if tag_of(q.cast()) == TAG_NULL_TEST && read::null_row(q) == 0 {
                read::null_arg(q)
            } else {
                q
            };
            let v = plain_var_impl(nt.cast());
            cq.is_fact_plain_or_nulltest = !v.is_null() && (read::var_no(v) as u32) == fact_rti;
            if !cq.is_fact_plain_or_nulltest
                && tag_of(q.cast()) == TAG_SUBLINK
                && nodes::sublink(q.cast())[0] == 2
                && throwing::volatile(q.cast())? == 0
                && !crate::ile::safety_pred::cte_body_expr_may_raise_stack_impl(
                    plist.raw.cast(),
                    arm.cast(),
                    q.cast(),
                    ptr::null_mut(),
                    false,
                )?
            {
                let r = throwing::local_varnos(read::sublink_test(q).cast())?;
                cq.is_fact_membership_sublink = bms_membership(r.cast()) == 1
                    && bms_singleton_member(r.cast())? == fact_rti as i32;
                bms_free(r)?;
            }
        }
        list_free(plist.raw.cast())?;
        Ok(cq)
    }
    fn fact_rel_info(&mut self, arm: PgPtr, fact_rti: u32) -> Result<(u32, bool), SiftError> {
        let rte = rt_fetch(fact_rti, read::query_rtable(arm.raw).cast())?.cast::<c_void>();
        let r0 = nodes::rte(rte.cast());
        let relid = r0[1] as u32;
        let rk = ((r0[0] >> 8) & 0xFF) as u8;
        let inh = ((r0[0] >> 16) & 1) != 0;
        let part_or_inh = rk == RELKIND_PARTITIONED_TABLE
            || (inh && catalog::attribute_type(u64::from(relid), 0)?.1 != 0);
        Ok((relid, part_or_inh))
    }
    fn query_own_aggs_may_raise(&mut self, q: PgPtr) -> Result<bool, SiftError> {
        Ok(invoke::bool_ptr(
            agg_query_aggs_may_raise as *mut sift_abi::PgNode,
            q.raw.cast(),
        )? != 0)
    }
    fn rel_exact_bounded(
        &mut self,
        raising_rel: u32,
        fact_rti: u32,
        first_arm: PgPtr,
        top: PgPtr,
    ) -> Result<bool, SiftError> {
        let arm = first_arm.raw.cast::<c_void>();
        let jt = read::query_jointree(arm);
        let quals = if !jt.is_null() {
            read::from_quals(jt)
        } else {
            ptr::null_mut()
        };
        Ok(invoke::bool_u32_u32_ptr_ptr_ptr(
            sift_agg_rel_exact_bounded as *mut sift_abi::PgNode,
            u64::from(raising_rel),
            u64::from(fact_rti),
            arm.cast(),
            quals.cast(),
            top.raw.cast(),
        )? != 0)
    }
    fn jointree_has_var(&mut self, jt: PgPtr, rti: u32, attno: i16) -> Result<bool, SiftError> {
        for k in expr_kids((jt.raw).cast(), false)? {
            if jt_has_var(k as usize as *mut sift_abi::PgNode, rti, attno)? {
                return Ok(true);
            }
        }
        Ok(false)
    }
    fn inspect_merge_col(
        &mut self,
        arms: &[PgPtr],
        setop: PgPtr,
        col: usize,
        parents_with_q: &[PgPtr],
        is_date: bool,
    ) -> Result<(Vec<MergeArmColFlags>, bool, bool), SiftError> {
        let plist = self.list_from_ptrs(parents_with_q)?;
        let mut raw = vec![MergeArmColFlags::default(); arms.len()];
        let mut exprs = vec![ptr::null_mut::<sift_abi::PgNode>(); arms.len()];
        let (mut all_eq, mut ok) = (true, true);
        let su = setop.raw.cast::<c_void>();
        for (i, &arm) in arms.iter().enumerate() {
            let te =
                list_nth((read::query_target_list(arm.raw)).cast(), col as i32)?.cast::<c_void>();
            let t = nodes::target_entry(te as usize as u64);
            let mut e = t[0] as usize as *mut sift_abi::PgNode;
            raw[i].resjunk = (t[2] >> 32) != 0;
            raw[i].type_ok = !raw[i].resjunk && column_type_matches(e, su.cast(), col as i32)?;
            exprs[i] = e.cast();
            if !raw[i].type_ok {
                ok = false;
                break;
            }
            raw[i].eq_to_arm0 = pg_equal(e, exprs[0].cast())?;
            all_eq &= raw[i].eq_to_arm0;
            let et = tag_of(e);
            if et != TAG_CONST
                && et != TAG_PARAM
                && throwing::has_vars(e)? == 0
                && throwing::sublink(e)? == 0
                && throwing::mutable(e)? == 0
                && !crate::ile::safety_pred::query_qual_may_raise_impl(
                    arm.raw.cast::<c_void>().cast(),
                    e,
                )?
            {
                e = throwing::eval_const(ptr::null_mut(), e)?;
            }
            let et2 = tag_of(e);
            raw[i].uniform_val_ok = (et2 == TAG_CONST
                || (et2 == TAG_PARAM && nodes::parameter(e)[0] == 0))
                && column_type_matches(e, su.cast(), col as i32)?;
        }
        let mut arm0_raises = false;
        let mut day_shift = false;
        if ok && all_eq {
            arm0_raises = crate::ile::safety_pred::cte_body_expr_may_raise_stack_impl(
                plist.raw.cast(),
                arms[0].raw.cast::<c_void>().cast(),
                exprs[0].cast(),
                ptr::null_mut(),
                false,
            )?;
        } else if ok {
            for (i, &arm) in arms.iter().enumerate() {
                raw[i].may_raise_strict =
                    crate::ile::safety_pred::cte_body_expr_may_raise_stack_impl(
                        plist.raw.cast(),
                        arm.raw.cast::<c_void>().cast(),
                        exprs[i].cast(),
                        ptr::null_mut(),
                        true,
                    )?;
            }
            if is_date {
                let mut eptrs: Vec<*mut sift_abi::PgNode> = exprs.iter().map(|&e| e).collect();
                let mut tmp: Vec<*mut sift_abi::PgNode> = vec![ptr::null_mut(); arms.len()];
                let mut base_p: *mut sift_abi::PgNode = ptr::null_mut();
                day_shift = invoke::bool_ptr_int_ptr_ptr(
                    sift_agg_union_day_shifts as *mut sift_abi::PgNode,
                    eptrs.as_mut_ptr().cast(),
                    arms.len() as u64,
                    tmp.as_mut_ptr().cast(),
                    (&raw mut base_p).cast(),
                )? != 0;
                let (mut wrap, mut base) = (
                    ptr::null_mut::<sift_abi::PgNode>(),
                    ptr::null_mut::<sift_abi::PgNode>(),
                );
                if !day_shift {
                    for (i, &e) in exprs.iter().enumerate() {
                        let op = date_shift_op(e.cast())?;
                        raw[i].is_date_shift = !op.is_null();
                        if !op.is_null() && wrap.is_null() {
                            wrap = e;
                            base = list_nth((read::op_args(op)).cast(), 0)?.cast();
                        }
                    }
                    if !wrap.is_null() {
                        for (i, &e) in exprs.iter().enumerate() {
                            let op = date_shift_op(e.cast())?;
                            if pg_equal(e.cast(), base.cast())? {
                                let zc =
                                    make_const(INTERVALOID, -1, 0, 16, palloc0(16)?, false, false)?;
                                raw[i].expr_eq_shift_base = true;
                                raw[i].zero_shift_raises =
                                    crate::ile::safety_pred::query_expr_may_raise_impl(
                                        arms[i].raw.cast::<c_void>().cast(),
                                        with_shift(wrap.cast(), base.cast(), zc)?,
                                    )?;
                            } else if !op.is_null()
                                && pg_equal(
                                    list_nth((read::op_args(op)).cast(), 0)?.cast(),
                                    base.cast(),
                                )?
                            {
                                raw[i].shift_base_eq_first = true;
                            }
                        }
                    }
                }
            }
        }
        list_free(plist.raw.cast())?;
        Ok((raw, arm0_raises, day_shift))
    }
    #[allow(clippy::too_many_arguments)]
    fn emit_collapsed_body(
        &mut self,
        q: PgPtr,
        setop: PgPtr,
        arms: &[PgPtr],
        arm_quals: &[Vec<PgPtr>],
        arm_rhs: &[(PgPtr, PgPtr)],
        branches: &[ParsedArmBranch],
        mode: CollapseMode,
        key: &UcKeyInfo,
        common_quals: &[PgPtr],
        quiet_indices: &[u32],
        guard_indices: &[u32],
        has_raising: bool,
        raising_idx: u32,
        col_strategies: &[(MergeColStrategy, u32)],
        has_sublinks: bool,
    ) -> Result<PgPtr, SiftError> {
        emit_collapsed_body_impl(EmitCollapsedBodyImplArgs {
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
        })
    }
    fn set_cte_query(&mut self, cte: PgPtr, body: PgPtr) {
        set::cte_query((cte.raw).cast(), (body.raw) as usize as u64);
    }
    fn add_cte_refcount(&mut self, cte: PgPtr, delta: i32) {
        let cur = nodes::cte((cte.raw) as usize as u64)[3] as i64 as i32;
        set::cte_refs((cte.raw).cast(), (cur + delta) as i64 as u64);
    }
    fn collect_plan_scans(
        &mut self,
        _stmt: PgPtr,
        _relations: PgPtr,
        _baseline: bool,
    ) -> Result<Vec<UcPlanScan>, SiftError> {
        Ok(Vec::new())
    }
}
fn check_unsafe_union_scan(
    p: *mut sift_abi::PgNode,
    rtable: *mut sift_abi::PgNode,
    relations: *mut sift_abi::PgNode,
    baseline: bool,
) -> Result<bool, SiftError> {
    if p.is_null() {
        return Ok(false);
    }
    let _ = catalog::check_stack()?;
    let t = tag_of(p);
    let is_scan = matches!(t, 37 | 81..=88);
    if is_scan {
        let excl = !baseline
            && invoke::bool_ptr(
                sift_is_agg_scan_excl_join_filter as *mut sift_abi::PgNode,
                p,
            )? != 0;
        let scanrelid = nodes::scan(p.cast())[0] as u32;
        let in_rels = !excl
            && scanrelid > 0
            && list_member_oid(
                relations.cast(),
                nodes::rte(rt_fetch(scanrelid, rtable)?.cast())[1] as u32,
            )?;
        let p0 = nodes::plan(p.cast());
        let has_ext = !bms_is_empty(p0[3]);
        let mut qr = Vec::new();
        if in_rels && baseline && !has_ext {
            for q in list_to_vec(p0[2] as usize as *mut PgList)? {
                qr.push(crate::ile::safety_pred::node_may_raise_impl(q as *mut _)?);
            }
        }
        if union_scan_is_unsafe(true, excl, in_rels, baseline, has_ext, &qr) {
            return Ok(true);
        }
    }
    let p1 = nodes::scan(p.cast());
    for c in list_to_vec(p1[1] as usize as *mut PgList)? {
        if check_unsafe_union_scan(
            c as usize as *mut sift_abi::PgNode,
            rtable,
            relations,
            baseline,
        )? {
            return Ok(true);
        }
    }
    if t == crate::plan::abi::rewrite::REWRITE_TAG_SUBQUERY_SCAN
        && check_unsafe_union_scan(
            p1[2] as usize as *mut sift_abi::PgNode,
            rtable,
            relations,
            baseline,
        )?
    {
        return Ok(true);
    }
    let p0 = nodes::plan(p.cast());
    Ok(check_unsafe_union_scan(
        p0[0] as usize as *mut sift_abi::PgNode,
        rtable,
        relations,
        baseline,
    )? || check_unsafe_union_scan(
        p0[1] as usize as *mut sift_abi::PgNode,
        rtable,
        relations,
        baseline,
    )?)
}
pub unsafe extern "C" fn sift_agg_union_cte_collapse(
    parse: *mut c_void,
    raising_rels: *mut *mut c_void,
    exact_safe: *mut bool,
) -> bool {
    unsafe {
        run_pg(false, || {
            let mut host = PlIrHost;
            let (changed, rels, ex) = run_union_cte_collapse(&mut host, PgPtr::new(parse.cast()))?;
            if !raising_rels.is_null() {
                *raising_rels = rels.raw.cast();
            }
            guard::write_opt(exact_safe, ex);
            Ok(changed)
        })
    }
}
pub unsafe extern "C" fn sift_agg_union_scans_safe(
    stmt: *const c_void,
    relations: *const c_void,
    baseline: bool,
) -> bool {
    if relations.is_null() {
        return true;
    }
    unsafe {
        run_pg(false, || {
            let s = nodes::planned_statement(stmt.cast_mut().cast());
            if check_unsafe_union_scan(
                s[0].cast(),
                s[2].cast(),
                relations.cast_mut().cast(),
                baseline,
            )? {
                return Ok(false);
            }
            for sp in list_to_vec(s[1])? {
                if check_unsafe_union_scan(
                    sp as usize as *mut sift_abi::PgNode,
                    s[2].cast(),
                    relations.cast_mut().cast(),
                    baseline,
                )? {
                    return Ok(false);
                }
            }
            Ok(true)
        })
    }
}
