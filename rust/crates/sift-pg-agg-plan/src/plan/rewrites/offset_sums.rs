//! Rust implementation of `rewrite` (`rw_ext_cb`, `sift_agg_collapse_offset_sums`,
//! `sift_agg_count_counts_rows`, `sift_agg_distinct_key_of_row`,
//! `sift_agg_count_present_vars`, `sift_agg_affine_*`, `sift_agg_date_trunc_bin`,
//! `sift_agg_derive_*`), replacing `src/host_pg/agg_plan_pl_rewrite.c`.

#![cfg(feature = "host-pg")]

use crate::plan::host::invoke;
use core::ffi::{c_int, c_void};

use sift_abi::pg::{BOOLOID, INT2OID, INT8OID};
use sift_host::SiftError;
use sift_planner::plan_rewrites::dispatch_entry;

use crate::plan::rewrites::planner::{derive_pack_rs, derive_unpack_rs, write_derive_rs};
use sift_pg_agg_abi::agg::CSiftAggSpec;
use sift_pg_agg_abi::core_expr_str::{CSiftAggCol, CSiftAggDerive};

use crate::plan::abi::rewrite::{
    F_SUM_INT2, REWRITE_TAG_AGGREF as TAG_AGGREF, TAG_OPER_EXPR, zero_col,
};
use crate::plan::bridge::pg::bms_equal;
use crate::plan::bridge::pg::bms_is_empty;
use crate::plan::bridge::pg::bms_is_member;
use crate::plan::bridge::pg::bms_membership;
use crate::plan::bridge::pg::copy_object;
use crate::plan::bridge::pg::expr_kids;
use crate::plan::bridge::pg::expr_replace_kids;
use crate::plan::bridge::pg::lappend_int;
use crate::plan::bridge::pg::list_len;
use crate::plan::bridge::pg::list_make1;
use crate::plan::bridge::pg::list_make1_oid;
use crate::plan::bridge::pg::list_member_int;
use crate::plan::bridge::pg::list_member_oid;
use crate::plan::bridge::pg::list_nth;
use crate::plan::bridge::pg::list_nth_int;
use crate::plan::bridge::pg::make_arg_list;
use crate::plan::bridge::pg::make_int8_const;
use crate::plan::bridge::pg::make_null_const;
use crate::plan::bridge::pg::make_opclause;
use crate::plan::bridge::pg::run_pg;
use crate::plan::bridge::pg::tag_of;
use crate::plan::bridge::pt::PlanRestHost;
use crate::plan::bridge::rewrite::p2u;
use crate::plan::bridge::rewrite::u2p;
use crate::plan::consts::{F_COUNT_ANY, SVD_NUM_EXPR};
use crate::plan::host::rewrite::node_get;
use crate::plan::host::rewrite::node_set::node_set;
use crate::plan::host::rewrite::throwing::pg_try;
use crate::plan::ir::extract_grain::{sift_agg_date_trunc_source, sift_agg_date_trunc_unit};
use crate::plan::s1::exports::{sift_agg_strip_zero_interval, sift_vn_derive_of};

fn int8_op(nm: &[u8], l: u64, r: u64, ret: u32) -> Result<u64, SiftError> {
    let op = pg_try(
        73,
        &[
            0,
            p2u(nm.as_ptr()),
            u64::from(INT8OID),
            u64::from(INT8OID),
            3,
        ],
    )?[0] as u32;
    let e = make_opclause(op, ret, l, r, 0)?;
    node_set(22, e, 6, pg_try(70, &[u64::from(op)])?[0], 0);
    Ok(e)
}

struct RwState {
    src_out: *mut CSiftAggCol,
    d_out: *mut CSiftAggDerive,
}

#[allow(clippy::too_many_arguments)]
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
                out[0] = u64::from(pg_try(71, &[a, 0, 0])?[0] != 0);
            } else {
                let kids = expr_kids(a, true)?;
                let mut nkids = Vec::with_capacity(kids.len());
                for k in kids {
                    nkids.push(collapse_offset_sums_impl(k)?);
                }
                out[0] = expr_replace_kids(a, &nkids)?;
            }
        }
        601 => {
            let sum = copy_object(a)?;
            let cnt = copy_object(a)?;
            node_set(
                18,
                sum,
                3,
                u64::from(F_SUM_INT2),
                node_get(20, sum, 0)[0] >> 32,
            );
            node_set(
                18,
                sum,
                4,
                list_make1_oid(INT2OID)?,
                node_get(20, sum, 1)[1],
            );
            node_set(18, sum, 1, make_arg_list(copy_object(b)?)?, 0);
            node_set(18, sum, 2, (-1i64) as u64, (-1i64) as u64);
            node_set(18, cnt, 3, u64::from(F_COUNT_ANY), u64::from(INT8OID));
            node_set(18, cnt, 6, u64::from(INT8OID), 0);
            node_set(
                18,
                cnt,
                4,
                list_make1_oid(INT2OID)?,
                node_get(20, cnt, 1)[1],
            );
            node_set(18, cnt, 1, make_arg_list(copy_object(b)?)?, 0);
            node_set(18, cnt, 2, (-1i64) as u64, (-1i64) as u64);
            let w = crate::plan::host::pg::make_or_copy(12, core::ptr::null_mut())? as u64;
            let cx = crate::plan::host::pg::make_or_copy(11, core::ptr::null_mut())? as u64;
            let eq0 = int8_op(b"=\0", copy_object(cnt)?, make_int8_const(0)?, BOOLOID)?;
            node_set(22, w, 4, eq0, make_null_const(INT8OID, -1, 0)?);
            node_set(22, w, 24, (-1i64) as u64, 0);
            let mul = int8_op(b"*\0", make_int8_const(in_u64[0] as i64)?, cnt, INT8OID)?;
            let add = int8_op(b"+\0", sum, mul, INT8OID)?;
            node_set(
                22,
                cx,
                22,
                u64::from(INT8OID),
                ((-1i32) as u32 as u64) << 32,
            );
            node_set(22, cx, 23, list_make1(w)?, 0);
            node_set(22, cx, 3, 0, add);
            out[0] = cx;
        }
        602 => match c {
            0 => {
                let rel = node_get(47, a, 1000 + b)[0];
                let ok = rel != 0 && ((node_get(48, rel, 0)[0] >> 24) & 0xFF) == 0;
                let baserels = node_get(47, a, 1)[1];
                out = [
                    u64::from(ok),
                    rel,
                    u64::from(bms_membership(baserels) == 1),
                    0,
                ];
            }
            1 => {
                let p0 = node_get(47, a, 0);
                let eqc = node_get(47, a, 1)[0];
                let gsets = node_get(1, p0[0], 1)[1];
                out = [eqc, p0[2], gsets, 0];
            }
            2 => {
                let rte = pg_try(116, &[b, a, 0, 0, 8])?[0];
                out[0] = node_get(2, rte, 0)[1];
            }
            _ => {
                let att = in_i32[0] as i16;
                let old_no = node_get(11, a, 0)[0];
                node_set(19, a, 1, old_no, i64::from(att) as u64);
                let t = pg_try(80, &[b, i64::from(att) as u64])?;
                node_set(19, a, 4, t[0], (t[1] & 0xFFFF_FFFF) | (t[2] << 32));
            }
        },
        603 => {
            if c == 0 {
                let r0 = node_get(48, a, 0);
                out = [r0[0] & 0xFFFF, r0[1], r0[2], r0[3]];
            } else {
                let r1 = node_get(48, a, 1);
                out = [r1[0], r1[1], 0, 0];
            }
        }
        604 => {
            if c == 0 {
                let i0 = node_get(50, a, 0);
                let nk = (i0[1] >> 16) & 0xFFFF;
                let pred_ok = if i0[3] == 0 {
                    true
                } else {
                    ((i0[1] >> 32) & 1) != 0
                        && pg_try(116, &[i0[3], pg_try(116, &[b, 0, 0, 0, 7])?[0], 0, 0, 6])?[0]
                            != 0
                };
                let ok = ((i0[1] >> 33) & 1) != 0
                    && ((i0[1] >> 34) & 1) != 0
                    && ((i0[1] >> 35) & 1) == 0
                    && nk >= 1
                    && pred_ok;
                let nnd = pg_try(126, &[a, 0, 0, 5])?[0];
                out = [u64::from(ok), nk, nnd, 0];
            } else {
                let i1 = node_get(50, a, 1);
                // SAFETY: `b < nkeycolumns`.
                unsafe {
                    out[0] = *u2p::<c_int>(i1[0]).add(b as usize) as u32 as u64;
                    out[1] = u64::from(*u2p::<u32>(i1[1]).add(b as usize));
                    out[2] = u64::from(*u2p::<u32>(i1[3]).add(b as usize));
                }
            }
        }
        605 => {
            if c == -1 {
                let em = node_get(46, a, 2);
                out[0] = u64::from(em[2] == 0 && bms_equal(em[3], b)?);
                out[1] = em[0];
            } else {
                let ec = node_get(46, a, 0);
                let has_c = (ec[0] & 1) != 0;
                let has_v = ((ec[0] >> 1) & 1) != 0;
                let ok = has_c
                    && !has_v
                    && list_member_oid(ec[1], b as u32)?
                    && (c == 0 || ec[2] == c as u32 as u64);
                out[0] = u64::from(ok);
                out[1] = ec[3];
            }
        }
        606 => match c {
            0 => {
                let tl = node_get(1, node_get(47, a, 0)[0], 0)[3];
                let sg = node_get(29, b, 0);
                out = [pg_try(57, &[b, tl, 0, 0])?[0], sg[1], sg[0], 0];
            }
            1 => out[0] = u64::from(list_member_int(a, b as i32)?),
            _ => {
                let dist = node_get(20, a, 1)[1];
                if list_len(dist) == 1 {
                    out[0] = 1;
                    out[1] = node_get(29, list_nth(dist, 0)?, 0)[1];
                }
            }
        },
        607 => {
            if c == 2 {
                let r = node_get(44, a, 0);
                let pushed = ((r[1] >> 1) & 1) != 0;
                let ok = !pushed
                    && !bms_is_empty(r[2])
                    && !bms_is_member(b as i32, r[2])?
                    && tag_of(r[0]) == TAG_OPER_EXPR;
                out = [u64::from(ok), r[0], 0, 0];
            } else if b == 0 {
                out[0] = node_get(44, a, 0)[0];
            } else {
                out[0] = node_get(14, a, 0)[2] >> 32;
            }
        }
        608 => {
            if c == 2 {
                if let Some(rc) = rc
                    && !rc.src_out.is_null()
                {
                    // SAFETY: writable `src_out`.
                    unsafe { (*rc.src_out).typid = a as u32 };
                }
            } else {
                let rs = node_get(54, a, 6);
                let mut col = zero_col();
                if invoke::bool_ptr_ptr_bool_ptr(u2p(rs[0]), rs[1], b, 0, p2u(&raw mut col))? != 0 {
                    let jf = i32::from(col.jtype)
                        | (i32::from(col.jsonb_cast) << 1)
                        | (i32::from(col.jint) << 2)
                        | (col.jmember << 3);
                    if c == 1
                        && let Some(rc) = rc
                        && !rc.src_out.is_null()
                    {
                        // SAFETY: writable `src_out`.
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
                invoke::call!(sift_agg_date_trunc_unit, bool_ptr_ptr, a, p2u(&raw mut us))?
            } else {
                let s = invoke::call!(sift_agg_strip_zero_interval, ptr_ptr, a)?;
                invoke::call!(sift_agg_date_trunc_source, ptr_ptr_ptr, s, p2u(&raw mut us))?
            };
            out[1] = us as u64;
        }
        610 => {
            let enc = node_get(55, 0, 5);
            let lim = node_get(55, 0, 2);
            let arith = node_get(54, a, 6)[2] != 0;
            let utf8 = enc[0] != 0;
            out = [
                u64::from(arith) | (u64::from(utf8) << 1) | (u64::from(utf8 || enc[1] == 1) << 2),
                lim[0],
                lim[1],
                lim[2],
            ];
        }
        611 => {
            if let Some(rc) = rc
                && !rc.d_out.is_null()
            {
                // SAFETY: `d_out` is valid writable `CSiftAggDerive`.
                unsafe { write_derive_rs(rc.d_out, in_u64, io_u8, c) };
            }
        }
        612 => {
            if let Some(rc) = rc
                && !rc.d_out.is_null()
                && invoke::call!(sift_vn_derive_of, bool_ptr_ptr_ptr, a, b, p2u(rc.d_out))? != 0
            {
                // SAFETY: `d_out` is valid writable.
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
) -> Result<u64, SiftError> {
    let cell = core::cell::RefCell::new(rc);
    let _ext = PlanRestHost::bind(|op, a, b, c, u, i, b8| {
        let mut g = cell.borrow_mut();
        rw_ext_dispatch(g.as_deref_mut(), op, a, b, c, u, i, b8)
    });
    let host = PlanRestHost::new(&_ext);
    dispatch_entry(entry, &host, args, out)?;
    Ok(out.first().copied().unwrap_or(0))
}

fn has_offset_sum_cand(n: u64) -> Result<bool, SiftError> {
    if n == 0 {
        return Ok(false);
    }
    if tag_of(n) == TAG_AGGREF {
        let a0 = node_get(20, n, 0);
        let a1 = node_get(20, n, 1);
        if a0[3] == 0 && a1[2] == 0 && a1[1] == 0 && list_len(a0[2]) == 1 {
            let te = list_nth(a0[2], 0)?;
            if tag_of(node_get(28, te, 0)[0]) == TAG_OPER_EXPR {
                return Ok(true);
            }
        }
    }
    for k in expr_kids(n, false)? {
        if has_offset_sum_cand(k)? {
            return Ok(true);
        }
    }
    Ok(false)
}

pub fn collapse_offset_sums_impl(expr: u64) -> Result<u64, SiftError> {
    if expr == 0 || !has_offset_sum_cand(expr)? {
        return Ok(expr);
    }
    let mut out = [0u64; 1];
    run_rw(7, None, &[expr], &mut out)
}

pub fn count_counts_rows_impl(root: u64, a: u64) -> Result<bool, SiftError> {
    let mut out = [0u64; 1];
    Ok(run_rw(8, None, &[root, a], &mut out)? != 0)
}

pub fn distinct_key_of_row_impl(a: u64, rel: u64) -> Result<bool, SiftError> {
    let mut out = [0u64; 1];
    Ok(run_rw(9, None, &[a, rel], &mut out)? != 0)
}

pub fn count_present_vars_impl(root: u64, a: u64) -> Result<u64, SiftError> {
    let mut out = [0u64; 1];
    run_rw(10, None, &[root, a], &mut out)
}

pub fn affine_of_impl(e: u64) -> Result<(u64, i64, u32), SiftError> {
    let mut out = [0u64; 3];
    if run_rw(11, None, &[e], &mut out)? == 0 {
        return Ok((0, 0, 0));
    }
    Ok((out[0], out[1] as i64, out[2] as u32))
}

pub fn date_trunc_bin_impl(
    rs: u64,
    e: u64,
    src: *mut CSiftAggCol,
) -> Result<(bool, i64, bool), SiftError> {
    let mut rc = RwState {
        src_out: src,
        d_out: core::ptr::null_mut(),
    };
    let mut out = [0u64; 3];
    if run_rw(12, Some(&mut rc), &[rs, e], &mut out)? == 0 {
        return Ok((false, 0, false));
    }
    Ok((true, out[1] as i64, out[2] != 0))
}

// ---- Exported C-ABI entrypoints ----

pub unsafe extern "C" fn sift_agg_collapse_offset_sums(expr: *mut c_void) -> *mut c_void {
    // SAFETY: zero live Drop locals across `run_pg`.
    u2p(unsafe { run_pg(p2u(expr), || collapse_offset_sums_impl(p2u(expr))) })
}

pub unsafe fn sift_agg_count_counts_rows(
    root: *mut sift_abi::HostPlannerInfo,
    a: *const c_void,
) -> bool {
    // SAFETY: zero live Drop locals across `run_pg`.
    unsafe { run_pg(false, || count_counts_rows_impl(p2u(root), p2u(a))) }
}

pub unsafe extern "C" fn sift_agg_distinct_key_of_row(
    a: *const c_void,
    rel: *const c_void,
) -> bool {
    // SAFETY: zero live Drop locals across `run_pg`.
    unsafe { run_pg(false, || distinct_key_of_row_impl(p2u(a), p2u(rel))) }
}

pub unsafe fn sift_agg_count_present_vars(
    root: *mut sift_abi::HostPlannerInfo,
    a: *const c_void,
) -> *mut c_void {
    // SAFETY: zero live Drop locals across `run_pg`.
    u2p(unsafe { run_pg(0u64, || count_present_vars_impl(p2u(root), p2u(a))) })
}

pub unsafe fn sift_agg_affine_of(
    e: *const c_void,
    delta: *mut i64,
    typid: *mut u32,
) -> *const c_void {
    // SAFETY: zero live Drop locals across `run_pg`.
    u2p(unsafe {
        run_pg(0u64, || {
            let (v, d, t) = affine_of_impl(p2u(e))?;
            if v != 0 {
                sift_pg_base::guard::write_opt(delta, d);
                sift_pg_base::guard::write_opt(typid, t);
            }
            Ok(v)
        })
    })
}

pub unsafe fn sift_agg_date_trunc_bin(
    rs: *const c_void,
    e: *const c_void,
    src: *mut CSiftAggCol,
    stride_us: *mut i64,
    date_source: *mut bool,
) -> bool {
    // SAFETY: zero live Drop locals across `run_pg`.
    unsafe {
        run_pg(false, || {
            let (ok, us, ds) = date_trunc_bin_impl(p2u(rs), p2u(e), src)?;
            if ok {
                sift_pg_base::guard::write_opt(stride_us, us);
                sift_pg_base::guard::write_opt(date_source, ds);
            }
            Ok(ok)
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
    // SAFETY: zero live Drop locals across `run_pg`.
    unsafe {
        run_pg(false, || {
            if !d.is_null() {
                *d = core::mem::MaybeUninit::zeroed().assume_init();
            }
            let mut rc = RwState {
                src_out: core::ptr::null_mut(),
                d_out: d,
            };
            let mut out = [0u64; 2];
            if run_rw(
                13,
                Some(&mut rc),
                &[p2u(rs), p2u(e), u64::from(key)],
                &mut out,
            )? == 0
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

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_derive_pack(
    ints: *mut c_void,
    s: *const CSiftAggSpec,
) -> *mut c_void {
    // SAFETY: zero live Drop locals across `run_pg`.
    u2p(unsafe {
        run_pg(p2u(ints), || {
            let encoded = derive_pack_rs(s)?;
            let mut l = p2u(ints);
            for v in encoded {
                l = lappend_int(l, v)?;
            }
            Ok(l)
        })
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_derive_unpack(
    s: *mut CSiftAggSpec,
    ints: *const c_void,
    at: c_int,
) {
    // SAFETY: zero live Drop locals across `run_pg`.
    unsafe {
        run_pg((), || {
            let n = (list_len(p2u(ints)) - at).max(0);
            let mut buf = Vec::with_capacity(n as usize);
            for i in 0..n {
                buf.push(list_nth_int(p2u(ints), at + i)?);
            }
            derive_unpack_rs(s, &buf)
        });
    }
}
