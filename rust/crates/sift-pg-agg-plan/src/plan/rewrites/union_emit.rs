//! Rust implementations of `flat_rewrite` (`FlatRewriteHost`) and
//! `union_collapse` (`UnionCollapseHost`), replacing
//! `src/host_pg/agg_plan_pl_flat_rewrite.c` and
//! `src/host_pg/agg_plan_pl_union_collapse.c`.

#![cfg(feature = "host-pg")]

use crate::plan::host::invoke;
use core::ffi::c_void;

use sift_abi::pg::{BOOLOID, DATEOID, INT4OID, INT8OID, INTERVALOID};
use sift_host::SiftError;
use sift_plan_ir::pg_ast::PgPtr;
use sift_plan_ir::union_collapse::{CollapseMode, MergeColStrategy, ParsedArmBranch};
use sift_plan_ir::union_collapse_driver::{UcKeyInfo, check_const_range_empty};

use crate::ile::call_raises_ops::agg_inner_quals;
use crate::plan::abi::rewrite::{
    INT4_EQUAL_OP, OID_RANGE_ELEM_CONTAINED_OP, REWRITE_TAG_CONST as TAG_CONST,
    REWRITE_TAG_PARAM as TAG_PARAM, TYPECACHE_RANGE_INFO,
};
use crate::plan::bridge::ast_helpers::case_when_impl;
use crate::plan::bridge::pg::copy_object;
use crate::plan::bridge::pg::expr_type_mod_coll;
use crate::plan::bridge::pg::lappend;
use crate::plan::bridge::pg::lappend_int;
use crate::plan::bridge::pg::lappend_oid;
use crate::plan::bridge::pg::list_copy;
use crate::plan::bridge::pg::list_len;
use crate::plan::bridge::pg::list_make1;
use crate::plan::bridge::pg::list_make2;
use crate::plan::bridge::pg::list_nth;
use crate::plan::bridge::pg::list_to_vec;
use crate::plan::bridge::pg::make_alias;
use crate::plan::bridge::pg::make_and_qual;
use crate::plan::bridge::pg::make_andclause;
use crate::plan::bridge::pg::make_ands_explicit;
use crate::plan::bridge::pg::make_const;
use crate::plan::bridge::pg::make_from_expr;
use crate::plan::bridge::pg::make_int4_const;
use crate::plan::bridge::pg::make_null_const;
use crate::plan::bridge::pg::make_opclause;
use crate::plan::bridge::pg::make_orclause;
use crate::plan::bridge::pg::make_rtr;
use crate::plan::bridge::pg::make_string_node;
use crate::plan::bridge::pg::make_var;
use crate::plan::bridge::pg::palloc0;
use crate::plan::bridge::pg::pg_equal;
use crate::plan::bridge::pg::tag_of;
use crate::plan::bridge::pg::vec_to_list;
use crate::plan::bridge::rewrite::p2u;
use crate::plan::bridge::rewrite::u2p;
use crate::plan::host::rewrite::node_get;
use crate::plan::host::rewrite::node_set::node_set;
use crate::plan::host::rewrite::throwing::pg_try;
use crate::plan::pb::exports::{sift_agg_make_date_pli, sift_agg_union_day_shifts};

use crate::plan::bridge::ir::pg_ptr;
use crate::plan::bridge::ir::ptr_u;
use crate::plan::rewrites::flat::make_join_expr;

// ---- Union collapse helpers ----

use super::union_collapse::{column_type_matches, date_shift_op, with_shift};

pub fn build_const_range_node(
    k: &UcKeyInfo,
    b: &ParsedArmBranch,
    rhs0: u64,
    rhs1: u64,
    rtc: u64,
) -> Result<u64, SiftError> {
    let rhs = [rhs0, rhs1];
    if b.is_range_val {
        return Ok(rhs[b.range_qual_idx as usize]);
    }
    let (lo_inf, lo_inc, lo_val) = if b.has_lo {
        (
            false,
            b.lo_inc,
            node_get(13, rhs[b.lo_qual_idx as usize], 0)[3],
        )
    } else {
        (true, false, 0)
    };
    let (hi_inf, hi_inc, hi_val) = if b.has_hi {
        (
            false,
            b.hi_inc,
            node_get(13, rhs[b.hi_qual_idx as usize], 0)[3],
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
            cmp = pg_try(86, &[2, rtc, lo_val, hi_val])?[0] as i64 as i32;
        }
        empty = check_const_range_empty(k.key_type, true, lo_inc, lo_i, true, hi_inc, hi_i, cmp);
    }
    let fl = u64::from(lo_inf)
        | (u64::from(lo_inc) << 1)
        | (u64::from(hi_inf) << 2)
        | (u64::from(hi_inc) << 3)
        | (u64::from(empty) << 4);
    let datum = pg_try(89, &[rtc, lo_val, hi_val, fl])?[0];
    make_const(k.range_type, -1, 0, -1, datum, false, false)
}

fn emit_values_col(
    vals: u64,
    vals_rti: u32,
    arm_vals: &mut [u64],
    name: &[u8],
    exprs: &[u64],
) -> Result<u64, SiftError> {
    let (typ, tm, coll) = expr_type_mod_coll(exprs[0])?;
    let r3 = node_get(2, vals, 3);
    let r4 = node_get(2, vals, 4);
    let cn = lappend(r4[2], make_string_node(name)?)?;
    node_set(15, vals, 9, cn, 0);
    let ct = lappend_oid(r3[0], typ)?;
    let ctm = lappend_int(r3[1], tm)?;
    let cc = lappend_oid(r3[2], coll)?;
    node_set(15, vals, 10, ct, ctm);
    node_set(15, vals, 11, cc, node_get(2, vals, 1)[3]);
    for (av, &ex) in arm_vals.iter_mut().zip(exprs.iter()) {
        *av = lappend(*av, ex)?;
    }
    make_var(vals_rti, list_len(ct) as i16, typ, tm, coll, 0)
}

#[allow(clippy::too_many_arguments)]
pub fn emit_collapsed_body_impl(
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
    let (qu, su, first) = (ptr_u(q), ptr_u(setop), ptr_u(arms[0]));
    let narms = arms.len();
    let mut arm_vals = vec![0u64; narms];
    let mut col_buf = vec![0u64; narms];
    let vals = crate::plan::host::pg::make_or_copy(2, core::ptr::null_mut())? as u64;
    let vals_rti = (list_len(node_get(1, first, 0)[1]) + 1) as u32;
    node_set(15, vals, 0, 5, 0);
    node_set(15, vals, 8, make_alias(b"_sift_ub", 0)?, 0);
    node_set(15, vals, 5, 0, 1);

    let mut bounds = 0u64;
    for qs in arm_quals {
        let l = vec_to_list(&qs.iter().map(|&p| ptr_u(p)).collect::<Vec<_>>())?;
        bounds = lappend(bounds, make_ands_explicit(l)?)?;
    }
    let contains = match mode {
        CollapseMode::AllEq => {
            for i in 0..narms {
                let r = if branches[i].eq_qual_idx == 0 {
                    arm_rhs[i].0
                } else {
                    arm_rhs[i].1
                };
                col_buf[i] = copy_object(ptr_u(r))?;
            }
            let kc = emit_values_col(vals, vals_rti, &mut arm_vals, b"_key", &col_buf)?;
            make_opclause(
                key.eq_op,
                BOOLOID,
                copy_object(ptr_u(key.key_var))?,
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
                col_buf[i] = copy_object(ptr_u(r))?;
            }
            let lo_c = emit_values_col(vals, vals_rti, &mut arm_vals, b"_lo", &col_buf)?;
            for i in 0..narms {
                let r = if branches[i].hi_qual_idx == 0 {
                    arm_rhs[i].0
                } else {
                    arm_rhs[i].1
                };
                col_buf[i] = copy_object(ptr_u(r))?;
            }
            let hi_c = emit_values_col(vals, vals_rti, &mut arm_vals, b"_hi", &col_buf)?;
            let l_op = make_opclause(
                if lo_inc { key.ge_op } else { key.gt_op },
                BOOLOID,
                copy_object(ptr_u(key.key_var))?,
                lo_c,
                key.key_coll,
            )?;
            let h_op = make_opclause(
                if hi_inc { key.le_op } else { key.lt_op },
                BOOLOID,
                copy_object(ptr_u(key.key_var))?,
                hi_c,
                key.key_coll,
            )?;
            make_andclause(list_make2(l_op, h_op)?)?
        }
        _ => {
            let tc = pg_try(
                83,
                &[u64::from(key.range_type), TYPECACHE_RANGE_INFO as u64, 0],
            )?[1];
            for i in 0..narms {
                if !branches[i].has_param {
                    col_buf[i] = build_const_range_node(
                        key,
                        &branches[i],
                        ptr_u(arm_rhs[i].0),
                        ptr_u(arm_rhs[i].1),
                        tc,
                    )?;
                } else {
                    let r = if branches[i].range_qual_idx == 0 {
                        arm_rhs[i].0
                    } else {
                        arm_rhs[i].1
                    };
                    let empty_d = pg_try(89, &[tc, 0, 0, 1 | 4 | 16])?[0];
                    let empty_c = make_const(key.range_type, -1, 0, -1, empty_d, false, false)?;
                    let ce = crate::plan::host::pg::make_or_copy(13, core::ptr::null_mut())? as u64;
                    node_set(22, ce, 27, u64::from(key.range_type), 0);
                    node_set(22, ce, 15, list_make2(copy_object(ptr_u(r))?, empty_c)?, 0);
                    col_buf[i] = ce;
                }
            }
            let rc = emit_values_col(vals, vals_rti, &mut arm_vals, b"_rng", &col_buf)?;
            make_opclause(
                OID_RANGE_ELEM_CONTAINED_OP,
                BOOLOID,
                copy_object(ptr_u(key.key_var))?,
                rc,
                0,
            )?
        }
    };

    let range_qual = make_orclause(bounds)?;
    let mut quals = 0u64;
    for &qi in quiet_indices {
        quals = lappend(quals, ptr_u(common_quals[qi as usize]))?;
    }
    if has_raising {
        let mut gq = 0u64;
        for &gi in guard_indices {
            gq = lappend(gq, ptr_u(common_quals[gi as usize]))?;
        }
        let cond = make_and_qual(range_qual, make_ands_explicit(gq)?)?;
        quals = lappend(
            quals,
            case_when_impl(cond, ptr_u(common_quals[raising_idx as usize]))?,
        )?;
    }
    let first_fl = node_get(24, node_get(1, first, 0)[2], 0)[0];
    let iq = invoke::call!(
        agg_inner_quals,
        ptr_ptr,
        make_from_expr(first_fl, make_ands_explicit(quals)?)?
    )?;
    let guard = make_and_qual(range_qual, iq)?;

    let mut bid_var = 0u64;
    let mut outputs = 0u64;
    let mut exprs = vec![0u64; narms];
    for tle in list_to_vec(node_get(1, qu, 0)[3])? {
        let te = copy_object(tle)?;
        let t0 = node_get(28, te, 0);
        let col = (t0[1] as i64 as i32) - 1;
        if (t0[2] >> 32) != 0 || col < 0 || col as usize >= col_strategies.len() {
            return Ok(PgPtr::default());
        }
        for i in 0..narms {
            let ate = list_nth(node_get(1, ptr_u(arms[i]), 0)[3], col)?;
            exprs[i] = node_get(28, ate, 0)[0];
        }
        let cname = format!("_out{}", col + 1);
        let (strat, wrap_arm) = col_strategies[col as usize];
        let new_e = match strat {
            MergeColStrategy::KeepExpr0 => exprs[0],
            MergeColStrategy::CaseWhenGuardExpr0 => case_when_impl(guard, exprs[0])?,
            MergeColStrategy::ValuesUniform => {
                for i in 0..narms {
                    let et = tag_of(exprs[i]);
                    col_buf[i] = if et == TAG_CONST || et == TAG_PARAM {
                        exprs[i]
                    } else {
                        pg_try(41, &[0, exprs[i], 3])?[0]
                    };
                }
                emit_values_col(vals, vals_rti, &mut arm_vals, cname.as_bytes(), &col_buf)?
            }
            MergeColStrategy::DayShiftValues => {
                let mut eptrs: Vec<*mut c_void> = exprs.iter().map(|&e| u2p(e)).collect();
                let mut sptrs: Vec<*mut c_void> = vec![core::ptr::null_mut(); narms];
                let mut base_p: *mut c_void = core::ptr::null_mut();
                let _ = invoke::call!(
                    sift_agg_union_day_shifts,
                    bool_ptr_int_ptr_ptr,
                    p2u(eptrs.as_mut_ptr()),
                    narms as u64,
                    p2u(sptrs.as_mut_ptr()),
                    p2u(&raw mut base_p)
                )?;
                for i in 0..narms {
                    col_buf[i] = p2u(sptrs[i]);
                }
                let sv =
                    emit_values_col(vals, vals_rti, &mut arm_vals, cname.as_bytes(), &col_buf)?;
                invoke::call!(sift_agg_make_date_pli, ptr_ptr_ptr, p2u(base_p), sv)?
            }
            MergeColStrategy::IntervalShiftValues { .. } => {
                let wrap = exprs[wrap_arm as usize];
                let base = list_nth(node_get(14, date_shift_op(wrap)?, 0)[3], 0)?;
                for i in 0..narms {
                    col_buf[i] = if pg_equal(exprs[i], base)? {
                        make_const(INTERVALOID, -1, 0, 16, palloc0(16)?, false, false)?
                    } else {
                        list_nth(node_get(14, date_shift_op(exprs[i])?, 0)[3], 1)?
                    };
                }
                let sv =
                    emit_values_col(vals, vals_rti, &mut arm_vals, cname.as_bytes(), &col_buf)?;
                with_shift(wrap, base, sv)?
            }
            _ => {
                if bid_var == 0 {
                    for i in 0..narms {
                        col_buf[i] = make_int4_const(i as i32)?;
                    }
                    bid_var = emit_values_col(vals, vals_rti, &mut arm_vals, b"_bid", &col_buf)?;
                }
                let (et, etm, ec) = expr_type_mod_coll(exprs[0])?;
                let ce = crate::plan::host::pg::make_or_copy(11, core::ptr::null_mut())? as u64;
                node_set(
                    22,
                    ce,
                    22,
                    u64::from(et),
                    u64::from(ec) | (((-1i32) as u32 as u64) << 32),
                );
                node_set(22, ce, 3, 0, make_null_const(et, etm, ec)?);
                let mut cargs = 0u64;
                for (i, &ex) in exprs.iter().enumerate() {
                    let w = crate::plan::host::pg::make_or_copy(12, core::ptr::null_mut())? as u64;
                    let eq = make_opclause(
                        INT4_EQUAL_OP,
                        BOOLOID,
                        copy_object(bid_var)?,
                        make_int4_const(i as i32)?,
                        0,
                    )?;
                    node_set(22, w, 4, eq, ex);
                    node_set(22, w, 24, (-1i64) as u64, 0);
                    cargs = lappend(cargs, w)?;
                }
                node_set(22, ce, 23, cargs, 0);
                ce
            }
        };
        if new_e == 0 || !column_type_matches(new_e, su, col)? {
            return Ok(PgPtr::default());
        }
        node_set(22, te, 0, new_e, 0);
        outputs = lappend(outputs, te)?;
    }

    let mut vlists = 0u64;
    for &av in &arm_vals {
        vlists = lappend(vlists, av)?;
    }
    node_set(15, vals, 11, node_get(2, vals, 3)[2], vlists);

    let body = crate::plan::host::pg::make_or_copy(1, qu as *mut _)? as u64;
    let fq3 = node_get(1, first, 3);
    let fq4 = node_get(1, first, 4);
    node_set(1, body, 12, fq3[3], (fq4[1] & 0xFFFF_FFFF) | (fq4[2] << 32));
    node_set(1, body, 3, 0, 0);
    node_set(1, body, 11, fq3[2], 0);
    let rt = lappend(list_copy(node_get(1, first, 0)[1])?, vals)?;
    node_set(1, body, 4, rt, 0);
    node_set(1, body, 2, outputs, 0);
    node_set(1, body, 5, 2, u64::from(has_sublinks));
    let from = if list_len(first_fl) == 1 {
        let join = make_join_expr(body, 0, list_nth(first_fl, 0)?, make_rtr(vals_rti)?)?;
        node_set(21, join, 2, contains, 0);
        list_make1(join)?
    } else {
        quals = lappend(quals, contains)?;
        lappend(list_copy(first_fl)?, make_rtr(vals_rti)?)?
    };
    quals = lappend(quals, range_qual)?;
    node_set(
        1,
        body,
        10,
        make_from_expr(from, make_ands_explicit(quals)?)?,
        0,
    );
    let body = copy_object(body)?;
    let _ = pg_try(47, &[body, (-1i64) as u64, 1, 0, 0])?;
    Ok(pg_ptr(body))
}
