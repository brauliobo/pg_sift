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
const SSC_STR: u32 = 2;
const SIFT_PDIM_DATE_DAY: u8 = 12;
const RELKIND_RELATION: i8 = b'r' as i8;
const RELKIND_INDEX: i8 = b'i' as i8;

unsafe extern "C" {
    fn pfree(ptr: *mut c_void);
    fn sift_f2_agg_strip_relabel_node(e: *const c_void) -> *const c_void;
    fn sift_agg_json_text_unambiguous(s: *const c_char) -> bool;
    fn sift_agg_pgexpr_exec(e: *const c_void) -> bool;
}

/* ---- 3. map_preagg_dim_cell / preagg_source_pred / preagg_pred_dpred ---- */

unsafe fn f2as_gather_pay(
    dim: *const c_void,
    dr: u32,
    used: u32,
    vec_base: *const u8,
    valid_base: *const *mut u64,
    n: u32,
    err: *mut SiftErrBuf,
) {
    let mut mask = used;
    while mask != 0 {
        let p = mask.trailing_zeros() as usize;
        mask &= mask - 1;
        let vp = unsafe { vec_base.add(p * 64).cast::<c_void>() };
        let vtype: c_int = unsafe { rd_off(vp, 28) };
        let vdata: *mut u8 = unsafe { rd_off(vp, 0) };
        let mut nn = [0u64; 32];
        let mut gr = SiftF2AsPgReq::sub(11)
            .i(2, p as c_int)
            .u(0, dr)
            .p(0, dim.cast_mut())
            .p(2, nn.as_mut_ptr().cast());
        if vtype as u32 == SVEC_STRVIEW {
            let mut sv = [0u8; 16];
            gr.i32s[1] = 0;
            gr.p[1] = sv.as_mut_ptr().cast();
            if unsafe { f2_ext_err(8, &mut gr, err) } != SiftStatus::Ok {
                return;
            }
            unsafe { ptr::copy_nonoverlapping(sv.as_ptr(), vdata.add(n as usize * 16), 16) };
        } else {
            let pcls: u32 = unsafe { rd_off(dim, 56 + p * 4) };
            let mut val = 0u64;
            gr.i32s[1] = if vtype as u32 == SVEC_DATUM && pcls == SSC_STR {
                1
            } else {
                2
            };
            gr.p[1] = (&raw mut val).cast();
            if unsafe { f2_ext_err(8, &mut gr, err) } != SiftStatus::Ok {
                return;
            }
            unsafe { wr_off(vdata.add(n as usize * 8).cast(), 0, val) };
        }
        if (nn[0] & 1) != 0 {
            unsafe {
                let vw = *valid_base.add(p);
                *vw.add((n >> 6) as usize) |= 1u64 << (n & 63);
            }
        }
    }
}

pub unsafe fn sift_f2as_pg_map_dim_cell(
    m: *mut c_void,
    grp: *const c_void,
    n: u32,
    err: *mut SiftErrBuf,
) {
    let dc = unsafe { ptr_off_mut(m, 15_296) };
    let pb = unsafe { ptr_off_mut(m, 12_464) };
    let u: *mut c_void = unsafe { rd_off(m, 0) };
    let em = unsafe { ptr_off_mut(u, 43_064) };
    let em_out: *const *mut c_void = unsafe { rd_off(em, 144) };
    let em_out_data: *const *mut c_void = unsafe { rd_off(em, 168) };
    let em_out_valid: *const *mut u64 = unsafe { rd_off(em, 152) };
    let pp: *const u8 = unsafe { rd_off(pb, 8) };
    let cube: c_int = unsafe { rd_off(pb, 48) };
    let cd = unsafe {
        pp.add(40 + cube as usize * 152)
            .cast::<CSiftPreaggCubeDesc>()
    };
    let nattr: c_int = unsafe { rd_off(dc, 2956) };
    let nword = (n >> 6) as usize;
    let nbit = 1u64 << (n & 63);
    for i in 0..nattr.max(0) as usize {
        let req_idx: c_int = unsafe { rd_off(dc, 2960 + i * 8) };
        let slot = unsafe { rd_off::<c_int>(dc, 2960 + i * 8 + 4) } as usize;
        let d: c_int = unsafe { rd_off(pb, 736 + req_idx as usize * 12) };
        let is_month: bool = unsafe { rd_off(pb, 736 + req_idx as usize * 12 + 8) };
        if d >= 0 {
            let grp_h = grp.cast::<CSiftPreaggGroupHdr>();
            if ((unsafe { (*grp_h).dim_null_mask } >> d) & 1) != 0 {
                continue;
            }
            let mut dr = SiftF2AsPgReq::sub(22)
                .u(0, n)
                .p(0, unsafe { *em_out.add(slot) });
            if is_month {
                let mon = unsafe { sift_agg_preagg_cell_month(cd, grp_h, d) };
                dr.i64s[0] = i64::from(month_first_day(mon));
            } else {
                dr.p[1] = unsafe {
                    ptr_off_mut(
                        pb,
                        1584 + d as usize
                            * core::mem::size_of::<crate::f2e_f2agg_ffi::preagg_scope::CSiftKeyDict>(
                            ),
                    )
                };
                dr.i64s[0] = if unsafe { (*cd).dim_kind[d as usize] } == SIFT_PDIM_DATE_DAY {
                    i64::from(unsafe { cell_day(&*cd, &*grp_h, d as usize) })
                } else {
                    unsafe { (*grp_h).keys[d as usize] }
                };
            }
            if unsafe { f2_op_err(11, &mut dr, err) } != SiftStatus::Ok {
                return;
            }
            unsafe { *(*em_out_valid.add(slot)).add(nword) |= nbit };
        } else if !unsafe { rd_off::<bool>(m, 121_256 + req_idx as usize) } {
            let cv: i64 = unsafe { rd_off(m, 121_328 + req_idx as usize * 8) };
            unsafe {
                let od = (*em_out_data.add(slot)).cast::<i64>();
                *od.add(n as usize) = cv;
                *(*em_out_valid.add(slot)).add(nword) |= nbit;
            }
        }
    }
    let mshifted: bool = unsafe { rd_off(dc, 3480) };
    if mshifted {
        let mut mr = SiftF2AsPgReq::sub(13)
            .p(0, m)
            .p(1, cd.cast_mut().cast())
            .p(2, grp.cast_mut().cast())
            .b(1, true);
        if unsafe { f2_op_err(12, &mut mr, err) } != SiftStatus::Ok {
            return;
        }
        if mr.b[0] {
            let d0 = mr.i32s[1];
            let in_jexpr: bool = unsafe { rd_off(dc, 3481) };
            if in_jexpr {
                let iv_pay: c_int = unsafe { rd_off(dc, 3500) };
                let mut iv = [0u8; 16];
                let ivn = if iv_pay >= 0 {
                    let upipe: *const c_void = unsafe { rd_off(u, 384) };
                    let rdim: c_int = unsafe { rd_off(m, 288) };
                    let mut ir = SiftF2AsPgReq::sub(14)
                        .i(1, iv_pay)
                        .u(0, unsafe { rd_off(m, 596) })
                        .p(0, unsafe { rd_off(upipe, 56 + rdim as usize * 8) })
                        .p(1, iv.as_mut_ptr().cast());
                    if unsafe { f2_op_err(12, &mut ir, err) } != SiftStatus::Ok {
                        return;
                    }
                    !ir.b[0]
                } else {
                    unsafe {
                        ptr::copy_nonoverlapping(dc.cast::<u8>().add(3504), iv.as_mut_ptr(), 16)
                    };
                    false
                };
                if !ivn {
                    let mut sr = SiftF2AsPgReq::sub(15).i(1, d0).p(0, iv.as_mut_ptr().cast());
                    if unsafe { f2_op_err(12, &mut sr, err) } != SiftStatus::Ok {
                        return;
                    }
                    if !sr.b[0] {
                        let mut er = SiftF2AsPgReq::sub(2);
                        er.p[0] = c"sift: map preagg shifted date overflowed verified range"
                            .as_ptr()
                            .cast_mut()
                            .cast();
                        let _ = unsafe { f2_ext_err(10, &mut er, err) };
                        return;
                    }
                    let sdata: *mut i64 = unsafe { rd_off(dc, 3520) };
                    let svalid: *mut u64 = unsafe { rd_off(dc, 3528) };
                    unsafe {
                        *sdata.add(n as usize) = i64::from(sr.i32s[2]);
                        *svalid.add(nword) |= nbit;
                    }
                }
            } else {
                let dslot = unsafe { rd_off::<c_int>(dc, 3496) } as usize;
                unsafe {
                    let od = (*em_out_data.add(dslot)).cast::<i64>();
                    *od.add(n as usize) = i64::from(d0);
                    *(*em_out_valid.add(dslot)).add(nword) |= nbit;
                }
            }
        }
    }
    let upipe: *const c_void = unsafe { rd_off(u, 384) };
    let ldim: c_int = unsafe { rd_off(dc, 0) };
    let lused: u32 = unsafe { rd_off(dc, 96) };
    if ldim >= 0 && lused != 0 {
        let dim: *const c_void = unsafe { rd_off(upipe, 56 + ldim as usize * 8) };
        let lrow: u32 = unsafe { rd_off(dc, 92) };
        unsafe {
            f2as_gather_pay(
                dim,
                lrow,
                lused,
                dc.cast::<u8>().add(104),
                dc.cast::<u8>().add(1128).cast(),
                n,
                err,
            );
        }
    }
    let kdim: c_int = unsafe { rd_off(dc, 1256) };
    let kused: u32 = unsafe { rd_off(dc, 1276) };
    let krow: u32 = unsafe { rd_off(dc, 1272) };
    if kdim >= 0 && kused != 0 && krow != 0 && !super::err_failed(err) {
        let dim: *const c_void = unsafe { rd_off(upipe, 56 + kdim as usize * 8) };
        unsafe {
            f2as_gather_pay(
                dim,
                krow,
                kused,
                dc.cast::<u8>().add(1280),
                dc.cast::<u8>().add(2304).cast(),
                n,
                err,
            );
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_r3_pg_map_dim_open_pgexpr(
    spec: *const c_void,
    e: *mut c_void,
    vars: *mut c_void,
    nin: c_int,
    pin: *const c_void,
    cache_slot: *mut *mut *mut c_void,
    ncache: c_int,
    idx: c_int,
    owned_out: *mut bool,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    let exec: *const c_void = unsafe { rd_off(spec, 26_544) };
    let ps: *mut c_void = if !exec.is_null() {
        unsafe { rd_off(exec, 0) }
    } else {
        ptr::null_mut()
    };
    let mut etr = SiftF2AsPgReq::sub(0).i(1, 1).p(0, e);
    let _ = unsafe { f2_ext_err(5, &mut etr, err) };
    let btr_oid = unsafe { f2_type_oid(0, etr.u32s[1], ptr::null_mut(), err) };
    let mut btr = SiftF2AsPgReq::default();
    btr.u32s[1] = btr_oid;
    if !unsafe { sift_agg_pgexpr_exec(e) } {
        let mut or = SiftF2AsPgReq::sub(17)
            .i(1, 0)
            .i(2, nin)
            .p(0, unsafe { f2_cur_mcxt() })
            .p(1, ptr::null_mut())
            .p(2, e)
            .p(3, vars)
            .p(5, pin.cast_mut());
        if unsafe { f2_op_err(12, &mut or, err) } != SiftStatus::Ok {
            return ptr::null_mut();
        }
        unsafe {
            wr_off(or.p[4], 16, btr.u32s[1]);
            *owned_out = true;
        }
        return or.p[4];
    }
    if !ps.is_null() && !cache_slot.is_null() {
        let existing = unsafe { *cache_slot };
        let pg = if !existing.is_null() && !unsafe { *existing.add(idx as usize) }.is_null() {
            unsafe { *existing.add(idx as usize) }
        } else {
            let estate: *const c_void = unsafe { rd_off(ps, 16) };
            let ex: *mut c_void = unsafe { rd_off(estate, 192) };
            let old = unsafe { f2_mcxt_switch(ex) };
            if unsafe { (*cache_slot).is_null() } {
                let arr = unsafe { f2_palloc_in(ex, ncache.max(1) as usize * 8, true, err) };
                if super::err_failed(err) {
                    let _ = unsafe { f2_mcxt_switch(old) };
                    return ptr::null_mut();
                }
                unsafe { *cache_slot = arr.cast() };
            }
            let mut or = SiftF2AsPgReq::sub(17)
                .i(1, 0)
                .i(2, nin)
                .p(0, ex)
                .p(1, ps)
                .p(2, e)
                .p(3, vars)
                .p(5, pin.cast_mut());
            let st = unsafe { f2_op_err(12, &mut or, err) };
            let _ = unsafe { f2_mcxt_switch(old) };
            if st != SiftStatus::Ok {
                return ptr::null_mut();
            }
            unsafe {
                wr_off(or.p[4], 16, btr.u32s[1]);
                *(*cache_slot).add(idx as usize) = or.p[4];
            }
            or.p[4]
        };
        unsafe { *owned_out = false };
        return pg;
    }
    ptr::null_mut()
}

#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_agg_map_dim_open_pgexpr(
    spec: *const c_void,
    e: *mut c_void,
    vars: *mut c_void,
    nin: c_int,
    pin: *const c_void,
    cache_slot: *mut *mut *mut c_void,
    ncache: c_int,
    idx: c_int,
    owned_out: *mut bool,
) -> *mut c_void {
    let mut r = ptr::null_mut();
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            r = sift_r3_pg_map_dim_open_pgexpr(
                spec, e, vars, nin, pin, cache_slot, ncache, idx, owned_out, eb,
            );
            super::err_status(eb)
        });
    }
    r
}

pub unsafe fn sift_r3_pg_map_dim_init_resid(m: *mut c_void, err: *mut SiftErrBuf) -> bool {
    let spec: *const c_void = unsafe { rd_off(m, 16) };
    let u: *const c_void = unsafe { rd_off(m, 0) };
    let x: *const c_void = unsafe { rd_off(u, 16) };
    let dc = unsafe { ptr_off_mut(m, 15_296) };
    let list_ext: *const c_void = unsafe { rd_off(m, 64) };
    let resid: *const c_void = unsafe { rd_off(x, 9648) };
    if list_ext.is_null() && !resid.is_null() {
        let nr = unsafe { sift_r3_pg_list_len(resid) };
        let exec: *mut c_void = unsafe { rd_off(spec, 26_544) };
        let cache_slot = if !exec.is_null() {
            unsafe { ptr_off_mut(exec, 56) }
        } else {
            ptr::null_mut()
        };
        for ri in 0..nr {
            let re = unsafe { sift_r3_pg_list_nth(resid, ri) };
            let nres: c_int = unsafe { rd_off(dc, 64_152) };
            if nres >= SIFT_AGG_MAX_KEYS {
                return false;
            }
            let mut etr = SiftF2AsPgReq::sub(0).i(1, 1).p(0, re);
            let _ = unsafe { f2_ext_err(5, &mut etr, err) };
            let btr_oid = unsafe { f2_type_oid(0, etr.u32s[1], ptr::null_mut(), err) };
            let mut btr = SiftF2AsPgReq::default();
            btr.u32s[1] = btr_oid;
            if btr.u32s[1] != BOOLOID {
                return false;
            }
            let mut vars: *mut c_void = ptr::null_mut();
            let mut vr = SiftF2AsPgReq::sub(17)
                .i(1, 1)
                .p(0, re)
                .p(1, (&raw mut vars).cast());
            if unsafe { f2_op_err(12, &mut vr, err) } != SiftStatus::Ok || !vr.b[0] {
                return false;
            }
            let mr = unsafe { ptr_off_mut(dc, 64_160 + nres as usize * 1304) };
            let mut or = SiftF2AsPgReq::sub(16)
                .i(2, nr)
                .i(3, ri)
                .p(0, m)
                .p(1, re)
                .p(2, vars)
                .p(3, unsafe { ptr_off_mut(mr, 20) })
                .p(4, unsafe { ptr_off_mut(mr, 276) })
                .p(6, unsafe { ptr_off_mut(dc, 105_888) })
                .p(7, cache_slot);
            if unsafe { f2_op_err(12, &mut or, err) } != SiftStatus::Ok || or.p[5].is_null() {
                return false;
            }
            unsafe {
                wr_off(mr, 8, or.p[5]);
                wr_off(mr, 16, or.i32s[1]);
                wr_off(mr, 0, or.b[0]);
                wr_off(dc, 64_152, nres + 1);
            }
        }
    }
    true
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_map_dim_init_resid(m: *mut c_void) -> bool {
    let mut r = false;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            r = sift_r3_pg_map_dim_init_resid(m, eb);
            super::err_status(eb)
        });
    }
    r
}

unsafe fn f2as_pred_val_datum(
    d: &CColDef,
    typ: u32,
    v: *const CColValue,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> bool {
    let isnull: bool = unsafe { rd_off(v.cast(), 24) };
    let ovf: bool = unsafe { rd_off(v.cast(), 25) };
    if isnull || ovf {
        return false;
    }
    if d.store == SIFT_COLS_INT {
        let iv: i64 = unsafe { rd_off(v.cast(), 0) };
        let val = match typ {
            BOOLOID => u64::from(iv != 0),
            INT2OID => u64::from(iv as u16),
            INT4OID | DATEOID => u64::from(iv as u32),
            INT8OID | TIMESTAMPOID | TIMESTAMPTZOID => iv as u64,
            _ => return false,
        };
        unsafe { *out = val };
        return true;
    }
    if d.store == SIFT_COLS_F4 && typ == FLOAT4OID {
        let fv: f64 = unsafe { rd_off(v.cast(), 0) };
        unsafe { *out = u64::from((fv as f32).to_bits()) };
        return true;
    }
    if d.store == SIFT_COLS_F8 && typ == FLOAT8OID {
        let fv: f64 = unsafe { rd_off(v.cast(), 0) };
        unsafe { *out = fv.to_bits() };
        return true;
    }
    if d.store == SIFT_COLS_STR && (typ == TEXTOID || typ == VARCHAROID) {
        let mut r = SiftF2AsPgReq::sub(7)
            .p(0, unsafe { rd_off(v.cast(), 0) })
            .i(1, unsafe { rd_off::<u32>(v.cast(), 8) } as c_int);
        if unsafe { f2_ext_err(4, &mut r, err) } != SiftStatus::Ok {
            return false;
        }
        unsafe { *out = r.u64s[0] };
        return true;
    }
    false
}

pub unsafe fn sift_r3_pg_preagg_stored_implied_preds(
    stored: *const c_void,
    base: *mut c_void,
    schema: *const c_void,
    pred: *const c_void,
    npred: c_int,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    let sidx: *mut c_void = unsafe { rd_off(stored, 0) };
    let mut srf = SiftF2AsPgReq::sub(3).p(0, sidx);
    let mut brf = SiftF2AsPgReq::sub(3).p(0, base);
    if unsafe { f2_op_err(2, &mut srf, err) } != SiftStatus::Ok
        || unsafe { f2_op_err(2, &mut brf, err) } != SiftStatus::Ok
    {
        return ptr::null_mut();
    }
    let predicate = srf.p[2];
    if predicate.is_null() {
        return ptr::null_mut();
    }
    let mut implied: *mut c_void = ptr::null_mut();
    const ST_TBL: [c_int; 6] = [3, 0, 1, 2, 5, 4];
    for k in 0..npred.max(0) as usize {
        let p = unsafe { pred.cast::<u8>().add(k * 32) };
        let col: c_int = unsafe { rd_off(p.cast(), 0) };
        let op: c_int = unsafe { rd_off(p.cast(), 4) };
        let nvals: c_int = unsafe { rd_off(p.cast(), 8) };
        let vals: *const CColValue = unsafe { rd_off(p.cast(), 16) };
        let d = unsafe { &*(*schema.cast::<CSiftColSchema>()).cols.add(col as usize) };
        if d.parent >= 0
            || d.lane != 0
            || (!d.path.is_null() && unsafe { *d.path } != 0)
            || d.attno <= 0
        {
            continue;
        }
        let mut att = d.attno;
        if !brf.p[5].is_null() {
            att = unsafe { *brf.p[5].cast::<i16>().add((att - 1) as usize) };
        }
        if att <= 0 {
            continue;
        }
        let mut atr = SiftF2AsPgReq::sub(8).u(0, srf.u32s[1]).i(1, i32::from(att));
        if unsafe { f2_ext_err(5, &mut atr, err) } != SiftStatus::Ok {
            return implied;
        }
        let (typ, tm, coll) = (atr.u32s[1], atr.i32s[2], atr.u32s[2]);
        let mut vr = SiftF2AsPgReq::sub(0)
            .i(1, i32::from(att))
            .i(2, tm)
            .u(0, typ)
            .u(1, coll);
        if unsafe { f2_ext_err(7, &mut vr, err) } != SiftStatus::Ok {
            return implied;
        }
        let var = vr.p[1];
        let mut imp = false;
        if op as u32 == SIFT_COLOP_ISNULL || op as u32 == SIFT_COLOP_NOTNULL {
            let mut ntr = SiftF2AsPgReq::sub(1)
                .b(0, op as u32 == SIFT_COLOP_ISNULL)
                .p(0, var);
            let _ = unsafe { f2_ext_err(7, &mut ntr, err) };
            let mut pir = SiftF2AsPgReq::sub(7).p(0, ntr.p[1]).p(1, predicate);
            let _ = unsafe { f2_ext_err(7, &mut pir, err) };
            imp = pir.b[0];
        } else {
            let mut tcr = SiftF2AsPgReq::sub(4).u(0, typ);
            let _ = unsafe { f2_ext_err(5, &mut tcr, err) };
            let (opf, opintype, eq_opr) = (tcr.u32s[1], tcr.u32s[2], tcr.u32s[3]);
            if opf != 0 && opintype != 0 {
                let lhs = if opintype == typ {
                    var
                } else {
                    let mut rr = SiftF2AsPgReq::sub(2).u(0, opintype).u(1, coll).p(0, var);
                    let _ = unsafe { f2_ext_err(7, &mut rr, err) };
                    rr.p[1]
                };
                let mut tlr = SiftF2AsPgReq::sub(5).u(0, opintype);
                let _ = unsafe { f2_ext_err(5, &mut tlr, err) };
                let (el, eb_b, ea) = (tlr.i32s[1], tlr.b[0], tlr.i32s[2]);
                if (SIFT_COLOP_EQ as c_int..=SIFT_COLOP_GE as c_int).contains(&op) && nvals == 1 {
                    let opno = if op as u32 == SIFT_COLOP_NE {
                        let mut nr = SiftF2AsPgReq::sub(0).i(1, 3).u(0, eq_opr);
                        let _ = unsafe { f2_ext_err(5, &mut nr, err) };
                        nr.u32s[1]
                    } else {
                        let mut mr = SiftF2AsPgReq::sub(3)
                            .u(0, opf)
                            .u(1, opintype)
                            .u(2, opintype)
                            .i(1, ST_TBL[(op - SIFT_COLOP_EQ as c_int) as usize]);
                        let _ = unsafe { f2_ext_err(5, &mut mr, err) };
                        mr.u32s[3]
                    };
                    let mut val = 0u64;
                    if opno != 0 && unsafe { f2as_pred_val_datum(d, typ, vals, &mut val, err) } {
                        let mut cr = SiftF2AsPgReq::sub(3)
                            .u(0, opintype)
                            .u(1, coll)
                            .i(1, el)
                            .u64v(0, val)
                            .b(0, eb_b);
                        let _ = unsafe { f2_ext_err(7, &mut cr, err) };
                        let mut opr = SiftF2AsPgReq::sub(4)
                            .u(0, opno)
                            .u(1, coll)
                            .p(0, lhs)
                            .p(1, cr.p[1]);
                        let _ = unsafe { f2_ext_err(7, &mut opr, err) };
                        let mut pir = SiftF2AsPgReq::sub(7).p(0, opr.p[2]).p(1, predicate);
                        let _ = unsafe { f2_ext_err(7, &mut pir, err) };
                        imp = pir.b[0];
                        if !imp
                            && typ == BOOLOID
                            && (op as u32 == SIFT_COLOP_EQ || op as u32 == SIFT_COLOP_NE)
                        {
                            let wt = (unsafe { rd_off::<i64>(vals.cast(), 0) } != 0)
                                == (op as u32 == SIFT_COLOP_EQ);
                            let clause = if wt {
                                var
                            } else {
                                let mut br = SiftF2AsPgReq::sub(5).p(0, var);
                                let _ = unsafe { f2_ext_err(7, &mut br, err) };
                                br.p[1]
                            };
                            pir.p[0] = clause;
                            let _ = unsafe { f2_ext_err(7, &mut pir, err) };
                            imp = pir.b[0];
                        }
                    }
                } else if (op as u32 == SIFT_COLOP_IN || op as u32 == SIFT_COLOP_NOTIN)
                    && (1..=256).contains(&nvals)
                {
                    let opno = if op as u32 == SIFT_COLOP_IN {
                        eq_opr
                    } else {
                        let nr_oid = unsafe { f2_type_oid(3, eq_opr, ptr::null_mut(), err) };
                        let mut nr = SiftF2AsPgReq::default();
                        nr.u32s[1] = nr_oid;
                        nr.u32s[1]
                    };
                    let mut ar = SiftF2AsPgReq::sub(0).i(1, 10).u(0, opintype);
                    let _ = unsafe { f2_ext_err(5, &mut ar, err) };
                    let arrtype = ar.u32s[1];
                    let mut elems = [0u64; 256];
                    let mut aok = opno != 0 && arrtype != 0;
                    for j in 0..nvals as usize {
                        if !aok {
                            break;
                        }
                        aok =
                            unsafe { f2as_pred_val_datum(d, typ, vals.add(j), &mut elems[j], err) };
                    }
                    if aok {
                        let mut car = SiftF2AsPgReq::sub(13)
                            .p(0, elems.as_mut_ptr().cast())
                            .i(1, nvals)
                            .u(0, opintype)
                            .i(2, el)
                            .b(0, eb_b)
                            .i(3, ea);
                        let _ = unsafe { f2_ext_err(4, &mut car, err) };
                        let mut cr = SiftF2AsPgReq::sub(3)
                            .u(0, arrtype)
                            .u(1, coll)
                            .i(1, -1)
                            .u64v(0, car.p[1] as usize as u64)
                            .b(0, false);
                        let _ = unsafe { f2_ext_err(7, &mut cr, err) };
                        let mut sar = SiftF2AsPgReq::sub(6)
                            .u(0, opno)
                            .u(1, coll)
                            .b(0, op as u32 == SIFT_COLOP_IN)
                            .p(0, lhs)
                            .p(1, cr.p[1]);
                        let _ = unsafe { f2_ext_err(7, &mut sar, err) };
                        let mut pir = SiftF2AsPgReq::sub(7).p(0, sar.p[2]).p(1, predicate);
                        let _ = unsafe { f2_ext_err(7, &mut pir, err) };
                        imp = pir.b[0];
                    }
                }
            }
        }
        if imp {
            implied = unsafe { sift_r3_pg_bms_add(ptr::null_mut(), implied, k as c_int, err) };
        }
    }
    implied
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_stored_implied_preds(
    stored: *const c_void,
    base: *mut c_void,
    schema: *const c_void,
    pred: *const c_void,
    npred: c_int,
) -> *mut c_void {
    let mut r = ptr::null_mut();
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            r = sift_r3_pg_preagg_stored_implied_preds(stored, base, schema, pred, npred, eb);
            super::err_status(eb)
        });
    }
    r
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_preagg_dpred_eval_mask(
    dp: *const crate::f2e_f2agg_ffi::preagg_dist::CSiftPreaggDictPred,
    dict: *const crate::flip5_agg_exec::CSiftGranuleDict,
    mask: *mut crate::f2e_f2agg_ffi::preagg_dist::CSiftPreaggDictMask,
    pcx: *mut c_void,
) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            let n = (*dict).n;
            let nw = (n + 63) >> 6;
            let cur_cx = f2_cur_mcxt();
            let old = f2_mcxt_switch(if !pcx.is_null() { pcx.cast() } else { cur_cx });
            let bits = if nw > 0 {
                f2_palloc_in(ptr::null_mut(), nw as usize * 8, true, eb).cast::<u64>()
            } else {
                ptr::null_mut()
            };
            wr_off(mask.cast(), 0, dict);
            wr_off(mask.cast(), 8, n);
            wr_off(mask.cast(), 12, false);
            wr_off(mask.cast(), 16, bits);
            let _ = f2_mcxt_switch(old);
            if super::err_failed(eb) {
                return super::err_status(eb);
            }
            let sc = f2_mcxt_create(2, cur_cx, c"sift_preagg_dpred", eb);
            if super::err_failed(eb) {
                return super::err_status(eb);
            }
            let old = f2_mcxt_switch(sc);
            let mut mr = SiftF2AsPgReq::sub(11)
                .p(0, rd_off(dp.cast(), 0))
                .i(1, i32::from(rd_off::<i16>(dp.cast(), 8)))
                .u(0, rd_off(dp.cast(), 12))
                .i(2, rd_off(dp.cast(), 16))
                .u(1, rd_off(dp.cast(), 20));
            let _ = f2_ext_err(7, &mut mr, eb);
            let mut ecr = SiftF2AsPgReq::sub(14).u(0, mr.u32s[0]);
            let _ = f2_ext_err(7, &mut ecr, eb);
            let (ec, pli) = (ecr.p[0], ecr.p[1]);
            let mut ir = SiftF2AsPgReq::sub(12).p(0, mr.p[1]);
            let _ = f2_ext_err(7, &mut ir, eb);
            let es = ir.p[1];
            let mut ev = SiftF2AsPgReq::sub(13).b(1, false).p(0, es).p(1, ec);
            if f2_ext_err(7, &mut ev, eb) == SiftStatus::Ok {
                wr_off(mask.cast(), 12, !ev.b[0] && (ev.u64s[0] as u8) != 0);
            }
            for code in 0..n {
                if super::err_failed(eb) {
                    break;
                }
                let o0 = *(*dict).off.add(code as usize);
                let o1 = *(*dict).off.add(code as usize + 1);
                let mut tr = SiftF2AsPgReq::sub(7)
                    .p(0, (*dict).bytes.add(o0 as usize).cast_mut().cast())
                    .i(1, (o1 - o0) as c_int);
                if f2_ext_err(4, &mut tr, eb) != SiftStatus::Ok {
                    break;
                }
                let t_ptr = tr.u64s[0] as usize as *mut c_void;
                let mut rr = SiftF2AsPgReq::sub(15).b(0, false).p(0, ec);
                let _ = f2_ext_err(7, &mut rr, eb);
                let mut pr = SiftF2AsPgReq::sub(16)
                    .b(0, false)
                    .u64v(0, tr.u64s[0])
                    .p(0, pli);
                let _ = f2_ext_err(7, &mut pr, eb);
                if f2_ext_err(7, &mut ev, eb) == SiftStatus::Ok
                    && !ev.b[0]
                    && (ev.u64s[0] as u8) != 0
                {
                    *bits.add((code >> 6) as usize) |= 1u64 << (code & 63);
                }
                pfree(t_ptr);
            }
            let mut fr = SiftF2AsPgReq::sub(15).b(0, true).p(0, ec);
            let _ = f2_ext_err(7, &mut fr, eb);
            let _ = f2_mcxt_switch(old);
            sift_f2as_pg_mcxt_delete(sc.cast(), eb);
            super::err_status(eb)
        });
    }
}
