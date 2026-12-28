#![cfg(feature = "host-pg")]
use super::union_collapse::{column_type_matches, date_shift_op, with_shift};
use crate::ile::call_raises_ops::agg_inner_quals;
use crate::plan::abi::rewrite::{
    INT4_EQUAL_OP, OID_RANGE_ELEM_CONTAINED_OP, REWRITE_TAG_CONST as TAG_CONST,
    REWRITE_TAG_PARAM as TAG_PARAM, TYPECACHE_RANGE_INFO,
};
use crate::plan::bridge::ast_helpers::case_when_impl;
use crate::plan::bridge::ir::pg_ptr;
use crate::plan::bridge::pg::{
    copy_object, expr_type_mod_coll, lappend, lappend_int, lappend_oid, list_copy, list_len,
    list_make1, list_make2, list_nth, list_to_vec, make_alias, make_and_qual, make_andclause,
    make_ands_explicit, make_const, make_from_expr, make_int4_const, make_null_const,
    make_opclause, make_orclause, make_rtr, make_string_node, make_var, palloc0, pg_equal, tag_of,
    vec_to_list,
};
use crate::plan::host::client::read;
use crate::plan::host::fields;
use crate::plan::host::invoke;
use crate::plan::host::rewrite as nodes;
use crate::plan::host::rewrite::catalog;
use crate::plan::host::rewrite::set;
use crate::plan::host::rewrite::throwing;
use crate::plan::pb::exports::{sift_agg_make_date_pli, sift_agg_union_day_shifts};
use crate::plan::rewrites::flat::make_join_expr;
use core::ffi::c_void;
use core::ptr;
use sift_abi::PgNode;
use sift_abi::pg::{BOOLOID, DATEOID, INT4OID, INT8OID, INTERVALOID};
use sift_host::SiftError;
use sift_plan_ir::pg_ast::PgPtr;
use sift_plan_ir::union_collapse::{CollapseMode, MergeColStrategy, ParsedArmBranch};
use sift_plan_ir::union_collapse_driver::{
    CheckConstRangeEmptyArgs, UcKeyInfo, check_const_range_empty,
};
pub fn build_const_range_node(
    k: &UcKeyInfo,
    b: &ParsedArmBranch,
    rhs0: *mut PgNode,
    rhs1: *mut PgNode,
    rtc: *mut PgNode,
) -> Result<u64, SiftError> {
    let rhs = [rhs0, rhs1];
    if b.is_range_val {
        return Ok((rhs[b.range_qual_idx as usize]) as usize as u64);
    }
    let (lo_inf, lo_inc, lo_val) = if b.has_lo {
        (
            false,
            b.lo_inc,
            read::const_value(rhs[b.lo_qual_idx as usize]),
        )
    } else {
        (true, false, 0)
    };
    let (hi_inf, hi_inc, hi_val) = if b.has_hi {
        (
            false,
            b.hi_inc,
            read::const_value(rhs[b.hi_qual_idx as usize]),
        )
    } else {
        (true, false, 0)
    };
    let mut empty = false;
    if !lo_inf && !hi_inf {
        let (mut lo_i, mut hi_i, mut cmp) = (0i64, 0i64, 0i32);
        if k.key_type == DATEOID || k.key_type == INT4OID {
            lo_i = lo_val as i32 as i64;
            hi_i = hi_val as i32 as i64;
        } else if k.key_type == INT8OID {
            lo_i = lo_val as i64;
            hi_i = hi_val as i64;
        } else {
            cmp = catalog::compare_range(rtc, lo_val, hi_val)? as i64 as i32;
        }
        empty = check_const_range_empty(CheckConstRangeEmptyArgs {
            key_type: k.key_type,
            has_lo: true,
            lo_inc,
            lo_val: lo_i,
            has_hi: true,
            hi_inc,
            hi_val: hi_i,
            cmp_result: cmp,
        });
    }
    let fl = u64::from(lo_inf)
        | (u64::from(lo_inc) << 1)
        | (u64::from(hi_inf) << 2)
        | (u64::from(hi_inc) << 3)
        | (u64::from(empty) << 4);
    let datum = catalog::make_range(rtc, lo_val, hi_val, fl)?;
    make_const(k.range_type, -1, 0, -1, datum, false, false)
}
fn emit_values_col(
    vals: *mut PgNode,
    vals_rti: u32,
    arm_vals: &mut [*mut PgNode],
    name: &[u8],
    exprs: &[*mut PgNode],
) -> Result<u64, SiftError> {
    let (typ, tm, coll) = expr_type_mod_coll(exprs[0])?;
    let r3 = nodes::rte_columns(vals);
    let r4 = nodes::rte_alias(vals);
    let cn = lappend(r4[2] as usize as *mut PgNode, make_string_node(name)?)?;
    set::alias_columns(vals, cn, 0);
    let ct = lappend_oid((r3[0]) as usize as u64, typ)?;
    let ctm = lappend_int(r3[1], tm)?;
    let cc = lappend_oid((r3[2]) as usize as u64, coll)?;
    set::column_types(vals, ct, ctm);
    set::column_values(vals, cc, nodes::rte_source(vals)[3] as usize as *mut PgNode);
    for (av, &ex) in arm_vals.iter_mut().zip(exprs.iter()) {
        *av = lappend(*av, ex as usize as u64)?;
    }
    make_var(
        vals_rti,
        list_len(ct as usize as *mut PgNode) as i16,
        typ,
        tm,
        coll,
        0,
    )
}
#[derive(Debug)]
pub struct EmitCollapsedBodyImplArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6, 'a7, 'a8> {
    pub q: PgPtr,
    pub setop: PgPtr,
    pub arms: &'a0 [PgPtr],
    pub arm_quals: &'a1 [Vec<PgPtr>],
    pub arm_rhs: &'a2 [(PgPtr, PgPtr)],
    pub branches: &'a3 [ParsedArmBranch],
    pub mode: CollapseMode,
    pub key: &'a4 UcKeyInfo,
    pub common_quals: &'a5 [PgPtr],
    pub quiet_indices: &'a6 [u32],
    pub guard_indices: &'a7 [u32],
    pub has_raising: bool,
    pub raising_idx: u32,
    pub col_strategies: &'a8 [(MergeColStrategy, u32)],
    pub has_sublinks: bool,
}
pub fn emit_collapsed_body_impl(
    EmitCollapsedBodyImplArgs {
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
    }: EmitCollapsedBodyImplArgs<'_, '_, '_, '_, '_, '_, '_, '_, '_>,
) -> Result<PgPtr, SiftError> {
    let (qu, su, first) = (
        q.raw.cast::<c_void>(),
        setop.raw.cast::<c_void>(),
        arms[0].raw.cast::<c_void>(),
    );
    let narms = arms.len();
    let mut arm_vals = vec![ptr::null_mut(); narms];
    let mut col_buf = vec![ptr::null_mut(); narms];
    let vals = crate::plan::host::pg::make_or_copy(2, ptr::null_mut())?;
    let vals_rti = (list_len(read::query_rtable(first).cast()) + 1) as u32;
    set::rte_kind(vals, 5);
    set::eref(vals, make_alias(b"_sift_ub", ptr::null_mut())?);
    set::rte_flags(vals, 0, 1);
    let mut bounds = ptr::null_mut::<PgNode>();
    for qs in arm_quals {
        let l = vec_to_list(
            &qs.iter()
                .map(|&p| (p.raw) as usize as u64)
                .collect::<Vec<_>>(),
        )?;
        bounds = lappend(bounds.cast(), make_ands_explicit(l)?)?.cast();
    }
    let contains = match mode {
        CollapseMode::AllEq => {
            for i in 0..narms {
                let r = if branches[i].eq_qual_idx == 0 {
                    arm_rhs[i].0
                } else {
                    arm_rhs[i].1
                };
                col_buf[i] = (copy_object((r.raw).cast())? as usize as *mut PgNode).cast();
            }
            let kc = emit_values_col(vals, vals_rti, &mut arm_vals, b"_key", &col_buf)?;
            make_opclause(
                key.eq_op,
                BOOLOID,
                copy_object((key.key_var.raw).cast())?,
                kc,
                key.key_coll,
            )?
        }
        CollapseMode::ParamUniformBounds { lo_inc, hi_inc } => {
            for i in 0..narms {
                let r = if branches[i].lo_qual_idx == 0 {
                    arm_rhs[i].0
                } else {
                    arm_rhs[i].1
                };
                col_buf[i] = (copy_object((r.raw).cast())? as usize as *mut PgNode).cast();
            }
            let lo_c = emit_values_col(vals, vals_rti, &mut arm_vals, b"_lo", &col_buf)?;
            for i in 0..narms {
                let r = if branches[i].hi_qual_idx == 0 {
                    arm_rhs[i].0
                } else {
                    arm_rhs[i].1
                };
                col_buf[i] = (copy_object((r.raw).cast())? as usize as *mut PgNode).cast();
            }
            let hi_c = emit_values_col(vals, vals_rti, &mut arm_vals, b"_hi", &col_buf)?;
            let l_op = make_opclause(
                if lo_inc { key.ge_op } else { key.gt_op },
                BOOLOID,
                copy_object((key.key_var.raw).cast())?,
                lo_c,
                key.key_coll,
            )?;
            let h_op = make_opclause(
                if hi_inc { key.le_op } else { key.lt_op },
                BOOLOID,
                copy_object((key.key_var.raw).cast())?,
                hi_c,
                key.key_coll,
            )?;
            make_andclause(list_make2(l_op, h_op)?)?
        }
        _ => {
            let tc = catalog::pg_try_cat_type_cache(
                u64::from(key.range_type),
                TYPECACHE_RANGE_INFO as u64,
            )?
            .1 as usize as *mut PgNode;
            for i in 0..narms {
                if !branches[i].has_param {
                    col_buf[i] = (build_const_range_node(
                        key,
                        &branches[i],
                        arm_rhs[i].0.raw.cast(),
                        arm_rhs[i].1.raw.cast(),
                        tc,
                    )? as usize as *mut PgNode)
                        .cast();
                } else {
                    let r = if branches[i].range_qual_idx == 0 {
                        arm_rhs[i].0
                    } else {
                        arm_rhs[i].1
                    };
                    let empty_d = catalog::make_range(tc, 0, 0, 1 | 4 | 16)?;
                    let empty_c = make_const(key.range_type, -1, 0, -1, empty_d, false, false)?;
                    let ce = crate::plan::host::pg::make_or_copy(13, ptr::null_mut())?;
                    set::coalesce_type(ce, u64::from(key.range_type), 0);
                    set::coalesce_args(ce, list_make2(copy_object((r.raw).cast())?, empty_c)?);
                    col_buf[i] = ce.cast();
                }
            }
            let rc = emit_values_col(vals, vals_rti, &mut arm_vals, b"_rng", &col_buf)?;
            make_opclause(
                OID_RANGE_ELEM_CONTAINED_OP,
                BOOLOID,
                copy_object((key.key_var.raw).cast())?,
                rc,
                0,
            )?
        }
    };
    let range_qual = make_orclause(bounds.cast())?;
    let mut quals = ptr::null_mut::<PgNode>();
    for &qi in quiet_indices {
        quals = (lappend(
            quals.cast(),
            (common_quals[qi as usize].raw) as usize as u64,
        )?)
        .cast();
    }
    if has_raising {
        let mut gq = ptr::null_mut::<PgNode>();
        for &gi in guard_indices {
            gq = (lappend(gq.cast(), (common_quals[gi as usize].raw) as usize as u64)?).cast();
        }
        let cond = make_and_qual(
            range_qual,
            make_ands_explicit(gq.cast())? as usize as *mut PgNode,
        )?;
        quals = (lappend(
            quals.cast(),
            case_when_impl(cond, (common_quals[raising_idx as usize].raw).cast())?,
        )?)
        .cast();
    }
    let first_fl = read::from_list(read::query_jointree(first)).cast::<c_void>();
    let iq = invoke::ptr_ptr(
        agg_inner_quals as *mut PgNode,
        make_from_expr(first_fl.cast(), make_ands_explicit(quals.cast())?)?,
    )?;
    let guard = make_and_qual(range_qual, iq)?;
    let mut bid_var = ptr::null_mut::<PgNode>();
    let mut outputs = ptr::null_mut::<PgNode>();
    let mut exprs = vec![ptr::null_mut::<PgNode>(); narms];
    for tle in list_to_vec(read::query_target_list(qu))? {
        let te = copy_object(tle as usize as *mut PgNode)?;
        let t0 = nodes::target_entry(te);
        let col = (t0[1] as i64 as i32) - 1;
        if (t0[2] >> 32) != 0 || col < 0 || col as usize >= col_strategies.len() {
            return Ok(PgPtr::default());
        }
        for i in 0..narms {
            let ate =
                list_nth((read::query_target_list(arms[i].raw)).cast(), col)?.cast::<c_void>();
            exprs[i] = (read::tle_expr(ate)).cast();
        }
        let cname = format!("_out{}", col + 1);
        let (strat, wrap_arm) = col_strategies[col as usize];
        let new_e = match strat {
            MergeColStrategy::KeepExpr0 => exprs[0],
            MergeColStrategy::CaseWhenGuardExpr0 => {
                (case_when_impl(guard, exprs[0].cast())? as usize as *mut PgNode).cast()
            }
            MergeColStrategy::ValuesUniform => {
                for i in 0..narms {
                    let et = tag_of(exprs[i].cast());
                    col_buf[i] = if et == TAG_CONST || et == TAG_PARAM {
                        exprs[i]
                    } else {
                        throwing::eval_const(ptr::null_mut(), exprs[i].cast())?.cast()
                    };
                }
                (emit_values_col(vals, vals_rti, &mut arm_vals, cname.as_bytes(), &col_buf)?
                    as usize as *mut PgNode)
                    .cast()
            }
            MergeColStrategy::DayShiftValues => {
                let mut eptrs: Vec<*mut PgNode> = exprs.iter().map(|&e| e).collect();
                let mut sptrs: Vec<*mut PgNode> = vec![ptr::null_mut(); narms];
                let mut base_p: *mut PgNode = ptr::null_mut();
                let _ = invoke::bool_ptr_int_ptr_ptr(
                    sift_agg_union_day_shifts as *mut PgNode,
                    eptrs.as_mut_ptr().cast(),
                    narms as u64,
                    sptrs.as_mut_ptr().cast(),
                    (&raw mut base_p).cast(),
                )?;
                for i in 0..narms {
                    col_buf[i] = sptrs[i].cast();
                }
                let sv = emit_values_col(vals, vals_rti, &mut arm_vals, cname.as_bytes(), &col_buf)?
                    as usize as *mut PgNode;
                (invoke::ptr_ptr_ptr(sift_agg_make_date_pli as *mut PgNode, base_p, sv)?).cast()
            }
            MergeColStrategy::IntervalShiftValues { .. } => {
                let wrap = exprs[wrap_arm as usize];
                let base = list_nth((read::op_args(date_shift_op(wrap.cast())?)).cast(), 0)?
                    .cast::<c_void>();
                for i in 0..narms {
                    col_buf[i] = if pg_equal(exprs[i].cast(), base.cast())? {
                        (make_const(INTERVALOID, -1, 0, 16, palloc0(16)?, false, false)? as usize
                            as *mut PgNode)
                            .cast()
                    } else {
                        list_nth((read::op_args(date_shift_op(exprs[i].cast())?)).cast(), 1)?
                            .cast::<c_void>()
                            .cast()
                    };
                }
                let sv =
                    emit_values_col(vals, vals_rti, &mut arm_vals, cname.as_bytes(), &col_buf)?;
                with_shift(wrap.cast(), base.cast(), sv)?.cast()
            }
            _ => {
                if bid_var.is_null() {
                    for i in 0..narms {
                        col_buf[i] = (make_int4_const(i as i32)? as usize as *mut PgNode).cast();
                    }
                    bid_var = (emit_values_col(vals, vals_rti, &mut arm_vals, b"_bid", &col_buf)?
                        as usize as *mut PgNode)
                        .cast();
                }
                let (et, etm, ec) = expr_type_mod_coll(exprs[0].cast())?;
                let ce = crate::plan::host::pg::make_or_copy(11, ptr::null_mut())?;
                set::case_type(
                    ce,
                    u64::from(et),
                    u64::from(ec) | (((-1i32) as u32 as u64) << 32),
                );
                set::case_results(ce, 0, make_null_const(et, etm, ec)?);
                let mut cargs = ptr::null_mut::<PgNode>();
                for (i, &ex) in exprs.iter().enumerate() {
                    let w = crate::plan::host::pg::make_or_copy(12, ptr::null_mut::<PgNode>())?;
                    let eq = make_opclause(
                        INT4_EQUAL_OP,
                        BOOLOID,
                        copy_object(bid_var.cast())?,
                        make_int4_const(i as i32)?,
                        0,
                    )?;
                    set::when_results(w, eq, ex as usize as u64);
                    set::when_location(w, (-1i64) as u64);
                    cargs = (lappend(cargs.cast(), w as usize as u64)?).cast();
                }
                set::case_args(ce, cargs.cast());
                ce.cast()
            }
        };
        if new_e.is_null() || !column_type_matches(new_e.cast(), su.cast(), col)? {
            return Ok(PgPtr::default());
        }
        set::target_expr(te as usize as *mut PgNode, new_e as usize as u64);
        outputs = lappend(outputs.cast(), te)?.cast();
    }
    let mut vlists = ptr::null_mut::<PgNode>();
    for &av in &arm_vals {
        vlists = (lappend(vlists.cast(), av as usize as u64)?).cast();
    }
    set::column_values(
        vals,
        crate::plan::host::client::fd_get(vals, fields::FD_RANGETBLENTRY_COLCOLLATIONS),
        vlists.cast(),
    );
    let body = crate::plan::host::pg::make_or_copy(1, qu.cast())?;
    let fq3 = nodes::dependencies(first.cast());
    let fq4 = nodes::statement(first.cast());
    set::statement(body, fq3[3], (fq4[1] & 0xFFFF_FFFF) | (fq4[2] << 32));
    set::set_operations(body, 0);
    set::permissions(body, fq3[2]);
    let rt = lappend(
        list_copy(read::query_rtable(first).cast())?,
        vals as usize as u64,
    )?;
    set::rtable(body, rt);
    set::target_list(body, outputs.cast());
    set::has_sublinks(body, u64::from(has_sublinks));
    let from = if list_len(first_fl.cast()) == 1 {
        let join = make_join_expr(
            body,
            0,
            list_nth(first_fl.cast(), 0)?.cast(),
            make_rtr(vals_rti)?,
        )?;
        set::join_quals(join, contains);
        list_make1(join)?
    } else {
        quals = lappend(quals.cast(), contains)?.cast();
        lappend(list_copy(first_fl.cast())?, make_rtr(vals_rti)?)?
    };
    quals = (lappend(quals.cast(), (range_qual) as usize as u64)?).cast();
    set::jointree(
        body,
        make_from_expr(from, make_ands_explicit(quals.cast())?)?,
    );
    let body = copy_object(body)?;
    let _ = throwing::increment_levels(body, (-1i64) as u64, 1)?;
    Ok(pg_ptr(body))
}
