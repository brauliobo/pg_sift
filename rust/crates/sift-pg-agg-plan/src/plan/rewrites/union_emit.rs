#![cfg(feature = "host-pg")]
use super::union_collapse::{column_type_matches, date_shift_op, with_shift};
use crate::ile::safety::agg_inner_quals;
use crate::pg::NodeOpt;
use crate::pg::borrow_node;
use crate::plan::abi::rewrite::{
    INT4_EQUAL_OP, OID_RANGE_ELEM_CONTAINED_OP, REWRITE_TAG_CONST as TAG_CONST, REWRITE_TAG_PARAM as TAG_PARAM,
    TYPECACHE_RANGE_INFO,
};
use crate::plan::bridge::ast_helpers::case_when_impl;
use crate::plan::bridge::ir::pg_ptr;
use crate::plan::bridge::pg::{
    copy_object, expr_type_mod_coll, lappend, lappend_int, lappend_oid, list_copy, list_first, list_len, list_make1,
    list_make2, list_nth, make_alias, make_and_qual, make_andclause, make_ands_explicit, make_const, make_from_expr,
    make_int4_const, make_null_const, make_opclause, make_orclause, make_rtr, make_string_node, make_var, palloc0,
    pg_equal, tag_of, vec_to_list,
};

use crate::plan::host::client::read;
use crate::plan::host::rewrite as nodes;
use crate::plan::host::rewrite::{catalog, set};
use crate::plan::pb::backend::run::path_properties::shift_date;
use crate::plan::pb::misc_plan::union_day_shifts;
use crate::plan::rewrites::flat::make_join_expr;
use core::ffi::c_void;
use core::ptr;
use sift_abi::PgNode;
use sift_abi::pg::{BOOLOID, DATEOID, INT4OID, INT8OID, INTERVALOID};
use sift_host::SiftError;
use sift_pg_base::pg::borrow::PgRefOpt;
use sift_pg_base::pg::borrow::{PgListRef, PgOidList, PgRef};
use sift_pg_sys::pg as sys;
use sift_pg_sys::pg::RTEKind;

use sift_plan_ir::union_collapse::{CollapseMode, MergeColStrategy, ParsedArmBranch};
use sift_plan_ir::union_collapse_driver::{UcKeyInfo, check_const_range_empty};
pub fn build_const_range_node(
    k: &UcKeyInfo<crate::pg::NodeOpt<'_>>,
    b: &ParsedArmBranch,
    rhs0: Option<PgRef<'_, sys::Node>>,
    rhs1: Option<PgRef<'_, sys::Node>>,
    rtc: PgRef<'_, sys::Node>,
) -> Result<u64, SiftError> {
    let rhs = [
        rhs0.map_or(ptr::null_mut(), |p| p.as_ptr().cast::<PgNode>()),
        rhs1.map_or(ptr::null_mut(), |p| p.as_ptr().cast::<PgNode>()),
    ];
    if b.is_range_val {
        return Ok((rhs[b.range_qual_idx as usize]) as usize as u64);
    }
    let (lo_inf, lo_inc, lo_val) = if b.has_lo {
        (false, b.lo_inc, read::const_value(crate::pg::planner_node(&rhs[b.lo_qual_idx as usize].cast())))
    } else {
        (true, false, 0)
    };
    let (hi_inf, hi_inc, hi_val) = if b.has_hi {
        (false, b.hi_inc, read::const_value(crate::pg::planner_node(&rhs[b.hi_qual_idx as usize].cast())))
    } else {
        (true, false, 0)
    };
    let mut empty = false;
    let rtc_p: *mut PgNode = rtc.as_ptr().cast();
    if !lo_inf && !hi_inf {
        let (mut lo_i, mut hi_i, mut cmp) = (0i64, 0i64, 0i32);
        if k.key_type == DATEOID || k.key_type == INT4OID {
            lo_i = lo_val as i32 as i64;
            hi_i = hi_val as i32 as i64;
        } else if k.key_type == INT8OID {
            lo_i = lo_val as i64;
            hi_i = hi_val as i64;
        } else {
            cmp = catalog::compare_range(unsafe { PgRef::from_raw(rtc_p) }, lo_val, hi_val)? as i64 as i32;
        }
        empty = check_const_range_empty(k.key_type, true, lo_inc, lo_i, true, hi_inc, hi_i, cmp);
    }
    let fl = u64::from(lo_inf)
        | (u64::from(lo_inc) << 1)
        | (u64::from(hi_inf) << 2)
        | (u64::from(hi_inc) << 3)
        | (u64::from(empty) << 4);
    let datum = catalog::make_range(rtc_p, lo_val, hi_val, fl)?;
    make_const(k.range_type, -1, 0, -1, datum, false, false)
}
fn emit_values_col(
    vals_r: PgRef<'_, sys::RangeTblEntry>,
    vals_rti: u32,
    arm_vals: &mut [NodeOpt<'_>],
    name: &[u8],
    exprs: &[NodeOpt<'_>],
) -> Result<u64, SiftError> {
    let (typ, tm, coll) =
        expr_type_mod_coll(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(exprs[0].as_ptr().cast()) })?;
    let names = nodes::column_names(Some(vals_r));
    let cn = lappend(
        unsafe { sift_pg_base::pg::borrow::PgListRef::from_raw((names.as_ptr().cast::<sift_abi::PgList>()).cast()) },
        make_string_node(name)?,
    )?;
    let ct = lappend_oid(crate::pg::p2u(vals_r.coltypes().as_ptr()), typ)?;
    let ctm = lappend_int(vals_r.coltypmods(), tm)?;
    let cc = lappend_oid(crate::pg::p2u(vals_r.colcollations().as_ptr()), coll)?;
    unsafe {
        set::alias_columns(vals_r, PgListRef::from_raw(cn.as_ptr().cast()));
        set::column_types(vals_r, PgOidList::from_raw(crate::pg::node_ptr(ct).cast()), ctm);
        set::column_values(vals_r, PgOidList::from_raw(crate::pg::node_ptr(cc).cast()), vals_r.values_lists());
    }
    for (av, &ex) in arm_vals.iter_mut().zip(exprs.iter()) {
        *av = unsafe {
            borrow_node(
                (lappend(
                    sift_pg_base::pg::borrow::PgListRef::from_raw(av.as_ptr().cast()),
                    ex.as_ptr() as usize as u64,
                )?)
                .as_ptr(),
            )
        };
    }
    make_var(vals_rti, list_len(crate::pg::planner_node(&crate::pg::node_ptr(ct))) as i16, typ, tm, coll, 0)
}
pub fn emit_collapsed_body_impl<'pg>(
    q: NodeOpt<'pg>,
    setop: NodeOpt<'pg>,
    arms: &[NodeOpt<'pg>],
    arm_quals: &[Vec<NodeOpt<'pg>>],
    arm_rhs: &[(NodeOpt<'pg>, NodeOpt<'pg>)],
    branches: &[ParsedArmBranch],
    mode: CollapseMode,
    key: &UcKeyInfo<crate::pg::NodeOpt<'_>>,
    common_quals: &[NodeOpt<'pg>],
    quiet_indices: &[u32],
    guard_indices: &[u32],
    has_raising: bool,
    raising_idx: u32,
    col_strategies: &[(MergeColStrategy, u32)],
    has_sublinks: bool,
) -> Result<NodeOpt<'pg>, SiftError> {
    let (qu, su, first) =
        (q.as_ptr().cast::<c_void>(), setop.as_ptr().cast::<c_void>(), arms[0].as_ptr().cast::<c_void>());
    let narms = arms.len();
    let mut arm_vals = vec![None; narms];
    let mut col_buf = vec![None; narms];
    let vals = crate::plan::host::pg::make_or_copy(2, ptr::null_mut())?;
    unsafe {
        let (Some(vals_r), Some(su_r)) = (PgRef::from_raw(vals.cast()), PgRef::from_raw(su.cast())) else {
            return Ok(None);
        };
        let vals_rti =
            (list_len(crate::pg::planner_node(&read::query_rtable(crate::pg::planner_node(&first.cast())).cast())) + 1)
                as u32;
        set::rte_kind(vals_r, RTEKind::RTE_VALUES);
        set::eref(
            crate::pg::required_node(&vals)?,
            make_alias(b"_sift_ub", sift_pg_base::pg::borrow::PgRef::from_raw(ptr::null_mut()))?,
        );
        set::from_entry(vals_r);
        let mut bounds = ptr::null_mut::<PgNode>();
        for qs in arm_quals {
            let l = vec_to_list(&qs.iter().map(|&p| (p.as_ptr()) as usize as u64).collect::<Vec<_>>())?;
            bounds = lappend(
                sift_pg_base::pg::borrow::PgListRef::from_raw((bounds.cast::<sift_abi::PgList>()).cast()),
                make_ands_explicit(l)?,
            )?
            .as_ptr()
            .cast();
        }
        let contains = match mode {
            CollapseMode::AllEq => {
                for i in 0..narms {
                    let r = if branches[i].eq_qual_idx == 0 { arm_rhs[i].0 } else { arm_rhs[i].1 };
                    col_buf[i] = borrow_node(crate::pg::node_ptr(copy_object(
                        sift_pg_base::pg::borrow::PgRef::from_raw((r.as_ptr()).cast()),
                    )?));
                }
                let kc = emit_values_col(vals_r, vals_rti, &mut arm_vals, b"_key", &col_buf)?;
                make_opclause(
                    key.eq_op,
                    BOOLOID,
                    copy_object(sift_pg_base::pg::borrow::PgRef::from_raw((key.key_var.as_ptr()).cast()))?,
                    kc,
                    key.key_coll,
                )?
            }
            CollapseMode::ParamUniformBounds { lo_inc, hi_inc } => {
                for i in 0..narms {
                    let r = if branches[i].lo_qual_idx == 0 { arm_rhs[i].0 } else { arm_rhs[i].1 };
                    col_buf[i] = borrow_node(crate::pg::node_ptr(copy_object(
                        sift_pg_base::pg::borrow::PgRef::from_raw((r.as_ptr()).cast()),
                    )?));
                }
                let lo_c = emit_values_col(vals_r, vals_rti, &mut arm_vals, b"_lo", &col_buf)?;
                for i in 0..narms {
                    let r = if branches[i].hi_qual_idx == 0 { arm_rhs[i].0 } else { arm_rhs[i].1 };
                    col_buf[i] = borrow_node(crate::pg::node_ptr(copy_object(
                        sift_pg_base::pg::borrow::PgRef::from_raw((r.as_ptr()).cast()),
                    )?));
                }
                let hi_c = emit_values_col(vals_r, vals_rti, &mut arm_vals, b"_hi", &col_buf)?;
                let l_op = make_opclause(
                    if lo_inc { key.ge_op } else { key.gt_op },
                    BOOLOID,
                    copy_object(sift_pg_base::pg::borrow::PgRef::from_raw((key.key_var.as_ptr()).cast()))?,
                    lo_c,
                    key.key_coll,
                )?;
                let h_op = make_opclause(
                    if hi_inc { key.le_op } else { key.lt_op },
                    BOOLOID,
                    copy_object(sift_pg_base::pg::borrow::PgRef::from_raw((key.key_var.as_ptr()).cast()))?,
                    hi_c,
                    key.key_coll,
                )?;
                make_andclause(PgListRef::from_raw(list_make2(l_op, h_op)?.as_ptr().cast()))?
            }
            _ => {
                let tc = crate::pg::node_ptr(
                    catalog::pg_try_cat_type_cache(u64::from(key.range_type), TYPECACHE_RANGE_INFO as u64)?.1,
                );
                let Some(tc_r) = PgRef::from_raw(tc.cast()) else {
                    return Ok(None);
                };
                for i in 0..narms {
                    if !branches[i].has_param {
                        col_buf[i] = borrow_node(crate::pg::node_ptr(build_const_range_node(
                            key,
                            &branches[i],
                            PgRef::from_raw(arm_rhs[i].0.as_ptr().cast()),
                            PgRef::from_raw(arm_rhs[i].1.as_ptr().cast()),
                            tc_r,
                        )?));
                    } else {
                        let r = if branches[i].range_qual_idx == 0 { arm_rhs[i].0 } else { arm_rhs[i].1 };
                        let empty_d = catalog::make_range(tc, 0, 0, 1 | 4 | 16)?;
                        let empty_c = make_const(key.range_type, -1, 0, -1, empty_d, false, false)?;
                        let ce = crate::plan::host::pg::make_or_copy(13, ptr::null_mut())?;
                        set::coalesce_type(sift_pg_base::pg::planner::live(ce)?, u64::from(key.range_type), 0);
                        set::coalesce_args(
                            sift_pg_base::pg::planner::live(ce)?,
                            (list_make2(
                                copy_object(sift_pg_base::pg::borrow::PgRef::from_raw((r.as_ptr()).cast()))?,
                                empty_c,
                            )?)
                            .as_ptr(),
                        );
                        col_buf[i] = borrow_node(ce);
                    }
                }
                let rc = emit_values_col(vals_r, vals_rti, &mut arm_vals, b"_rng", &col_buf)?;
                make_opclause(
                    OID_RANGE_ELEM_CONTAINED_OP,
                    BOOLOID,
                    copy_object(sift_pg_base::pg::borrow::PgRef::from_raw((key.key_var.as_ptr()).cast()))?,
                    rc,
                    0,
                )?
            }
        };
        let range_qual = make_orclause(PgListRef::from_raw(bounds.cast()))?;
        let mut quals = ptr::null_mut::<PgNode>();
        for &qi in quiet_indices {
            quals = (lappend(
                sift_pg_base::pg::borrow::PgListRef::from_raw(quals.cast()),
                (common_quals[qi as usize].as_ptr()) as usize as u64,
            )?)
            .as_ptr()
            .cast();
        }
        if has_raising {
            let mut gq = ptr::null_mut::<PgNode>();
            for &gi in guard_indices {
                gq = (lappend(
                    sift_pg_base::pg::borrow::PgListRef::from_raw(gq.cast()),
                    (common_quals[gi as usize].as_ptr()) as usize as u64,
                )?)
                .as_ptr()
                .cast();
            }
            let cond = make_and_qual(
                range_qual,
                sift_pg_base::pg::borrow::PgRef::from_raw(crate::pg::node_ptr(make_ands_explicit(
                    sift_pg_base::pg::borrow::PgRef::from_raw(gq.cast()),
                )?)),
            )?;
            quals = (lappend(
                sift_pg_base::pg::borrow::PgListRef::from_raw(quals.cast()),
                case_when_impl(cond, common_quals[raising_idx as usize])?,
            )?)
            .as_ptr()
            .cast();
        }
        let first_fl = read::from_list(crate::pg::planner_node(
            &read::query_jointree(crate::pg::planner_node(&first.cast())).cast(),
        ))
        .cast::<c_void>();
        let iq = agg_inner_quals(PgRef::from_raw(
            (make_from_expr(
                sift_pg_base::pg::borrow::PgRef::from_raw(first_fl.cast()),
                make_ands_explicit(sift_pg_base::pg::borrow::PgRef::from_raw(quals.cast()))?,
            )?)
            .as_ptr()
            .cast(),
        ))
        .map(|p| p.map_or(ptr::null_mut(), |n| n.as_ptr().cast::<PgNode>()))?;
        let guard = make_and_qual(range_qual, sift_pg_base::pg::borrow::PgRef::from_raw(iq))?;
        let mut bid_var = ptr::null_mut::<PgNode>();
        let mut outputs = ptr::null_mut::<PgNode>();
        let mut exprs = vec![ptr::null_mut::<PgNode>(); narms];
        for tle in sift_pg_base::pg::ast::list_iter_ptr::<PgNode>(
            read::query_target_list(crate::pg::planner_node(&qu.cast())).cast(),
        ) {
            let te = copy_object(sift_pg_base::pg::borrow::PgRef::from_raw(tle))?;
            let t0 = nodes::target_entry(te);
            let col = (t0[1] as i64 as i32) - 1;
            if (t0[2] >> 32) != 0 || col < 0 || col as usize >= col_strategies.len() {
                return Ok(None);
            }
            for i in 0..narms {
                let ate = list_nth(
                    crate::pg::planner_list(
                        &(read::query_target_list(crate::pg::tagged(arms[i]).and_then(|node| node.cast()))).cast(),
                    ),
                    col,
                )
                .as_ptr()
                .cast::<sift_abi::PgList>()
                .cast::<c_void>();
                exprs[i] = (read::tle_expr(crate::pg::planner_node(&ate.cast()))).cast();
            }
            let cname = format!("_out{}", col + 1);
            let (strat, wrap_arm) = col_strategies[col as usize];
            let new_e = match strat {
                MergeColStrategy::KeepExpr0 => exprs[0],
                MergeColStrategy::CaseWhenGuardExpr0 => crate::pg::node_ptr(case_when_impl(
                    guard,
                    sift_pg_base::pg::borrow::PgRef::from_raw(exprs[0].cast()),
                )?)
                .cast(),
                MergeColStrategy::ValuesUniform => {
                    for i in 0..narms {
                        let et = tag_of(crate::pg::planner_node(&exprs[i].cast()));
                        col_buf[i] = borrow_node(if et == TAG_CONST || et == TAG_PARAM {
                            exprs[i]
                        } else {
                            crate::plan::host::pg::ast_eval_const(exprs[i].cast(), ptr::null_mut())?
                        });
                    }
                    crate::pg::node_ptr(emit_values_col(vals_r, vals_rti, &mut arm_vals, cname.as_bytes(), &col_buf)?)
                        .cast()
                }
                MergeColStrategy::DayShiftValues => {
                    let arm_exprs: Vec<_> = exprs.iter().map(|&e| PgRef::from_raw(e.cast())).collect();
                    let (base, shifts) = union_day_shifts(&arm_exprs)?.unwrap_or_default();
                    for i in 0..narms {
                        col_buf[i] = borrow_node(shifts.get(i).copied().flatten().as_ptr());
                    }
                    let sv = crate::pg::node_ptr(emit_values_col(
                        vals_r,
                        vals_rti,
                        &mut arm_vals,
                        cname.as_bytes(),
                        &col_buf,
                    )?);
                    shift_date(base, PgRef::from_raw(sv.cast()))?.as_ptr().cast()
                }
                MergeColStrategy::IntervalShiftValues { .. } => {
                    let wrap = exprs[wrap_arm as usize];
                    let Some(wrap_r) = PgRef::from_raw(wrap.cast()) else {
                        return Ok(None);
                    };
                    let base =
                        list_first(crate::pg::planner_list(&(read::op_args(date_shift_op(wrap_r)?.as_ptr())).cast()))
                            .as_ptr()
                            .cast::<c_void>();
                    let Some(base_r) = PgRef::from_raw(base.cast()) else {
                        return Ok(None);
                    };
                    for i in 0..narms {
                        col_buf[i] = borrow_node(
                            if pg_equal(
                                crate::pg::planner_node(&exprs[i].cast()),
                                crate::pg::planner_node(&base.cast()),
                            )? {
                                crate::pg::node_ptr(make_const(INTERVALOID, -1, 0, 16, palloc0(16)?, false, false)?)
                            } else if let Some(er) = PgRef::from_raw(exprs[i].cast()) {
                                list_nth(
                                    crate::pg::planner_list(&(read::op_args(date_shift_op(er)?.as_ptr())).cast()),
                                    1,
                                )
                                .as_ptr()
                                .cast()
                            } else {
                                ptr::null_mut()
                            },
                        );
                    }
                    let sv = emit_values_col(vals_r, vals_rti, &mut arm_vals, cname.as_bytes(), &col_buf)?;
                    with_shift(wrap_r, base_r, sv)?.as_ptr().cast()
                }
                _ => {
                    if bid_var.is_null() {
                        for i in 0..narms {
                            col_buf[i] = borrow_node(crate::pg::node_ptr(make_int4_const(i as i32)?));
                        }
                        bid_var =
                            crate::pg::node_ptr(emit_values_col(vals_r, vals_rti, &mut arm_vals, b"_bid", &col_buf)?)
                                .cast();
                    }
                    let (et, etm, ec) = expr_type_mod_coll(sift_pg_base::pg::borrow::PgRef::from_raw(exprs[0].cast()))?;
                    let ce = crate::plan::host::pg::make_or_copy(11, ptr::null_mut())?;
                    set::case_type(
                        sift_pg_base::pg::planner::live(ce)?,
                        u64::from(et),
                        u64::from(ec) | (((-1i32) as u32 as u64) << 32),
                    );
                    set::case_results(sift_pg_base::pg::planner::live(ce)?, 0, make_null_const(et, etm, ec)?);
                    let mut cargs = ptr::null_mut::<PgNode>();
                    for (i, &ex) in exprs.iter().enumerate() {
                        let w = crate::plan::host::pg::make_or_copy(12, ptr::null_mut::<PgNode>())?;
                        let eq = make_opclause(
                            INT4_EQUAL_OP,
                            BOOLOID,
                            copy_object(sift_pg_base::pg::borrow::PgRef::from_raw(bid_var.cast()))?,
                            make_int4_const(i as i32)?,
                            0,
                        )?;
                        set::when_results(sift_pg_base::pg::planner::live(w)?, eq, ex as usize as u64);
                        set::when_location(crate::pg::required_node(&w)?, (-1i64) as u64);
                        cargs =
                            (lappend(sift_pg_base::pg::borrow::PgListRef::from_raw(cargs.cast()), w as usize as u64)?)
                                .as_ptr()
                                .cast();
                    }
                    set::case_args(sift_pg_base::pg::planner::live(ce)?, cargs.cast());
                    ce.cast()
                }
            };
            let Some(new_er) = PgRef::from_raw(new_e.cast()) else {
                return Ok(None);
            };
            if !column_type_matches(new_er, su_r, col)? {
                return Ok(None);
            }
            set::target_expr(crate::pg::required_node(&crate::pg::node_ptr(te))?, new_e as usize as u64);
            outputs = lappend(sift_pg_base::pg::borrow::PgListRef::from_raw(outputs.cast()), te)?.as_ptr().cast();
        }
        let mut vlists = ptr::null_mut::<PgNode>();
        for &av in &arm_vals {
            vlists =
                (lappend(sift_pg_base::pg::borrow::PgListRef::from_raw(vlists.cast()), av.as_ptr() as usize as u64)?)
                    .as_ptr()
                    .cast();
        }
        set::column_values(vals_r, vals_r.colcollations(), PgListRef::from_raw(vlists.cast()));
        let body = crate::plan::host::pg::make_or_copy(1, qu.cast())?;
        let fq3 = nodes::dependencies(PgRef::from_raw(first.cast()));
        let fq4 = nodes::statement(PgRef::from_raw(first.cast()));
        set::statement(sift_pg_base::pg::planner::live(body)?, fq3[3], (fq4[1] & 0xFFFF_FFFF) | (fq4[2] << 32));
        set::set_operations(crate::pg::required_node(&body)?, 0);
        set::permissions(crate::pg::required_node(&body)?, fq3[2]);
        let rt = lappend(
            sift_pg_base::pg::borrow::PgListRef::from_raw(
                (list_copy(read::query_rtable(crate::pg::planner_node(&first.cast())).cast())?).cast(),
            ),
            vals as usize as u64,
        )?;
        set::rtable(crate::pg::required_node(&body)?, (rt).as_ptr());
        set::target_list(crate::pg::required_node(&body)?, outputs.cast());
        set::has_sublinks(crate::pg::required_node(&body)?, u64::from(has_sublinks));
        let from = if list_len(crate::pg::planner_node(&first_fl.cast())) == 1 {
            let join = make_join_expr(
                PgRef::from_raw(body.cast()),
                0,
                PgRef::from_raw(
                    (list_first(crate::pg::planner_list(&first_fl.cast())).as_ptr().cast::<sift_abi::PgList>()).cast(),
                ),
                make_rtr(vals_rti)?,
            )?;
            set::join_quals(crate::pg::required_node(&join.as_ptr())?, contains);
            list_make1(join.as_ptr())?
        } else {
            quals = lappend(sift_pg_base::pg::borrow::PgListRef::from_raw(quals.cast()), contains)?.as_ptr().cast();
            (lappend(
                sift_pg_base::pg::borrow::PgListRef::from_raw((list_copy(first_fl.cast())?).cast()),
                make_rtr(vals_rti)?,
            )?)
            .as_ptr()
        };
        quals = crate::pg::node_raw(lappend(
            sift_pg_base::pg::borrow::PgListRef::from_raw(quals.cast()),
            crate::pg::p2u(crate::pg::node_raw(range_qual)),
        )?);
        set::jointree(
            crate::pg::required_node(&body)?,
            crate::pg::node_raw(make_from_expr(
                sift_pg_base::pg::borrow::PgRef::from_raw(from),
                make_ands_explicit(sift_pg_base::pg::borrow::PgRef::from_raw(quals.cast()))?,
            )?),
        );
        let body = copy_object(sift_pg_base::pg::borrow::PgRef::from_raw(body))?;
        let _ = crate::plan::host::pg::ast_increment_levels(crate::pg::node_ptr(body), ((-1i64) as u64) as i64, 1)?;
        Ok(pg_ptr(body))
    }
}
