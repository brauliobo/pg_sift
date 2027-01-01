#![cfg(feature = "host-pg")]
use crate::pg::NodeOpt;
use crate::pg::borrow_node;
use crate::plan::abi::rewrite::{F_COUNT_STAR, F_FLOAT8_FLOAT4, F_FLOAT8_NUMERIC, F_NUMERIC_INT4, TAG_SETOP};
use crate::plan::bridge::ast_helpers::make_simple_agg;
use crate::plan::bridge::pg::{
    copy_object, expr_type_mod_coll, lappend, lappend_int, lappend_oid, list_copy, list_first, list_make1, list_nth,
    list_ptrs, make_alias, make_const, make_from_expr, make_int4_const, make_int8_const, make_null_const,
    make_opclause, make_rtr, make_tlist_entry, make_var, pstrdup_bytes, rt_fetch, tag_of,
};

use crate::plan::host::client::read;
use crate::plan::host::rewrite as nodes;
use crate::plan::host::rewrite::{catalog, set, throwing};
use crate::plan::join::pg::u64_p;
use crate::plan::pb::backend::sift_range::flatten_join_vars;
use core::ffi::c_void;
use core::ptr;
use sift_abi::pg::{BOOLOID, FLOAT8OID, INT8OID, NUMERICOID};
use sift_abi::{PgList, PgNode};
use sift_host::SiftError;
use sift_pg_base::pg::borrow::PgRefOpt as _;
use sift_pg_base::pg::borrow::{PgIntList, PgListRef, PgOidList, PgRef};

use sift_pg_base::pg::planner::live;
use sift_pg_sys::pg::RTEKind;

use sift_planner::plan_tail::{AvgNumCast, copies_cast_func_oid, plan_avg_outer_coercion};
fn cte_columns(
    entry: PgRef<'_, sift_pg_sys::RangeTblEntry>,
    targets: PgListRef<'_, sift_pg_sys::pg::Node>,
    visible_only: bool,
) -> Result<(), SiftError> {
    let (mut names, mut types, mut mods, mut collations) = (ptr::null_mut::<sift_abi::PgNode>(), 0, PgIntList::NIL, 0);
    for te in targets.iter().flatten() {
        let t = nodes::target_entry(u64_p(te.as_ptr()));
        if visible_only && t[2] >> 32 != 0 {
            continue;
        }
        let name = if visible_only && t[3] == 0 {
            pstrdup_bytes(b"c\0")?
        } else {
            unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(crate::plan::host::pg::duplicate(t[3] as *mut _)?) }
        };
        names = crate::pg::node_raw(lappend(
            unsafe { sift_pg_base::pg::borrow::PgListRef::from_raw((names).cast()) },
            throwing::make_string((name).as_ptr())?,
        )?);
        let (ty, tm, coll) =
            expr_type_mod_coll(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(crate::pg::node_ptr(t[0])) })?;
        types = lappend_oid(types, ty)?;
        mods = lappend_int(mods, tm)?;
        collations = lappend_oid(collations, coll)?;
    }
    unsafe {
        set::alias_columns(entry, PgListRef::from_raw(names.cast()));
        set::column_types(entry, PgOidList::from_raw(crate::pg::node_ptr(types).cast()), mods);
        set::column_values(entry, PgOidList::from_raw(crate::pg::node_ptr(collations).cast()), PgListRef::NIL);
    }
    set::from_entry(entry);
    Ok(())
}
fn make_sgc(sref: u32, typid: u32) -> Result<u64, SiftError> {
    let ops = catalog::sort_operators(u64::from(typid), 0)?;
    if ops[1] == 0 {
        return Ok(0);
    }
    crate::plan::bridge::pg::make_sgc_node(sref, ops)
}
fn mul_by_copies(val: u64, val_type: u32, copies_var: u64) -> Result<u64, SiftError> {
    let mut rhs = copy_object(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(crate::pg::node_ptr(copies_var)) })?;
    let cast_fn = copies_cast_func_oid(val_type);
    if cast_fn != 0 {
        rhs = throwing::make_func(u64::from(cast_fn), u64::from(val_type), list_make1(crate::pg::node_ptr(rhs))?)?;
    }
    let rt = expr_type_mod_coll(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(crate::pg::node_ptr(rhs)) })?.0;
    crate::plan::bridge::pg::make_named_binop(false, b"*\0", val_type, rt, val_type, val, rhs)
}
fn sum_of_expr(e: u64) -> Result<u64, SiftError> {
    let t = expr_type_mod_coll(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(crate::pg::node_ptr(e)) })?.0;
    let sumfn = crate::plan::host::pg::lookup_function(u64::from(t), b"sum\0".as_ptr().cast_mut().cast())? as u32;
    make_simple_agg(sumfn, t, e, 0, false)
}
fn update_setop_cols(n: NodeOpt<'_>, cols: NodeOpt<'_>) -> Result<(), SiftError> {
    if tag_of(crate::pg::planner_node(&n.as_ptr())) != TAG_SETOP {
        return Ok(());
    }
    let (mut ct, mut ctm, mut cc) = (0u64, sift_pg_base::pg::borrow::PgIntList::NIL, 0u64);
    for te in list_ptrs(cols.as_ptr().cast()) {
        let (et, etm, ec) = expr_type_mod_coll(unsafe {
            sift_pg_base::pg::borrow::PgRef::from_raw((read::tle_expr(crate::pg::planner_node(&te))).cast())
        })?;
        ct = lappend_oid(ct, et)?;
        ctm = lappend_int(ctm, etm)?;
        cc = lappend_oid(cc, ec)?;
    }
    set::set_types(crate::pg::required_node(&n.as_ptr().cast())?, ct, ctm.as_ptr().cast());
    set::set_collations(crate::pg::required_node(&n.as_ptr())?, cc);
    let s0 = nodes::set_operation(crate::pg::tagged(n).and_then(|node| node.cast()));
    update_setop_cols(unsafe { borrow_node(crate::pg::node_ptr(s0[1])) }, cols)?;
    update_setop_cols(unsafe { borrow_node(crate::pg::node_ptr(s0[2])) }, cols)
}
pub(crate) fn shared_reduce_build_impl(
    a: u64,
    b: u64,
    c: u64,
    d: i32,
    in_u64: &[u64],
    in_i32: &[i32],
) -> Result<[u64; 4], SiftError> {
    let mut out = [0u64; 4];
    let (ap, bp, cp) = (crate::pg::node_ptr(a), crate::pg::node_ptr(b), crate::pg::node_ptr(c));
    match d {
        1 => {
            let sq = crate::plan::host::pg::make_or_copy(1, ptr::null_mut())?;
            set::command_type(crate::pg::required_node(&sq)?, 1);
            let rte = crate::plan::host::pg::make_or_copy(2, ptr::null_mut())?;
            let ct0 = nodes::cte(a);
            let rte_entry = unsafe { live(rte)? };
            set::rte_kind(rte_entry, RTEKind::RTE_CTE);
            set::cte_name(crate::pg::required_node(&rte)?, crate::plan::host::pg::duplicate(ct0[0] as *mut _)?);
            set::cte_reference(rte_entry, 1);
            set::alias(crate::pg::required_node(&rte)?, make_alias(b"_f", None)?);
            set::eref(crate::pg::required_node(&rte)?, make_alias(b"_f", None)?);
            let targets = unsafe {
                PgListRef::from_raw(
                    read::query_target_list(crate::pg::planner_node(&crate::pg::node_ptr(ct0[1]))).cast(),
                )
            };
            cte_columns(rte_entry, targets, true)?;
            let (ct, ctm, cc) = (rte_entry.coltypes(), rte_entry.coltypmods(), rte_entry.colcollations());
            set::rtable(crate::pg::required_node(&sq)?, list_make1(rte)?);
            set::jointree(
                crate::pg::required_node(&sq)?,
                (make_from_expr(
                    unsafe {
                        sift_pg_base::pg::borrow::PgRef::from_raw(list_make1(crate::pg::node_ptr(make_rtr(1)?))?)
                    },
                    0,
                )?)
                .as_ptr(),
            );
            let (mut tl, mut gc, mut resno) = (ptr::null_mut::<PgNode>(), ptr::null_mut::<PgNode>(), 0i16);
            for &fatt in in_i32 {
                let typid = ct.get((fatt - 1) as usize).unwrap_or_default();
                let v = make_var(
                    1,
                    fatt as i16,
                    typid,
                    ctm.get((fatt - 1) as usize).unwrap_or_default(),
                    cc.get((fatt - 1) as usize).unwrap_or_default(),
                    0,
                )?;
                resno += 1;
                let te = make_tlist_entry(v, resno, pstrdup_bytes(format!("_g{resno}").as_bytes())?, false)?;
                let sgc = make_sgc(resno as u32, typid)?;
                if sgc == 0 {
                    return Ok(out);
                }
                set::target_position(te, i64::from(resno) as u64, resno as u64);
                tl = lappend(
                    unsafe { sift_pg_base::pg::borrow::PgListRef::from_raw((tl.cast::<sift_abi::PgList>()).cast()) },
                    te,
                )?
                .as_ptr()
                .cast();
                gc = lappend(unsafe { sift_pg_base::pg::borrow::PgListRef::from_raw(gc.cast()) }, sgc)?.as_ptr().cast();
            }
            set::target_list(crate::pg::required_node(&sq)?, tl.cast());
            set::group_clause(crate::pg::required_node(&sq)?, gc.cast());
            out = [sq as usize as u64, resno as u64, 0, 0];
        }
        2 => {
            let dq = crate::plan::host::pg::make_or_copy(1, ptr::null_mut())?;
            set::command_type(crate::pg::required_node(&dq)?, 1);
            set::has_aggs(crate::pg::required_node(&dq)?, 1);
            let orig_rt = read::query_rtable(crate::pg::planner_node(&ap)).cast::<c_void>();
            let rt = crate::plan::bridge::pg::copy_node(unsafe {
                sift_pg_base::pg::borrow::PgRef::from_raw(orig_rt.cast())
            })?
            .as_ptr()
            .cast::<PgList>();
            set::rtable(crate::pg::required_node(&dq)?, rt.cast());
            set::permissions(
                crate::pg::required_node(&dq)?,
                copy_object(unsafe {
                    sift_pg_base::pg::borrow::PgRef::from_raw(
                        (read::query_rteperminfos(crate::pg::planner_node(&ap))).cast(),
                    )
                })?,
            );
            let entries = unsafe { PgListRef::<sift_pg_sys::RangeTblEntry>::from_raw(rt.cast()) };
            for entry in entries.iter().flatten() {
                if entry.rtekind() == RTEKind::RTE_FUNCTION {
                    for rtf in entry.functions().iter().flatten() {
                        let fe = nodes::range_function(crate::pg::planner_node(&rtf.as_ptr().cast()))[0];
                        let nf =
                            unsafe { flatten_join_vars(PgRef::from_raw(fe.cast()), PgRef::from_raw(orig_rt.cast())) }?;
                        set::range_function(crate::pg::required_node(&rtf.as_ptr().cast())?, nf.as_ptr());
                    }
                }
            }
            let dummy = crate::plan::host::pg::make_or_copy(2, ptr::null_mut())?;
            let dummy_entry = unsafe { live(dummy)? };
            set::rte_kind(dummy_entry, RTEKind::RTE_RESULT);
            set::eref(crate::pg::required_node(&dummy)?, make_alias(b"_unused", None)?);
            crate::plan::host::client::list_replace(rt, (in_i32[0] - 1) as u64 as i64, dummy);
            for jrte_entry in entries.iter().flatten() {
                if jrte_entry.rtekind() == RTEKind::RTE_JOIN {
                    set::join_alias_vars(jrte_entry, PgListRef::NIL, Some(PgIntList::NIL));
                    set::clear_join_columns(jrte_entry);
                    set::alias_columns(jrte_entry, PgListRef::NIL);
                }
            }
            set::jointree(
                crate::pg::required_node(&dq)?,
                crate::pg::node_raw(make_from_expr(
                    unsafe {
                        sift_pg_base::pg::borrow::PgRef::from_raw(list_make1(crate::pg::node_raw(
                            crate::plan::bridge::pg::copy_node(sift_pg_base::pg::borrow::PgRef::from_raw(bp))?,
                        ))?)
                    },
                    copy_object(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(cp) })?,
                )?),
            );
            let (mut tl, mut gc, mut resno) = (ptr::null_mut::<PgNode>(), ptr::null_mut::<PgNode>(), 1i16);
            let in0 = crate::pg::node_ptr(in_u64[0]);
            let te0 = make_tlist_entry(
                copy_object(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(in0) })?,
                resno,
                pstrdup_bytes(b"_k\0")?,
                false,
            )?;
            let sgc0 = make_sgc(
                resno as u32,
                expr_type_mod_coll(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(in0) })?.0,
            )?;
            if sgc0 == 0 {
                return Ok(out);
            }
            set::target_position(te0, 1, 1);
            tl = lappend(unsafe { sift_pg_base::pg::borrow::PgListRef::from_raw(tl.cast()) }, te0)?.as_ptr().cast();
            gc = lappend(unsafe { sift_pg_base::pg::borrow::PgListRef::from_raw(gc.cast()) }, sgc0)?.as_ptr().cast();
            let in1 = crate::pg::node_ptr(in_u64[1]);
            for &dg in &in_i32[1..] {
                let e = crate::plan::bridge::pg::copy_node(unsafe {
                    sift_pg_base::pg::borrow::PgRef::from_raw(
                        list_nth(crate::pg::planner_list(&in1), dg - 1).as_ptr().cast(),
                    )
                })?;
                resno += 1;
                let te = make_tlist_entry(
                    u64_p((e).as_ptr()),
                    resno,
                    pstrdup_bytes(format!("_d{resno}").as_bytes())?,
                    false,
                )?;
                let sgc = make_sgc(resno as u32, expr_type_mod_coll(e)?.0)?;
                if sgc == 0 {
                    return Ok(out);
                }
                set::target_position(te, i64::from(resno) as u64, resno as u64);
                tl = lappend(unsafe { sift_pg_base::pg::borrow::PgListRef::from_raw(tl.cast()) }, te)?.as_ptr().cast();
                gc = lappend(unsafe { sift_pg_base::pg::borrow::PgListRef::from_raw(gc.cast()) }, sgc)?.as_ptr().cast();
            }
            resno += 1;
            let cnt = make_simple_agg(F_COUNT_STAR, 0, 0, 0, true)?;
            tl = lappend(
                unsafe { sift_pg_base::pg::borrow::PgListRef::from_raw(tl.cast()) },
                make_tlist_entry(cnt, resno, pstrdup_bytes(b"_copies\0")?, false)?,
            )?
            .as_ptr()
            .cast();
            set::target_list(crate::pg::required_node(&dq)?, tl.cast());
            set::group_clause(crate::pg::required_node(&dq)?, gc.cast());
            out[0] = dq as usize as u64;
        }
        3 => {
            let aq = crate::plan::host::pg::make_or_copy(1, ptr::null_mut())?;
            set::command_type(crate::pg::required_node(&aq)?, 1);
            let srte = crate::plan::host::pg::make_or_copy(2, ptr::null_mut())?;
            let srte_entry = unsafe { live(srte)? };
            set::rte_kind(srte_entry, RTEKind::RTE_CTE);
            set::cte_name(crate::pg::required_node(&srte)?, (pstrdup_bytes(b"_sift_sr\0")?).as_ptr());
            set::cte_reference(srte_entry, 2);
            set::alias(crate::pg::required_node(&srte)?, make_alias(b"_s", None)?);
            set::eref(crate::pg::required_node(&srte)?, make_alias(b"_s", None)?);
            let targets = unsafe { PgListRef::from_raw(read::query_target_list(crate::pg::planner_node(&ap)).cast()) };
            cte_columns(srte_entry, targets, false)?;
            let (ct, ctm, cc) = (srte_entry.coltypes(), srte_entry.coltypmods(), srte_entry.colcollations());
            let mut rt = list_make1(srte)?;
            let (mut tl, mut resno) = (ptr::null_mut::<PgNode>(), 0i16);
            if !bp.is_null() {
                let drte = crate::plan::host::pg::make_or_copy(2, ptr::null_mut::<PgNode>())?;
                let drte_entry = unsafe { live(drte)? };
                set::rte_kind(drte_entry, RTEKind::RTE_SUBQUERY);
                set::subquery(crate::pg::required_node(&drte)?, bp);
                set::alias(crate::pg::required_node(&drte)?, make_alias(b"_d", None)?);
                set::eref(crate::pg::required_node(&drte)?, make_alias(b"_d", None)?);
                let mut dcn = ptr::null_mut::<PgNode>();
                let dtl = read::query_target_list(crate::pg::planner_node(&bp)).cast::<c_void>();
                for te in list_ptrs(dtl.cast()) {
                    let nm =
                        crate::plan::host::pg::duplicate((read::tle_resname(crate::pg::planner_node(&te))).cast())?;
                    dcn = lappend(
                        unsafe { sift_pg_base::pg::borrow::PgListRef::from_raw(dcn.cast()) },
                        throwing::make_string(nm)?,
                    )?
                    .as_ptr()
                    .cast();
                }
                set::alias_columns(drte_entry, unsafe { PgListRef::from_raw(dcn.cast()) });
                set::from_entry(drte_entry);
                rt = (lappend(
                    unsafe { sift_pg_base::pg::borrow::PgListRef::from_raw((rt).cast()) },
                    drte as usize as u64,
                )?)
                .as_ptr();
                let dk_e = read::tle_expr(crate::pg::planner_node(
                    &list_first(crate::pg::planner_list(&dtl.cast())).as_ptr().cast::<c_void>().cast(),
                ))
                .cast::<c_void>();
                let (dkt, dktm, dkc) =
                    expr_type_mod_coll(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(dk_e.cast()) })?;
                let kcoll = cc.get(0).unwrap_or_default();
                let eq = make_opclause(
                    c as u32,
                    BOOLOID,
                    make_var(1, 1, ct.get(0).unwrap_or_default(), ctm.get(0).unwrap_or_default(), kcoll, 0)?,
                    make_var(2, 1, dkt, dktm, dkc, 0)?,
                    kcoll,
                )?;
                set::operator_function(eq, catalog::operator_info(c)?[0]);
                let j = crate::plan::host::pg::make_or_copy(5, ptr::null_mut())?;
                let node = crate::pg::required_node(&j)?;
                set::join_identity(node, 0, 0);
                set::join_args(node, make_rtr(1)?, make_rtr(2)?);
                set::join_quals(crate::pg::required_node(&j)?, eq);
                set::jointree(
                    crate::pg::required_node(&aq)?,
                    (make_from_expr(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(list_make1(j)?) }, 0)?).as_ptr(),
                );
                for (di, dte) in crate::plan::host::client::list_ptrs(dtl.cast())
                    .map(|p| p.cast::<c_void>())
                    .skip(1)
                    .take(in_i32.len())
                    .enumerate()
                {
                    let (et, etm, ec) = expr_type_mod_coll(unsafe {
                        sift_pg_base::pg::borrow::PgRef::from_raw(
                            (read::tle_expr(crate::pg::planner_node(&dte.cast()))).cast(),
                        )
                    })?;
                    resno += 1;
                    let v = make_var(2, (di + 2) as i16, et, etm, ec, 0)?;
                    tl = lappend(
                        unsafe { sift_pg_base::pg::borrow::PgListRef::from_raw(tl.cast()) },
                        make_tlist_entry(v, resno, pstrdup_bytes(format!("c{resno}").as_bytes())?, false)?,
                    )?
                    .as_ptr()
                    .cast();
                }
            } else {
                set::jointree(
                    crate::pg::required_node(&aq)?,
                    (make_from_expr(
                        unsafe {
                            sift_pg_base::pg::borrow::PgRef::from_raw(list_make1(crate::pg::node_ptr(make_rtr(1)?))?)
                        },
                        0,
                    )?)
                    .as_ptr(),
                );
                for &dg in in_i32 {
                    resno += 1;
                    let e = copy_object(unsafe {
                        sift_pg_base::pg::borrow::PgRef::from_raw(
                            list_nth(crate::pg::planner_list(&crate::pg::node_ptr(in_u64[0])), dg - 1).as_ptr().cast(),
                        )
                    })?;
                    tl = lappend(
                        unsafe { sift_pg_base::pg::borrow::PgListRef::from_raw(tl.cast()) },
                        make_tlist_entry(e, resno, pstrdup_bytes(format!("c{resno}").as_bytes())?, false)?,
                    )?
                    .as_ptr()
                    .cast();
                }
            }
            set::rtable(crate::pg::required_node(&aq)?, rt);
            for (idx, ((col_t, col_tm), col_c)) in ct.iter().zip(ctm).zip(cc).enumerate() {
                let v = make_var(1, (idx + 1) as i16, col_t, col_tm, col_c, 0)?;
                resno += 1;
                tl = lappend(
                    unsafe { sift_pg_base::pg::borrow::PgListRef::from_raw(tl.cast()) },
                    make_tlist_entry(v, resno, pstrdup_bytes(format!("c{resno}").as_bytes())?, false)?,
                )?
                .as_ptr()
                .cast();
            }
            resno += 1;
            let cp_e =
                if b != 0 { make_var(2, (in_i32.len() + 2) as i16, INT8OID, -1, 0, 0)? } else { make_int8_const(1)? };
            tl = lappend(
                unsafe { sift_pg_base::pg::borrow::PgListRef::from_raw(tl.cast()) },
                make_tlist_entry(cp_e, resno, pstrdup_bytes(b"_copies\0")?, false)?,
            )?
            .as_ptr()
            .cast();
            set::target_list(crate::pg::required_node(&aq)?, tl.cast());
            out[0] = u64_p(aq);
        }
        4 => out[0] = mul_by_copies(a, b as u32, c)?,
        5 => {
            let (st, out_t) = ((c & 0xFFFF_FFFF) as u32, (c >> 32) as u32);
            let num_agg = sum_of_expr(mul_by_copies(make_var(a as u32, in_i32[0] as i16, st, -1, 0, 0)?, st, b)?)?;
            let den_agg =
                sum_of_expr(mul_by_copies(make_var(a as u32, in_i32[1] as i16, INT8OID, -1, 0, 0)?, INT8OID, b)?)?;
            let num_agg_p = crate::pg::node_ptr(num_agg);
            let nat = (nodes::aggregate(crate::pg::planner_node(&num_agg_p))[0] >> 32) as u32;
            let plan = plan_avg_outer_coercion(nat, out_t);
            let num_e = match plan.num_cast {
                AvgNumCast::Float4ToFloat8 => {
                    throwing::make_func(u64::from(F_FLOAT8_FLOAT4), u64::from(FLOAT8OID), list_make1(num_agg_p)?)?
                }
                AvgNumCast::CoerceToNumeric => {
                    throwing::coerce(num_agg, u64::from(nat), u64::from(NUMERICOID), (-1i64) as u64, 1)?
                }
                AvgNumCast::None => num_agg,
            };
            let den_e = if plan.den_to_float8 {
                throwing::make_func(
                    u64::from(F_FLOAT8_NUMERIC),
                    u64::from(FLOAT8OID),
                    list_make1(crate::pg::node_ptr(den_agg))?,
                )?
            } else {
                den_agg
            };
            let den_p = crate::pg::node_ptr(den_e);
            let dt = expr_type_mod_coll(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(den_p) })?.0;
            let eq_op = crate::plan::host::pg::lookup_operator(
                u64::from(dt),
                u64::from(dt),
                u64::from(0 != 0),
                b"=\0".as_ptr().cast_mut().cast(),
            )? as u32;
            let zero = if plan.zero_is_float8 {
                make_const(FLOAT8OID, -1, 0, 8, 0.0f64.to_bits(), false, true)?
            } else {
                throwing::make_func(
                    u64::from(F_NUMERIC_INT4),
                    u64::from(NUMERICOID),
                    list_make1(crate::pg::node_ptr(make_int4_const(0)?))?,
                )?
            };
            let eq0 = make_opclause(
                eq_op,
                BOOLOID,
                copy_object(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(den_p) })?,
                zero,
                0,
            )?;
            set::operator_function(eq0, catalog::operator_info(u64::from(eq_op))?[0]);
            let div_e = crate::plan::bridge::pg::make_named_binop(false, b"/\0", out_t, out_t, out_t, num_e, den_e)?;
            let ce =
                crate::plan::bridge::pg::make_case_when_node(eq0, make_null_const(out_t, -1, 0)?, div_e, out_t, 0)?;
            out[0] = ce;
        }
        6 => {
            let scte = crate::plan::host::pg::make_or_copy(6, ptr::null_mut())?;
            let node = crate::pg::required_node(&scte)?;
            set::cte_identity(node, (pstrdup_bytes(b"_sift_sr\0")?).as_ptr(), (-1i64) as u64);
            set::materialization(node, 1);
            set::cte_query(crate::pg::required_node(&scte)?, c);
            set::cte_refs(crate::pg::required_node(&scte)?, in_u64.len() as u64);
            set::cte_refs(crate::pg::required_node(&bp)?, 1);
            set::materialization(crate::pg::required_node(&bp)?, 0);
            let ctes = crate::plan::host::pg::insert(
                (read::query_cte_list(crate::pg::planner_node(&ap)).cast::<c_void>()).cast(),
                (in_i32[0] + 1) as u64 as i64,
                scte,
            )?;
            set::cte_list(a, ctes);
            let mut names = ptr::null_mut::<PgNode>();
            for te in
                list_ptrs(read::query_target_list(crate::pg::planner_node(&crate::pg::node_ptr(in_u64[0]))).cast())
            {
                let nm = crate::plan::host::pg::duplicate((read::tle_resname(crate::pg::planner_node(&te))).cast())?;
                names = lappend(
                    unsafe { sift_pg_base::pg::borrow::PgListRef::from_raw(names.cast()) },
                    throwing::make_string(nm)?,
                )?
                .as_ptr()
                .cast();
            }
            let setop_rte = rt_fetch(
                in_i32[1] as u32,
                crate::pg::planner_list(&read::query_rtable(crate::pg::planner_node(&ap)).cast()),
            )
            .as_ptr()
            .cast::<c_void>();
            let setop_entry = unsafe { live(setop_rte)? };
            let setop_q = crate::pg::node_ptr(nodes::rte_source(Some(setop_entry))[0]);
            let srt = read::query_rtable(crate::pg::planner_node(&setop_q)).cast::<c_void>();
            for (i, &arm_q) in in_u64.iter().enumerate() {
                let arte =
                    rt_fetch(in_i32[2 + i] as u32, crate::pg::planner_list(&srt.cast())).as_ptr().cast::<c_void>();
                set::subquery(crate::pg::required_node(&arte.cast())?, crate::pg::node_ptr(arm_q));
                unsafe {
                    set::alias_columns(live(arte)?, PgListRef::from_raw(list_copy(names.cast())?.cast()));
                }
            }
            set::alias_columns(setop_entry, unsafe { PgListRef::from_raw(names.cast()) });
        }
        7 => {
            let atl = read::query_target_list(crate::pg::planner_node(&bp)).cast::<c_void>();
            update_setop_cols(
                unsafe { borrow_node(read::query_set_operations(crate::pg::planner_node(&ap))) },
                unsafe { borrow_node(atl) },
            )?;
            let mut ntl = ptr::null_mut::<PgNode>();
            for (i, te) in list_ptrs(atl.cast()).enumerate() {
                let rn = (i + 1) as i16;
                let t = nodes::target_entry(u64_p(te));
                let (et, etm, ec) = expr_type_mod_coll(unsafe {
                    sift_pg_base::pg::borrow::PgRef::from_raw(crate::pg::node_ptr(t[0]))
                })?;
                let v = make_var(c as u32, rn, et, etm, ec, 0)?;
                let nm = crate::plan::host::pg::duplicate(t[3] as *mut _)?;
                ntl = lappend(
                    unsafe { sift_pg_base::pg::borrow::PgListRef::from_raw(ntl.cast()) },
                    make_tlist_entry(v, rn, unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(nm) }, false)?,
                )?
                .as_ptr()
                .cast();
            }
            set::target_list(crate::pg::required_node(&ap)?, ntl.cast());
        }
        _ => {}
    }
    Ok(out)
}
