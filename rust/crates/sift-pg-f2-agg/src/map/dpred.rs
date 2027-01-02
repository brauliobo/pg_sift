use crate::common::{call_eb, closed};
use crate::common::{pfree, sift_agg_pgexpr_exec};
use crate::consts::MJ_SRC_ELEM0;
use crate::consts::{SIFT_AGG_MAX_KEYS, SIFT_PDIM_DATE_DAY};
use crate::leaf::pg_context::sift_r3_pg_bms_add;
use crate::leaf::pg_req::{
    expr, f2_cur_mcxt, f2_palloc_in, f2_type_oid, scan, sift_f2as_array_make, sift_f2as_attr_type, sift_f2as_bool_not,
    sift_f2as_create_context, sift_f2as_eval_expr, sift_f2as_family_member, sift_f2as_implied, sift_f2as_init_expr,
    sift_f2as_make_const, sift_f2as_make_var, sift_f2as_mutate, sift_f2as_null_test, sift_f2as_op_clause,
    sift_f2as_relabel, sift_f2as_reset_context, sift_f2as_scalar_array, sift_f2as_set_param, sift_f2as_text_datum,
    sift_f2as_type_cache, sift_f2as_type_layout, sift_f2as_type_oid,
};
use crate::map::abi::CMapAggPgIn;
use crate::map::abi::{CMapPreagg, CSiftAggExec, CSiftPreaggStored};
use crate::map::dim::init::sift_pg_map_pgexpr_vars;
use crate::map::dim::jexpr::open_rcol_expr;
use crate::preagg::cells::view::StoredCell;
use crate::preagg::dist::bind::sift_agg_preagg_cell_month;
use crate::preagg::dist::{CSiftPreaggDictMask, CSiftPreaggDictPred};
use crate::preagg::elem_month::pay_str;
use crate::two::core::abi_ops::cell_day;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::agg::SVEC_DATUM;
use sift_abi::calendar::month_first_day;
use sift_abi::col::{
    SIFT_COL_CMP_EQ, SIFT_COL_CMP_GE, SIFT_COL_CMP_IN, SIFT_COL_CMP_ISNULL, SIFT_COL_CMP_NE, SIFT_COL_CMP_NOTIN,
    SIFT_COL_CMP_NOTNULL, SIFT_COLS_F4, SIFT_COLS_F8, SIFT_COLS_INT, SIFT_COLS_STR,
};
use sift_abi::pg::{
    BOOLOID, DATEOID, FLOAT4OID, FLOAT8OID, INT2OID, INT4OID, INT8OID, TEXTOID, TIMESTAMPOID, TIMESTAMPTZOID,
    VARCHAROID,
};
use sift_host::SiftError;
use sift_pg_agg_abi::svec_typed::SvecMut;
use sift_pg_agg_exec::abi::spec::CSiftAggSpec;
use sift_pg_agg_exec::shared::sys::crt_expr_eval::CSiftAggPgExpr;
use sift_pg_agg_plan::plan::consts::SSC_STR;
use sift_pg_agg_plan::plan::views::StarDimView;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::error::pg_try;
use sift_pg_base::pg::{
    PgMcxtGuard,
    mcxt::{host_mcxt_delete, mcxt_create_small_here},
    mem::alloc_typed_in,
};
use sift_pg_f2_storage::storage::l0::zone_verdict::{SiftColDef, SiftColPred, SiftColValue};
use sift_pg_table::col::api::SiftColSchema;
/* ---- 3. map_preagg_dim_cell / preagg_source_pred / preagg_pred_dpred ---- */
#[inline]
unsafe fn f2as_gather_pay(
    dim: StarDimView<'_>,
    dr: u32,
    used: u32,
    vec_base: *const u8,
    valid_base: *const *mut u64,
    n: u32,
) -> Result<(), SiftError> {
    use sift_pg_agg_exec::{CSiftStrView, CSiftVec};
    unsafe {
        let mut mask = used;
        let nu = n as usize;
        let nword = (n >> 6) as usize;
        let vec_p: *const CSiftVec = vec_base.cast();
        while mask != 0 {
            let p = mask.trailing_zeros() as usize;
            mask &= mask - 1;
            let v = &opt_slice(vec_p, p + 1)[p];
            let mut dst = SvecMut::from_raw(v.ty(), v.data_mut_ptr(), nu + 1)?;
            let valid = if let SvecMut::StrView(xs) = dst {
                let sv = if dr == 0 { None } else { pay_str(dim, p, dr - 1) };
                xs[nu].write(sv.unwrap_or_else(CSiftStrView::empty));
                sv.is_some()
            } else {
                let value = if dr == 0 { None } else { dim.value(p, dr - 1) };
                let (valid, bits) = (value.is_some(), value.unwrap_or(0));
                let val = if valid && v.ty() == SVEC_DATUM && dim.pay_class(p) == Some(SSC_STR) {
                    dim.as_raw().arena.add(bits as usize) as u64
                } else {
                    bits
                };
                dst.write_scalar(nu, val)?;
                valid
            };
            if valid {
                let vp = opt_slice(valid_base, p + 1)[p];
                opt_slice_mut(vp, nword + 1)[nword] |= 1u64 << (n & 63);
            }
        }
        Ok(())
    }
}
pub(crate) fn map_dim_cell(
    state: &mut CMapPreagg<'_>,
    cell: StoredCell<'_>,
    n: u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let u = state.run;
        let out = u.out();
        let cd = cell.cube();
        let nattr = state.dim_ctx.nattr.max(0) as usize;
        let nu = n as usize;
        let nword = (n >> 6) as usize;
        let nbit = 1u64 << (n & 63);
        let put_scalar = |v: &sift_pg_agg_exec::CSiftVec, bits: u64| {
            SvecMut::from_raw(v.ty(), v.data_mut_ptr(), nu + 1)?.write_scalar(nu, bits)
        };
        for i in 0..nattr {
            let req_idx = state.dim_ctx.attr[i].req_idx as usize;
            let slot = state.dim_ctx.attr[i].slot;
            let d = state.pb.db.req[req_idx].dim;
            let is_month = state.pb.db.req[req_idx].is_month;
            if d >= 0 {
                if cell.is_null(d) {
                    continue;
                }
                let mut dict = None;
                let key = if is_month {
                    let mon = sift_agg_preagg_cell_month(cd, &cell, d);
                    i64::from(month_first_day(mon))
                } else {
                    dict = Some(&state.pb.dict[d as usize]);
                    if cd.dim_kind[d as usize] == SIFT_PDIM_DATE_DAY {
                        i64::from(cell_day(cd, &cell, d as usize))
                    } else {
                        cell.keys[d as usize]
                    }
                };
                crate::preagg::elem::dicts::sift_agg_preagg_dict_str_vec(&*out.vec(slot), dict, key, n)?;
                out.mark_valid(slot, nu);
            } else if !state.req_const_null[req_idx] {
                let cv = state.req_const_val[req_idx];
                put_scalar(&*out.vec(slot), cv as u64)?;
                out.mark_valid(slot, nu);
            }
        }
        if state.dim_ctx.month_shifted {
            if let Some(Some(d0)) = crate::map::dim::sift_agg_map_month_start_of_cell(state, cell) {
                if state.dim_ctx.month_in_jexpr {
                    if let Some(iv) = crate::map::dim::month_shift(state, state.period_row) {
                        let mut shifted: i32 = 0;
                        if !sift_pg_agg_exec::unnest::leaf::sift_agg_shift_date(d0, &iv, &mut shifted) {
                            return Err(sift_host::SiftError::invariant(
                                "sift: map preagg shifted date overflowed verified range",
                            ));
                        }
                        opt_slice_mut(state.dim_ctx.shift_data, nu + 1)[nu] = i64::from(shifted);
                        opt_slice_mut(state.dim_ctx.shift_valid, nword + 1)[nword] |= nbit;
                    }
                } else {
                    out.put_i64(state.dim_ctx.month_date_slot, nu, i64::from(d0));
                }
            }
        }
        let ldim = state.dim_ctx.ldim;
        let lused = state.dim_ctx.ldim_pay_used;
        if ldim >= 0 && lused != 0 {
            f2as_gather_pay(
                u.dim(ldim),
                state.dim_ctx.ldim_row,
                lused,
                (&raw const state.dim_ctx.lvec).cast(),
                (&raw const state.dim_ctx.lvalid).cast(),
                n,
            )?;
        }
        let kdim = state.dim_ctx.kdim;
        let kused = state.dim_ctx.kdim_pay_used;
        let krow = state.dim_ctx.kdim_row;
        if kdim >= 0 && kused != 0 && krow != 0 {
            f2as_gather_pay(
                u.dim(kdim),
                krow,
                kused,
                (&raw const state.dim_ctx.kvec).cast(),
                (&raw const state.dim_ctx.kvalid).cast(),
                n,
            )?;
        }
        Ok(())
    }
}
pub(crate) unsafe fn map_dim_open_pgexpr(
    spec: *const CSiftAggSpec,
    e: *mut c_void,
    vars: *mut sift_abi::PgList,
    pin: &[CMapAggPgIn],
    cache_slot: *mut *mut *mut CSiftAggPgExpr,
    ncache: c_int,
    idx: c_int,
) -> Result<(*mut c_void, bool), SiftError> {
    unsafe {
        let exec = (*spec).exec.cast::<CSiftAggExec>();
        let ps = if exec.is_null() { ptr::null_mut() } else { (*exec).ps };
        let restype = expr_base_type(&*e.cast::<sift_abi::PgNode>())?;
        let open = |cx: *mut sift_abi::HostMemCtx, ps: *mut sift_pg_sys::pg::PlanState| {
            let mut opened = ptr::null_mut();
            let nin = pin.len() as c_int;
            pg_try(|eb| {
                let pin = pin.as_ptr().cast_mut().cast();
                scan::sift_pg_f2scan_agg_pgexpr_open(cx, ps, e.cast(), vars.cast(), &raw mut opened, pin, nin, eb)
            })?;
            (*opened.cast::<CSiftAggPgExpr>()).restype = restype;
            Ok::<*mut c_void, SiftError>(opened.cast())
        };
        if !sift_agg_pgexpr_exec(e.cast()) {
            return Ok((open(f2_cur_mcxt().cast(), ptr::null_mut())?, true));
        }
        if ps.is_null() || cache_slot.is_null() {
            return Ok((ptr::null_mut(), false));
        }
        let ncache = ncache.max(1) as usize;
        let estate = sift_pg_base::sys::pg_planstate_state(ps.cast());
        let query_cx: *mut sift_abi::HostMemCtx = sift_pg_base::sys::pg_estate_query_cxt(estate.cast()).cast();
        if (*cache_slot).is_null() {
            *cache_slot =
                call_eb(|eb| f2_palloc_in(query_cx, ncache * size_of::<*mut CSiftAggPgExpr>(), true, eb))?.cast();
        }
        let cached = &mut opt_slice_mut(*cache_slot, ncache)[idx as usize];
        if cached.is_null() {
            let _query_cx = sift_pg_base::pg::PgMcxtGuard::switch(query_cx);
            *cached = open(query_cx, ps.cast())?.cast();
        }
        Ok(((*cached).cast(), false))
    }
}
fn expr_base_type(e: &sift_abi::PgNode) -> Result<u32, sift_host::SiftError> {
    unsafe {
        let mut of_expr = expr::F2AsTypeOid { kind: 1, node: ptr::from_ref(e).cast_mut().cast(), ..Default::default() };
        pg_try(|eb| sift_f2as_type_oid(&mut of_expr, eb))?;
        call_eb(|eb| f2_type_oid(0, of_expr.result, ptr::null_mut(), eb))
    }
}
pub(crate) fn map_dim_init_resid(state: &mut CMapPreagg<'_>) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let resid = state.run.ext().resid;
        if !state.list_ext.is_null() || resid.is_null() {
            return Ok(true);
        }
        let cache_slot = match state.run.spec().exec.cast::<CSiftAggExec>().as_mut() {
            Some(exec) => (&raw mut exec.map_resid).cast(),
            None => ptr::null_mut(),
        };
        let quals = sift_pg_base::pg::ast::list_iter_ptr::<c_void>(resid.cast());
        let nquals = quals.len() as c_int;
        for (i, qual) in quals.enumerate() {
            let slot = state.dim_ctx.nresid as usize;
            if slot >= SIFT_AGG_MAX_KEYS || expr_base_type(&*qual.cast::<sift_abi::PgNode>())? != BOOLOID {
                return Ok(false);
            }
            let mut vars = ptr::null_mut();
            if !sift_pg_map_pgexpr_vars(qual.cast::<sift_abi::PgNode>().as_ref(), &mut vars)? {
                return Ok(false);
            }
            let Some(opened) = open_rcol_expr(state, qual, vars, cache_slot, nquals, i as c_int)? else {
                return Ok(false);
            };
            state.dim_ctx.resid_uses_elem0 |= opened.src_kind[..opened.nin as usize].contains(&MJ_SRC_ELEM0);
            state.dim_ctx.resid[slot] = opened;
            state.dim_ctx.nresid += 1;
        }
        Ok(true)
    }
}
fn f2as_pred_val_datum(d: &SiftColDef, typ: u32, vr: &SiftColValue, out: &mut u64) -> Result<bool, SiftError> {
    unsafe {
        if vr.isnull || vr.overflow {
            return Ok(false);
        }
        if d.store == SIFT_COLS_INT {
            let iv = vr.v.i;
            let val = match typ {
                BOOLOID | INT2OID | INT4OID | DATEOID | INT8OID | TIMESTAMPOID | TIMESTAMPTZOID => {
                    sift_abi::datum::from_int(typ, iv) as u64
                }
                _ => return Ok(false),
            };
            *out = val;
            return Ok(true);
        }
        if d.store == SIFT_COLS_F4 && typ == FLOAT4OID {
            *out = sift_pg_base::pg::float4::datum(vr.v.f) as u64;
            return Ok(true);
        }
        if d.store == SIFT_COLS_F8 && typ == FLOAT8OID {
            *out = vr.v.f.to_bits();
            return Ok(true);
        }
        if d.store == SIFT_COLS_STR && (typ == TEXTOID || typ == VARCHAROID) {
            let s_m = vr.v.s.cast_mut();
            let mut r = expr::F2AsTextDatum { data: s_m.cast(), length: vr.len as c_int, ..Default::default() };
            pg_try(|eb| sift_f2as_text_datum(&mut r, eb))?;
            *out = r.datum;
            return Ok(true);
        }
        Ok(false)
    }
}
pub unsafe fn sift_r3_pg_preagg_stored_implied_preds(
    stored: *const CSiftPreaggStored,
    base: *mut u8,
    cols: &[SiftColDef],
    preds: &[SiftColPred],
) -> Result<*mut sift_abi::PgBitmapset, SiftError> {
    unsafe {
        let sidx: *mut c_void = (&*stored).index.cast();
        let stored_fields = crate::common::relation_fields(&*sidx.cast())?;
        let base_fields = crate::common::relation_fields(&*base.cast())?;
        let predicate = stored_fields.predicate;
        if predicate.is_null() {
            return Ok(ptr::null_mut());
        }
        let mut implied: *mut sift_abi::PgBitmapset = ptr::null_mut();
        const ST_TBL: [c_int; 6] = [3, 0, 1, 2, 5, 4];
        for (k, p_ref) in preds.iter().enumerate() {
            let (col, op, nvals, vals) = (p_ref.col, p_ref.op, p_ref.nvals, p_ref.vals);
            let d = &cols[col as usize];
            if d.parent >= 0 || d.lane != 0 || !d.path_bytes().is_empty() || d.attno <= 0 {
                continue;
            }
            let mut att = d.attno;
            if !base_fields.keys.is_null() {
                att = core::ptr::read_unaligned(base_fields.keys.cast::<i16>().add((att - 1) as usize));
            }
            if att <= 0 {
                continue;
            }
            let mut atr =
                expr::F2AsAttrType { relation: stored_fields.heap_oid, number: i32::from(att), ..Default::default() };
            pg_try(|eb| sift_f2as_attr_type(&mut atr, eb))?;
            let (typ, tm, coll) = (atr.type_id, atr.typmod, atr.collation);
            let mut vr = expr::F2AsMakeVar {
                attribute: i32::from(att),
                typmod: tm,
                type_id: typ,
                collation: coll,
                ..Default::default()
            };
            pg_try(|eb| sift_f2as_make_var(&mut vr, eb))?;
            let var = vr.variable;
            let mut imp = false;
            if op == SIFT_COL_CMP_ISNULL || op == SIFT_COL_CMP_NOTNULL {
                let mut ntr = expr::F2AsNullTest {
                    is_null: op == SIFT_COL_CMP_ISNULL,
                    argument: (var).cast(),
                    ..Default::default()
                };
                pg_try(|eb| sift_f2as_null_test(&mut ntr, eb))?;
                imp = predicate_implied(ntr.test, predicate.cast())?;
            } else {
                let mut tcr = expr::F2AsTypeCache { type_id: typ, ..Default::default() };
                pg_try(|eb| sift_f2as_type_cache(&mut tcr, eb))?;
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
                        pg_try(|eb| sift_f2as_relabel(&mut rr, eb))?;
                        rr.result.cast()
                    };
                    let mut tlr = expr::F2AsTypeLayout { type_id: opintype, ..Default::default() };
                    pg_try(|eb| sift_f2as_type_layout(&mut tlr, eb))?;
                    let (el, eb_b, ea) = (tlr.length, tlr.by_value, tlr.alignment);
                    if (SIFT_COL_CMP_EQ..=SIFT_COL_CMP_GE).contains(&op) && nvals == 1 {
                        let opno = if op == SIFT_COL_CMP_NE {
                            let mut nr = expr::F2AsTypeOid { kind: 3, oid: eq_opr, ..Default::default() };
                            pg_try(|eb| sift_f2as_type_oid(&mut nr, eb))?;
                            nr.result
                        } else {
                            let mut mr = expr::F2AsFamilyMember {
                                family: opf,
                                left_type: opintype,
                                right_type: opintype,
                                strategy: ST_TBL[(op - SIFT_COL_CMP_EQ) as usize],
                                ..Default::default()
                            };
                            pg_try(|eb| sift_f2as_family_member(&mut mr, eb))?;
                            mr.operator
                        };
                        let mut val = 0u64;
                        if opno != 0 && f2as_pred_val_datum(d, typ, &*vals, &mut val)? {
                            let rhs = call_eb(|eb| sift_f2as_make_const(opintype, coll, el, val, eb_b, eb))?;
                            let mut opr = expr::F2AsOpClause {
                                operator: opno,
                                collation: coll,
                                left: (lhs).cast(),
                                right: (rhs).cast(),
                                ..Default::default()
                            };
                            pg_try(|eb| sift_f2as_op_clause(&mut opr, eb))?;
                            imp = predicate_implied(opr.clause, predicate.cast())?;
                            if !imp && typ == BOOLOID && (op == SIFT_COL_CMP_EQ || op == SIFT_COL_CMP_NE) {
                                let wt = ((*vals).v.i != 0) == (op == SIFT_COL_CMP_EQ);
                                let clause = if wt {
                                    var
                                } else {
                                    let mut br = expr::F2AsBoolNot { expression: (var).cast(), ..Default::default() };
                                    pg_try(|eb| sift_f2as_bool_not(&mut br, eb))?;
                                    br.result.cast()
                                };
                                imp = predicate_implied(clause, predicate.cast())?;
                            }
                        }
                    } else if (op == SIFT_COL_CMP_IN || op == SIFT_COL_CMP_NOTIN) && (1..=256).contains(&nvals) {
                        let opno = if op == SIFT_COL_CMP_IN {
                            eq_opr
                        } else {
                            let nr_oid = call_eb(|eb| f2_type_oid(3, eq_opr, ptr::null_mut(), eb))?;
                            nr_oid
                        };
                        let mut ar = expr::F2AsTypeOid { kind: 10, oid: opintype, ..Default::default() };
                        pg_try(|eb| sift_f2as_type_oid(&mut ar, eb))?;
                        let arrtype = ar.result;
                        let mut elems = [0u64; 256];
                        let mut aok = opno != 0 && arrtype != 0;
                        for j in 0..nvals as usize {
                            if !aok {
                                break;
                            }
                            aok = f2as_pred_val_datum(d, typ, &*vals.add(j), &mut elems[j])?;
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
                            pg_try(|eb| sift_f2as_array_make(&mut car, eb))?;
                            let rhs =
                                call_eb(|eb| sift_f2as_make_const(arrtype, coll, -1, car.array as u64, false, eb))?;
                            let mut sar = expr::F2AsScalarArray {
                                operator: opno,
                                collation: coll,
                                use_or: op == SIFT_COL_CMP_IN,
                                left: (lhs).cast(),
                                right: (rhs).cast(),
                                ..Default::default()
                            };
                            pg_try(|eb| sift_f2as_scalar_array(&mut sar, eb))?;
                            imp = predicate_implied(sar.expression.cast(), predicate.cast())?;
                        }
                    }
                }
            }
            if imp {
                implied = call_eb(|eb| sift_r3_pg_bms_add(ptr::null_mut(), implied, k as c_int, eb))?;
            }
        }
        Ok(implied)
    }
}
pub unsafe extern "C" fn sift_preagg_stored_implied_preds(
    stored: *const sift_abi::handles::SiftPreaggStored,
    base: *mut sift_abi::HostRel,
    schema: *const sift_abi::handles::SiftColSchema,
    pred: *const sift_abi::handles::SiftColPred,
    npred: c_int,
) -> *mut sift_abi::PgBitmapset {
    unsafe {
        crate::preagg::core::host::run_pg_res(ptr::null_mut(), || {
            sift_r3_pg_preagg_stored_implied_preds(
                stored.cast(),
                base.cast(),
                schema.cast::<SiftColSchema>().as_ref().map_or(&[], SiftColSchema::cols),
                opt_slice(pred.cast(), npred.max(0) as usize),
            )
        })
    }
}
pub(crate) fn sift_agg_preagg_dpred_eval_mask(
    dp: &CSiftPreaggDictPred,
    dict: &sift_pg_agg_exec::CSiftGranuleDict,
    owner: &sift_abi::HostMemCtx,
) -> Result<CSiftPreaggDictMask, SiftError> {
    unsafe {
        let n = dict.n;
        let nw = n.div_ceil(64) as usize;
        let bits = if nw == 0 { ptr::null_mut() } else { alloc_typed_in::<u64>(owner.as_ptr(), nw, true)? };
        let sc = mcxt_create_small_here(c"sift_preagg_dpred")?;
        let result = (|| {
            let _guard = PgMcxtGuard::switch(sc);
            let node_m = dp.node.cast_mut();
            let mut mr = expr::F2AsMutate {
                node: node_m.cast(),
                attribute: i32::from(dp.attno),
                type_id: dp.typid,
                typmod: dp.typmod,
                collation: dp.collid,
                ..Default::default()
            };
            pg_try(|eb| sift_f2as_mutate(&mut mr, eb))?;
            let mut ecr = expr::F2AsCreateContext { type_id: mr.type_id, ..Default::default() };
            pg_try(|eb| sift_f2as_create_context(&mut ecr, eb))?;
            let (ec, pli) = (ecr.context, ecr.params);
            let result = (|| {
                let mut ir = expr::F2AsInitExpr { expression: mr.result.cast(), ..Default::default() };
                pg_try(|eb| sift_f2as_init_expr(&mut ir, eb))?;

                let mut ev = expr::F2AsEvalExpr {
                    use_context: false,
                    state: ir.state.cast(),
                    context: ec.cast(),
                    ..Default::default()
                };
                pg_try(|eb| sift_f2as_eval_expr(&mut ev, eb))?;
                let null_pass = !ev.is_null && (ev.datum as u8) != 0;
                let offs = opt_slice(dict.off, n as usize + 1);
                let words = opt_slice_mut(bits, nw);
                for code in 0..n as usize {
                    let mut rr = expr::F2AsResetContext { free_context: false, context: ec.cast() };
                    pg_try(|eb| sift_f2as_reset_context(&mut rr, eb))?;
                    let mut tr = expr::F2AsTextDatum {
                        data: dict.bytes.add(offs[code] as usize).cast_mut().cast(),
                        length: (offs[code + 1] - offs[code]) as c_int,
                        ..Default::default()
                    };
                    pg_try(|eb| sift_f2as_text_datum(&mut tr, eb))?;
                    sift_f2as_set_param(pli.cast(), tr.datum);
                    pg_try(|eb| sift_f2as_eval_expr(&mut ev, eb))?;
                    if !ev.is_null && (ev.datum as u8) != 0 {
                        words[code >> 6] |= 1u64 << (code & 63);
                    }
                    pfree(core::ptr::with_exposed_provenance_mut(tr.datum as usize));
                }
                Ok(CSiftPreaggDictMask { dict, n, null_pass, bits })
            })();
            let mut fr = expr::F2AsResetContext { free_context: true, context: ec.cast() };
            closed(result, pg_try(|eb| sift_f2as_reset_context(&mut fr, eb)))
        })();
        closed(result, host_mcxt_delete(sc))
    }
}
fn predicate_implied(predicate: *mut c_void, clauses: *mut sift_abi::PgList) -> Result<bool, SiftError> {
    let mut request = expr::F2AsImplied { predicate: predicate.cast(), clauses: clauses.cast(), ..Default::default() };
    pg_try(|eb| unsafe { sift_f2as_implied(&mut request, eb) })?;
    Ok(request.implied)
}
