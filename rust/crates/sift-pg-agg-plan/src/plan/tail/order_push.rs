#![cfg(feature = "host-pg")]
use crate::plan::abi::rewrite::{
    F_COUNT_STAR, F_FLOAT8_FLOAT4, F_FLOAT8_NUMERIC, F_NUMERIC_INT4, TAG_SETOP,
};
use crate::plan::bridge::ast_helpers::make_simple_agg;
use crate::plan::bridge::pg::{
    copy_object, expr_type_mod_coll, lappend, lappend_int, lappend_oid, list_copy, list_len,
    list_make1, list_nth, list_nth_int, list_nth_oid, list_ptrs, make_alias, make_const,
    make_from_expr, make_int4_const, make_int8_const, make_null_const, make_opclause, make_rtr,
    make_tlist_entry, make_var, pstrdup_bytes, rt_fetch, tag_of,
};
use crate::plan::host::client::read;
use crate::plan::host::rewrite::{catalog, set, throwing};
use crate::plan::host::{invoke, rewrite as nodes};
use crate::plan::join::pg::u64_p;
use crate::plan::pb::exports::sift_shared_flatten_join_vars;
use core::ffi::c_void;
use core::ptr;
use sift_abi::PgList;
use sift_abi::pg::{BOOLOID, FLOAT8OID, INT8OID, NUMERICOID};
use sift_host::SiftError;
use sift_planner::plan_tail::{AvgNumCast, copies_cast_func_oid, plan_avg_outer_coercion};
fn make_sgc(sref: u32, typid: u32) -> Result<u64, SiftError> {
    let ops = catalog::sort_operators(u64::from(typid), 0)?;
    if ops[1] == 0 {
        return Ok(0);
    }
    crate::plan::bridge::pg::make_sgc_node(sref, ops)
}
fn mul_by_copies(val: u64, val_type: u32, copies_var: u64) -> Result<u64, SiftError> {
    let mut rhs = copy_object(copies_var as usize as *mut sift_abi::PgNode)?;
    let cast_fn = copies_cast_func_oid(val_type);
    if cast_fn != 0 {
        rhs = throwing::make_func(
            u64::from(cast_fn),
            u64::from(val_type),
            list_make1(rhs as usize as *mut sift_abi::PgNode)?,
        )?;
    }
    let rt = expr_type_mod_coll(rhs as usize as *mut sift_abi::PgNode)?.0;
    crate::plan::bridge::pg::make_named_binop(false, b"*\0", val_type, rt, val_type, val, rhs)
}
fn sum_of_expr(e: u64) -> Result<u64, SiftError> {
    let t = expr_type_mod_coll(e as usize as *mut sift_abi::PgNode)?.0;
    let sumfn = catalog::lookup_function(b"sum\0".as_ptr().cast_mut().cast(), u64::from(t))? as u32;
    make_simple_agg(sumfn, t, e, 0, false)
}
fn update_setop_cols(
    n: *mut sift_abi::PgNode,
    cols: *mut sift_abi::PgNode,
) -> Result<(), SiftError> {
    if tag_of(n) != TAG_SETOP {
        return Ok(());
    }
    let (mut ct, mut ctm, mut cc) = (0u64, ptr::null_mut::<sift_abi::PgNode>(), 0u64);
    for te in list_ptrs(cols.cast()) {
        let (et, etm, ec) = expr_type_mod_coll((read::tle_expr(te)).cast())?;
        ct = lappend_oid(ct, et)?;
        ctm = lappend_int(ctm.cast(), etm)?.cast();
        cc = lappend_oid(cc, ec)?;
    }
    set::set_types(n, ct, ctm.cast());
    set::set_collations(n, cc);
    let s0 = nodes::set_operation(n);
    update_setop_cols(s0[1] as usize as *mut sift_abi::PgNode, cols)?;
    update_setop_cols(s0[2] as usize as *mut sift_abi::PgNode, cols)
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
    let (ap, bp, cp) = (
        a as usize as *mut sift_abi::PgNode,
        b as usize as *mut sift_abi::PgNode,
        c as usize as *mut sift_abi::PgNode,
    );
    match d {
        1 => {
            let sq = crate::plan::host::pg::make_or_copy(1, ptr::null_mut())?;
            set::command_type(sq, 1);
            let rte = crate::plan::host::pg::make_or_copy(2, ptr::null_mut())?;
            let ct0 = nodes::cte(a);
            set::rte_kind(rte, 6);
            set::cte_name(rte, crate::plan::host::pg::duplicate(ct0[0] as *mut _)?);
            set::cte_reference(rte, 1, 0);
            set::alias(rte, make_alias(b"_f", ptr::null_mut())?);
            set::eref(rte, make_alias(b"_f", ptr::null_mut())?);
            let (mut cn, mut ct, mut ctm, mut cc) = (
                ptr::null_mut::<sift_abi::PgNode>(),
                0u64,
                ptr::null_mut::<sift_abi::PgNode>(),
                0u64,
            );
            for te in
                list_ptrs(read::query_target_list(ct0[1] as usize as *mut sift_abi::PgNode).cast())
            {
                let t = nodes::target_entry(u64_p(te));
                if (t[2] >> 32) != 0 {
                    continue;
                }
                let nm = if t[3] != 0 {
                    crate::plan::host::pg::duplicate(t[3] as *mut _)?
                } else {
                    pstrdup_bytes(b"c\0")?
                };
                cn = lappend(cn.cast(), throwing::make_string(nm)?)?.cast();
                let (et, etm, ec) = expr_type_mod_coll(t[0] as usize as *mut sift_abi::PgNode)?;
                ct = lappend_oid(ct, et)?;
                ctm = lappend_int(ctm.cast(), etm)?.cast();
                cc = lappend_oid(cc, ec)?;
            }
            set::alias_columns(rte, cn.cast(), 0);
            set::column_types(rte, ct, ctm.cast());
            set::column_values(rte, cc, ptr::null_mut());
            set::rte_flags(rte, 0, 1);
            set::rtable(sq, list_make1(rte)?);
            set::jointree(
                sq,
                make_from_expr(
                    list_make1(make_rtr(1)? as usize as *mut sift_abi::PgNode)?,
                    0,
                )?,
            );
            let (mut tl, mut gc, mut resno) = (
                ptr::null_mut::<sift_abi::PgNode>(),
                ptr::null_mut::<sift_abi::PgNode>(),
                0i16,
            );
            for &fatt in in_i32 {
                let typid = list_nth_oid(ct, fatt - 1)?;
                let v = make_var(
                    1,
                    fatt as i16,
                    typid,
                    list_nth_int(ctm.cast(), fatt - 1)?,
                    list_nth_oid(cc, fatt - 1)?,
                    0,
                )?;
                resno += 1;
                let te = make_tlist_entry(
                    v,
                    resno,
                    pstrdup_bytes(format!("_g{resno}").as_bytes())?,
                    false,
                )?;
                let sgc = make_sgc(resno as u32, typid)?;
                if sgc == 0 {
                    return Ok(out);
                }
                set::target_position(te, i64::from(resno) as u64, resno as u64);
                tl = lappend(tl.cast(), te)?.cast();
                gc = lappend(gc.cast(), sgc)?.cast();
            }
            set::target_list(sq, tl.cast());
            set::group_clause(sq, gc.cast());
            out = [sq as usize as u64, resno as u64, 0, 0];
        }
        2 => {
            let dq = crate::plan::host::pg::make_or_copy(1, ptr::null_mut())?;
            set::command_type(dq, 1);
            set::has_aggs(dq, 1);
            let orig_rt = read::query_rtable(ap).cast::<c_void>();
            let rt = crate::plan::bridge::pg::copy_node(orig_rt.cast())?.cast::<PgList>();
            set::rtable(dq, rt.cast());
            set::permissions(dq, copy_object((read::query_rteperminfos(ap)).cast())?);
            for frte in list_ptrs(rt.cast()) {
                if (nodes::rte(frte)[0] & 0xFF) == 4 {
                    for rtf in
                        list_ptrs(nodes::rte_join(frte)[1] as usize as *const sift_abi::PgNode)
                    {
                        let fe = nodes::range_function(rtf)[0];
                        let nf = invoke::ptr_ptr_ptr(
                            sift_shared_flatten_join_vars as *mut sift_abi::PgNode,
                            fe,
                            orig_rt.cast(),
                        )?;
                        set::range_function(rtf, nf);
                    }
                }
            }
            let dummy = crate::plan::host::pg::make_or_copy(2, ptr::null_mut())?;
            set::rte_kind(dummy, 99);
            set::eref(dummy, make_alias(b"_unused", ptr::null_mut())?);
            crate::plan::host::client::list_replace(rt, (in_i32[0] - 1) as u64 as i64, dummy);
            for jrte in list_ptrs(rt.cast()) {
                if (nodes::rte(jrte)[0] & 0xFF) == 3 {
                    set::join_alias_vars(jrte, 0, 0);
                    set::join_columns(jrte, 0, 0);
                    if !read::rte_eref(jrte).is_null() {
                        set::alias_columns(jrte, ptr::null_mut(), 0);
                    }
                }
            }
            set::jointree(
                dq,
                make_from_expr(
                    list_make1(crate::plan::bridge::pg::copy_node(bp)?)?,
                    copy_object(cp)?,
                )?,
            );
            let (mut tl, mut gc, mut resno) = (
                ptr::null_mut::<sift_abi::PgNode>(),
                ptr::null_mut::<sift_abi::PgNode>(),
                1i16,
            );
            let in0 = in_u64[0] as usize as *mut sift_abi::PgNode;
            let te0 = make_tlist_entry(copy_object(in0)?, resno, pstrdup_bytes(b"_k\0")?, false)?;
            let sgc0 = make_sgc(resno as u32, expr_type_mod_coll(in0)?.0)?;
            if sgc0 == 0 {
                return Ok(out);
            }
            set::target_position(te0, 1, 1);
            tl = lappend(tl.cast(), te0)?.cast();
            gc = lappend(gc.cast(), sgc0)?.cast();
            let in1 = in_u64[1] as usize as *mut sift_abi::PgNode;
            for &dg in &in_i32[1..] {
                let e = crate::plan::bridge::pg::copy_node(list_nth(in1, dg - 1)?.cast())?;
                resno += 1;
                let te = make_tlist_entry(
                    u64_p(e),
                    resno,
                    pstrdup_bytes(format!("_d{resno}").as_bytes())?,
                    false,
                )?;
                let sgc = make_sgc(resno as u32, expr_type_mod_coll(e)?.0)?;
                if sgc == 0 {
                    return Ok(out);
                }
                set::target_position(te, i64::from(resno) as u64, resno as u64);
                tl = lappend(tl.cast(), te)?.cast();
                gc = lappend(gc.cast(), sgc)?.cast();
            }
            resno += 1;
            let cnt = make_simple_agg(F_COUNT_STAR, 0, 0, 0, true)?;
            tl = lappend(
                tl.cast(),
                make_tlist_entry(cnt, resno, pstrdup_bytes(b"_copies\0")?, false)?,
            )?
            .cast();
            set::target_list(dq, tl.cast());
            set::group_clause(dq, gc.cast());
            out[0] = dq as usize as u64;
        }
        3 => {
            let aq = crate::plan::host::pg::make_or_copy(1, ptr::null_mut())?;
            set::command_type(aq, 1);
            let srte = crate::plan::host::pg::make_or_copy(2, ptr::null_mut())?;
            set::rte_kind(srte, 6);
            set::cte_name(srte, pstrdup_bytes(b"_sift_sr\0")?);
            set::cte_reference(srte, 2, 0);
            set::alias(srte, make_alias(b"_s", ptr::null_mut())?);
            set::eref(srte, make_alias(b"_s", ptr::null_mut())?);
            let (mut cn, mut ct, mut ctm, mut cc) = (
                ptr::null_mut::<sift_abi::PgNode>(),
                0u64,
                ptr::null_mut::<sift_abi::PgNode>(),
                0u64,
            );
            let stl = read::query_target_list(ap).cast::<c_void>();
            for te in list_ptrs(stl.cast()) {
                let t = nodes::target_entry(u64_p(te));
                cn = (lappend(
                    cn.cast(),
                    throwing::make_string(crate::plan::host::pg::duplicate(t[3] as *mut _)?)?,
                )?)
                .cast();
                let (et, etm, ec) = expr_type_mod_coll(t[0] as usize as *mut sift_abi::PgNode)?;
                ct = lappend_oid(ct, et)?;
                ctm = lappend_int(ctm.cast(), etm)?.cast();
                cc = lappend_oid(cc, ec)?;
            }
            set::alias_columns(srte, cn.cast(), 0);
            set::column_types(srte, ct, ctm.cast());
            set::column_values(srte, cc, ptr::null_mut());
            set::rte_flags(srte, 0, 1);
            let mut rt = list_make1(srte)?;
            let (mut tl, mut resno) = (ptr::null_mut::<sift_abi::PgNode>(), 0i16);
            if !bp.is_null() {
                let drte =
                    crate::plan::host::pg::make_or_copy(2, ptr::null_mut::<sift_abi::PgNode>())?;
                set::rte_kind(drte, 2);
                set::subquery(drte, bp);
                set::alias(drte, make_alias(b"_d", ptr::null_mut())?);
                set::eref(drte, make_alias(b"_d", ptr::null_mut())?);
                let mut dcn = ptr::null_mut::<sift_abi::PgNode>();
                let dtl = read::query_target_list(bp).cast::<c_void>();
                for te in list_ptrs(dtl.cast()) {
                    let nm = crate::plan::host::pg::duplicate((read::tle_resname(te)).cast())?;
                    dcn = lappend(dcn.cast(), throwing::make_string(nm)?)?.cast();
                }
                set::alias_columns(drte, dcn.cast(), 0);
                set::rte_flags(drte, 0, 1);
                rt = lappend(rt, drte as usize as u64)?;
                let dk_e =
                    read::tle_expr(list_nth(dtl.cast(), 0)?.cast::<c_void>()).cast::<c_void>();
                let (dkt, dktm, dkc) = expr_type_mod_coll(dk_e.cast())?;
                let kcoll = list_nth_oid(cc, 0)?;
                let eq = make_opclause(
                    c as u32,
                    BOOLOID,
                    make_var(
                        1,
                        1,
                        list_nth_oid(ct, 0)?,
                        list_nth_int(ctm.cast(), 0)?,
                        kcoll,
                        0,
                    )?,
                    make_var(2, 1, dkt, dktm, dkc, 0)?,
                    kcoll,
                )?;
                set::operator_function(eq, catalog::operator_info(c)?[0]);
                let j = crate::plan::host::pg::make_or_copy(5, ptr::null_mut())?;
                set::join_identity(j, 0, 0);
                set::join_args(j, make_rtr(1)?, make_rtr(2)?);
                set::join_quals(j, eq);
                set::jointree(aq, make_from_expr(list_make1(j)?, 0)?);
                for (di, dte) in
                    unsafe { sift_pg_base::pg::ast::list_iter_ptr::<c_void>(dtl.cast()) }
                        .skip(1)
                        .take(in_i32.len())
                        .enumerate()
                {
                    let (et, etm, ec) = expr_type_mod_coll((read::tle_expr(dte)).cast())?;
                    resno += 1;
                    let v = make_var(2, (di + 2) as i16, et, etm, ec, 0)?;
                    tl = lappend(
                        tl.cast(),
                        make_tlist_entry(
                            v,
                            resno,
                            pstrdup_bytes(format!("c{resno}").as_bytes())?,
                            false,
                        )?,
                    )?
                    .cast();
                }
            } else {
                set::jointree(
                    aq,
                    make_from_expr(
                        list_make1(make_rtr(1)? as usize as *mut sift_abi::PgNode)?,
                        0,
                    )?,
                );
                for &dg in in_i32 {
                    resno += 1;
                    let e = copy_object(
                        list_nth(in_u64[0] as usize as *mut sift_abi::PgNode, dg - 1)?.cast(),
                    )?;
                    tl = lappend(
                        tl.cast(),
                        make_tlist_entry(
                            e,
                            resno,
                            pstrdup_bytes(format!("c{resno}").as_bytes())?,
                            false,
                        )?,
                    )?
                    .cast();
                }
            }
            set::rtable(aq, rt);
            for (idx, ((col_t, col_tm), col_c)) in unsafe {
                sift_pg_base::pg::ast::list_iter_oid(ct as usize as *const _)
                    .zip(sift_pg_base::pg::ast::list_iter_int(ctm.cast()))
                    .zip(sift_pg_base::pg::ast::list_iter_oid(
                        cc as usize as *const _,
                    ))
            }
            .take(list_len(stl.cast()) as usize)
            .enumerate()
            {
                let v = make_var(1, (idx + 1) as i16, col_t, col_tm, col_c, 0)?;
                resno += 1;
                tl = lappend(
                    tl.cast(),
                    make_tlist_entry(
                        v,
                        resno,
                        pstrdup_bytes(format!("c{resno}").as_bytes())?,
                        false,
                    )?,
                )?
                .cast();
            }
            resno += 1;
            let cp_e = if b != 0 {
                make_var(2, (in_i32.len() + 2) as i16, INT8OID, -1, 0, 0)?
            } else {
                make_int8_const(1)?
            };
            tl = lappend(
                tl.cast(),
                make_tlist_entry(cp_e, resno, pstrdup_bytes(b"_copies\0")?, false)?,
            )?
            .cast();
            set::target_list(aq, tl.cast());
            out[0] = u64_p(aq);
        }
        4 => out[0] = mul_by_copies(a, b as u32, c)?,
        5 => {
            let (st, out_t) = ((c & 0xFFFF_FFFF) as u32, (c >> 32) as u32);
            let num_agg = sum_of_expr(mul_by_copies(
                make_var(a as u32, in_i32[0] as i16, st, -1, 0, 0)?,
                st,
                b,
            )?)?;
            let den_agg = sum_of_expr(mul_by_copies(
                make_var(a as u32, in_i32[1] as i16, INT8OID, -1, 0, 0)?,
                INT8OID,
                b,
            )?)?;
            let num_agg_p = num_agg as usize as *mut sift_abi::PgNode;
            let nat = (nodes::aggregate(num_agg_p)[0] >> 32) as u32;
            let plan = plan_avg_outer_coercion(nat, out_t);
            let num_e = match plan.num_cast {
                AvgNumCast::Float4ToFloat8 => throwing::make_func(
                    u64::from(F_FLOAT8_FLOAT4),
                    u64::from(FLOAT8OID),
                    list_make1(num_agg_p)?,
                )?,
                AvgNumCast::CoerceToNumeric => throwing::coerce(
                    num_agg,
                    u64::from(nat),
                    u64::from(NUMERICOID),
                    (-1i64) as u64,
                    1,
                )?,
                AvgNumCast::None => num_agg,
            };
            let den_e = if plan.den_to_float8 {
                throwing::make_func(
                    u64::from(F_FLOAT8_NUMERIC),
                    u64::from(FLOAT8OID),
                    list_make1(den_agg as usize as *mut sift_abi::PgNode)?,
                )?
            } else {
                den_agg
            };
            let den_p = den_e as usize as *mut sift_abi::PgNode;
            let dt = expr_type_mod_coll(den_p)?.0;
            let eq_op = catalog::lookup_operator(
                0,
                b"=\0".as_ptr().cast_mut().cast(),
                u64::from(dt),
                u64::from(dt),
            )? as u32;
            let zero = if plan.zero_is_float8 {
                make_const(FLOAT8OID, -1, 0, 8, 0.0f64.to_bits(), false, true)?
            } else {
                throwing::make_func(
                    u64::from(F_NUMERIC_INT4),
                    u64::from(NUMERICOID),
                    list_make1(make_int4_const(0)? as usize as *mut sift_abi::PgNode)?,
                )?
            };
            let eq0 = make_opclause(eq_op, BOOLOID, copy_object(den_p)?, zero, 0)?;
            set::operator_function(eq0, catalog::operator_info(u64::from(eq_op))?[0]);
            let div_e = crate::plan::bridge::pg::make_named_binop(
                false, b"/\0", out_t, out_t, out_t, num_e, den_e,
            )?;
            let ce = crate::plan::bridge::pg::make_case_when_node(
                eq0,
                make_null_const(out_t, -1, 0)?,
                div_e,
                out_t,
                0,
            )?;
            out[0] = ce;
        }
        6 => {
            let scte = crate::plan::host::pg::make_or_copy(6, ptr::null_mut())?;
            set::cte_identity(scte, pstrdup_bytes(b"_sift_sr\0")?, (-1i64) as u64);
            set::materialization(scte, 1);
            set::cte_query(scte, c);
            set::cte_refs(scte, in_u64.len() as u64);
            set::cte_refs(bp, 1);
            set::materialization(bp, 0);
            let ctes = crate::plan::host::pg::insert(
                (read::query_cte_list(ap).cast::<c_void>()).cast(),
                (in_i32[0] + 1) as u64 as i64,
                scte,
            )?;
            set::cte_list(a, ctes);
            let mut names = ptr::null_mut::<sift_abi::PgNode>();
            for te in list_ptrs(
                read::query_target_list(in_u64[0] as usize as *mut sift_abi::PgNode).cast(),
            ) {
                let nm = crate::plan::host::pg::duplicate((read::tle_resname(te)).cast())?;
                names = lappend(names.cast(), throwing::make_string(nm)?)?.cast();
            }
            let setop_rte =
                rt_fetch(in_i32[1] as u32, read::query_rtable(ap).cast())?.cast::<c_void>();
            let setop_q = nodes::rte_source(setop_rte.cast())[0] as usize as *mut sift_abi::PgNode;
            let srt = read::query_rtable(setop_q).cast::<c_void>();
            for (i, &arm_q) in in_u64.iter().enumerate() {
                let arte = rt_fetch(in_i32[2 + i] as u32, srt.cast())?.cast::<c_void>();
                set::subquery(arte.cast(), arm_q as usize as *mut sift_abi::PgNode);
                set::alias_columns(arte.cast(), list_copy(names.cast())?, 0);
            }
            set::alias_columns(setop_rte.cast(), names.cast(), 0);
        }
        7 => {
            let atl = read::query_target_list(bp).cast::<c_void>();
            update_setop_cols((read::query_set_operations(ap)).cast(), atl.cast())?;
            let mut ntl = ptr::null_mut::<sift_abi::PgNode>();
            for (i, te) in list_ptrs(atl.cast()).enumerate() {
                let rn = (i + 1) as i16;
                let t = nodes::target_entry(u64_p(te));
                let (et, etm, ec) = expr_type_mod_coll(t[0] as usize as *mut sift_abi::PgNode)?;
                let v = make_var(c as u32, rn, et, etm, ec, 0)?;
                let nm = crate::plan::host::pg::duplicate(t[3] as *mut _)?;
                ntl = lappend(ntl.cast(), make_tlist_entry(v, rn, nm, false)?)?.cast();
            }
            set::target_list(ap, ntl.cast());
        }
        _ => {}
    }
    Ok(out)
}
