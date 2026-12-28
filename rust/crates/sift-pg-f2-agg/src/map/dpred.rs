use crate::common::{pfree, sift_agg_pgexpr_exec};
use crate::consts::{SIFT_AGG_MAX_KEYS, SIFT_PDIM_DATE_DAY};
use crate::leaf::pg_context::{
    sift_f2as_pg_mcxt_delete, sift_r3_pg_bms_add, sift_r3_pg_list_len, sift_r3_pg_list_nth,
};
use crate::leaf::pg_req::{
    SiftF2AsPgReq, f2_cur_mcxt, f2_mcxt_create, f2_mcxt_switch, f2_op_err, f2_palloc_in,
    f2_type_oid, sift_f2as_array_make, sift_f2as_attr_type, sift_f2as_bool_not,
    sift_f2as_create_context, sift_f2as_eval_expr, sift_f2as_family_member, sift_f2as_implied,
    sift_f2as_init_expr, sift_f2as_invariant, sift_f2as_make_const, sift_f2as_make_var,
    sift_f2as_mutate, sift_f2as_null_test, sift_f2as_op_clause, sift_f2as_relabel,
    sift_f2as_reset_context, sift_f2as_scalar_array, sift_f2as_set_param, sift_f2as_text_datum,
    sift_f2as_type_cache, sift_f2as_type_layout, sift_f2as_type_oid,
};
use crate::map::abi::{CMapAggExec, CMapPreagg, CMapPreaggStored};
use crate::preagg::dist::bind::sift_agg_preagg_cell_month;
use crate::preagg::elem_month::CSiftPreaggCubeDesc;
use crate::preagg::scope::CSiftPreaggGroupHdr;
use crate::two::core::abi_ops::cell_day;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::agg::{SVEC_DATUM, SVEC_STRVIEW};
use sift_abi::calendar::month_first_day;
use sift_abi::col::{
    SIFT_COL_CMP_EQ, SIFT_COL_CMP_GE, SIFT_COL_CMP_IN, SIFT_COL_CMP_ISNULL, SIFT_COL_CMP_NE,
    SIFT_COL_CMP_NOTIN, SIFT_COL_CMP_NOTNULL, SIFT_COLS_F4, SIFT_COLS_F8, SIFT_COLS_INT,
    SIFT_COLS_STR,
};
use sift_abi::pg::{
    BOOLOID, DATEOID, FLOAT4OID, FLOAT8OID, INT2OID, INT4OID, INT8OID, TEXTOID, TIMESTAMPOID,
    TIMESTAMPTZOID, VARCHAROID,
};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_pg_agg_exec::abi::spec::CSiftAggSpec;
use sift_pg_agg_exec::shared::sys::crt_expr_eval::CSiftAggPgExpr;
use sift_pg_agg_plan::plan::consts::SSC_STR;
use sift_pg_agg_plan::plan::join::pg::u64_p;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_core::sys::root::col::abi::SiftColValue;
use sift_pg_f2_storage::storage::abi::base::CColPred;
use sift_pg_f2_storage::storage::abi::base::{CColDef, CColValue};
use sift_pg_f2_storage::storage::abi::structs::CSiftColSchema;
/* ---- 3. map_preagg_dim_cell / preagg_source_pred / preagg_pred_dpred ---- */
unsafe fn f2as_gather_pay(
    dim: *const c_void,
    dr: u32,
    used: u32,
    vec_base: *const u8,
    valid_base: *const *mut u64,
    n: u32,
) {
    use crate::sink::slice::make_strview;
    use sift_pg_agg_exec::{CSiftStrView, CSiftVec};
    use sift_pg_agg_plan::plan::abi::star::{
        CSiftStarDim, star_pay_bits, star_pay_len, star_pay_null,
    };
    unsafe {
        let dim = &*dim.cast::<CSiftStarDim>();
        let mut mask = used;
        while mask != 0 {
            let p = mask.trailing_zeros() as usize;
            mask &= mask - 1;
            let v = &*vec_base.cast::<CSiftVec>().add(p);
            let valid = dr != 0 && !star_pay_null(dim, p, dr - 1);
            let bits = if valid {
                star_pay_bits(dim, p, dr - 1)
            } else {
                0
            };
            if v.r#type == SVEC_STRVIEW {
                *v.data.cast::<CSiftStrView>().add(n as usize) = if valid {
                    make_strview(dim.arena.add(bits as usize), star_pay_len(dim, p, dr - 1))
                } else {
                    make_strview(ptr::null(), 0)
                };
            } else {
                *v.data.cast::<u64>().add(n as usize) =
                    if valid && v.r#type == SVEC_DATUM && dim.shape.pcls[p] == SSC_STR {
                        u64_p(dim.arena.add(bits as usize).cast::<core::ffi::c_void>())
                    } else {
                        bits
                    };
            }
            if valid {
                *(*valid_base.add(p)).add((n >> 6) as usize) |= 1u64 << (n & 63);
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
    unsafe {
        let state = m.cast::<CMapPreagg>();
        let dc = &raw mut (*state).dim_ctx;
        let pb = &raw mut (*state).pb;
        let u = (*state).u;
        let em = &raw mut (*u).em;
        let em_out = (*em).out;
        let em_out_data = (*em).out_data;
        let em_out_valid = (*em).out_valid;
        let pp = (*pb).pp;
        let cube = (*pb).cube;
        let cd = pp
            .add(40 + cube as usize * 152)
            .cast::<CSiftPreaggCubeDesc>();
        let nattr: c_int = (*dc).nattr;
        let nword = (n >> 6) as usize;
        let nbit = 1u64 << (n & 63);
        for i in 0..nattr.max(0) as usize {
            let req_idx = (*dc).attr[i].req_idx as usize;
            let slot = (*dc).attr[i].slot as usize;
            let d = (*pb).db.req[req_idx].dim;
            let is_month = (*pb).db.req[req_idx].is_month;
            if d >= 0 {
                let grp_h = grp.cast::<CSiftPreaggGroupHdr>();
                if (((*grp_h).dim_null_mask >> d) & 1) != 0 {
                    continue;
                }
                let mut dr = SiftF2AsPgReq::sub(22).u(0, n).p(0, *em_out.add(slot));
                if is_month {
                    let mon = sift_agg_preagg_cell_month(&*cd, &*grp_h, d);
                    dr.i64s[0] = i64::from(month_first_day(mon));
                } else {
                    dr.p[1] = (&raw mut (*pb).dict[d as usize]).cast();
                    dr.i64s[0] = if (*cd).dim_kind[d as usize] == SIFT_PDIM_DATE_DAY {
                        i64::from(cell_day(&*cd, &*grp_h, d as usize))
                    } else {
                        (*grp_h).keys[d as usize]
                    };
                }
                if f2_op_err(11, &mut dr, err) != SiftStatus::Ok {
                    return;
                }
                *(*em_out_valid.add(slot)).add(nword) |= nbit;
            } else if !((*state).req_const_null[req_idx]) {
                let cv: i64 = (*state).req_const_val[req_idx];
                {
                    let od = (*em_out_data.add(slot)).cast::<i64>();
                    *od.add(n as usize) = cv;
                    *(*em_out_valid.add(slot)).add(nword) |= nbit;
                }
            }
        }
        let mshifted: bool = (*dc).month_shifted;
        if mshifted {
            let mut mr = SiftF2AsPgReq::sub(13)
                .ptrs((m, cd.cast_mut(), grp.cast_mut()))
                .b(1, true);
            if f2_op_err(12, &mut mr, err) != SiftStatus::Ok {
                return;
            }
            if mr.b[0] {
                let d0 = mr.i32s[1];
                let in_jexpr: bool = (*dc).month_in_jexpr;
                if in_jexpr {
                    let iv_pay: c_int = (*dc).month_iv_pay;
                    let mut iv = [0u8; 16];
                    let ivn = if iv_pay >= 0 {
                        let upipe = (*u).pipe;
                        let rdim: c_int = (*state).range_dim;
                        let mut ir = SiftF2AsPgReq::sub(14)
                            .i(1, iv_pay)
                            .u(0, (*state).period_row)
                            .ptrs(((*upipe).dim[rdim as usize].cast_mut(), iv.as_mut_ptr()));
                        if f2_op_err(12, &mut ir, err) != SiftStatus::Ok {
                            return;
                        }
                        !ir.b[0]
                    } else {
                        ptr::copy_nonoverlapping(
                            (&raw const (*dc).month_const_iv).cast(),
                            iv.as_mut_ptr(),
                            16,
                        );
                        false
                    };
                    if !ivn {
                        let mut sr = SiftF2AsPgReq::sub(15).i(1, d0).p(0, iv.as_mut_ptr());
                        if f2_op_err(12, &mut sr, err) != SiftStatus::Ok {
                            return;
                        }
                        if !sr.b[0] {
                            let mut er = SiftF2AsPgReq::default();
                            er.p[0] = c"sift: map preagg shifted date overflowed verified range"
                                .as_ptr()
                                .cast_mut()
                                .cast();
                            let _ = sift_f2as_invariant(&mut er, err);
                            return;
                        }
                        let sdata: *mut i64 = (*dc).shift_data;
                        let svalid: *mut u64 = (*dc).shift_valid;
                        *sdata.add(n as usize) = i64::from(sr.i32s[2]);
                        *svalid.add(nword) |= nbit;
                    }
                } else {
                    let dslot = ((*dc).month_date_slot) as usize;
                    {
                        let od = (*em_out_data.add(dslot)).cast::<i64>();
                        *od.add(n as usize) = i64::from(d0);
                        *(*em_out_valid.add(dslot)).add(nword) |= nbit;
                    }
                }
            }
        }
        let upipe = (*u).pipe;
        let ldim: c_int = (*dc).ldim;
        let lused: u32 = (*dc).ldim_pay_used;
        if ldim >= 0 && lused != 0 {
            let dim: *const c_void = (*upipe).dim[ldim as usize];
            let lrow: u32 = (*dc).ldim_row;
            f2as_gather_pay(
                dim,
                lrow,
                lused,
                (&raw const (*dc).lvec).cast(),
                (&raw const (*dc).lvalid).cast(),
                n,
            );
        }
        let kdim: c_int = (*dc).kdim;
        let kused: u32 = (*dc).kdim_pay_used;
        let krow: u32 = (*dc).kdim_row;
        if kdim >= 0 && kused != 0 && krow != 0 && !crate::common::err_failed(err) {
            let dim: *const c_void = (*upipe).dim[kdim as usize];
            f2as_gather_pay(
                dim,
                krow,
                kused,
                (&raw const (*dc).kvec).cast(),
                (&raw const (*dc).kvalid).cast(),
                n,
            );
        }
    }
}
#[derive(Debug)]
pub struct SiftR3PgMapDimOpenPgexprArgs {
    pub spec: *const c_void,
    pub e: *mut c_void,
    pub vars: *mut c_void,
    pub nin: c_int,
    pub pin: *const c_void,
    pub cache_slot: *mut *mut *mut c_void,
    pub ncache: c_int,
    pub idx: c_int,
    pub owned_out: *mut bool,
    pub err: *mut SiftErrBuf,
}
pub unsafe fn sift_r3_pg_map_dim_open_pgexpr(
    SiftR3PgMapDimOpenPgexprArgs {
        spec,
        e,
        vars,
        nin,
        pin,
        cache_slot,
        ncache,
        idx,
        owned_out,
        err,
    }: SiftR3PgMapDimOpenPgexprArgs,
) -> *mut c_void {
    let exec: *const c_void = unsafe { (*spec.cast::<CSiftAggSpec>()).exec };
    let ps: *mut c_void = if !exec.is_null() {
        unsafe { (*exec.cast::<CMapAggExec>()).ps }
    } else {
        ptr::null_mut()
    };
    let mut etr = SiftF2AsPgReq::default().i(1, 1).p(0, e);
    let _ = unsafe { sift_f2as_type_oid(&mut etr, err) };
    let btr_oid = unsafe { f2_type_oid(0, etr.u32s[1], ptr::null_mut(), err) };
    let mut btr = SiftF2AsPgReq::default();
    btr.u32s[1] = btr_oid;
    if !unsafe { sift_agg_pgexpr_exec(e) } {
        let mut or = SiftF2AsPgReq::sub(17)
            .i(1, 0)
            .i(2, nin)
            .ptrs((f2_cur_mcxt(), ptr::null_mut::<c_void>(), e, vars))
            .p(5, pin.cast_mut());
        if unsafe { f2_op_err(12, &mut or, err) } != SiftStatus::Ok {
            return ptr::null_mut();
        }
        unsafe {
            (*or.p[4].cast::<CSiftAggPgExpr>()).restype = btr.u32s[1];
            *owned_out = true;
        }
        return or.p[4];
    }
    if !ps.is_null() && !cache_slot.is_null() {
        let existing = unsafe { *cache_slot };
        let pg = if !existing.is_null() && !unsafe { *existing.add(idx as usize) }.is_null() {
            unsafe { *existing.add(idx as usize) }
        } else {
            let estate = unsafe { sift_pg_base::sys::pg_planstate_state(ps.cast()) };
            let ex: *mut sift_abi::HostMemCtx =
                unsafe { sift_pg_base::sys::pg_estate_query_cxt(estate.cast()).cast() };
            let old = unsafe { f2_mcxt_switch(ex) };
            if unsafe { (*cache_slot).is_null() } {
                let arr = unsafe { f2_palloc_in(ex, ncache.max(1) as usize * 8, true, err) };
                if crate::common::err_failed(err) {
                    let _ = unsafe { f2_mcxt_switch(old) };
                    return ptr::null_mut();
                }
                unsafe { *cache_slot = arr.cast() };
            }
            let mut or = SiftF2AsPgReq::sub(17)
                .i(1, 0)
                .i(2, nin)
                .ptrs((ex, ps, e, vars))
                .p(5, pin.cast_mut());
            let st = unsafe { f2_op_err(12, &mut or, err) };
            let _ = unsafe { f2_mcxt_switch(old) };
            if st != SiftStatus::Ok {
                return ptr::null_mut();
            }
            unsafe {
                (*or.p[4].cast::<CSiftAggPgExpr>()).restype = btr.u32s[1];
                *(*cache_slot).add(idx as usize) = or.p[4];
            }
            or.p[4]
        };
        unsafe { *owned_out = false };
        return pg;
    }
    ptr::null_mut()
}
pub unsafe fn sift_r3_pg_map_dim_init_resid(m: *mut c_void, err: *mut SiftErrBuf) -> bool {
    unsafe {
        let state = m.cast::<CMapPreagg>();
        let spec = (*state).spec;
        let dc = &raw mut (*state).dim_ctx;
        let list_ext = (*state).list_ext;
        let resid = (*(*(*state).u).x).resid;
        if list_ext.is_null() && !resid.is_null() {
            let nr = sift_r3_pg_list_len(resid.cast());
            let exec: *mut c_void = (*spec).exec;
            let cache_slot = if !exec.is_null() {
                (&raw mut (*exec.cast::<CMapAggExec>()).map_resid).cast::<c_void>()
            } else {
                ptr::null_mut()
            };
            for ri in 0..nr {
                let re = sift_r3_pg_list_nth(resid.cast(), ri);
                let nres: c_int = (*dc).nresid;
                if nres >= SIFT_AGG_MAX_KEYS as i32 {
                    return false;
                }
                let mut etr = SiftF2AsPgReq::default().i(1, 1).p(0, re);
                let _ = sift_f2as_type_oid(&mut etr, err);
                let btr_oid = f2_type_oid(0, etr.u32s[1], ptr::null_mut(), err);
                let mut btr = SiftF2AsPgReq::default();
                btr.u32s[1] = btr_oid;
                if btr.u32s[1] != BOOLOID {
                    return false;
                }
                let mut vars: *mut c_void = ptr::null_mut();
                let mut vr = SiftF2AsPgReq::sub(17).i(1, 1).ptrs((re, &raw mut vars));
                if f2_op_err(12, &mut vr, err) != SiftStatus::Ok || !vr.b[0] {
                    return false;
                }
                let mr = &raw mut (*dc).resid[nres as usize];
                let mut or = SiftF2AsPgReq::sub(16)
                    .i(2, nr)
                    .i(3, ri)
                    .ptrs((m, re, vars, &raw mut (*mr).src_kind, &raw mut (*mr).pay))
                    .p(6, &raw mut (*dc).resid_uses_elem0)
                    .p(7, cache_slot);
                if f2_op_err(12, &mut or, err) != SiftStatus::Ok || or.p[5].is_null() {
                    return false;
                }
                (*mr).pg = or.p[5];
                (*mr).nin = or.i32s[1];
                (*mr).owned = or.b[0];
                (*dc).nresid = nres + 1;
            }
        }
        true
    }
}
unsafe fn f2as_pred_val_datum(
    d: &CColDef,
    typ: u32,
    v: *const CColValue,
    out: &mut u64,
    err: &mut SiftErrBuf,
) -> bool {
    unsafe {
        let v = v.cast::<SiftColValue>();
        let isnull = (*v).isnull;
        let ovf: bool = (*v).overflow;
        if isnull || ovf {
            return false;
        }
        if d.store == SIFT_COLS_INT {
            let iv = (*v).v.i;
            let val = match typ {
                BOOLOID => u64::from(iv != 0),
                INT2OID => u64::from(iv as u16),
                INT4OID | DATEOID => u64::from(iv as u32),
                INT8OID | TIMESTAMPOID | TIMESTAMPTZOID => iv as u64,
                _ => return false,
            };
            *out = val;
            return true;
        }
        if d.store == SIFT_COLS_F4 && typ == FLOAT4OID {
            let fv = (*v).v.f;
            *out = u64::from((fv as f32).to_bits());
            return true;
        }
        if d.store == SIFT_COLS_F8 && typ == FLOAT8OID {
            let fv = (*v).v.f;
            *out = fv.to_bits();
            return true;
        }
        if d.store == SIFT_COLS_STR && (typ == TEXTOID || typ == VARCHAROID) {
            let mut r = SiftF2AsPgReq::default()
                .p(0, (*v).v.s.cast_mut())
                .i(1, ((*v).len) as i32);
            if sift_f2as_text_datum(&mut r, err) != SiftStatus::Ok {
                return false;
            }
            *out = r.u64s[0];
            return true;
        }
        false
    }
}
pub unsafe fn sift_r3_pg_preagg_stored_implied_preds(
    stored: *const c_void,
    base: *mut c_void,
    schema: *const c_void,
    pred: *const c_void,
    npred: c_int,
    err: &mut SiftErrBuf,
) -> *mut sift_abi::PgBitmapset {
    let sidx: *mut c_void = unsafe { (*stored.cast::<CMapPreaggStored>()).index.cast() };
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
    let mut implied: *mut sift_abi::PgBitmapset = ptr::null_mut();
    const ST_TBL: [c_int; 6] = [3, 0, 1, 2, 5, 4];
    let preds =
        unsafe { sift_pg_base::guard::opt_slice(pred.cast::<CColPred>(), npred.max(0) as usize) };
    for (k, p) in preds.iter().enumerate() {
        let (col, op, nvals, vals) = (p.col, p.op, p.nvals, p.vals);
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
        let mut atr = SiftF2AsPgReq::default()
            .u(0, srf.u32s[1])
            .i(1, i32::from(att));
        if unsafe { sift_f2as_attr_type(&mut atr, err) } != SiftStatus::Ok {
            return implied;
        }
        let (typ, tm, coll) = (atr.u32s[1], atr.i32s[2], atr.u32s[2]);
        let mut vr = SiftF2AsPgReq::default()
            .i(1, i32::from(att))
            .i(2, tm)
            .u(0, typ)
            .u(1, coll);
        if unsafe { sift_f2as_make_var(&mut vr, err) } != SiftStatus::Ok {
            return implied;
        }
        let var = vr.p[1];
        let mut imp = false;
        if op as u32 == SIFT_COL_CMP_ISNULL || op as u32 == SIFT_COL_CMP_NOTNULL {
            let mut ntr = SiftF2AsPgReq::default()
                .b(0, op as u32 == SIFT_COL_CMP_ISNULL)
                .p(0, var);
            let _ = unsafe { sift_f2as_null_test(&mut ntr, err) };
            let mut pir = SiftF2AsPgReq::default().p(0, ntr.p[1]).p(1, predicate);
            let _ = unsafe { sift_f2as_implied(&mut pir, err) };
            imp = pir.b[0];
        } else {
            let mut tcr = SiftF2AsPgReq::default().u(0, typ);
            let _ = unsafe { sift_f2as_type_cache(&mut tcr, err) };
            let (opf, opintype, eq_opr) = (tcr.u32s[1], tcr.u32s[2], tcr.u32s[3]);
            if opf != 0 && opintype != 0 {
                let lhs = if opintype == typ {
                    var
                } else {
                    let mut rr = SiftF2AsPgReq::default().u(0, opintype).u(1, coll).p(0, var);
                    let _ = unsafe { sift_f2as_relabel(&mut rr, err) };
                    rr.p[1]
                };
                let mut tlr = SiftF2AsPgReq::default().u(0, opintype);
                let _ = unsafe { sift_f2as_type_layout(&mut tlr, err) };
                let (el, eb_b, ea) = (tlr.i32s[1], tlr.b[0], tlr.i32s[2]);
                if (SIFT_COL_CMP_EQ as i32..=SIFT_COL_CMP_GE as i32).contains(&op) && nvals == 1 {
                    let opno = if op as u32 == SIFT_COL_CMP_NE {
                        let mut nr = SiftF2AsPgReq::default().i(1, 3).u(0, eq_opr);
                        let _ = unsafe { sift_f2as_type_oid(&mut nr, err) };
                        nr.u32s[1]
                    } else {
                        let mut mr = SiftF2AsPgReq::default()
                            .u(0, opf)
                            .u(1, opintype)
                            .u(2, opintype)
                            .i(1, ST_TBL[(op - SIFT_COL_CMP_EQ as i32) as usize]);
                        let _ = unsafe { sift_f2as_family_member(&mut mr, err) };
                        mr.u32s[3]
                    };
                    let mut val = 0u64;
                    if opno != 0 && unsafe { f2as_pred_val_datum(d, typ, vals, &mut val, err) } {
                        let rhs =
                            unsafe { sift_f2as_make_const(opintype, coll, el, val, eb_b, err) };
                        let mut opr = SiftF2AsPgReq::default()
                            .u(0, opno)
                            .u(1, coll)
                            .p(0, lhs)
                            .p(1, rhs);
                        let _ = unsafe { sift_f2as_op_clause(&mut opr, err) };
                        let mut pir = SiftF2AsPgReq::default().p(0, opr.p[2]).p(1, predicate);
                        let _ = unsafe { sift_f2as_implied(&mut pir, err) };
                        imp = pir.b[0];
                        if !imp
                            && typ == BOOLOID
                            && (op as u32 == SIFT_COL_CMP_EQ || op as u32 == SIFT_COL_CMP_NE)
                        {
                            let wt =
                                (unsafe { (*vals).v_bits } != 0) == (op as u32 == SIFT_COL_CMP_EQ);
                            let clause = if wt {
                                var
                            } else {
                                let mut br = SiftF2AsPgReq::default().p(0, var);
                                let _ = unsafe { sift_f2as_bool_not(&mut br, err) };
                                br.p[1]
                            };
                            pir.p[0] = clause;
                            let _ = unsafe { sift_f2as_implied(&mut pir, err) };
                            imp = pir.b[0];
                        }
                    }
                } else if (op as u32 == SIFT_COL_CMP_IN || op as u32 == SIFT_COL_CMP_NOTIN)
                    && (1..=256).contains(&nvals)
                {
                    let opno = if op as u32 == SIFT_COL_CMP_IN {
                        eq_opr
                    } else {
                        let nr_oid = unsafe { f2_type_oid(3, eq_opr, ptr::null_mut(), err) };
                        let mut nr = SiftF2AsPgReq::default();
                        nr.u32s[1] = nr_oid;
                        nr.u32s[1]
                    };
                    let mut ar = SiftF2AsPgReq::default().i(1, 10).u(0, opintype);
                    let _ = unsafe { sift_f2as_type_oid(&mut ar, err) };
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
                        let mut car = SiftF2AsPgReq::default()
                            .p(0, elems.as_mut_ptr())
                            .i(1, nvals)
                            .u(0, opintype)
                            .i(2, el)
                            .b(0, eb_b)
                            .i(3, ea);
                        let _ = unsafe { sift_f2as_array_make(&mut car, err) };
                        let rhs = unsafe {
                            sift_f2as_make_const(arrtype, coll, -1, u64_p(car.p[1]), false, err)
                        };
                        let mut sar = SiftF2AsPgReq::default()
                            .u(0, opno)
                            .u(1, coll)
                            .b(0, op as u32 == SIFT_COL_CMP_IN)
                            .p(0, lhs)
                            .p(1, rhs);
                        let _ = unsafe { sift_f2as_scalar_array(&mut sar, err) };
                        let mut pir = SiftF2AsPgReq::default().p(0, sar.p[2]).p(1, predicate);
                        let _ = unsafe { sift_f2as_implied(&mut pir, err) };
                        imp = pir.b[0];
                    }
                }
            }
        }
        if imp {
            implied = unsafe { sift_r3_pg_bms_add(ptr::null_mut(), implied, k as i32, err) };
        }
    }
    implied
}
pub unsafe extern "C" fn sift_preagg_stored_implied_preds(
    stored: *const c_void,
    base: *mut c_void,
    schema: *const c_void,
    pred: *const c_void,
    npred: c_int,
) -> *mut sift_abi::PgBitmapset {
    let mut r = ptr::null_mut();
    unsafe {
        pg_global::call(|eb| {
            r = sift_r3_pg_preagg_stored_implied_preds(stored, base, schema, pred, npred, eb);
            crate::common::err_status(eb)
        });
    }
    r
}
pub(crate) unsafe fn sift_agg_preagg_dpred_eval_mask(
    dp: &crate::preagg::dist::CSiftPreaggDictPred,
    dict: *const sift_pg_agg_exec::CSiftGranuleDict,
    mask: *mut crate::preagg::dist::CSiftPreaggDictMask,
    pcx: *mut sift_abi::HostMemCtx,
) {
    unsafe {
        pg_global::call(|eb| {
            let n = (*dict).n;
            let nw = (n + 63) >> 6;
            let cur_cx = f2_cur_mcxt();
            let old = f2_mcxt_switch(if !pcx.is_null() { pcx } else { cur_cx });
            let bits = if nw > 0 {
                f2_palloc_in(ptr::null_mut(), nw as usize * 8, true, eb).cast::<u64>()
            } else {
                ptr::null_mut()
            };
            (*mask).dict = dict;
            (*mask).n = n;
            (*mask).null_pass = false;
            (*mask).bits = bits;
            let _ = f2_mcxt_switch(old);
            if crate::common::err_failed(eb) {
                return crate::common::err_status(eb);
            }
            let sc = f2_mcxt_create(2, cur_cx, c"sift_preagg_dpred", eb);
            if crate::common::err_failed(eb) {
                return crate::common::err_status(eb);
            }
            let old = f2_mcxt_switch(sc);
            let mut mr = SiftF2AsPgReq::default()
                .p(0, dp.node.cast_mut())
                .i(1, i32::from(dp.attno))
                .u(0, dp.typid)
                .i(2, dp.typmod)
                .u(1, dp.collid);
            let _ = sift_f2as_mutate(&mut mr, eb);
            let mut ecr = SiftF2AsPgReq::default().u(0, mr.u32s[0]);
            let _ = sift_f2as_create_context(&mut ecr, eb);
            let (ec, pli) = (ecr.p[0], ecr.p[1]);
            let mut ir = SiftF2AsPgReq::default().p(0, mr.p[1]);
            let _ = sift_f2as_init_expr(&mut ir, eb);
            let es = ir.p[1];
            let mut ev = SiftF2AsPgReq::default().b(1, false).p(0, es).p(1, ec);
            if sift_f2as_eval_expr(&mut ev, eb) == SiftStatus::Ok {
                (*mask).null_pass = !ev.b[0] && (ev.u64s[0] as u8) != 0;
            }
            for code in 0..n {
                if crate::common::err_failed(eb) {
                    break;
                }
                let o0 = *(*dict).off.add(code as usize);
                let o1 = *(*dict).off.add(code as usize + 1);
                let mut tr = SiftF2AsPgReq::default()
                    .p(0, (*dict).bytes.add(o0 as usize).cast_mut())
                    .i(1, (o1 - o0) as i32);
                if sift_f2as_text_datum(&mut tr, eb) != SiftStatus::Ok {
                    break;
                }
                let t_ptr = tr.u64s[0] as usize as *mut c_void;
                let mut rr = SiftF2AsPgReq::default().b(0, false).p(0, ec);
                let _ = sift_f2as_reset_context(&mut rr, eb);
                sift_f2as_set_param(pli, tr.u64s[0]);
                if sift_f2as_eval_expr(&mut ev, eb) == SiftStatus::Ok
                    && !ev.b[0]
                    && (ev.u64s[0] as u8) != 0
                {
                    *bits.add((code >> 6) as usize) |= 1u64 << (code & 63);
                }
                pfree(t_ptr);
            }
            let mut fr = SiftF2AsPgReq::default().b(0, true).p(0, ec);
            let _ = sift_f2as_reset_context(&mut fr, eb);
            let _ = f2_mcxt_switch(old);
            sift_f2as_pg_mcxt_delete(sc, eb);
            crate::common::err_status(eb)
        });
    }
}
