use crate::common::{pfree, sift_agg_pgexpr_exec};
use crate::consts::{SIFT_AGG_MAX_KEYS, SIFT_PDIM_DATE_DAY};
use crate::leaf::pg_context::{
    sift_f2as_pg_mcxt_delete, sift_r3_pg_bms_add,
};
use crate::leaf::pg_req::{
    expr, f2_cur_mcxt, f2_mcxt_create, f2_palloc_in, f2_type_oid, scan, sift_f2as_array_make,
    sift_f2as_attr_type, sift_f2as_bool_not, sift_f2as_create_context, sift_f2as_eval_expr,
    sift_f2as_family_member, sift_f2as_implied, sift_f2as_init_expr, sift_f2as_invariant,
    sift_f2as_make_const, sift_f2as_make_var, sift_f2as_mutate, sift_f2as_null_test,
    sift_f2as_op_clause, sift_f2as_relabel, sift_f2as_reset_context, sift_f2as_scalar_array,
    sift_f2as_set_param, sift_f2as_text_datum, sift_f2as_type_cache, sift_f2as_type_layout,
    sift_f2as_type_oid,
};
use crate::map::abi::{CMapAggExec, CMapPreagg, CMapPreaggStored};
use crate::preagg::dist::bind::sift_agg_preagg_cell_month;
use crate::preagg::elem_month::CSiftPreaggCubeDesc;
use crate::preagg::scope::CSiftPreaggGroupHdr;
use crate::two::core::abi_ops::cell_day;
use core::ffi::{c_int, c_void};
use crate::common::result_to_status;
use core::ptr;
use sift_host::SiftError;
use sift_abi::agg::SVEC_DATUM;
use sift_pg_agg_abi::svec_typed::SvecMut;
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
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_core::sys::root::col::abi::SiftColValue;
use sift_pg_f2_storage::storage::abi::base::{CColDef, CColPred, CColValue};
use sift_pg_f2_storage::storage::abi::structs::CSiftColSchema;
use sift_pg_f2_storage::storage::common::pg_rs_call;
/* ---- 3. map_preagg_dim_cell / preagg_source_pred / preagg_pred_dpred ---- */
unsafe fn f2as_gather_pay(
    dim: *const c_void,
    dr: u32,
    used: u32,
    vec_base: *const u8,
    valid_base: *const *mut u64,
    n: u32,
) -> Result<(), SiftError> {
    use crate::sink::slice::make_strview;
    use sift_pg_agg_exec::CSiftVec;
    use sift_pg_agg_plan::plan::abi::star::{
        CSiftStarDim, star_pay_bits, star_pay_len, star_pay_null,
    };
    unsafe {
        let dim = &*dim.cast::<CSiftStarDim>();
        let mut mask = used;
        let nu = n as usize;
        let nword = (n >> 6) as usize;
        let vec_p: *const CSiftVec = vec_base.cast();
        while mask != 0 {
            let p = mask.trailing_zeros() as usize;
            mask &= mask - 1;
            let v = &opt_slice(vec_p, p + 1)[p];
            let valid = dr != 0 && !star_pay_null(dim, p, dr - 1);
            let bits = if valid {
                star_pay_bits(dim, p, dr - 1)
            } else {
                0
            };
            let mut dst = SvecMut::from_raw(v.r#type, v.data, nu + 1)?;
            if let SvecMut::StrView(xs) = dst {
                xs[nu].write(if valid {
                    make_strview(dim.arena.add(bits as usize), star_pay_len(dim, p, dr - 1))
                } else {
                    make_strview(ptr::null(), 0)
                });
            } else {
                let val = if valid && v.r#type == SVEC_DATUM && dim.shape.pcls[p] == SSC_STR {
                    dim.arena.add(bits as usize) as u64
                } else {
                    bits
                };
                dst.write_scalar(nu, val)?;
            }
            if valid {
                let vp = opt_slice(valid_base, p + 1)[p];
                opt_slice_mut(vp, nword + 1)[nword] |= 1u64 << (n & 63);
            }
        }
        Ok(())
    }
}
pub unsafe fn sift_f2as_pg_map_dim_cell(
    m: *mut c_void,
    grp: *const CSiftPreaggGroupHdr,
    n: u32,
    err: *mut SiftErrBuf,
) {
    unsafe {
        let state = &mut *m.cast::<CMapPreagg>();
        let u = &mut *state.u;
        let em_out = u.em.out;
        let em_out_valid = u.em.out_valid;
        let cd_ptr = state
            .pb
            .pp
            .add(40 + state.pb.cube as usize * 152)
            .cast::<CSiftPreaggCubeDesc>();
        let cd = &*cd_ptr;
        let grp_h = &*grp;
        let nattr = state.dim_ctx.nattr.max(0) as usize;
        let nu = n as usize;
        let nword = (n >> 6) as usize;
        let nbit = 1u64 << (n & 63);
        let put_scalar = |v: &sift_pg_agg_exec::CSiftVec, bits: u64| {
            SvecMut::from_raw(v.r#type, v.data, nu + 1)?.write_scalar(nu, bits)
        };
        for i in 0..nattr {
            let req_idx = state.dim_ctx.attr[i].req_idx as usize;
            let slot = state.dim_ctx.attr[i].slot as usize;
            let d = state.pb.db.req[req_idx].dim;
            let is_month = state.pb.db.req[req_idx].is_month;
            if d >= 0 {
                if ((grp_h.dim_null_mask >> d) & 1) != 0 {
                    continue;
                }
                let mut dict: *mut c_void = core::ptr::null_mut();
                let key = if is_month {
                    let mon = sift_agg_preagg_cell_month(cd, grp_h, d);
                    i64::from(month_first_day(mon))
                } else {
                    dict = (&raw mut state.pb.dict[d as usize]).cast();
                    if cd.dim_kind[d as usize] == SIFT_PDIM_DATE_DAY {
                        i64::from(cell_day(cd, grp_h, d as usize))
                    } else {
                        grp_h.keys[d as usize]
                    }
                };
                let put = crate::preagg::elem::dicts::sift_agg_preagg_dict_str_vec(
                    opt_slice(em_out, slot + 1)[slot].cast(),
                    dict.cast(),
                    key,
                    n,
                );
                if result_to_status(err, put) != SiftStatus::Ok {
                    return;
                }
                let ov = opt_slice(em_out_valid, slot + 1)[slot];
                opt_slice_mut(ov, nword + 1)[nword] |= nbit;
            } else if !state.req_const_null[req_idx] {
                let cv = state.req_const_val[req_idx];
                let out_v = &*opt_slice(em_out, slot + 1)[slot];
                if result_to_status(err, put_scalar(out_v, cv as u64)) != SiftStatus::Ok {
                    return;
                }
                let ov = opt_slice(em_out_valid, slot + 1)[slot];
                opt_slice_mut(ov, nword + 1)[nword] |= nbit;
            }
        }
        if state.dim_ctx.month_shifted {
            let mut mr_flag1: bool = true;
            let mut mr_index1: i32 = 0;
            let (st, mr_out) = crate::leaf::pg_req::try_pg_err(err, || {
                crate::map::dim::sift_agg_map_month_start_of_cell(
                    m.cast(),
                    cd_ptr.cast(),
                    grp.cast(),
                    &raw mut mr_index1,
                    &raw mut mr_flag1,
                )
            });
            let (SiftStatus::Ok, Some(mr_flag0)) = (st, mr_out) else {
                return;
            };
            if mr_flag0 {
                let d0 = mr_index1;
                if state.dim_ctx.month_in_jexpr {
                    let iv_pay = state.dim_ctx.month_iv_pay;
                    let mut iv = [0u8; 16];
                    let ivn = if iv_pay >= 0 {
                        let upipe = &*u.pipe;
                        let rdim = state.range_dim;
                        let dim_m = upipe.dim[rdim as usize].cast_mut();
                        let mut ir_flag0: bool = Default::default();
                        if scan::sift_pg_f2scan_agg_rdim_shift_interval(
                            dim_m.cast(),
                            iv.as_mut_ptr().cast(),
                            &raw mut ir_flag0,
                            state.period_row,
                            iv_pay,
                            err,
                        ) != SiftStatus::Ok
                        {
                            return;
                        }
                        !ir_flag0
                    } else {
                        sift_pg_base::guard::copy_opt(
                            (&raw const state.dim_ctx.month_const_iv).cast(),
                            iv.as_mut_ptr(),
                            16,
                        );
                        false
                    };
                    if !ivn {
                        let mut sr_flag0: bool = Default::default();
                        let mut sr_index2: i32 = Default::default();
                        if scan::sift_pg_f2scan_agg_shift_date(
                            iv.as_mut_ptr().cast(),
                            &raw mut sr_flag0,
                            d0,
                            &raw mut sr_index2,
                            err,
                        ) != SiftStatus::Ok
                        {
                            return;
                        }
                        if !sr_flag0 {
                            let msg_m = c"sift: map preagg shifted date overflowed verified range"
                                .as_ptr()
                                .cast_mut();
                            let mut er = expr::F2AsInvariant {
                                message: msg_m.cast(),
                                ..Default::default()
                            };
                            let _ = sift_f2as_invariant(&mut er, err);
                            return;
                        }
                        opt_slice_mut(state.dim_ctx.shift_data, nu + 1)[nu] = i64::from(sr_index2);
                        opt_slice_mut(state.dim_ctx.shift_valid, nword + 1)[nword] |= nbit;
                    }
                } else {
                    let dslot = state.dim_ctx.month_date_slot as usize;
                    let out_v = &*opt_slice(em_out, dslot + 1)[dslot];
                    if result_to_status(err, put_scalar(out_v, i64::from(d0) as u64)) != SiftStatus::Ok {
                        return;
                    }
                    let ov = opt_slice(em_out_valid, dslot + 1)[dslot];
                    opt_slice_mut(ov, nword + 1)[nword] |= nbit;
                }
            }
        }
        let upipe = &*u.pipe;
        let ldim = state.dim_ctx.ldim;
        let lused = state.dim_ctx.ldim_pay_used;
        if ldim >= 0 && lused != 0 {
            let put = f2as_gather_pay(
                upipe.dim[ldim as usize],
                state.dim_ctx.ldim_row,
                lused,
                (&raw const state.dim_ctx.lvec).cast(),
                (&raw const state.dim_ctx.lvalid).cast(),
                n,
            );
            if result_to_status(err, put) != SiftStatus::Ok {
                return;
            }
        }
        let kdim = state.dim_ctx.kdim;
        let kused = state.dim_ctx.kdim_pay_used;
        let krow = state.dim_ctx.kdim_row;
        if kdim >= 0 && kused != 0 && krow != 0 && !crate::common::err_failed(err) {
            let put = f2as_gather_pay(
                upipe.dim[kdim as usize],
                krow,
                kused,
                (&raw const state.dim_ctx.kvec).cast(),
                (&raw const state.dim_ctx.kvalid).cast(),
                n,
            );
            result_to_status(err, put);
        }
    }
}
pub unsafe fn sift_r3_pg_map_dim_open_pgexpr(
    spec: *const sift_abi::handles::SiftAggSpec,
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
    unsafe {
        let exec = (&*spec.cast::<CSiftAggSpec>()).exec;
        let ps = if !exec.is_null() {
            (&*exec.cast::<CMapAggExec>()).ps
        } else {
            ptr::null_mut()
        };
        let mut etr = expr::F2AsTypeOid {
            kind: 1,
            node: e.cast(),
            ..Default::default()
        };
        let _ = sift_f2as_type_oid(&mut etr, err);
        let btr_oid = f2_type_oid(0, etr.result, ptr::null_mut(), err);
        let pin_m = pin.cast_mut();
        if !sift_agg_pgexpr_exec(e.cast()) {
            let mut or_ptr4 = core::ptr::null_mut();
            if scan::sift_pg_f2scan_agg_pgexpr_open(
                f2_cur_mcxt().cast(),
                ptr::null_mut(),
                e.cast(),
                vars.cast(),
                &raw mut or_ptr4,
                pin_m.cast(),
                nin,
                err,
            ) != SiftStatus::Ok
            {
                return ptr::null_mut();
            }
            (&mut *or_ptr4.cast::<CSiftAggPgExpr>()).restype = btr_oid;
            *owned_out = true;
            return or_ptr4.cast();
        }
        if !ps.is_null() && !cache_slot.is_null() {
            let iu = idx as usize;
            let existing = *cache_slot;
            let pg = if !existing.is_null() && !opt_slice(existing, iu + 1)[iu].is_null() {
                opt_slice(existing, iu + 1)[iu]
            } else {
                let estate = sift_pg_base::sys::pg_planstate_state(ps.cast());
                let ex: *mut sift_abi::HostMemCtx =
                    sift_pg_base::sys::pg_estate_query_cxt(estate.cast()).cast();
                let mut _old_mcxt = Some(sift_pg_base::pg::PgMcxtGuard::switch(ex));
                if (*cache_slot).is_null() {
                    let arr = f2_palloc_in(ex, ncache.max(1) as usize * 8, true, err);
                    if crate::common::err_failed(err) {
                        drop(_old_mcxt.take());
                        return ptr::null_mut();
                    }
                    *cache_slot = arr.cast();
                }
                let mut or_ptr4 = core::ptr::null_mut();
                let st = scan::sift_pg_f2scan_agg_pgexpr_open(
                    ex.cast(),
                    ps.cast(),
                    e.cast(),
                    vars.cast(),
                    &raw mut or_ptr4,
                    pin_m.cast(),
                    nin,
                    err,
                );
                drop(_old_mcxt.take());
                if st != SiftStatus::Ok {
                    return ptr::null_mut();
                }
                (&mut *or_ptr4.cast::<CSiftAggPgExpr>()).restype = btr_oid;
                opt_slice_mut(*cache_slot, iu + 1)[iu] = or_ptr4.cast();
                or_ptr4.cast()
            };
            *owned_out = false;
            return pg;
        }
        ptr::null_mut()
    }
}
pub unsafe fn sift_r3_pg_map_dim_init_resid(m: *mut c_void, err: *mut SiftErrBuf) -> bool {
    unsafe {
        let state = &mut *m.cast::<CMapPreagg>();
        let spec = &*state.spec;
        let list_ext = state.list_ext;
        let resid = (&*(&*state.u).x).resid;
        if list_ext.is_null() && !resid.is_null() {
            let exec = spec.exec;
            let cache_slot: *mut u8 = if !exec.is_null() {
                (&raw mut (&mut *exec.cast::<CMapAggExec>()).map_resid).cast()
            } else {
                ptr::null_mut()
            };
            let resid_iter = sift_pg_base::pg::ast::list_iter_ptr::<c_void>(resid.cast());
            let nr = resid_iter.len() as c_int;
            for (ri_u, re) in resid_iter.enumerate() {
                let ri = ri_u as c_int;
                let nres = state.dim_ctx.nresid;
                if nres >= SIFT_AGG_MAX_KEYS as i32 {
                    return false;
                }
                let mut etr = expr::F2AsTypeOid {
                    kind: 1,
                    node: re.cast(),
                    ..Default::default()
                };
                let _ = sift_f2as_type_oid(&mut etr, err);
                let btr_oid = f2_type_oid(0, etr.result, ptr::null_mut(), err);
                if btr_oid != BOOLOID {
                    return false;
                }
                let mut vars: *mut c_void = core::ptr::null_mut();
                let mut vr_flag0: bool = Default::default();
                if scan::sift_pg_f2scan_agg_pgexpr_vars(
                    re.cast(),
                    (&raw mut vars).cast(),
                    &raw mut vr_flag0,
                    err,
                ) != SiftStatus::Ok
                    || !vr_flag0
                {
                    return false;
                }
                let mr = &mut state.dim_ctx.resid[nres as usize];
                let mut or_ptr5 = core::ptr::null_mut();
                let mut or_flag0: bool = Default::default();
                let mut or_index1: i32 = Default::default();
                if scan::sift_pg_f2scan_agg_map_dim_open_rcol_expr(
                    m.cast(),
                    re.cast(),
                    vars.cast(),
                    (&raw mut mr.src_kind).cast(),
                    (&raw mut mr.pay).cast(),
                    &raw mut or_ptr5,
                    (&raw mut state.dim_ctx.resid_uses_elem0).cast(),
                    cache_slot.cast(),
                    &raw mut or_flag0,
                    &raw mut or_index1,
                    nr,
                    ri,
                    err,
                ) != SiftStatus::Ok
                    || or_ptr5.is_null()
                {
                    return false;
                }
                mr.pg = or_ptr5.cast();
                mr.nin = or_index1;
                mr.owned = or_flag0;
                state.dim_ctx.nresid = nres + 1;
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
    err: *mut SiftErrBuf,
) -> bool {
    unsafe {
        let vr = &*v.cast::<SiftColValue>();
        if vr.isnull || vr.overflow {
            return false;
        }
        if d.store == SIFT_COLS_INT {
            let iv = vr.v.i;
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
            *out = u64::from((vr.v.f as f32).to_bits());
            return true;
        }
        if d.store == SIFT_COLS_F8 && typ == FLOAT8OID {
            *out = vr.v.f.to_bits();
            return true;
        }
        if d.store == SIFT_COLS_STR && (typ == TEXTOID || typ == VARCHAROID) {
            let s_m = vr.v.s.cast_mut();
            let mut r = expr::F2AsTextDatum {
                data: s_m.cast(),
                length: vr.len as c_int,
                ..Default::default()
            };
            if sift_f2as_text_datum(&mut r, err) != SiftStatus::Ok {
                return false;
            }
            *out = r.datum;
            return true;
        }
        false
    }
}
pub unsafe fn sift_r3_pg_preagg_stored_implied_preds(
    stored: *const c_void,
    base: *mut u8,
    schema: *const CSiftColSchema,
    pred: *const c_void,
    npred: c_int,
    err: *mut SiftErrBuf,
) -> *mut sift_abi::PgBitmapset {
    unsafe {
        let sidx: *mut c_void = (&*stored.cast::<CMapPreaggStored>()).index.cast();
        let (status, stored_fields) = crate::leaf::pg_req::f2_rel_fields(sidx.cast(), false, err);
        if status != SiftStatus::Ok {
            return ptr::null_mut();
        }
        let (status, base_fields) = crate::leaf::pg_req::f2_rel_fields(base.cast(), false, err);
        if status != SiftStatus::Ok {
            return ptr::null_mut();
        }
        let predicate = stored_fields.predicate;
        if predicate.is_null() {
            return ptr::null_mut();
        }
        let sch = &*schema;
        let cols = opt_slice(sch.cols, sch.ncols.max(0) as usize);
        let mut implied: *mut sift_abi::PgBitmapset = ptr::null_mut();
        const ST_TBL: [c_int; 6] = [3, 0, 1, 2, 5, 4];
        for k in 0..npred.max(0) as usize {
            let p = pred.cast::<u8>().add(k * 32);
            let p_ref = &*p.cast::<CColPred>();
            let (col, op, nvals, vals) = (p_ref.col, p_ref.op, p_ref.nvals, p_ref.vals);
            let d = &cols[col as usize];
            if d.parent >= 0 || d.lane != 0 || (!d.path.is_null() && (*d.path) != 0) || d.attno <= 0
            {
                continue;
            }
            let mut att = d.attno;
            if !base_fields.keys.is_null() {
                att = core::ptr::read_unaligned(
                    base_fields.keys.cast::<i16>().add((att - 1) as usize),
                );
            }
            if att <= 0 {
                continue;
            }
            let mut atr = expr::F2AsAttrType {
                relation: stored_fields.heap_oid,
                number: i32::from(att),
                ..Default::default()
            };
            if sift_f2as_attr_type(&mut atr, err) != SiftStatus::Ok {
                return implied;
            }
            let (typ, tm, coll) = (atr.type_id, atr.typmod, atr.collation);
            let mut vr = expr::F2AsMakeVar {
                attribute: i32::from(att),
                typmod: tm,
                type_id: typ,
                collation: coll,
                ..Default::default()
            };
            if sift_f2as_make_var(&mut vr, err) != SiftStatus::Ok {
                return implied;
            }
            let var = vr.variable;
            let mut imp = false;
            if op as u32 == SIFT_COL_CMP_ISNULL || op as u32 == SIFT_COL_CMP_NOTNULL {
                let mut ntr = expr::F2AsNullTest {
                    is_null: op as u32 == SIFT_COL_CMP_ISNULL,
                    argument: (var).cast(),
                    ..Default::default()
                };
                let _ = sift_f2as_null_test(&mut ntr, err);
                imp = predicate_implied(ntr.test, predicate.cast(), err);
            } else {
                let mut tcr = expr::F2AsTypeCache {
                    type_id: typ,
                    ..Default::default()
                };
                let _ = sift_f2as_type_cache(&mut tcr, err);
                let (opf, opintype, eq_opr) = (tcr.family, tcr.input_type, tcr.equality);
                if opf != 0 && opintype != 0 {
                    let lhs = if opintype == typ {
                        var
                    } else {
                        let mut rr = expr::F2AsRelabel {
                            type_id: opintype,
                            collation: coll,
                            argument: (var).cast(),
                            ..Default::default()
                        };
                        let _ = sift_f2as_relabel(&mut rr, err);
                        rr.result.cast()
                    };
                    let mut tlr = expr::F2AsTypeLayout {
                        type_id: opintype,
                        ..Default::default()
                    };
                    let _ = sift_f2as_type_layout(&mut tlr, err);
                    let (el, eb_b, ea) = (tlr.length, tlr.by_value, tlr.alignment);
                    if (SIFT_COL_CMP_EQ as c_int..=SIFT_COL_CMP_GE as c_int).contains(&op)
                        && nvals == 1
                    {
                        let opno = if op as u32 == SIFT_COL_CMP_NE {
                            let mut nr = expr::F2AsTypeOid {
                                kind: 3,
                                oid: eq_opr,
                                ..Default::default()
                            };
                            let _ = sift_f2as_type_oid(&mut nr, err);
                            nr.result
                        } else {
                            let mut mr = expr::F2AsFamilyMember {
                                family: opf,
                                left_type: opintype,
                                right_type: opintype,
                                strategy: ST_TBL[(op - SIFT_COL_CMP_EQ as c_int) as usize],
                                ..Default::default()
                            };
                            let _ = sift_f2as_family_member(&mut mr, err);
                            mr.operator
                        };
                        let mut val = 0u64;
                        if opno != 0 && f2as_pred_val_datum(d, typ, vals, &mut val, err) {
                            let rhs = sift_f2as_make_const(opintype, coll, el, val, eb_b, err);
                            let mut opr = expr::F2AsOpClause {
                                operator: opno,
                                collation: coll,
                                left: (lhs).cast(),
                                right: (rhs).cast(),
                                ..Default::default()
                            };
                            let _ = sift_f2as_op_clause(&mut opr, err);
                            imp = predicate_implied(opr.clause, predicate.cast(), err);
                            if !imp
                                && typ == BOOLOID
                                && (op as u32 == SIFT_COL_CMP_EQ || op as u32 == SIFT_COL_CMP_NE)
                            {
                                let wt = (core::ptr::read_unaligned(vals.cast::<i64>()) != 0)
                                    == (op as u32 == SIFT_COL_CMP_EQ);
                                let clause = if wt {
                                    var
                                } else {
                                    let mut br = expr::F2AsBoolNot {
                                        expression: (var).cast(),
                                        ..Default::default()
                                    };
                                    let _ = sift_f2as_bool_not(&mut br, err);
                                    br.result.cast()
                                };
                                imp = predicate_implied(clause, predicate.cast(), err);
                            }
                        }
                    } else if (op as u32 == SIFT_COL_CMP_IN || op as u32 == SIFT_COL_CMP_NOTIN)
                        && (1..=256).contains(&nvals)
                    {
                        let opno = if op as u32 == SIFT_COL_CMP_IN {
                            eq_opr
                        } else {
                            let nr_oid = f2_type_oid(3, eq_opr, ptr::null_mut(), err);
                            nr_oid
                        };
                        let mut ar = expr::F2AsTypeOid {
                            kind: 10,
                            oid: opintype,
                            ..Default::default()
                        };
                        let _ = sift_f2as_type_oid(&mut ar, err);
                        let arrtype = ar.result;
                        let mut elems = [0u64; 256];
                        let mut aok = opno != 0 && arrtype != 0;
                        for j in 0..nvals as usize {
                            if !aok {
                                break;
                            }
                            aok = f2as_pred_val_datum(d, typ, vals.add(j), &mut elems[j], err);
                        }
                        if aok {
                            let mut car = expr::F2AsArrayMake {
                                values: (elems.as_mut_ptr()).cast(),
                                count: nvals,
                                element_type: opintype,
                                length: el,
                                by_value: eb_b,
                                alignment: ea,
                                ..Default::default()
                            };
                            let _ = sift_f2as_array_make(&mut car, err);
                            let rhs = sift_f2as_make_const(
                                arrtype,
                                coll,
                                -1,
                                car.array as u64,
                                false,
                                err,
                            );
                            let mut sar = expr::F2AsScalarArray {
                                operator: opno,
                                collation: coll,
                                use_or: op as u32 == SIFT_COL_CMP_IN,
                                left: (lhs).cast(),
                                right: (rhs).cast(),
                                ..Default::default()
                            };
                            let _ = sift_f2as_scalar_array(&mut sar, err);
                            imp = predicate_implied(sar.expression.cast(), predicate.cast(), err);
                        }
                    }
                }
            }
            if imp {
                implied = sift_r3_pg_bms_add(ptr::null_mut(), implied, k as c_int, &mut *err);
            }
        }
        implied
    }
}
pub unsafe extern "C" fn sift_preagg_stored_implied_preds(
    stored: *const sift_abi::handles::SiftPreaggStored,
    base: *mut sift_abi::HostRel,
    schema: *const sift_abi::handles::SiftColSchema,
    pred: *const sift_abi::handles::SiftColPred,
    npred: c_int,
) -> *mut sift_abi::PgBitmapset {
    let mut r = ptr::null_mut();
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            r = sift_r3_pg_preagg_stored_implied_preds(
                stored.cast(),
                base.cast(),
                schema.cast(),
                pred.cast(),
                npred,
                eb,
            );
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
        pg_rs_call(ptr::null_mut(), |eb| {
            let dr = &*dict;
            let mr_out = &mut *mask;
            let n = dr.n;
            let nw = (n + 63) >> 6;
            let cur_cx = f2_cur_mcxt();
            let _old_mcxt =
                sift_pg_base::pg::PgMcxtGuard::switch(if !pcx.is_null() { pcx } else { cur_cx });
            let bits = if nw > 0 {
                f2_palloc_in(ptr::null_mut(), nw as usize * 8, true, eb).cast::<u64>()
            } else {
                ptr::null_mut()
            };
            mr_out.dict = dict;
            mr_out.n = n;
            mr_out.null_pass = false;
            mr_out.bits = bits;
            drop(_old_mcxt);
            if crate::common::err_failed(eb) {
                return crate::common::err_status(eb);
            }
            let sc = f2_mcxt_create(2, cur_cx, c"sift_preagg_dpred", eb);
            if crate::common::err_failed(eb) {
                return crate::common::err_status(eb);
            }
            let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(sc);
            let node_m = dp.node.cast_mut();
            let mut mr = expr::F2AsMutate {
                node: node_m.cast(),
                attribute: i32::from(dp.attno),
                type_id: dp.typid,
                typmod: dp.typmod,
                collation: dp.collid,
                ..Default::default()
            };
            let _ = sift_f2as_mutate(&mut mr, eb);
            let mut ecr = expr::F2AsCreateContext {
                type_id: mr.type_id,
                ..Default::default()
            };
            let _ = sift_f2as_create_context(&mut ecr, eb);
            let (ec, pli) = (ecr.context, ecr.params);
            let mut ir = expr::F2AsInitExpr {
                expression: mr.result.cast(),
                ..Default::default()
            };
            let _ = sift_f2as_init_expr(&mut ir, eb);
            let es = ir.state;
            let mut ev = expr::F2AsEvalExpr {
                use_context: false,
                state: es.cast(),
                context: ec.cast(),
                ..Default::default()
            };
            if sift_f2as_eval_expr(&mut ev, eb) == SiftStatus::Ok {
                mr_out.null_pass = !ev.is_null && (ev.datum as u8) != 0;
            }
            let offs = opt_slice(dr.off, n as usize + 1);
            let bits_sl = opt_slice_mut(bits, nw as usize);
            for code in 0..n {
                if crate::common::err_failed(eb) {
                    break;
                }
                let cu = code as usize;
                let o0 = offs[cu];
                let o1 = offs[cu + 1];
                let bp_m = dr.bytes.add(o0 as usize).cast_mut();
                let mut tr = expr::F2AsTextDatum {
                    data: bp_m.cast(),
                    length: (o1 - o0) as c_int,
                    ..Default::default()
                };
                if sift_f2as_text_datum(&mut tr, eb) != SiftStatus::Ok {
                    break;
                }
                let t_ptr = core::ptr::with_exposed_provenance_mut(tr.datum as usize);
                let mut rr = expr::F2AsResetContext {
                    free_context: false,
                    context: ec.cast(),
                };
                let _ = sift_f2as_reset_context(&mut rr, eb);
                sift_f2as_set_param(pli.cast(), tr.datum);
                if sift_f2as_eval_expr(&mut ev, eb) == SiftStatus::Ok
                    && !ev.is_null
                    && (ev.datum as u8) != 0
                {
                    bits_sl[(code >> 6) as usize] |= 1u64 << (code & 63);
                }
                pfree(t_ptr);
            }
            let mut fr = expr::F2AsResetContext {
                free_context: true,
                context: (ec).cast(),
            };
            let _ = sift_f2as_reset_context(&mut fr, eb);
            drop(_old_mcxt);
            sift_f2as_pg_mcxt_delete(sc, eb);
            crate::common::err_status(eb)
        });
    }
}
unsafe fn predicate_implied(
    predicate: *mut c_void,
    clauses: *mut sift_abi::PgList,
    err: *mut SiftErrBuf,
) -> bool {
    let mut request = expr::F2AsImplied {
        predicate: predicate.cast(),
        clauses: clauses.cast(),
        ..Default::default()
    };
    let _ = unsafe { sift_f2as_implied(&mut request, err) };
    request.implied
}
