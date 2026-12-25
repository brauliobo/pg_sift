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

/* ---- 2. agg/zones_dyn.c ---- */

unsafe fn f2as_dyn_typeof_num(
    clause: *const c_void,
    jatt: i16,
    kout: *mut *const c_char,
    err: *mut SiftErrBuf,
) -> bool {
    if clause.is_null() {
        return false;
    }
    let mut cr = SiftF2AsPgReq::sub(0).p(0, clause.cast_mut());
    if unsafe { f2_ext_err(6, &mut cr, err) } != SiftStatus::Ok
        || cr.i32s[1] != 1
        || cr.u32s[0] != TEXT_EQ_OP
        || unsafe { sift_r3_pg_list_len(cr.p[1]) } != 2
    {
        return false;
    }
    let a0 = unsafe { sift_r3_pg_list_nth(cr.p[1], 0) };
    let a1 = unsafe { sift_r3_pg_list_nth(cr.p[1], 1) };
    let mut fn_n = unsafe { sift_f2_agg_strip_relabel_node(a0) };
    let mut other = a1;
    let (_, mut fr) = unsafe { f2_ext1(6, 0, fn_n.cast_mut(), err) };
    if fn_n.is_null() || fr.i32s[1] != 2 || fr.u32s[0] != F_JSONB_TYPEOF {
        fn_n = unsafe { sift_f2_agg_strip_relabel_node(other) };
        other = a0;
        fr.p[0] = fn_n.cast_mut();
        let _ = unsafe { f2_ext_err(6, &mut fr, err) };
        if fn_n.is_null() || fr.i32s[1] != 2 || fr.u32s[0] != F_JSONB_TYPEOF {
            return false;
        }
    }
    let c_n = unsafe { sift_f2_agg_strip_relabel_node(other) };
    if unsafe { sift_r3_pg_list_len(fr.p[1]) } != 1 || c_n.is_null() {
        return false;
    }
    let mut ccr = SiftF2AsPgReq::sub(0).p(0, c_n.cast_mut());
    if unsafe { f2_ext_err(6, &mut ccr, err) } != SiftStatus::Ok
        || ccr.i32s[1] != 4
        || ccr.b[0]
        || ccr.u32s[0] != TEXTOID
    {
        return false;
    }
    let mut dr = SiftF2AsPgReq::sub(8).u64v(0, ccr.u64s[0]);
    if unsafe { f2_ext_err(4, &mut dr, err) } != SiftStatus::Ok || dr.u32s[0] != 6 {
        return false;
    }
    if unsafe { core::slice::from_raw_parts(dr.p[0].cast::<u8>(), 6) } != b"number" {
        return false;
    }
    let mut jr = SiftF2AsPgReq::sub(6)
        .b(1, false)
        .p(0, unsafe { sift_r3_pg_list_nth(fr.p[1], 0) });
    if unsafe { f2_ext_err(8, &mut jr, err) } != SiftStatus::Ok || !jr.b[0] {
        return false;
    }
    let (_, vr) = unsafe { f2_ext1(6, 0, jr.p[1], err) };
    if vr.u32s[0] != SIFT_AGG_BQ_RELID || vr.u32s[1] != 0 {
        return false;
    }
    if jatt > 0 && vr.i32s[2] != i32::from(jatt) {
        return false;
    }
    unsafe { *kout = jr.p[2].cast() };
    true
}

unsafe fn f2as_dyn_host_att(
    host_rf: &SiftF2AsPgReq,
    doc: *const c_void,
    err: *mut SiftErrBuf,
) -> i16 {
    let mut vr = SiftF2AsPgReq::sub(0).p(0, doc.cast_mut());
    if unsafe { f2_ext_err(6, &mut vr, err) } != SiftStatus::Ok
        || vr.u32s[0] != SIFT_AGG_BQ_RELID
        || vr.u32s[1] != 0
        || vr.i32s[2] <= 0
    {
        return 0;
    }
    let td = host_rf.p[1];
    let (_, ar0) = unsafe { f2_attr_info(td, 0, err) };
    let natts = ar0.i32s[5];
    if host_rf.i32s[1] as i8 == RELKIND_INDEX {
        let indkeys = host_rf.p[5].cast::<i16>();
        for i in 0..natts.max(0) as usize {
            if i32::from(unsafe { *indkeys.add(i) }) == vr.i32s[2] {
                let (_, ar) = unsafe { f2_attr_info(td, i as c_int, err) };
                return if !ar.b[1] && ar.u32s[0] == JSONBOID {
                    (i + 1) as i16
                } else {
                    0
                };
            }
        }
        return 0;
    }
    if vr.i32s[2] > natts {
        return 0;
    }
    let (_, ar) = unsafe { f2_attr_info(td, vr.i32s[2] - 1, err) };
    if !ar.b[1] && ar.u32s[0] == JSONBOID {
        vr.i32s[2] as i16
    } else {
        0
    }
}

unsafe fn f2as_dyn_member_var(
    spec: *const c_void,
    td: *mut c_void,
    n: *const c_void,
    want_str: bool,
    aout: *mut i16,
    kout: *mut *const c_char,
    lout: *mut u32,
    err: *mut SiftErrBuf,
) -> bool {
    let e = unsafe { sift_f2_agg_strip_relabel_node(n) };
    if e.is_null() {
        return false;
    }
    let mut vr = SiftF2AsPgReq::sub(0).p(0, e.cast_mut());
    if unsafe { f2_ext_err(6, &mut vr, err) } != SiftStatus::Ok
        || vr.i32s[1] != 3
        || vr.u32s[0] != SIFT_AGG_BQ_RELID
        || vr.u32s[1] != 0
        || vr.i32s[2] < SIFT_AGG_JMEMBER_VATT
    {
        return false;
    }
    let mut mr = SiftF2AsPgReq::sub(7).i(1, vr.i32s[2]).p(0, spec.cast_mut());
    if unsafe { f2_ext_err(8, &mut mr, err) } != SiftStatus::Ok
        || unsafe { sift_r3_pg_list_len(mr.p[1]) } != 1
        || mr.i32s[2] <= 0
    {
        return false;
    }
    let (_, ar0) = unsafe { f2_attr_info(td, 0, err) };
    if mr.i32s[2] > ar0.i32s[5] {
        return false;
    }
    let (_, ar) = unsafe { f2_attr_info(td, mr.i32s[2] - 1, err) };
    if ar.b[1] || ar.u32s[0] != JSONBOID {
        return false;
    }
    let typid = mr.u32s[0];
    if want_str {
        if typid != TEXTOID || mr.b[0] {
            return false;
        }
    } else if !matches!(typid, INT8OID | INT4OID | INT2OID) {
        return false;
    }
    let mut sv = SiftF2AsPgReq::sub(6).p(0, unsafe { sift_r3_pg_list_nth(mr.p[1], 0) });
    let _ = unsafe { f2_ext_err(6, &mut sv, err) };
    unsafe {
        *aout = mr.i32s[2] as i16;
        *kout = sv.p[1].cast();
        if !lout.is_null() {
            *lout = typid;
        }
    }
    true
}

#[allow(clippy::too_many_arguments)]
unsafe fn f2as_dyn_extract_int(
    spec: *const c_void,
    host_rf: &SiftF2AsPgReq,
    n: *const c_void,
    aout: *mut i16,
    kout: *mut *const c_char,
    lout: *mut u32,
    cg: *mut bool,
    err: *mut SiftErrBuf,
) -> bool {
    let mut e = unsafe { sift_f2_agg_strip_relabel_node(n) };
    let mut gk: *const c_char = ptr::null();
    let mut cw_expr: *mut c_void = ptr::null_mut();
    unsafe { *cg = false };
    if !e.is_null() {
        let mut er = SiftF2AsPgReq::sub(0).p(0, e.cast_mut());
        if unsafe { f2_ext_err(6, &mut er, err) } == SiftStatus::Ok && er.i32s[1] == 9 {
            if !er.p[1].is_null() || unsafe { sift_r3_pg_list_len(er.p[2]) } != 1 {
                return false;
            }
            if !er.p[3].is_null() {
                let (_, dr) = unsafe { f2_ext1(6, 0, er.p[3], err) };
                if dr.i32s[1] != 4 || !dr.b[0] {
                    return false;
                }
            }
            cw_expr = er.p[4];
            if !unsafe { f2as_dyn_typeof_num(cw_expr, 0, &mut gk, err) } {
                return false;
            }
            unsafe { *cg = true };
            e = unsafe { sift_f2_agg_strip_relabel_node(er.p[5]) };
        }
    }
    if e.is_null() {
        return false;
    }
    if unsafe { f2as_dyn_member_var(spec, host_rf.p[1], e, false, aout, kout, lout, err) } {
        return gk.is_null()
            || unsafe { CStr::from_ptr(gk).to_bytes() == CStr::from_ptr(*kout).to_bytes() };
    }
    let mut er = SiftF2AsPgReq::sub(0).p(0, e.cast_mut());
    if unsafe { f2_ext_err(6, &mut er, err) } != SiftStatus::Ok {
        return false;
    }
    let (typid, doc, key): (u32, *mut c_void, *const c_char) = if er.i32s[1] == 10 {
        if !matches!(er.u32s[0], INT8OID | INT4OID | INT2OID) {
            return false;
        }
        let mut jr = SiftF2AsPgReq::sub(6).b(1, true).p(0, er.p[1]);
        if unsafe { f2_ext_err(8, &mut jr, err) } != SiftStatus::Ok || !jr.b[0] {
            return false;
        }
        (er.u32s[0], jr.p[1], jr.p[2].cast())
    } else if er.i32s[1] == 2 {
        if unsafe { sift_r3_pg_list_len(er.p[1]) } != 1
            || !matches!(er.u32s[1], INT8OID | INT4OID | INT2OID)
        {
            return false;
        }
        let mut jr = SiftF2AsPgReq::sub(6)
            .b(1, false)
            .p(0, unsafe { sift_r3_pg_list_nth(er.p[1], 0) });
        if unsafe { f2_ext_err(8, &mut jr, err) } != SiftStatus::Ok || !jr.b[0] {
            return false;
        }
        (er.u32s[1], jr.p[1], jr.p[2].cast())
    } else {
        return false;
    };
    let hatt = unsafe { f2as_dyn_host_att(host_rf, doc, err) };
    if hatt == 0 {
        return false;
    }
    if !gk.is_null() {
        let (_, vr) = unsafe { f2_ext1(6, 0, doc, err) };
        let mut gk2 = ptr::null();
        if !unsafe { f2as_dyn_typeof_num(cw_expr, vr.i32s[2] as i16, &mut gk2, err) }
            || unsafe { CStr::from_ptr(gk2).to_bytes() != CStr::from_ptr(key).to_bytes() }
        {
            return false;
        }
    }
    unsafe {
        *aout = hatt;
        *kout = key;
        *lout = typid;
    }
    true
}

unsafe fn dyn_member_side(
    spec: *const c_void,
    td: *mut c_void,
    hrf: &SiftF2AsPgReq,
    node: *mut c_void,
    attno: &mut i16,
    key: &mut *const c_char,
    err: *mut SiftErrBuf,
) -> bool {
    if unsafe { f2as_dyn_member_var(spec, td, node, true, attno, key, ptr::null_mut(), err) } {
        return true;
    }
    let mut jr = SiftF2AsPgReq::sub(6).b(1, true).p(0, node);
    if unsafe { f2_ext_err(8, &mut jr, err) } == SiftStatus::Ok && jr.b[0] {
        *attno = unsafe { f2as_dyn_host_att(hrf, jr.p[1], err) };
        *key = jr.p[2].cast();
        return *attno != 0;
    }
    false
}

pub unsafe fn sift_f2as_pg_agg_dyn_preds(
    spec: *const c_void,
    host: *mut c_void,
    n_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> *const c_void {
    unsafe { *n_out = 0 };
    let vqual: *const c_void = unsafe { rd_off(spec, 6888) };
    if vqual.is_null() || host.is_null() {
        return ptr::null();
    }
    let mut hrf = SiftF2AsPgReq::sub(3).p(0, host);
    if unsafe { f2_op_err(2, &mut hrf, err) } != SiftStatus::Ok {
        return ptr::null();
    }
    let rk = hrf.i32s[1] as i8;
    if rk != RELKIND_RELATION && rk != RELKIND_INDEX {
        return ptr::null();
    }
    let td = hrf.p[1];
    let (_, ar0) = unsafe { f2_attr_info(td, 0, err) };
    let natts = ar0.i32s[5];
    let mut has_jb = false;
    for a in 0..natts.max(0) {
        let (_, ar) = unsafe { f2_attr_info(td, a, err) };
        if !ar.b[1] && ar.u32s[0] == JSONBOID {
            has_jb = true;
            break;
        }
    }
    if !has_jb {
        return ptr::null();
    }
    let nq = unsafe { sift_r3_pg_list_len(vqual) };
    let prune_n: c_int = unsafe { rd_off(spec, 6896) };
    let out =
        unsafe { f2_palloc_in(ptr::null_mut(), nq.max(1) as usize * 56, false, err) }.cast::<u8>();
    if super::err_failed(err) {
        return ptr::null();
    }
    let mut nout = 0 as c_int;
    for idx in 0..nq {
        if idx > prune_n {
            break;
        }
        let cl = unsafe { sift_r3_pg_list_nth(vqual, idx) };
        let mut or = SiftF2AsPgReq::sub(0).p(0, cl);
        if unsafe { f2_ext_err(6, &mut or, err) } != SiftStatus::Ok
            || or.i32s[1] != 1
            || unsafe { sift_r3_pg_list_len(or.p[1]) } != 2
        {
            continue;
        }
        let mut opno = or.u32s[0];
        let collid = or.u32s[1];
        let lhs = unsafe { sift_r3_pg_list_nth(or.p[1], 0) };
        let mut rhs = unsafe { sift_r3_pg_list_nth(or.p[1], 1) };
        let mut attno = 0i16;
        let mut key: *const c_char = ptr::null();
        let mut ltype = 0u32;
        let mut cg = false;
        if idx < prune_n && opno == TEXT_EQ_OP {
            let mut tbr = SiftF2AsPgReq::sub(7).b(1, true).u(0, collid);
            let _ = unsafe { f2_ext_err(5, &mut tbr, err) };
            if tbr.b[0] {
                let mut cnode = rhs;
                let mut m =
                    unsafe { dyn_member_side(spec, td, &hrf, lhs, &mut attno, &mut key, err) };
                if !m {
                    cnode = lhs;
                    m = unsafe { dyn_member_side(spec, td, &hrf, rhs, &mut attno, &mut key, err) };
                }
                if m {
                    let mut etr = SiftF2AsPgReq::sub(0).i(1, 1).p(0, cnode);
                    let _ = unsafe { f2_ext_err(5, &mut etr, err) };
                    let mut ev = SiftF2AsPgReq::sub(5).p(0, spec.cast_mut()).p(1, cnode);
                    if etr.u32s[1] == TEXTOID
                        && unsafe { f2_ext_err(8, &mut ev, err) } == SiftStatus::Ok
                        && ev.b[0]
                        && !ev.b[1]
                    {
                        let mut dr = SiftF2AsPgReq::sub(8).u64v(0, ev.u64s[0]);
                        if unsafe { f2_ext_err(4, &mut dr, err) } != SiftStatus::Ok {
                            return ptr::null();
                        }
                        let sl = dr.u32s[0];
                        let cp =
                            unsafe { f2_palloc_in(ptr::null_mut(), sl as usize + 1, false, err) }
                                .cast::<u8>();
                        let kdup_p =
                            unsafe { f2_pstrdup(ptr::null_mut(), key.cast_mut().cast(), err) };
                        let mut kdup = SiftF2AsPgReq::default();
                        kdup.p[1] = kdup_p;
                        if super::err_failed(err) {
                            return ptr::null();
                        }
                        unsafe {
                            if sl > 0 {
                                ptr::copy_nonoverlapping(dr.p[0].cast::<u8>(), cp, sl as usize);
                            }
                            *cp.add(sl as usize) = 0;
                            let dst = out.add(nout as usize * 56);
                            ptr::write_bytes(dst, 0, 56);
                            wr_off(dst.cast(), 0, attno);
                            wr_off(dst.cast(), 8, kdup.p[1]);
                            wr_off(dst.cast(), 16, CStr::from_ptr(key).to_bytes().len() as u32);
                            wr_off(dst.cast(), 20, SIFT_DYNP_STR_EQ);
                            wr_off(dst.cast(), 40, cp);
                            wr_off(dst.cast(), 48, sl);
                            wr_off(dst.cast(), 53, sift_agg_json_text_unambiguous(cp.cast()));
                        }
                        nout += 1;
                        continue;
                    }
                }
            }
        }
        if !unsafe {
            f2as_dyn_extract_int(
                spec, &hrf, lhs, &mut attno, &mut key, &mut ltype, &mut cg, err,
            )
        } {
            let cm_oid = unsafe { f2_type_oid(2, opno, ptr::null_mut(), err) };
            let mut cm = SiftF2AsPgReq::default();
            cm.u32s[1] = cm_oid;
            opno = cm.u32s[1];
            if opno == 0
                || !unsafe {
                    f2as_dyn_extract_int(
                        spec, &hrf, rhs, &mut attno, &mut key, &mut ltype, &mut cg, err,
                    )
                }
            {
                continue;
            }
            rhs = lhs;
        }
        let mut etr = SiftF2AsPgReq::sub(0).i(1, 1).p(0, rhs);
        let _ = unsafe { f2_ext_err(5, &mut etr, err) };
        let rt = etr.u32s[1];
        let mut ipr = SiftF2AsPgReq::sub(7).b(1, false).u(0, ltype).u(1, rt);
        let _ = unsafe { f2_ext_err(5, &mut ipr, err) };
        let mut ev = SiftF2AsPgReq::sub(5).p(0, spec.cast_mut()).p(1, rhs);
        if ipr.b[0]
            && unsafe { f2_ext_err(8, &mut ev, err) } == SiftStatus::Ok
            && ev.b[0]
            && !ev.b[1]
        {
            let mut ocr = SiftF2AsPgReq::sub(0).i(1, 7).u(0, ltype);
            let _ = unsafe { f2_ext_err(5, &mut ocr, err) };
            ocr.i32s[1] = 5; // get_opclass_family
            ocr.u32s[0] = ocr.u32s[1];
            let _ = unsafe { f2_ext_err(5, &mut ocr, err) };
            let sr_st = unsafe { f2_op_strat(opno, ocr.u32s[1], err) };
            let mut sr = SiftF2AsPgReq::default();
            sr.i32s[1] = sr_st;
            let v = match rt {
                INT2OID => i64::from(ev.u64s[0] as i16),
                INT4OID => i64::from(ev.u64s[0] as i32),
                _ => ev.u64s[0] as i64,
            };
            let (mut is_eq, mut lo, mut hi) = (false, 0i64, 0i64);
            if !unsafe { sift_r3_rs_dyn_int_range(sr.i32s[1], v, &mut is_eq, &mut lo, &mut hi) } {
                continue;
            }
            let mut guarded = cg;
            if !guarded {
                for j in 0..nq {
                    let gc = unsafe { sift_r3_pg_list_nth(vqual, j) };
                    let mut gk = ptr::null();
                    if unsafe { f2as_dyn_typeof_num(gc, attno, &mut gk, err) }
                        && unsafe {
                            CStr::from_ptr(gk).to_bytes() == CStr::from_ptr(key).to_bytes()
                        }
                    {
                        guarded = true;
                        break;
                    }
                }
            }
            let kdup_p = unsafe { f2_pstrdup(ptr::null_mut(), key.cast_mut().cast(), err) };
            let mut kdup = SiftF2AsPgReq::default();
            kdup.p[1] = kdup_p;
            if super::err_failed(err) {
                return ptr::null();
            }
            unsafe {
                let dst = out.add(nout as usize * 56);
                ptr::write_bytes(dst, 0, 56);
                wr_off(dst.cast(), 0, attno);
                wr_off(dst.cast(), 8, kdup.p[1]);
                wr_off(dst.cast(), 16, CStr::from_ptr(key).to_bytes().len() as u32);
                wr_off(dst.cast(), 52, guarded);
                wr_off(
                    dst.cast(),
                    20,
                    if is_eq {
                        SIFT_DYNP_I64_EQ
                    } else {
                        SIFT_DYNP_I64_RANGE
                    },
                );
                wr_off(dst.cast(), 24, lo);
                wr_off(dst.cast(), 32, hi);
            }
            nout += 1;
        }
    }
    unsafe { *n_out = nout };
    if nout > 0 { out.cast() } else { ptr::null() }
}
