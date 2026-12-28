#![cfg(feature = "host-pg")]
use crate::plan::abi::rewrite::{
    F_SUM_INT2, REWRITE_TAG_AGGREF as TAG_AGGREF, TAG_OPER_EXPR, zero_col,
};
use crate::plan::bridge::pg::{
    bms_equal, bms_is_empty, bms_is_member, bms_membership, copy_object, expr_kids,
    expr_replace_kids, lappend_int, list_len, list_make1, list_make1_oid, list_member_int,
    list_member_oid, list_nth, list_nth_int, make_arg_list, make_int8_const, make_null_const,
    make_opclause, run_pg, tag_of,
};
use crate::plan::bridge::pt::PlanRestHost;
use crate::plan::bridge::rewrite::u2p;
use crate::plan::consts::{F_COUNT_ANY, SVD_NUM_EXPR};
use crate::plan::host::client::read;
use crate::plan::host::invoke;
use crate::plan::host::rewrite as nodes;
use crate::plan::host::rewrite::catalog;
use crate::plan::host::rewrite::set;
use crate::plan::host::rewrite::throwing;
use crate::plan::host::snapshot;
use crate::plan::ir::extract_grain::{sift_agg_date_trunc_source, sift_agg_date_trunc_unit};
use crate::plan::rewrites::planner::{derive_pack_rs, derive_unpack_rs, write_derive_rs};
use crate::plan::s1::exports::{sift_agg_strip_zero_interval, sift_vn_derive_of};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::PgNode;
use sift_abi::pg::{BOOLOID, INT2OID, INT8OID};
use sift_host::SiftError;
use sift_pg_agg_abi::agg::CSiftAggSpec;
use sift_pg_agg_abi::core_expr_str::{CSiftAggCol, CSiftAggDerive};
use sift_pg_base::zero::FromZeros;
use sift_planner::plan_rewrites::dispatch_entry;
fn int8_op(nm: &[u8], l: u64, r: u64, ret: u32) -> Result<u64, SiftError> {
    let op = catalog::lookup_operator(
        0,
        nm.as_ptr().cast_mut().cast(),
        u64::from(INT8OID),
        u64::from(INT8OID),
    )? as u32;
    let e = make_opclause(op, ret, l, r, 0)?;
    set::operator_function(e, catalog::operator_info(u64::from(op))?[0]);
    Ok(e)
}
struct RwState {
    src_out: *mut CSiftAggCol,
    d_out: *mut CSiftAggDerive,
}
fn rw_ext_dispatch(
    rc: Option<&mut RwState>,
    op: u32,
    a: u64,
    b: u64,
    c: i32,
    in_u64: &[u64],
    in_i32: &[i32],
    io_u8: &mut [u8],
) -> Result<[u64; 4], SiftError> {
    let mut out = [0u64; 4];
    match op {
        600 => {
            if b == 1 {
                out[0] = u64::from(catalog::pg_try_cat_operator_info(a)?.0 != 0);
            } else {
                let kids = expr_kids(a as usize as *mut PgNode, true)?;
                let mut nkids = Vec::with_capacity(kids.len());
                for k in kids {
                    nkids.push(
                        (collapse_offset_sums_impl(k as usize as *mut PgNode)?) as usize as u64,
                    );
                }
                out[0] = expr_replace_kids(a as usize as *mut PgNode, &nkids)?;
            }
        }
        601 => {
            let sum = copy_object(a as usize as *mut PgNode)? as usize as *mut PgNode;
            let cnt = copy_object(a as usize as *mut PgNode)? as usize as *mut PgNode;
            set::agg_function(sum, u64::from(F_SUM_INT2), nodes::aggregate(sum)[0] >> 32);
            set::agg_types(
                sum,
                list_make1_oid(INT2OID)?,
                nodes::aggregate_options(sum)[1],
            );
            set::agg_args(sum, make_arg_list(copy_object(b as usize as *mut PgNode)?)?);
            set::agg_numbers(sum, (-1i64) as u64, (-1i64) as u64);
            set::agg_function(cnt, u64::from(F_COUNT_ANY), u64::from(INT8OID));
            set::agg_transition(cnt, u64::from(INT8OID), 0);
            set::agg_types(
                cnt,
                list_make1_oid(INT2OID)?,
                nodes::aggregate_options(cnt)[1],
            );
            set::agg_args(cnt, make_arg_list(copy_object(b as usize as *mut PgNode)?)?);
            set::agg_numbers(cnt, (-1i64) as u64, (-1i64) as u64);
            let w = crate::plan::host::pg::make_or_copy(12, ptr::null_mut())?;
            let cx = crate::plan::host::pg::make_or_copy(11, ptr::null_mut())?;
            let eq0 = int8_op(b"=\0", copy_object(cnt)?, make_int8_const(0)?, BOOLOID)?;
            set::when_results(w, eq0, make_null_const(INT8OID, -1, 0)?);
            set::when_location(w, (-1i64) as u64);
            let mul = int8_op(
                b"*\0",
                make_int8_const(in_u64[0] as i64)?,
                cnt as usize as u64,
                INT8OID,
            )?;
            let add = int8_op(b"+\0", sum as usize as u64, mul, INT8OID)?;
            set::case_type(cx, u64::from(INT8OID), ((-1i32) as u32 as u64) << 32);
            set::case_args(cx, list_make1(w)?);
            set::case_results(cx, 0, add);
            out[0] = cx as usize as u64;
        }
        602 => match c {
            0 => {
                let rel = nodes::simple_rel(a as usize as *mut PgNode, b);
                let ok = !rel.is_null() && ((nodes::relation(rel.cast())[0] >> 24) & 0xFF) == 0;
                let baserels = read::planner_baserels(a as usize as *mut PgNode);
                out = [
                    u64::from(ok),
                    (rel) as usize as u64,
                    u64::from(bms_membership(baserels.cast()) == 1),
                    0,
                ];
            }
            1 => {
                let p0 = nodes::planner(a as *const _);
                let eqc = read::planner_classes(a as usize as *mut PgNode).cast::<c_void>();
                let gsets =
                    read::query_grouping_sets(p0[0] as usize as *mut PgNode).cast::<c_void>();
                out = [(eqc) as usize as u64, p0[2], (gsets) as usize as u64, 0];
            }
            2 => {
                let rte = catalog::planner_rte(b, a as usize as *mut PgNode)?;
                out[0] = nodes::rte(rte)[1];
            }
            _ => {
                let att = in_i32[0] as i16;
                let old_no = read::var_no(a as usize as *mut PgNode);
                set::var_source(a, old_no, i64::from(att) as u64);
                let t = catalog::attribute_layout(b, i64::from(att) as u64)?;
                set::var_type(
                    a as usize as *mut PgNode,
                    t.0,
                    (t.1 & 0xFFFF_FFFF) | (t.2 << 32),
                );
            }
        },
        603 => {
            if c == 0 {
                let r0 = nodes::relation(a as *const _);
                out = [r0[0] & 0xFFFF, r0[1], r0[2], r0[3]];
            } else {
                let r1 = nodes::relation_paths(a as usize as *mut PgNode);
                out = [r1[0] as usize as u64, r1[1] as usize as u64, 0, 0];
            }
        }
        604 => {
            if c == 0 {
                let i0 = nodes::index(a as *const _);
                let nk = (i0[1] >> 16) & 0xFFFF;
                let pred_ok = if i0[3] == 0 {
                    true
                } else {
                    ((i0[1] >> 32) & 1) != 0
                        && catalog::implied(
                            i0[3] as usize as *mut PgNode,
                            catalog::actual_clauses(b as usize as *mut PgNode)?,
                        )? != 0
                };
                let ok = ((i0[1] >> 33) & 1) != 0
                    && ((i0[1] >> 34) & 1) != 0
                    && ((i0[1] >> 35) & 1) == 0
                    && nk >= 1
                    && pred_ok;
                let nnd = catalog::nulls_equal(a as usize as *mut PgNode)?;
                out = [u64::from(ok), nk, nnd, 0];
            } else {
                let i1 = nodes::index_columns(a as *const _);
                unsafe {
                    out[0] = *u2p::<c_int>(i1[0]).add(b as usize) as u32 as u64;
                    out[1] = u64::from(*u2p::<u32>(i1[1]).add(b as usize));
                    out[2] = u64::from(*u2p::<u32>(i1[3]).add(b as usize));
                }
            }
        }
        605 => {
            if c == -1 {
                let em = nodes::member(a as usize as *mut PgNode);
                out[0] = u64::from(em[2] == 0 && bms_equal(em[3], b)?);
                out[1] = em[0];
            } else {
                let ec = nodes::equivalence_class(a);
                let has_c = (ec[0] & 1) != 0;
                let has_v = ((ec[0] >> 1) & 1) != 0;
                let ok = has_c
                    && !has_v
                    && list_member_oid(ec[1] as usize as *mut sift_abi::PgList, b as u32)?
                    && (c == 0 || ec[2] == c as u32 as u64);
                out[0] = u64::from(ok);
                out[1] = ec[3];
            }
        }
        606 => match c {
            0 => {
                let tl = read::query_target_list(read::planner_parse(a as usize as *mut PgNode))
                    .cast::<c_void>();
                let sg = nodes::sort_group(b);
                out = [
                    throwing::sort_expression(b, tl.cast())? as usize as u64,
                    sg[1],
                    sg[0],
                    0,
                ];
            }
            1 => out[0] = u64::from(list_member_int(a, b as i32)?),
            _ => {
                let dist =
                    nodes::aggregate_options(a as usize as *mut PgNode)[1] as usize as *mut PgNode;
                if list_len(dist) == 1 {
                    out[0] = 1;
                    out[1] = nodes::sort_group(list_nth(dist, 0)? as usize as u64)[1];
                }
            }
        },
        607 => {
            if c == 2 {
                let r = nodes::restriction(a);
                let pushed = ((r[1] >> 1) & 1) != 0;
                let ok = !pushed
                    && !bms_is_empty(r[2])
                    && !bms_is_member(b as i32, r[2] as usize as *mut sift_abi::PgBitmapset)?
                    && tag_of(r[0] as usize as *mut PgNode) == TAG_OPER_EXPR;
                out = [u64::from(ok), r[0], 0, 0];
            } else if b == 0 {
                out[0] = nodes::restriction(a)[0];
            } else {
                out[0] = nodes::operator(a as usize as *mut PgNode)[2] >> 32;
            }
        }
        608 => {
            if c == 2 {
                if let Some(rc) = rc
                    && !rc.src_out.is_null()
                {
                    unsafe { (*rc.src_out).typid = a as u32 };
                }
            } else {
                let rs = nodes::resolver(a);
                let mut col = zero_col();
                if invoke::bool_ptr_ptr_bool_ptr(
                    rs.0,
                    rs.1,
                    b as usize as *mut PgNode,
                    0,
                    (&raw mut col).cast(),
                )? != 0
                {
                    let jf = i32::from(col.jtype)
                        | (i32::from(col.jsonb_cast) << 1)
                        | (i32::from(col.jint) << 2)
                        | (col.jmember << 3);
                    if c == 1
                        && let Some(rc) = rc
                        && !rc.src_out.is_null()
                    {
                        unsafe { *rc.src_out = col };
                    }
                    out = [
                        1,
                        if c == 1 {
                            u64::from(col.typid)
                        } else {
                            u64::from(col.attno as u32) | (u64::from(col.typid) << 32)
                        },
                        u64::from(col.src) | (u64::from(col.slot as u32) << 32),
                        u64::from(col.scale as u16)
                            | (u64::from(col.jleaf as u16) << 16)
                            | (u64::from(jf as u32) << 32),
                    ];
                }
            }
        }
        609 => {
            let mut us = 0i64;
            out[0] = if c == 0 {
                invoke::bool_ptr_ptr(
                    sift_agg_date_trunc_unit as *mut PgNode,
                    a as usize as *mut PgNode,
                    (&raw mut us).cast(),
                )?
            } else {
                let s = invoke::ptr_ptr(
                    sift_agg_strip_zero_interval as *mut PgNode,
                    a as usize as *mut PgNode,
                )?;
                (invoke::ptr_ptr_ptr(
                    sift_agg_date_trunc_source as *mut PgNode,
                    s,
                    (&raw mut us).cast(),
                )?) as usize as u64
            };
            out[1] = us as u64;
        }
        610 => {
            let enc = snapshot::planner_constants().encoding;
            let lim = snapshot::expression_limits();
            let arith = nodes::resolver(a).2;
            let utf8 = enc & (1 << 16) != 0;
            out = [
                u64::from(arith)
                    | (u64::from(utf8) << 1)
                    | (u64::from(utf8 || (enc >> 24) & 0xff == 1) << 2),
                lim.case_conds,
                lim.arith_tokens,
                lim.arith_stack,
            ];
        }
        611 => {
            if let Some(rc) = rc
                && !rc.d_out.is_null()
            {
                unsafe { write_derive_rs(rc.d_out, in_u64, io_u8, c) };
            }
        }
        612 => {
            if let Some(rc) = rc
                && !rc.d_out.is_null()
                && invoke::bool_ptr_ptr_ptr(
                    sift_vn_derive_of as *mut PgNode,
                    a as usize as *mut PgNode,
                    b as usize as *mut PgNode,
                    rc.d_out.cast(),
                )? != 0
            {
                unsafe { (*rc.d_out).kind = SVD_NUM_EXPR };
                out[0] = 1;
            }
        }
        _ => {}
    }
    Ok(out)
}
fn run_rw(
    entry: u32,
    rc: Option<&mut RwState>,
    args: &[u64],
    out: &mut [u64],
) -> Result<*mut PgNode, SiftError> {
    let cell = core::cell::RefCell::new(rc);
    let _ext = PlanRestHost::bind(|op, a, b, c, u, i, b8| {
        let mut g = cell.borrow_mut();
        rw_ext_dispatch(g.as_deref_mut(), op, a, b, c, u, i, b8)
    });
    let host = PlanRestHost::new(&_ext);
    dispatch_entry(entry, &host, args, out)?;
    Ok(out.first().copied().unwrap_or(0) as usize as *mut PgNode)
}
fn has_offset_sum_cand(n: *mut PgNode) -> Result<bool, SiftError> {
    if n.is_null() {
        return Ok(false);
    }
    if tag_of(n) == TAG_AGGREF {
        let a0 = nodes::aggregate(n);
        let a1 = nodes::aggregate_options(n);
        if a0[3] == 0 && a1[2] == 0 && a1[1] == 0 && list_len(a0[2] as usize as *mut PgNode) == 1 {
            let te = list_nth(a0[2] as usize as *mut PgNode, 0)?.cast::<c_void>();
            if tag_of((read::tle_expr(te)).cast()) == TAG_OPER_EXPR {
                return Ok(true);
            }
        }
    }
    for k in expr_kids(n, false)? {
        if has_offset_sum_cand(k as usize as *mut PgNode)? {
            return Ok(true);
        }
    }
    Ok(false)
}
pub fn collapse_offset_sums_impl(expr: *mut PgNode) -> Result<*mut PgNode, SiftError> {
    if expr.is_null() || !has_offset_sum_cand(expr)? {
        return Ok(expr);
    }
    let mut out = [0u64; 1];
    run_rw(7, None, &[expr as usize as u64], &mut out)
}
pub fn count_counts_rows_impl(root: *mut PgNode, a: *mut PgNode) -> Result<bool, SiftError> {
    let mut out = [0u64; 1];
    Ok(!run_rw(
        8,
        None,
        &[(root) as usize as u64, (a) as usize as u64],
        &mut out,
    )?
    .is_null())
}
pub fn distinct_key_of_row_impl(a: *mut PgNode, rel: *mut PgNode) -> Result<bool, SiftError> {
    let mut out = [0u64; 1];
    Ok(!run_rw(
        9,
        None,
        &[(a) as usize as u64, (rel) as usize as u64],
        &mut out,
    )?
    .is_null())
}
pub fn count_present_vars_impl(
    root: *mut PgNode,
    a: *mut PgNode,
) -> Result<*mut PgNode, SiftError> {
    let mut out = [0u64; 1];
    run_rw(
        10,
        None,
        &[(root) as usize as u64, a as usize as u64],
        &mut out,
    )
}
pub fn affine_of_impl(e: u64) -> Result<(*mut PgNode, i64, u32), SiftError> {
    let mut out = [0u64; 3];
    if run_rw(11, None, &[e], &mut out)?.is_null() {
        return Ok((ptr::null_mut::<PgNode>().cast(), 0, 0));
    }
    Ok((out[0] as usize as *mut PgNode, out[1] as i64, out[2] as u32))
}
pub fn date_trunc_bin_impl(
    rs: *mut PgNode,
    e: *mut PgNode,
    src: *mut CSiftAggCol,
) -> Result<(bool, i64, bool), SiftError> {
    let mut rc = RwState {
        src_out: src,
        d_out: ptr::null_mut(),
    };
    let mut out = [0u64; 3];
    if run_rw(
        12,
        Some(&mut rc),
        &[(rs) as usize as u64, e as usize as u64],
        &mut out,
    )?
    .is_null()
    {
        return Ok((false, 0, false));
    }
    Ok((true, out[1] as i64, out[2] != 0))
}
pub unsafe extern "C" fn sift_agg_collapse_offset_sums(expr: *mut c_void) -> *mut c_void {
    unsafe {
        run_pg(expr, || {
            (collapse_offset_sums_impl(expr.cast())).map(|p| p.cast())
        })
    }
}
pub unsafe extern "C" fn sift_agg_distinct_key_of_row(
    a: *const c_void,
    rel: *const c_void,
) -> bool {
    unsafe {
        run_pg(false, || {
            distinct_key_of_row_impl(a.cast_mut().cast(), rel.cast_mut().cast())
        })
    }
}
pub unsafe extern "C" fn sift_agg_derive_of(
    rs: *const c_void,
    e: *const c_void,
    key: bool,
    d: *mut CSiftAggDerive,
    restype: *mut u32,
) -> bool {
    unsafe {
        run_pg(false, || {
            if !d.is_null() {
                *d = FromZeros::new_zeroed();
            }
            let mut rc = RwState {
                src_out: ptr::null_mut(),
                d_out: d,
            };
            let mut out = [0u64; 2];
            if run_rw(
                13,
                Some(&mut rc),
                &[
                    (rs.cast_mut()) as usize as u64,
                    (e.cast_mut()) as usize as u64,
                    u64::from(key),
                ],
                &mut out,
            )?
            .is_null()
            {
                return Ok(false);
            }
            if !restype.is_null() {
                *restype = out[1] as u32;
            }
            Ok(true)
        })
    }
}
pub unsafe extern "C" fn sift_agg_derive_pack(
    ints: *mut c_void,
    s: *const CSiftAggSpec,
) -> *mut c_void {
    unsafe {
        run_pg(ints, || {
            let encoded = derive_pack_rs(s)?;
            let mut l = ints;
            for v in encoded {
                l = lappend_int(l.cast(), v)?.cast();
            }
            Ok(l)
        })
    }
}
pub unsafe extern "C" fn sift_agg_derive_unpack(
    s: *mut CSiftAggSpec,
    ints: *const c_void,
    at: c_int,
) {
    unsafe {
        run_pg((), || {
            let n = (list_len(ints.cast_mut().cast()) - at).max(0);
            let mut buf = Vec::with_capacity(n as usize);
            for i in 0..n {
                buf.push(list_nth_int(ints.cast_mut().cast(), at + i)?);
            }
            derive_unpack_rs(s, &buf)
        });
    }
}
