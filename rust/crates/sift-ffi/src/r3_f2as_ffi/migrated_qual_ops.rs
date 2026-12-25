#![allow(unused_imports)]
//! Rust port of `f2_agg_pg_f2as_qual.c` (`range_qual.c`, `zones_dyn.c`,
//! `map_preagg_dim_cell.c`, `preagg_source_pred.c`, `preagg_pred_dpred.c`)
//! backed by `sift_f2as_pg_op` and `sift_f2as_pg_ext_op`.

use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;

use sift_abi::agg::{SVEC_DATUM, SVEC_STRVIEW};
use sift_abi::calendar::month_first_day;
use sift_abi::col::{
    SIFT_COLD_LOSSY, SIFT_COLOP_EQ, SIFT_COLOP_GE, SIFT_COLOP_GT, SIFT_COLOP_IN, SIFT_COLOP_ISNULL,
    SIFT_COLOP_LE, SIFT_COLOP_LT, SIFT_COLOP_NE, SIFT_COLOP_NOTIN, SIFT_COLOP_NOTNULL,
    SIFT_COLS_F4, SIFT_COLS_F8, SIFT_COLS_INT, SIFT_COLS_STR,
};
use sift_abi::pg::{BOOLOID, FLOAT4OID, FLOAT8OID, INT2OID, INT4OID, INT8OID, TEXTOID};
use sift_abi::pg::{DATEOID, JSONBOID, TIMESTAMPOID, TIMESTAMPTZOID, VARCHAROID};
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use super::agg_qual_dim::{sift_r3_rs_dyn_int_range, sift_r3_rs_range_bound_limits};
use super::agg_two_core_ffi::abi_ops::cell_day;
use super::pg_bridge_a::{
    sift_f2as_pg_mcxt_delete, sift_r3_pg_bms_add, sift_r3_pg_list_len, sift_r3_pg_list_nth,
};
use super::pg_req::{
    SiftF2AsPgReq, f2_attr_info, f2_cat_name, f2_cur_mcxt, f2_ext_err, f2_ext1, f2_ext2,
    f2_mcxt_create, f2_mcxt_switch, f2_op_err, f2_op_strat, f2_op1, f2_op2, f2_palloc_in,
    f2_pred_implied, f2_pstrdup, f2_rel_close, f2_rel_fields, f2_rel_open, f2_slot_op, f2_type_oid,
    ptr_off_mut, rd_off, wr_off,
};
use crate::f2d_storage_ffi::abi::{CColDef, CColPred, CColValue};
use crate::f2d_storage_ffi::abi_structs::CSiftColSchema;
use crate::f2e_f2agg_ffi::preagg_dist::bind::sift_agg_preagg_cell_month;
use crate::f2e_f2agg_ffi::preagg_elem_month::CSiftPreaggCubeDesc;
use crate::f2e_f2agg_ffi::preagg_scope::CSiftPreaggGroupHdr;
use crate::flip5_agg_exec::CSiftGranuleDict;
use crate::r3_f2_pc_ffi::pg_rs_call;

const TSRANGEOID: u32 = 3908;
const TSTZRANGEOID: u32 = 3910;
const DATERANGEOID: u32 = 3912;
const TEXT_EQ_OP: u32 = 98;
const F_JSONB_TYPEOF: u32 = 3210;
const F_LOWER_ANYRANGE: u32 = 3848;
const F_UPPER_ANYRANGE: u32 = 3849;
const F_RANGE_OVERLAPS: u32 = 3857;
const F_RANGE_CONTAINS_ELEM: u32 = 3858;
const F_RANGE_CONTAINS: u32 = 3859;
const F_RANGE_CONTAINED_BY: u32 = 3861;
const SIFT_COLW_R_CONTAINS: c_int = 16;
const SIFT_COLW_R_CONTAINED: c_int = 17;
const SIFT_COLW_R_OVERLAPS: c_int = 18;
const SIFT_COLW_R_ELEM: c_int = 24;
const SIFT_AGG_BQ_RELID: u32 = 1;
const SIFT_AGG_MAX_SETS: c_int = 4;
const SIFT_AGG_MAX_KEYS: c_int = 32;
const SIFT_AGG_JMEMBER_VATT: c_int = 31_744;
const SIFT_DYNP_I64_RANGE: c_int = 0;
const SIFT_DYNP_I64_EQ: c_int = 1;
const SIFT_DYNP_STR_EQ: c_int = 2;
const SSC_STR: u8 = 2;
const SIFT_PDIM_DATE_DAY: u8 = 12;
const RELKIND_RELATION: i8 = b'r' as i8;
const RELKIND_INDEX: i8 = b'i' as i8;

unsafe extern "C" {
    fn pfree(ptr: *mut c_void);
    fn sift_f2_agg_strip_relabel_node(e: *const c_void) -> *const c_void;
    fn sift_agg_json_text_unambiguous(s: *const c_char) -> bool;
    fn sift_agg_pgexpr_exec(e: *const c_void) -> bool;
}

pub use super::migrated_map_dpred::*;
pub use super::migrated_zones_dyn::*;
/* ---- 1. agg/range_qual.c ---- */

#[inline]
unsafe fn col_def_is_range_shape(d: &CColDef) -> bool {
    d.lane == 0
        && d.r#type == sift_abi::col::SIFT_COLT_VARLENA
        && (d.flags & 0x0004) != 0
        && (d.flags & 0x0010) == 0
}

#[inline]
unsafe fn col_def_is_wide(d: &CColDef) -> bool {
    use sift_abi::col::*;
    d.lanes > 0
        || d.lane > 0
        || matches!(
            d.r#type,
            SIFT_COLT_MONEY
                | SIFT_COLT_INTERVAL
                | SIFT_COLT_TIME
                | SIFT_COLT_ENUM
                | SIFT_COLT_VARLENA
                | SIFT_COLT_MACADDR
                | SIFT_COLT_MACADDR8
                | SIFT_COLT_TIMETZ
        )
        || (d.store == SIFT_COLS_STR && matches!(d.r#type, SIFT_COLT_BYTEA | SIFT_COLT_UUID))
}

unsafe fn f2as_range_col(
    in_p: *const c_void,
    schema: *const CSiftColSchema,
    first: *const c_int,
    n: *const c_void,
    err: *mut SiftErrBuf,
) -> *const CColDef {
    let mut nr = SiftF2AsPgReq::sub(0).p(0, n.cast_mut());
    if unsafe { f2_ext_err(6, &mut nr, err) } != SiftStatus::Ok || nr.i32s[1] != 3 {
        return ptr::null();
    }
    if nr.u32s[0] != SIFT_AGG_BQ_RELID
        || nr.u32s[1] != 0
        || !matches!(nr.u32s[2], DATERANGEOID | TSRANGEOID | TSTZRANGEOID)
    {
        return ptr::null();
    }
    let is_table: bool = unsafe { rd_off(in_p, 4) };
    let nkeys: c_int = unsafe { rd_off(in_p, 8) };
    for a in 0..nkeys.max(0) as usize {
        let ka: i32 = if is_table {
            (a + 1) as i32
        } else {
            i32::from(unsafe { rd_off::<i16>(in_p, 12 + a * 2) })
        };
        let fa = unsafe { *first.add(a + 1) };
        if ka == nr.i32s[2] && fa >= 0 {
            let d = unsafe { (*schema).cols.add(fa as usize) };
            return if is_table || unsafe { col_def_is_range_shape(&*d) } {
                d
            } else {
                ptr::null()
            };
        }
    }
    ptr::null()
}

pub unsafe fn sift_r3_pg_agg_range_test(
    in_p: *const c_void,
    schema: *const c_void,
    first: *const c_int,
    q: *const c_void,
    out: *mut c_void,
    err: *mut SiftErrBuf,
) -> bool {
    let mut qr = SiftF2AsPgReq::sub(0).p(0, q.cast_mut());
    if unsafe { f2_ext_err(6, &mut qr, err) } != SiftStatus::Ok {
        return false;
    }
    if qr.i32s[1] == 1 {
        let args = qr.p[1];
        if unsafe { sift_r3_pg_list_len(args) } != 2 {
            return false;
        }
        let mut opno = qr.u32s[0];
        let mut arg = unsafe { sift_r3_pg_list_nth(args, 0) };
        let mut c = unsafe { sift_r3_pg_list_nth(args, 1) };
        let mut ar = SiftF2AsPgReq::sub(0).p(0, arg);
        if unsafe { f2_ext_err(6, &mut ar, err) } != SiftStatus::Ok {
            return false;
        }
        if ar.i32s[1] == 4 {
            let tmp = arg;
            arg = c;
            c = tmp;
            let mut cr = SiftF2AsPgReq::sub(0).i(1, 2).u(0, opno);
            let _ = unsafe { f2_ext_err(5, &mut cr, err) };
            opno = cr.u32s[1];
        }
        if opno == 0 {
            return false;
        }
        let mut cr = SiftF2AsPgReq::sub(0).p(0, c);
        if unsafe { f2_ext_err(6, &mut cr, err) } != SiftStatus::Ok || cr.i32s[1] != 4 || cr.b[0] {
            return false;
        }
        ar.p[0] = arg;
        if unsafe { f2_ext_err(6, &mut ar, err) } != SiftStatus::Ok {
            return false;
        }
        let is_table: bool = unsafe { rd_off(in_p, 4) };
        if ar.i32s[1] == 2 {
            if (ar.u32s[0] != F_LOWER_ANYRANGE && ar.u32s[0] != F_UPPER_ANYRANGE)
                || ar.u32s[1] != cr.u32s[0]
            {
                return false;
            }
            let farg0 = unsafe { sift_r3_pg_list_nth(ar.p[1], 0) };
            let d = unsafe { f2as_range_col(in_p, schema.cast(), first, farg0, err) };
            if d.is_null() {
                return false;
            }
            let upper = ar.u32s[0] == F_UPPER_ANYRANGE;
            let mut tcr = SiftF2AsPgReq::sub(4).u(0, cr.u32s[0]);
            let _ = unsafe { f2_ext_err(5, &mut tcr, err) };
            let sr_st = unsafe { f2_op_strat(opno, tcr.u32s[1], err) };
            let mut sr = SiftF2AsPgReq::default();
            sr.i32s[1] = sr_st;
            let v = if cr.u32s[0] == DATEOID {
                i64::from(cr.u64s[0] as i32)
            } else {
                cr.u64s[0] as i64
            };
            let (mut lv, mut hv, mut ls, mut hs) = (0i64, 0i64, false, false);
            if !unsafe {
                sift_r3_rs_range_bound_limits(
                    v, upper, sr.i32s[1], &mut lv, &mut hv, &mut ls, &mut hs,
                )
            } {
                return false;
            }
            let values = unsafe { f2_palloc_in(ptr::null_mut(), 96, true, err) }.cast::<u8>();
            let p = unsafe { f2_palloc_in(ptr::null_mut(), 64, true, err) }.cast::<u8>();
            if super::err_failed(err) {
                return false;
            }
            let lane = i32::from(unsafe { (*d).id }) + if upper { 2 } else { 1 };
            let mut etr = SiftF2AsPgReq::sub(0).i(1, 1).p(0, farg0);
            let _ = unsafe { f2_ext_err(5, &mut etr, err) };
            unsafe {
                wr_off(values.cast(), 0, lv);
                wr_off(values.add(48).cast(), 0, hv);
                wr_off(p.cast(), 0, lane);
                wr_off(p.cast(), 4, if ls { SIFT_COLOP_GT } else { SIFT_COLOP_GE });
                wr_off(p.cast(), 8, 1 as c_int);
                wr_off(p.cast(), 16, values);
                wr_off(p.add(32).cast(), 0, lane);
                wr_off(
                    p.add(32).cast(),
                    4,
                    if hs { SIFT_COLOP_LT } else { SIFT_COLOP_LE },
                );
                wr_off(p.add(32).cast(), 8, 1 as c_int);
                wr_off(p.add(32).cast(), 16, values.add(48));
                ptr::write_bytes(out.cast::<u8>(), 0, 104);
                wr_off(out, 0, p);
                wr_off(out, 8, 2 as c_int);
                wr_off(out, 32, if is_table { i32::from((*d).id) + 1 } else { 0 });
                wr_off(out, 36, etr.u32s[1]);
            }
            return true;
        }
        let d = unsafe { f2as_range_col(in_p, schema.cast(), first, arg, err) };
        if d.is_null() {
            return false;
        }
        let mut fnr = SiftF2AsPgReq::sub(0).i(1, 4).u(0, opno);
        let _ = unsafe { f2_ext_err(5, &mut fnr, err) };
        let kind = match fnr.u32s[1] {
            F_RANGE_OVERLAPS => SIFT_COLW_R_OVERLAPS,
            F_RANGE_CONTAINS_ELEM => SIFT_COLW_R_ELEM,
            F_RANGE_CONTAINS => SIFT_COLW_R_CONTAINS,
            F_RANGE_CONTAINED_BY => SIFT_COLW_R_CONTAINED,
            _ => 0,
        };
        if kind != 0 {
            let mut etr = SiftF2AsPgReq::sub(0).i(1, 1).p(0, arg);
            let _ = unsafe { f2_ext_err(5, &mut etr, err) };
            let mut str_r = SiftF2AsPgReq::sub(0)
                .p(0, d.cast_mut().cast())
                .u(0, etr.u32s[1])
                .i(1, kind)
                .u64v(0, cr.u64s[0]);
            if unsafe { f2_ext_err(8, &mut str_r, err) } == SiftStatus::Ok
                && str_r.i32s[2] == 1
                && str_r.i32s[3] > 0
            {
                unsafe {
                    ptr::write_bytes(out.cast::<u8>(), 0, 104);
                    wr_off(out, 0, str_r.p[1]);
                    wr_off(out, 8, str_r.i32s[3]);
                    wr_off(out, 32, if is_table { i32::from((*d).id) + 1 } else { 0 });
                    wr_off(out, 36, etr.u32s[1]);
                }
                return true;
            }
        }
        return false;
    }
    if qr.i32s[1] == 5 || qr.i32s[1] == 6 {
        let any = qr.i32s[1] == 5;
        let args = qr.p[1];
        let nargs = unsafe { sift_r3_pg_list_len(args) };
        let kids =
            unsafe { f2_palloc_in(ptr::null_mut(), nargs.max(1) as usize * 104, false, err) };
        if super::err_failed(err) {
            return false;
        }
        let mut n = 0 as c_int;
        for i in 0..nargs {
            let a = unsafe { sift_r3_pg_list_nth(args, i) };
            if unsafe {
                sift_r3_pg_agg_range_test(
                    in_p,
                    schema,
                    first,
                    a,
                    ptr_off_mut(kids, n as usize * 104),
                    err,
                )
            } {
                n += 1;
            } else if any || super::err_failed(err) {
                return false;
            }
        }
        if n > 0 {
            unsafe {
                ptr::write_bytes(out.cast::<u8>(), 0, 104);
                wr_off(out, 12, any);
                wr_off(out, 24, kids);
                wr_off(out, 16, n);
            }
            return true;
        }
    }
    false
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_agg_range_test(
    in_p: *const c_void,
    schema: *const c_void,
    first: *const c_int,
    q: *const c_void,
    out: *mut c_void,
) -> bool {
    let mut r = false;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            r = sift_r3_pg_agg_range_test(in_p, schema, first, q, out, eb);
            super::err_status(eb)
        });
    }
    r
}

unsafe fn f2as_sample_admits(
    view: *const c_void,
    schema: *const CSiftColSchema,
    test: *const c_void,
    g: u32,
    err: *mut SiftErrBuf,
) -> bool {
    let npreds: c_int = unsafe { rd_off(test, 8) };
    let preds: *const u8 = unsafe { rd_off(test, 0) };
    for k in 0..npreds.max(0) as usize {
        let p = unsafe { preds.add(k * 32) };
        let col: c_int = unsafe { rd_off(p.cast(), 0) };
        let d = unsafe { (*schema).cols.add(col as usize) };
        let mut r = SiftF2AsPgReq::sub(1)
            .i(1, col)
            .i(2, col - i32::from(unsafe { (*d).lane }))
            .u(0, g)
            .p(0, view.cast_mut())
            .p(1, d.cast())
            .p(2, p.cast_mut().cast());
        if unsafe { f2_ext_err(8, &mut r, err) } != SiftStatus::Ok || r.b[0] {
            return false;
        }
    }
    let nkids: c_int = unsafe { rd_off(test, 16) };
    let kids: *const u8 = unsafe { rd_off(test, 24) };
    let any: bool = unsafe { rd_off(test, 12) };
    for k in 0..nkids.max(0) as usize {
        if unsafe { f2as_sample_admits(view, schema, kids.add(k * 104).cast(), g, err) } == any {
            return any;
        }
    }
    !any
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_agg_range_prune(indexoid: u32, quals: *const c_void) -> f64 {
    let mut share = 1.0f64;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            let Some((rel, r_rel)) = super::pg_req::f2_open_and_op3(indexoid, 4, eb) else {
                return super::err_status(eb);
            };
            let schema: *const CSiftColSchema = rd_off(r_rel, 8);
            let first: *const c_int = rd_off(r_rel, 704);
            let in_buf = f2_palloc_in(ptr::null_mut(), 10_632, true, eb);
            if super::err_failed(eb) {
                return super::err_status(eb);
            }
            let mut ir = SiftF2AsPgReq::sub(3).p(0, in_buf).p(1, rel);
            let _ = f2_ext_err(8, &mut ir, eb);
            let mut tests = [0u8; 4 * 104];
            let mut n = 0 as c_int;
            let nq = sift_r3_pg_list_len(quals);
            for i in 0..nq {
                if n >= SIFT_AGG_MAX_SETS {
                    break;
                }
                let q = sift_r3_pg_list_nth(quals, i);
                if sift_r3_pg_agg_range_test(
                    in_buf,
                    schema.cast(),
                    first,
                    q,
                    tests.as_mut_ptr().add(n as usize * 104).cast(),
                    eb,
                ) {
                    n += 1;
                }
            }
            if n > 0 && !super::err_failed(eb) {
                let mut cv = SiftF2AsPgReq::sub(2).u(0, indexoid).b(0, false);
                if f2_ext_err(8, &mut cv, eb) == SiftStatus::Ok && !cv.p[0].is_null() {
                    let ns: u32 = rd_off(cv.p[0], 36);
                    if ns > 0 {
                        let mut keep = 0u32;
                        for g in 0..ns {
                            let mut k = 0;
                            while k < n
                                && f2as_sample_admits(
                                    cv.p[0],
                                    schema,
                                    tests.as_ptr().add(k as usize * 104).cast(),
                                    g,
                                    eb,
                                )
                            {
                                k += 1;
                            }
                            if k == n {
                                keep += 1;
                            }
                        }
                        share = f64::from(keep.max(1)) / f64::from(ns);
                    }
                }
            }
            pfree(in_buf);
            f2_rel_close(0, rel, 1, eb)
        });
    }
    share
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_r3_pg_agg_time_bound_zones(
    spec: *const c_void,
    in_p: *const c_void,
    schema: *const c_void,
    first: *const c_int,
    params: *mut c_void,
    zones: *mut c_void,
    n_io: *mut c_int,
    err: *mut SiftErrBuf,
) {
    let vqual: *const c_void = unsafe { rd_off(spec, 6888) };
    let vqual_prune_n: c_int = unsafe { rd_off(spec, 6896) };
    let nq = unsafe { sift_r3_pg_list_len(vqual) };
    let is_table: bool = unsafe { rd_off(in_p, 4) };
    let nkeys: c_int = unsafe { rd_off(in_p, 8) };
    let mut safe_att = 0i16;
    let mut safe_type = 0u32;
    let mut safe_allow_inf = true;
    let mut safe_lo = 0i64;
    let mut safe_hi = 0i64;
    for i in 0..nq {
        if unsafe { *n_io } >= SIFT_AGG_MAX_SETS {
            break;
        }
        let mut tb = [0u8; 56];
        let mut tr = SiftF2AsPgReq::sub(4)
            .p(0, unsafe { sift_r3_pg_list_nth(vqual, i) })
            .p(1, params)
            .p(2, tb.as_mut_ptr().cast());
        if unsafe { f2_ext_err(8, &mut tr, err) } != SiftStatus::Ok {
            return;
        }
        if !tr.b[0] {
            if i >= vqual_prune_n {
                break;
            }
            continue;
        }
        let tb_p = tb.as_ptr().cast::<c_void>();
        let tb_att: i16 = unsafe { rd_off(tb_p, 0) };
        let tb_type: u32 = unsafe { rd_off(tb_p, 4) };
        let tb_mr: bool = unsafe { rd_off(tb_p, 34) };
        let tb_sai: bool = unsafe { rd_off(tb_p, 35) };
        let tb_slo: i64 = unsafe { rd_off(tb_p, 40) };
        let tb_shi: i64 = unsafe { rd_off(tb_p, 48) };
        if i >= vqual_prune_n {
            if !tb_mr {
                break;
            }
            if safe_att == 0 {
                safe_att = tb_att;
                safe_type = tb_type;
                safe_lo = tb_slo;
                safe_hi = tb_shi;
                safe_allow_inf = tb_sai;
            } else if safe_att != tb_att || safe_type != tb_type {
                break;
            } else {
                safe_lo = safe_lo.max(tb_slo);
                safe_hi = safe_hi.min(tb_shi);
                safe_allow_inf &= tb_sai;
            }
            if safe_lo > safe_hi {
                break;
            }
        }
        let mut att = 0 as c_int;
        if tb_att > 0 {
            if is_table {
                att = if i32::from(tb_att) <= nkeys {
                    i32::from(tb_att)
                } else {
                    0
                };
            } else {
                for k in 0..nkeys.max(0) as usize {
                    if unsafe { rd_off::<i16>(in_p, 12 + k * 2) } == tb_att {
                        att = (k + 1) as c_int;
                        break;
                    }
                }
            }
        }
        let mut leaf = -1;
        if att > 0 {
            let fa = unsafe { *first.add(att as usize) };
            if fa >= 0 && fa < unsafe { (*schema.cast::<CSiftColSchema>()).ncols } {
                let d = unsafe { &*(*schema.cast::<CSiftColSchema>()).cols.add(fa as usize) };
                if d.parent < 0
                    && d.lane == 0
                    && d.store == SIFT_COLS_INT
                    && !unsafe { col_def_is_wide(d) }
                    && (d.flags & SIFT_COLD_LOSSY) == 0
                {
                    leaf = fa;
                }
            }
        }
        if leaf < 0 {
            continue;
        }
        let mut zp = [0u8; 104];
        let zpp = zp.as_mut_ptr().cast::<c_void>();
        let tb_empty: bool = unsafe { rd_off(tb_p, 8) };
        let tb_has_lo: bool = unsafe { rd_off(tb_p, 9) };
        let tb_has_hi: bool = unsafe { rd_off(tb_p, 10) };
        if tb_empty {
            let p = unsafe { f2_palloc_in(ptr::null_mut(), 32, true, err) };
            if super::err_failed(err) {
                return;
            }
            unsafe {
                wr_off(p, 0, leaf);
                wr_off(p, 4, SIFT_COLOP_IN);
                wr_off(zpp, 0, p);
                wr_off(zpp, 8, 1 as c_int);
            }
        } else if tb_has_lo || tb_has_hi {
            let preds = unsafe { f2_palloc_in(ptr::null_mut(), 64, true, err) }.cast::<u8>();
            let vals = unsafe { f2_palloc_in(ptr::null_mut(), 96, true, err) }.cast::<u8>();
            if super::err_failed(err) {
                return;
            }
            let mut np = 0usize;
            if tb_has_lo {
                let lo: i64 = unsafe { rd_off(tb_p, 16) };
                unsafe {
                    wr_off(vals.add(np * 48).cast(), 0, lo);
                    wr_off(preds.add(np * 32).cast(), 0, leaf);
                    wr_off(preds.add(np * 32).cast(), 4, SIFT_COLOP_GE);
                    wr_off(preds.add(np * 32).cast(), 8, 1 as c_int);
                    wr_off(preds.add(np * 32).cast(), 16, vals.add(np * 48));
                }
                np += 1;
            }
            if tb_has_hi {
                let hi: i64 = unsafe { rd_off(tb_p, 24) };
                unsafe {
                    wr_off(vals.add(np * 48).cast(), 0, hi);
                    wr_off(preds.add(np * 32).cast(), 0, leaf);
                    wr_off(preds.add(np * 32).cast(), 4, SIFT_COLOP_LT);
                    wr_off(preds.add(np * 32).cast(), 8, 1 as c_int);
                    wr_off(preds.add(np * 32).cast(), 16, vals.add(np * 48));
                }
                np += 1;
            }
            unsafe {
                wr_off(zpp, 0, preds);
                wr_off(zpp, 8, np as c_int);
            }
        } else {
            continue;
        }
        if i >= vqual_prune_n || tb_mr {
            unsafe {
                wr_off(zpp, 72, true);
                wr_off(zpp, 80, leaf);
                wr_off(
                    zpp,
                    76,
                    if i >= vqual_prune_n {
                        safe_type
                    } else {
                        tb_type
                    },
                );
                wr_off(
                    zpp,
                    73,
                    if i >= vqual_prune_n {
                        safe_allow_inf
                    } else {
                        tb_sai
                    },
                );
                wr_off(zpp, 88, if i >= vqual_prune_n { safe_lo } else { tb_slo });
                wr_off(zpp, 96, if i >= vqual_prune_n { safe_hi } else { tb_shi });
            }
        }
        unsafe {
            let idx = *n_io as usize;
            ptr::copy_nonoverlapping(zp.as_ptr(), zones.cast::<u8>().add(idx * 104), 104);
            *n_io += 1;
        }
    }
}

#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_f2_agg_time_bound_zones(
    spec: *const c_void,
    in_p: *const c_void,
    schema: *const c_void,
    first: *const c_int,
    params: *mut c_void,
    zones: *mut c_void,
    n: *mut c_int,
) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_r3_pg_agg_time_bound_zones(spec, in_p, schema, first, params, zones, n, eb);
            super::err_status(eb)
        });
    }
}
