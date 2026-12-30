use crate::common::pfree;
use crate::consts::{
    DATERANGEOID, F_LOWER_ANYRANGE, F_RANGE_CONTAINED_BY, F_RANGE_CONTAINS, F_RANGE_OVERLAPS,
    F_UPPER_ANYRANGE, RANGE_CONTAINS_ELEM_OID, SIFT_AGG_MAX_SETS, SIFT_COLW_R_CONTAINED,
    SIFT_COLW_R_CONTAINS, SIFT_COLW_R_ELEM, SIFT_COLW_R_OVERLAPS, TSRANGEOID, TSTZRANGEOID,
};
use crate::leaf::pg_context::{sift_r3_pg_list_len, sift_r3_pg_list_nth};
use crate::leaf::pg_req::{
    expr, f2_op_strat, f2_palloc_in, f2_rel_close, f2_type_oid, sift_f2as_card_view,
    sift_f2as_init_input, sift_f2as_shape_test, sift_f2as_time_bound, sift_f2as_type_cache,
    sift_f2as_zone_empty,
};
pub use crate::map::dpred::*;
use crate::scan::batch::bridge::CSiftColRelPrefix;
use crate::scan::zones::CSiftColPrune;
pub use crate::scan::zones_dyn::*;
use crate::source::qual_dim::sift_r3_rs_range_bound_limits;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::col::{
    SIFT_COL_CMP_GE, SIFT_COL_CMP_GT, SIFT_COL_CMP_IN, SIFT_COL_CMP_LE, SIFT_COL_CMP_LT,
    SIFT_COLD_LOSSY, SIFT_COLS_INT,
};
use sift_abi::pg::DATEOID;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_pg_agg_exec::abi::spec::CSiftAggSpec;
use sift_pg_agg_plan::plan::consts::SIFT_AGG_BQ_RELID;
use sift_pg_agg_plan::plan::{
    cost::model::SiftCardStatsView, expr::lower::CSiftAggInput, qual::time_bounds::CSiftTimeBound,
};
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_f2_storage::storage::abi::base::{CColDef, CColPred, CColValue};
use sift_pg_f2_storage::storage::abi::structs::CSiftColSchema;
/* ---- 1. agg/range_qual.c ---- */
#[inline]
fn col_def_is_range_shape(d: &CColDef) -> bool {
    d.lane == 0
        && d.r#type == sift_abi::col::SIFT_COLT_VARLENA
        && (d.flags & 0x0004) != 0
        && (d.flags & 0x0010) == 0
}
#[inline]
fn col_def_is_wide(d: &CColDef) -> bool {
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
    agg_input: &CSiftAggInput,
    schema: &CSiftColSchema,
    first: *const c_int,
    n: *const c_void,
    err: &mut SiftErrBuf,
) -> *const CColDef {
    unsafe {
        let (st, nr) = expr::read_node_info(crate::common::host_arg(n), err);
        if st != SiftStatus::Ok || nr.kind != 3 {
            return ptr::null();
        }
        if nr.identifier != SIFT_AGG_BQ_RELID
            || nr.metadata != 0
            || !matches!(nr.type_id, DATERANGEOID | TSRANGEOID | TSTZRANGEOID)
        {
            return ptr::null();
        }
        let is_table = agg_input.is_table;
        for a in 0..agg_input.nkeys.max(0) as usize {
            let ka: i32 = if is_table {
                (a + 1) as i32
            } else {
                i32::from(agg_input.keys[a])
            };
            let fa = *first.add(a + 1);
            if ka == nr.attribute && fa >= 0 {
                let d = schema.cols.add(fa as usize);
                return if is_table || col_def_is_range_shape(&*d) {
                    d
                } else {
                    ptr::null()
                };
            }
        }
        ptr::null()
    }
}
unsafe fn fill_bounds(preds: *mut CColPred, vals: *mut CColValue, col: i32, bounds: &[(i64, u32)]) {
    unsafe {
        let preds = crate::guard::opt_slice_mut(preds, bounds.len());
        let vals = crate::guard::opt_slice_mut(vals, bounds.len());
        for ((pred, val), &(value, op)) in preds.iter_mut().zip(vals).zip(bounds) {
            val.v_bits = value as u64;
            pred.col = col;
            pred.op = op as i32;
            pred.nvals = 1;
            pred.vals = val;
        }
    }
}
pub unsafe fn sift_r3_pg_agg_range_test(
    in_p: *const c_void,
    schema: *const sift_abi::handles::SiftColSchema,
    first: *const c_int,
    q: *const c_void,
    out: *mut c_void,
    err: &mut SiftErrBuf,
) -> bool {
    unsafe {
        let agg_input = &*in_p.cast::<CSiftAggInput>();
        let col_schema = &*schema.cast::<CSiftColSchema>();
        let out_ref = &mut *out.cast::<CSiftColPrune>();
        let (st, qr) = expr::read_node_info(crate::common::host_arg(q), err);
        if st != SiftStatus::Ok {
            return false;
        }
        if qr.kind == 1 {
            let args = qr.arguments;
            if sift_r3_pg_list_len(args.cast()) != 2 {
                return false;
            }
            let mut opno = qr.identifier;
            let mut arg = sift_r3_pg_list_nth(args.cast(), 0);
            let mut c = sift_r3_pg_list_nth(args.cast(), 1);
            let (st, mut ar) = expr::read_node_info(arg.cast(), err);
            if st != SiftStatus::Ok {
                return false;
            }
            if ar.kind == 4 {
                core::mem::swap(&mut arg, &mut c);
                opno = f2_type_oid(2, opno, ptr::null_mut(), err);
            }
            if opno == 0 {
                return false;
            }
            let (st, cr) = expr::read_node_info(c.cast(), err);
            if st != SiftStatus::Ok || cr.kind != 4 || cr.is_null {
                return false;
            }
            let (st, ar2) = expr::read_node_info(arg.cast(), err);
            if st != SiftStatus::Ok {
                return false;
            }
            ar = ar2;
            let is_table = agg_input.is_table;
            if ar.kind == 2 {
                if (ar.identifier != F_LOWER_ANYRANGE && ar.identifier != F_UPPER_ANYRANGE)
                    || ar.metadata != cr.identifier
                {
                    return false;
                }
                let farg0 = sift_r3_pg_list_nth(ar.arguments.cast(), 0);
                let Some(d) = f2as_range_col(agg_input, col_schema, first, farg0, err).as_ref()
                else {
                    return false;
                };
                let upper = ar.identifier == F_UPPER_ANYRANGE;
                let mut tcr = expr::F2AsTypeCache {
                    type_id: cr.identifier,
                    ..Default::default()
                };
                let _ = sift_f2as_type_cache(&mut tcr, err);
                let sr_st = f2_op_strat(opno, tcr.family, err);
                let v = if cr.identifier == DATEOID {
                    i64::from(cr.datum as i32)
                } else {
                    cr.datum as i64
                };
                let (mut lv, mut hv, mut ls, mut hs) = (0i64, 0i64, false, false);
                if !sift_r3_rs_range_bound_limits(
                    v, upper, sr_st, &mut lv, &mut hv, &mut ls, &mut hs,
                ) {
                    return false;
                }
                let values = f2_palloc_in(ptr::null_mut(), size_of::<[CColValue; 2]>(), true, err)
                    .cast::<CColValue>();
                let p = f2_palloc_in(ptr::null_mut(), size_of::<[CColPred; 2]>(), true, err)
                    .cast::<CColPred>();
                if crate::common::err_failed(err) {
                    return false;
                }
                let lane = i32::from(d.id) + if upper { 2 } else { 1 };
                let range_type = f2_type_oid(1, 0, farg0.cast(), err);
                let bounds = [
                    (lv, if ls { SIFT_COL_CMP_GT } else { SIFT_COL_CMP_GE }),
                    (hv, if hs { SIFT_COL_CMP_LT } else { SIFT_COL_CMP_LE }),
                ];
                fill_bounds(p, values, lane, &bounds);
                *out_ref = sift_pg_base::zero::FromZeros::new_zeroed();
                out_ref.preds = p;
                out_ref.npreds = 2;
                out_ref.range_head = if is_table { i32::from(d.id) + 1 } else { 0 };
                out_ref.range_type = range_type;
                return true;
            }
            let d_ptr = f2as_range_col(agg_input, col_schema, first, arg, err);
            let Some(d) = d_ptr.as_ref() else {
                return false;
            };
            let fn_oid = f2_type_oid(4, opno, ptr::null_mut(), err);
            let kind = match fn_oid {
                F_RANGE_OVERLAPS => SIFT_COLW_R_OVERLAPS,
                RANGE_CONTAINS_ELEM_OID => SIFT_COLW_R_ELEM,
                F_RANGE_CONTAINS => SIFT_COLW_R_CONTAINS,
                F_RANGE_CONTAINED_BY => SIFT_COLW_R_CONTAINED,
                _ => 0,
            };
            if kind != 0 {
                let range_type = f2_type_oid(1, 0, arg.cast(), err);
                let mut str_r = expr::F2AsShapeTest {
                    column: crate::common::host_arg(d_ptr),
                    type_id: range_type,
                    strategy: kind,
                    datum: cr.datum,
                    ..Default::default()
                };
                if sift_f2as_shape_test(&mut str_r, err) == SiftStatus::Ok
                    && str_r.alternatives == 1
                    && str_r.count > 0
                {
                    *out_ref = sift_pg_base::zero::FromZeros::new_zeroed();
                    out_ref.preds = str_r.predicates.cast();
                    out_ref.npreds = str_r.count;
                    out_ref.range_head = if is_table { i32::from(d.id) + 1 } else { 0 };
                    out_ref.range_type = range_type;
                    return true;
                }
            }
            return false;
        }
        if qr.kind == 5 || qr.kind == 6 {
            let any = qr.kind == 5;
            let args = qr.arguments;
            let nargs = sift_r3_pg_list_len(args.cast());
            let kids = f2_palloc_in(
                ptr::null_mut(),
                nargs.max(1) as usize * size_of::<CSiftColPrune>(),
                false,
                err,
            )
            .cast::<CSiftColPrune>();
            if crate::common::err_failed(err) {
                return false;
            }
            let mut n = 0;
            for a in sift_pg_base::pg::ast::list_iter_ptr::<c_void>(args.cast())
                .take(nargs.max(0) as usize)
            {
                if sift_r3_pg_agg_range_test(
                    in_p,
                    schema,
                    first,
                    a,
                    kids.add(n as usize).cast(),
                    err,
                ) {
                    n += 1;
                } else if any || crate::common::err_failed(err) {
                    return false;
                }
            }
            if n > 0 {
                *out_ref = sift_pg_base::zero::FromZeros::new_zeroed();
                out_ref.any = any;
                out_ref.kids = kids.cast();
                out_ref.nkids = n;
                return true;
            }
        }
        false
    }
}
unsafe fn f2as_sample_admits(
    view: *mut c_void,
    schema: &CSiftColSchema,
    test: &CSiftColPrune,
    g: u32,
    err: &mut SiftErrBuf,
) -> bool {
    unsafe {
        for pred in opt_slice(test.preds, test.npreds.max(0) as usize) {
            let col = pred.col;
            let d = schema.cols.add(col as usize);
            let mut r = expr::F2AsZoneEmpty {
                index: col,
                column: col - i32::from((*d).lane),
                sample: g,
                view: view.cast(),
                predicates: d.cast(),
                spec: crate::common::host_arg(core::ptr::from_ref(pred)),
                ..Default::default()
            };
            if sift_f2as_zone_empty(&mut r, err) != SiftStatus::Ok || r.empty {
                return false;
            }
        }
        for kid in opt_slice(test.kids, test.nkids.max(0) as usize) {
            if f2as_sample_admits(view, schema, kid, g, err) == test.any {
                return test.any;
            }
        }
        !test.any
    }
}
pub unsafe extern "C" fn sift_f2_agg_range_prune(
    indexoid: u32,
    quals: *const sift_abi::PgList,
) -> f64 {
    let mut share = 1.0f64;
    unsafe {
        pg_global::call(|eb| {
            let Some((rel, r_rel)) = crate::leaf::pg_req::f2_open_relation_with(
                indexoid,
                crate::leaf::pg_req::scan::sift_pg_f2scan_col_plan_rel,
                eb,
            ) else {
                return crate::common::err_status(eb);
            };
            let rel_prefix = &*r_rel.cast::<CSiftColRelPrefix>();
            let schema = &*rel_prefix.schema.cast::<CSiftColSchema>();
            let first = rel_prefix.first;
            let in_buf = f2_palloc_in(ptr::null_mut(), 10_632, true, eb);
            if crate::common::err_failed(eb) {
                return crate::common::err_status(eb);
            }
            let mut ir = expr::F2AsInitInput {
                input: in_buf.cast(),
                relation: rel.cast(),
            };
            let _ = sift_f2as_init_input(&mut ir, eb);
            let mut tests: [CSiftColPrune; SIFT_AGG_MAX_SETS] =
                sift_pg_base::zero::FromZeros::new_zeroed();
            let mut n = 0;
            for q in sift_pg_base::pg::ast::list_iter_ptr::<c_void>(quals.cast()) {
                if n >= SIFT_AGG_MAX_SETS {
                    break;
                }
                if sift_r3_pg_agg_range_test(
                    in_buf,
                    ptr::from_ref(schema).cast(),
                    first,
                    q,
                    (&raw mut tests[n]).cast(),
                    eb,
                ) {
                    n += 1;
                }
            }
            if n > 0 && !crate::common::err_failed(eb) {
                let mut cv = expr::F2AsCardView {
                    relid: indexoid,
                    required: false,
                    ..Default::default()
                };
                if sift_f2as_card_view(&mut cv, eb) == SiftStatus::Ok && !cv.view.is_null() {
                    let ns: u32 = (*cv.view.cast::<SiftCardStatsView>()).n_sample;
                    if ns > 0 {
                        let mut keep = 0u32;
                        for g in 0..ns {
                            if tests[..n]
                                .iter()
                                .all(|t| f2as_sample_admits(cv.view.cast(), schema, t, g, eb))
                            {
                                keep += 1;
                            }
                        }
                        share = f64::from(keep.max(1)) / f64::from(ns);
                    }
                }
            }
            pfree(in_buf.cast());
            f2_rel_close(0, rel.cast(), 1, eb)
        });
    }
    share
}
pub unsafe fn sift_r3_pg_agg_time_bound_zones(
    spec: *const sift_abi::handles::SiftAggSpec,
    in_p: *const c_void,
    schema: *const CSiftColSchema,
    first: *const c_int,
    params: *mut c_void,
    zones: *mut c_void,
    n_io: *mut c_int,
    err: &mut SiftErrBuf,
) {
    unsafe {
        let agg_input = &*in_p.cast::<CSiftAggInput>();
        let col_schema = &*schema;
        let agg_spec = &*spec.cast::<CSiftAggSpec>();
        let vqual = agg_spec.vqual;
        let vqual_prune_n: c_int = agg_spec.vqual_prune_n;
        let is_table = agg_input.is_table;
        let nkeys = agg_input.nkeys;
        let mut safe_att = 0i16;
        let mut safe_type = 0u32;
        let mut safe_allow_inf = true;
        let mut safe_lo = 0i64;
        let mut safe_hi = 0i64;
        for (i_u, vq) in sift_pg_base::pg::ast::list_iter_ptr::<c_void>(vqual.cast()).enumerate() {
            let i = i_u as c_int;
            if (*n_io) >= SIFT_AGG_MAX_SETS as i32 {
                break;
            }
            let mut tb: CSiftTimeBound = sift_pg_base::zero::FromZeros::new_zeroed();
            let mut tr = expr::F2AsTimeBound {
                expression: vq.cast(),
                spec: params.cast(),
                bound: (&raw mut tb).cast(),
                ..Default::default()
            };
            if sift_f2as_time_bound(&mut tr, err) != SiftStatus::Ok {
                return;
            }
            if !tr.valid {
                if i >= vqual_prune_n {
                    break;
                }
                continue;
            }
            let tb_att = tb.attno as i16;
            if i >= vqual_prune_n {
                if !tb.may_raise {
                    break;
                }
                if safe_att == 0 {
                    safe_att = tb_att;
                    safe_type = tb.vartype;
                    safe_lo = tb.safe_lo;
                    safe_hi = tb.safe_hi;
                    safe_allow_inf = tb.safe_allow_inf;
                } else if safe_att != tb_att || safe_type != tb.vartype {
                    break;
                } else {
                    safe_lo = safe_lo.max(tb.safe_lo);
                    safe_hi = safe_hi.min(tb.safe_hi);
                    safe_allow_inf &= tb.safe_allow_inf;
                }
                if safe_lo > safe_hi {
                    break;
                }
            }
            let mut att = 0;
            if tb_att > 0 {
                if is_table {
                    att = if i32::from(tb_att) <= nkeys {
                        i32::from(tb_att)
                    } else {
                        0
                    };
                } else {
                    for k in 0..nkeys.max(0) as usize {
                        if agg_input.keys[k] == tb_att {
                            att = (k + 1) as c_int;
                            break;
                        }
                    }
                }
            }
            let mut leaf = -1;
            if att > 0 {
                let fa = *first.add(att as usize);
                if fa >= 0 && fa < col_schema.ncols {
                    let d = &*col_schema.cols.add(fa as usize);
                    if d.parent < 0
                        && d.lane == 0
                        && d.store == SIFT_COLS_INT
                        && !col_def_is_wide(d)
                        && (d.flags & SIFT_COLD_LOSSY) == 0
                    {
                        leaf = fa;
                    }
                }
            }
            if leaf < 0 {
                continue;
            }
            let mut zone: CSiftColPrune = sift_pg_base::zero::FromZeros::new_zeroed();
            if tb.empty {
                let p = f2_palloc_in(ptr::null_mut(), size_of::<CColPred>(), true, err)
                    .cast::<CColPred>();
                if crate::common::err_failed(err) {
                    return;
                }
                let pred = &mut *p;
                pred.col = leaf;
                pred.op = SIFT_COL_CMP_IN as i32;
                zone.preds = p;
                zone.npreds = 1;
            } else if tb.has_lo || tb.has_hi {
                let preds = f2_palloc_in(ptr::null_mut(), size_of::<[CColPred; 2]>(), true, err)
                    .cast::<CColPred>();
                let vals = f2_palloc_in(ptr::null_mut(), size_of::<[CColValue; 2]>(), true, err)
                    .cast::<CColValue>();
                if crate::common::err_failed(err) {
                    return;
                }
                let bounds = [(tb.lo, SIFT_COL_CMP_GE), (tb.hi, SIFT_COL_CMP_LT)];
                let bounds = &bounds[usize::from(!tb.has_lo)..=usize::from(tb.has_hi)];
                fill_bounds(preds, vals, leaf, bounds);
                zone.preds = preds;
                zone.npreds = bounds.len() as c_int;
            } else {
                continue;
            }
            if i >= vqual_prune_n || tb.may_raise {
                zone.has_safe_guard = true;
                zone.safe_col = leaf;
                (
                    zone.safe_type,
                    zone.safe_allow_inf,
                    zone.safe_lo,
                    zone.safe_hi,
                ) = if i >= vqual_prune_n {
                    (safe_type, safe_allow_inf, safe_lo, safe_hi)
                } else {
                    (tb.vartype, tb.safe_allow_inf, tb.safe_lo, tb.safe_hi)
                };
            }
            zones
                .cast::<CSiftColPrune>()
                .add(*n_io as usize)
                .write_unaligned(zone);
            *n_io += 1;
        }
    }
}
