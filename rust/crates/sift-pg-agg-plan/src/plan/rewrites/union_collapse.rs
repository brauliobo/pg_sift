//! Rust implementations of `flat_rewrite` (`FlatRewriteHost`) and
//! `union_collapse` (`UnionCollapseHost`), replacing
//! `src/host_pg/agg_plan_pl_flat_rewrite.c` and
//! `src/host_pg/agg_plan_pl_union_collapse.c`.

#![cfg(feature = "host-pg")]

use crate::plan::host::invoke;
use core::ffi::c_void;

use sift_abi::pg::{DATEOID, INTERVALOID};
use sift_host::SiftError;
use sift_plan_ir::pg_ast::PgPtr;
use sift_plan_ir::union_collapse::{
    BranchQualInput, CollapseMode, CommonQualFlags, MergeArmColFlags, MergeColStrategy,
    ParsedArmBranch, union_scan_is_unsafe,
};
use sift_plan_ir::union_collapse_driver::{
    UcKeyInfo, UcPlanScan, UnionCollapseHost, run_union_cte_collapse,
};

use crate::ile::jsonb_exact::sift_agg_rel_exact_bounded;
use crate::ile::safety_pred::agg_query_aggs_may_raise;
use crate::plan::abi::rewrite::{
    F_DATE_TIMESTAMP, RELKIND_PARTITIONED_TABLE, REWRITE_TAG_CONST as TAG_CONST,
    REWRITE_TAG_PARAM as TAG_PARAM, REWRITE_TAG_QUERY as TAG_QUERY,
    REWRITE_TAG_SUBLINK as TAG_SUBLINK, REWRITE_TAG_VAR as TAG_VAR, TAG_FUNC_EXPR, TAG_NULL_TEST,
    TAG_OPER_EXPR, TYPECACHE_BTREE_OPFAMILY, TYPECACHE_EQ_OPR, TYPECACHE_GT_OPR, TYPECACHE_LT_OPR,
    TYPECACHE_RANGE_INFO,
};
use crate::plan::bridge::ast_helpers::{
    coll_det, collect_union_arms_impl, has_outer_vars_impl, plain_var_impl,
    query_is_simple_arm_impl,
};
use crate::plan::bridge::pg::bms_equal;
use crate::plan::bridge::pg::bms_free;
use crate::plan::bridge::pg::bms_is_empty;
use crate::plan::bridge::pg::bms_is_member;
use crate::plan::bridge::pg::bms_membership;
use crate::plan::bridge::pg::bms_singleton_member;
use crate::plan::bridge::pg::copy_object;
use crate::plan::bridge::pg::expr_kids;
use crate::plan::bridge::pg::expr_type_mod_coll;
use crate::plan::bridge::pg::list_free;
use crate::plan::bridge::pg::list_len;
use crate::plan::bridge::pg::list_make2;
use crate::plan::bridge::pg::list_member_oid;
use crate::plan::bridge::pg::list_nth;
use crate::plan::bridge::pg::list_nth_int;
use crate::plan::bridge::pg::list_nth_oid;
use crate::plan::bridge::pg::list_to_vec;
use crate::plan::bridge::pg::make_const;
use crate::plan::bridge::pg::palloc0;
use crate::plan::bridge::pg::pg_equal;
use crate::plan::bridge::pg::rt_fetch;
use crate::plan::bridge::pg::run_pg;
use crate::plan::bridge::pg::tag_of;
use crate::plan::bridge::rewrite::p2u;
use crate::plan::bridge::rewrite::u2p;
use crate::plan::consts::{F_DATE_PL_INTERVAL, F_ELEM_CONTAINED_BY_RANGE};
use crate::plan::host::rewrite::node_get;
use crate::plan::host::rewrite::node_set::node_set;
use crate::plan::host::rewrite::throwing::pg_try;
use crate::plan::pb::exports::sift_agg_union_day_shifts;
use crate::plan::pb::misc_plan::sift_is_agg_scan_excl_join_filter;
use crate::plan::qual::filter::conjuncts_impl;

use crate::plan::bridge::ir::PlIrHost;
use crate::plan::bridge::ir::pg_ptr;
use crate::plan::bridge::ir::ptr_u;

// ---- Union collapse helpers ----

pub fn date_shift_op(expr: u64) -> Result<u64, SiftError> {
    if tag_of(expr) != TAG_FUNC_EXPR {
        return Ok(0);
    }
    let f = node_get(15, expr, 0);
    if f[0] as u32 != F_DATE_TIMESTAMP || list_len(f[3]) != 1 {
        return Ok(0);
    }
    let a0 = list_nth(f[3], 0)?;
    if tag_of(a0) != TAG_OPER_EXPR {
        return Ok(0);
    }
    let eo = node_get(14, a0, 0);
    if pg_try(70, &[eo[0]])?[0] as u32 != F_DATE_PL_INTERVAL || list_len(eo[3]) != 2 {
        return Ok(0);
    }
    if tag_of(list_nth(eo[3], 1)?) != TAG_CONST {
        return Ok(0);
    }
    Ok(a0)
}

pub fn with_shift(wrapper: u64, base: u64, shift: u64) -> Result<u64, SiftError> {
    let cast = copy_object(wrapper)?;
    let op = list_nth(node_get(15, cast, 0)[3], 0)?;
    node_set(22, op, 5, list_make2(base, shift)?, 0);
    Ok(cast)
}

pub fn column_type_matches(e: u64, setop: u64, col: i32) -> Result<bool, SiftError> {
    let (et, etm, ec) = expr_type_mod_coll(e)?;
    let s0 = node_get(26, setop, 0);
    let s1 = node_get(26, setop, 1);
    Ok(et == list_nth_oid(s0[3], col)?
        && etm == list_nth_int(s1[0], col)?
        && ec == list_nth_oid(s1[1], col)?)
}

use super::union_emit::{build_const_range_node, emit_collapsed_body_impl};

fn jt_has_var(n: u64, rti: u32, attno: i16) -> Result<bool, SiftError> {
    if n == 0 {
        return Ok(false);
    }
    let t = tag_of(n);
    if t == TAG_VAR {
        let v = node_get(11, n, 0);
        return Ok((v[0] as u32) == rti && (v[1] as i64 as i16) == attno && (v[2] as u32) == 0);
    }
    if t == TAG_QUERY {
        return Ok(false);
    }
    for k in expr_kids(n, false)? {
        if jt_has_var(k, rti, attno)? {
            return Ok(true);
        }
    }
    Ok(false)
}

impl UnionCollapseHost for PlIrHost {
    fn list_append_unique_oid(&mut self, list: PgPtr, oid: u32) -> Result<PgPtr, SiftError> {
        Ok(pg_ptr(
            crate::plan::host::pg::unique_oid(ptr_u(list) as *mut _, u64::from(oid))? as u64,
        ))
    }

    fn collect_union_arms(&mut self, q: PgPtr, nrtes: i32) -> Result<Vec<PgPtr>, SiftError> {
        let qu = ptr_u(q);
        let setops = node_get(1, qu, 1)[3];
        let mut refs = 0u64;
        if !collect_union_arms_impl(qu, setops, true, true, nrtes, 0, 0, &mut refs)? {
            return Ok(Vec::new());
        }
        let rtable = node_get(1, qu, 0)[1];
        let mut arms = Vec::new();
        for r in list_to_vec(refs)? {
            let rti = node_get(25, r, 0)[0] as u32;
            let sub = node_get(2, rt_fetch(rti, rtable)?, 1)[0];
            if node_get(1, sub, 0)[2] == 0
                || !query_is_simple_arm_impl(sub, false, true)
                || has_outer_vars_impl(sub, 0)?
                || pg_try(55, &[sub, 0, 0])?[0] != 0
            {
                return Ok(Vec::new());
            }
            arms.push(pg_ptr(sub));
        }
        Ok(arms)
    }

    fn arm_conjuncts(&mut self, arm_q: PgPtr) -> Result<Vec<PgPtr>, SiftError> {
        let jt = node_get(1, ptr_u(arm_q), 0)[2];
        let ql = conjuncts_impl(node_get(24, jt, 0)[1])?;
        Ok(list_to_vec(ql)?.into_iter().map(pg_ptr).collect())
    }

    fn first_input_quiet(
        &mut self,
        first_arm: PgPtr,
        parents_with_q: &[PgPtr],
    ) -> Result<bool, SiftError> {
        let first = ptr_u(first_arm);
        let input = crate::plan::host::pg::make_or_copy(1, first as *mut _)? as u64;
        let sources =
            crate::plan::host::pg::make_or_copy(4, node_get(1, first, 0)[2] as *mut _)? as u64;
        node_set(1, input, 2, 0, 0);
        node_set(21, sources, 0, 0, 0);
        node_set(1, input, 10, sources, 0);
        let plist = self.list_from_ptrs(parents_with_q)?;
        let raises = crate::ile::safety_pred::cte_body_expr_may_raise_stack_impl(
            ptr_u(plist) as *mut _,
            core::ptr::null_mut(),
            input as *mut _,
            core::ptr::null_mut(),
            false,
        )?;
        list_free(ptr_u(plist))?;
        Ok(!raises)
    }

    fn arm_perminfos_equal(&mut self, a: PgPtr, b: PgPtr) -> Result<bool, SiftError> {
        pg_equal(node_get(1, ptr_u(a), 3)[2], node_get(1, ptr_u(b), 3)[2])
    }

    fn setop_ncols(&self, setop: PgPtr) -> usize {
        list_len(node_get(26, ptr_u(setop), 0)[3]).max(0) as usize
    }

    fn setop_col_is_date(&self, setop: PgPtr, col: usize) -> bool {
        let ct = node_get(26, ptr_u(setop), 0)[3];
        col < list_len(ct).max(0) as usize && list_nth_oid(ct, col as i32).unwrap_or(0) == DATEOID
    }

    fn inspect_branch_qual(
        &mut self,
        arm_q: PgPtr,
        qual: PgPtr,
        key: &mut UcKeyInfo,
    ) -> Result<(BranchQualInput, PgPtr), SiftError> {
        let mut out_q = BranchQualInput::default();
        let mut out_rhs = 0u64;
        let q = ptr_u(qual);
        if tag_of(q) != TAG_OPER_EXPR {
            return Ok((out_q, PgPtr::default()));
        }
        let eo = node_get(14, q, 0);
        if list_len(eo[3]) != 2 || !coll_det((eo[2] >> 32) as u32)? {
            return Ok((out_q, PgPtr::default()));
        }
        let mut left = list_nth(eo[3], 0)?;
        let mut right = list_nth(eo[3], 1)?;
        let mut opno = eo[0] as u32;
        if matches!(tag_of(left), TAG_CONST | TAG_PARAM) {
            core::mem::swap(&mut left, &mut right);
            opno = pg_try(70, &[u64::from(opno)])?[2] as u32;
            if opno == 0 {
                return Ok((out_q, PgPtr::default()));
            }
        }
        out_q.is_valid_op = true;
        let mut key_ok = false;
        if tag_of(left) == TAG_VAR {
            let v0 = node_get(11, left, 0);
            if (v0[2] as u32) == 0 && (v0[1] as i64 as i16) > 0 {
                if ptr_u(key.key_var) != 0 {
                    key_ok = pg_equal(ptr_u(key.key_var), left)?;
                } else {
                    let rte = rt_fetch(v0[0] as u32, node_get(1, ptr_u(arm_q), 0)[1])?;
                    let r0 = node_get(2, rte, 0);
                    let vcoll = v0[3] as u32;
                    if (r0[0] & 0xFF) == 1
                        && crate::ile::keys_src::rel_scannable_impl(r0[1] as u32)?
                        && coll_det(vcoll)?
                    {
                        let vt = (v0[2] >> 32) as u32;
                        let tc = pg_try(
                            83,
                            &[
                                u64::from(vt),
                                (TYPECACHE_BTREE_OPFAMILY
                                    | TYPECACHE_EQ_OPR
                                    | TYPECACHE_LT_OPR
                                    | TYPECACHE_GT_OPR) as u64,
                                1,
                            ],
                        )?;
                        if tc[0] != 0 {
                            let opf = tc[3] as u32;
                            let le = if opf != 0 {
                                pg_try(73, &[u64::from(opf), u64::from(vt), u64::from(vt), 2, 0])?
                                    [0] as u32
                            } else {
                                0
                            };
                            let ge = if opf != 0 {
                                pg_try(73, &[u64::from(opf), u64::from(vt), u64::from(vt), 4, 0])?
                                    [0] as u32
                            } else {
                                0
                            };
                            *key = UcKeyInfo {
                                key_var: pg_ptr(left),
                                key_varno: v0[0] as u32,
                                key_type: vt,
                                key_coll: vcoll,
                                btree_opf: opf,
                                eq_op: tc[0] as u32,
                                lt_op: tc[1] as u32,
                                le_op: le,
                                gt_op: tc[2] as u32,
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
                pg_try(70, &[u64::from(opno)])?[0] as u32 == F_ELEM_CONTAINED_BY_RANGE;
            let rt = tag_of(right);
            if rt == TAG_CONST {
                let k = node_get(13, right, 0);
                if ((k[2] >> 32) & 1) == 0 {
                    out_q.rhs_kind = 1;
                    out_q.rhs_type = k[0] as u32;
                }
            } else if rt == TAG_PARAM {
                let pm = node_get(31, right, 0);
                if pm[0] == 0 {
                    out_q.rhs_kind = 2;
                    out_q.rhs_type = pm[2] as u32;
                }
            }
            out_q.btree_strat = if key.btree_opf != 0 {
                pg_try(72, &[u64::from(opno), u64::from(key.btree_opf), 0])?[0] as u16
            } else {
                0
            };
            out_q.eq_op_match = opno == key.eq_op;
        }
        Ok((out_q, pg_ptr(out_rhs)))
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
        let tc = pg_try(
            83,
            &[u64::from(key.range_type), TYPECACHE_RANGE_INFO as u64, 0],
        )?[1];
        let r = build_const_range_node(key, branch, ptr_u(rhs0), ptr_u(rhs1), tc)?;
        let val = node_get(13, r, 0)[3];
        let non_empty = pg_try(87, &[3, val])?[0] == 0;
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
        let (arm, q) = (ptr_u(first_arm), ptr_u(qual));
        cq.may_raise = crate::ile::safety_pred::cte_body_expr_may_raise_stack_impl(
            ptr_u(plist) as *mut _,
            arm as *mut _,
            q as *mut _,
            core::ptr::null_mut(),
            false,
        )?;
        if cq.may_raise {
            let relids = pg_try(51, &[0, q, 0, 1])?[0];
            cq.at_join = bms_membership(relids) == 2;
            cq.has_fact_rel = bms_is_member(fact_rti as i32, relids)?;
            if !cq.at_join {
                cq.raises_at_join_ok = true;
            } else if inner_sources_all {
                let sources = pg_try(51, &[node_get(1, arm, 0)[2], 0, 0, 3])?[0];
                cq.raises_at_join_ok = bms_equal(relids, sources)?;
                bms_free(sources)?;
            }
            bms_free(relids)?;
        } else {
            let nt = if tag_of(q) == TAG_NULL_TEST && node_get(18, q, 0)[2] == 0 {
                node_get(18, q, 0)[1]
            } else {
                q
            };
            let v = plain_var_impl(nt);
            cq.is_fact_plain_or_nulltest = v != 0 && (node_get(11, v, 0)[0] as u32) == fact_rti;
            if !cq.is_fact_plain_or_nulltest
                && tag_of(q) == TAG_SUBLINK
                && node_get(19, q, 0)[0] == 2
                && pg_try(55, &[q, 0, 0])?[0] == 0
                && !crate::ile::safety_pred::cte_body_expr_may_raise_stack_impl(
                    ptr_u(plist) as *mut _,
                    arm as *mut _,
                    q as *mut _,
                    core::ptr::null_mut(),
                    false,
                )?
            {
                let r = pg_try(51, &[0, node_get(19, q, 0)[1], 0, 1])?[0];
                cq.is_fact_membership_sublink =
                    bms_membership(r) == 1 && bms_singleton_member(r)? == fact_rti as i32;
                bms_free(r)?;
            }
        }
        list_free(ptr_u(plist))?;
        Ok(cq)
    }

    fn fact_rel_info(&mut self, arm: PgPtr, fact_rti: u32) -> Result<(u32, bool), SiftError> {
        let rte = rt_fetch(fact_rti, node_get(1, ptr_u(arm), 0)[1])?;
        let r0 = node_get(2, rte, 0);
        let relid = r0[1] as u32;
        let rk = ((r0[0] >> 8) & 0xFF) as u8;
        let inh = ((r0[0] >> 16) & 1) != 0;
        let part_or_inh = rk == RELKIND_PARTITIONED_TABLE
            || (inh && pg_try(78, &[u64::from(relid), 0, 0, 0, 1])?[3] != 0);
        Ok((relid, part_or_inh))
    }

    fn query_own_aggs_may_raise(&mut self, q: PgPtr) -> Result<bool, SiftError> {
        Ok(invoke::call!(agg_query_aggs_may_raise, bool_ptr, ptr_u(q))? != 0)
    }

    fn rel_exact_bounded(
        &mut self,
        raising_rel: u32,
        fact_rti: u32,
        first_arm: PgPtr,
        top: PgPtr,
    ) -> Result<bool, SiftError> {
        let arm = ptr_u(first_arm);
        let jt = node_get(1, arm, 0)[2];
        let quals = if jt != 0 { node_get(24, jt, 0)[1] } else { 0 };
        Ok(invoke::call!(
            sift_agg_rel_exact_bounded,
            bool_u32_u32_ptr_ptr_ptr,
            u64::from(raising_rel),
            u64::from(fact_rti),
            arm,
            quals,
            ptr_u(top)
        )? != 0)
    }

    fn jointree_has_var(&mut self, jt: PgPtr, rti: u32, attno: i16) -> Result<bool, SiftError> {
        for k in expr_kids(ptr_u(jt), false)? {
            if jt_has_var(k, rti, attno)? {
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
        let mut exprs = vec![0u64; arms.len()];
        let (mut all_eq, mut ok) = (true, true);
        let su = ptr_u(setop);
        for (i, &arm) in arms.iter().enumerate() {
            let te = list_nth(node_get(1, ptr_u(arm), 0)[3], col as i32)?;
            let t = node_get(28, te, 0);
            let mut e = t[0];
            raw[i].resjunk = (t[2] >> 32) != 0;
            raw[i].type_ok = !raw[i].resjunk && column_type_matches(e, su, col as i32)?;
            exprs[i] = e;
            if !raw[i].type_ok {
                ok = false;
                break;
            }
            raw[i].eq_to_arm0 = pg_equal(e, exprs[0])?;
            all_eq &= raw[i].eq_to_arm0;
            let et = tag_of(e);
            if et != TAG_CONST
                && et != TAG_PARAM
                && pg_try(55, &[e, 9, 0])?[0] == 0
                && pg_try(55, &[e, 5, 0])?[0] == 0
                && pg_try(55, &[e, 1, 0])?[0] == 0
                && !crate::ile::safety_pred::query_qual_may_raise_impl(
                    ptr_u(arm) as *mut _,
                    e as *mut _,
                )?
            {
                e = pg_try(41, &[0, e, 3])?[0];
            }
            let et2 = tag_of(e);
            raw[i].uniform_val_ok = (et2 == TAG_CONST
                || (et2 == TAG_PARAM && node_get(31, e, 0)[0] == 0))
                && column_type_matches(e, su, col as i32)?;
        }
        let mut arm0_raises = false;
        let mut day_shift = false;
        if ok && all_eq {
            arm0_raises = crate::ile::safety_pred::cte_body_expr_may_raise_stack_impl(
                ptr_u(plist) as *mut _,
                ptr_u(arms[0]) as *mut _,
                exprs[0] as *mut _,
                core::ptr::null_mut(),
                false,
            )?;
        } else if ok {
            for (i, &arm) in arms.iter().enumerate() {
                raw[i].may_raise_strict =
                    crate::ile::safety_pred::cte_body_expr_may_raise_stack_impl(
                        ptr_u(plist) as *mut _,
                        ptr_u(arm) as *mut _,
                        exprs[i] as *mut _,
                        core::ptr::null_mut(),
                        true,
                    )?;
            }
            if is_date {
                let mut eptrs: Vec<*mut c_void> = exprs.iter().map(|&e| u2p(e)).collect();
                let mut tmp: Vec<*mut c_void> = vec![core::ptr::null_mut(); arms.len()];
                let mut base_p: *mut c_void = core::ptr::null_mut();
                day_shift = invoke::call!(
                    sift_agg_union_day_shifts,
                    bool_ptr_int_ptr_ptr,
                    p2u(eptrs.as_mut_ptr()),
                    arms.len() as u64,
                    p2u(tmp.as_mut_ptr()),
                    p2u(&raw mut base_p)
                )? != 0;
                let (mut wrap, mut base) = (0u64, 0u64);
                if !day_shift {
                    for (i, &e) in exprs.iter().enumerate() {
                        let op = date_shift_op(e)?;
                        raw[i].is_date_shift = op != 0;
                        if op != 0 && wrap == 0 {
                            wrap = e;
                            base = list_nth(node_get(14, op, 0)[3], 0)?;
                        }
                    }
                    if wrap != 0 {
                        for (i, &e) in exprs.iter().enumerate() {
                            let op = date_shift_op(e)?;
                            if pg_equal(e, base)? {
                                let zc =
                                    make_const(INTERVALOID, -1, 0, 16, palloc0(16)?, false, false)?;
                                raw[i].expr_eq_shift_base = true;
                                raw[i].zero_shift_raises =
                                    crate::ile::safety_pred::query_expr_may_raise_impl(
                                        ptr_u(arms[i]) as *mut _,
                                        with_shift(wrap, base, zc)? as *mut _,
                                    )?;
                            } else if op != 0
                                && pg_equal(list_nth(node_get(14, op, 0)[3], 0)?, base)?
                            {
                                raw[i].shift_base_eq_first = true;
                            }
                        }
                    }
                }
            }
        }
        list_free(ptr_u(plist))?;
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

    fn set_cte_query(&mut self, cte: PgPtr, body: PgPtr) {
        node_set(17, ptr_u(cte), 0, ptr_u(body), 0);
    }

    fn add_cte_refcount(&mut self, cte: PgPtr, delta: i32) {
        let cur = node_get(30, ptr_u(cte), 0)[3] as i64 as i32;
        node_set(17, ptr_u(cte), 1, (cur + delta) as i64 as u64, 0);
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
    p: u64,
    rtable: u64,
    relations: u64,
    baseline: bool,
) -> Result<bool, SiftError> {
    if p == 0 {
        return Ok(false);
    }
    let _ = pg_try(96, &[])?;
    let t = tag_of(p);
    let is_scan = matches!(t, 37 | 81..=88);
    if is_scan {
        let excl = !baseline && invoke::call!(sift_is_agg_scan_excl_join_filter, bool_ptr, p)? != 0;
        let scanrelid = node_get(52, p, 1)[0] as u32;
        let in_rels = !excl
            && scanrelid > 0
            && list_member_oid(
                relations,
                node_get(2, rt_fetch(scanrelid, rtable)?, 0)[1] as u32,
            )?;
        let p0 = node_get(52, p, 0);
        let has_ext = !bms_is_empty(p0[3]);
        let mut qr = Vec::new();
        if in_rels && baseline && !has_ext {
            for q in list_to_vec(p0[2])? {
                qr.push(crate::ile::safety_pred::node_may_raise_impl(q as *mut _)?);
            }
        }
        if union_scan_is_unsafe(true, excl, in_rels, baseline, has_ext, &qr) {
            return Ok(true);
        }
    }
    let p1 = node_get(52, p, 1);
    for c in list_to_vec(p1[1])? {
        if check_unsafe_union_scan(c, rtable, relations, baseline)? {
            return Ok(true);
        }
    }
    if t == crate::plan::abi::rewrite::REWRITE_TAG_SUBQUERY_SCAN
        && check_unsafe_union_scan(p1[2], rtable, relations, baseline)?
    {
        return Ok(true);
    }
    let p0 = node_get(52, p, 0);
    Ok(check_unsafe_union_scan(p0[0], rtable, relations, baseline)?
        || check_unsafe_union_scan(p0[1], rtable, relations, baseline)?)
}

pub unsafe extern "C" fn sift_agg_union_cte_collapse(
    parse: *mut c_void,
    raising_rels: *mut *mut c_void,
    exact_safe: *mut bool,
) -> bool {
    // SAFETY: zero live Drop locals across `run_pg`.
    unsafe {
        run_pg(false, || {
            let mut host = PlIrHost;
            let (changed, rels, ex) = run_union_cte_collapse(&mut host, pg_ptr(p2u(parse)))?;
            if !raising_rels.is_null() {
                *raising_rels = u2p(ptr_u(rels));
            }
            sift_pg_base::guard::write_opt(exact_safe, ex);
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
    // SAFETY: zero live Drop locals across `run_pg`.
    unsafe {
        run_pg(false, || {
            let s = node_get(52, p2u(stmt), 2);
            if check_unsafe_union_scan(s[0], s[2], p2u(relations), baseline)? {
                return Ok(false);
            }
            for sp in list_to_vec(s[1])? {
                if check_unsafe_union_scan(sp, s[2], p2u(relations), baseline)? {
                    return Ok(false);
                }
            }
            Ok(true)
        })
    }
}
