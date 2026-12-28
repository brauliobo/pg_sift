use super::agg_zones::{col_def_is_wide, index_col};
use crate::common::{err_failed, err_status, host_alloc_in};
use crate::consts::BT_EQUAL_STRATEGY;
use crate::scan::bridge::{scan_set_ext_preds_impl, scan_set_ext_recheck_impl};
use crate::scan::fill::pg_scan::{
    CF2ScanRelMeta, CF2ZoneClauseInfo, SiftPgZonesEvalOpArgs, pg_list_nth,
    sift_f2e_pg_collate_is_c, sift_f2e_pg_collation_ascii_lower,
    sift_f2e_pg_collation_deterministic, sift_pg_scan_rel_meta, sift_pg_zones_eval_op,
    sift_pg_zones_unpack_clause, sift_r3_pred_key_value_try,
};
use core::ffi::{c_char, c_int};
use core::mem::size_of;
use core::ptr;
use sift_abi::col::{
    SIFT_COL_CMP_EQ, SIFT_COL_CMP_IIN, SIFT_COL_CMP_IN, SIFT_COL_CMP_ISNULL, SIFT_COL_CMP_NOTNULL,
    SIFT_COLS_F4, SIFT_COLS_F8, SIFT_COLS_INT, SIFT_COLS_STR, SIFT_COLT_BOOL,
};
use sift_abi::pg::{
    BOOLOID, FLOAT4OID, FLOAT8OID, INT2OID, INT4OID, INT8OID, NUMERICOID, TEXTOID, VARCHAROID,
};
use sift_abi::{HostRel, SiftErrBuf};
use sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftAggSpec;
use sift_pg_agg_plan::plan::expr::lower::CSiftAggInput;
use sift_pg_base::abi::SIFT_AGG_BQ_RELID;
use sift_pg_base::abi::consts::{
    BT_GREATER_STRATEGY, BT_LESS_STRATEGY, SIFT_AGG_JB_VATT, SIFT_AGG_JF8_VATT,
    SIFT_AGG_JHELD_VATT, SIFT_AGG_JINT_VATT, SIFT_AGG_JTEXT_VATT, TEXT_EQUAL_OPERATOR,
};
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_f2_storage::consts::SK_SEARCHARRAY;
use sift_pg_f2_storage::storage::l0::zone_verdict::{
    SiftColDef, SiftColPred, SiftColValUnion, SiftColValue,
};
use sift_pg_table::col::api::SiftColSchema;
#[inline]
const fn is_text_type(t: u32) -> bool {
    t == TEXTOID || t == VARCHAROID
}
#[inline]
const fn is_int_type(t: u32) -> bool {
    matches!(t, INT2OID | INT4OID | INT8OID)
}
use crate::preagg::core::pred::{vatt_is_json, vatt_is_member, vatt_leaf};
#[inline]
unsafe fn eval_const_pg(
    spec: *const CSiftAggSpec,
    node: *const sift_abi::PgNode,
    err: &mut SiftErrBuf,
) -> Option<(u64, bool)> {
    let (mut d, mut isnull) = (0u64, false);
    let ok = unsafe {
        sift_pg_zones_eval_op(SiftPgZonesEvalOpArgs {
            op: 0,
            a0: spec.cast(),
            b0: node.cast(),
            c0: ptr::null(),
            o0: 0,
            o1: 0,
            i0: 0,
            d0: 0,
            out0: ptr::addr_of_mut!(d).cast(),
            out1: ptr::addr_of_mut!(isnull).cast(),
            out2: ptr::null_mut(),
            err,
        })
    };
    if ok && !err_failed(err) {
        Some((d, isnull))
    } else {
        None
    }
}
#[inline]
unsafe fn deconstruct_arr_pg(
    d: u64,
    err: &mut SiftErrBuf,
) -> Option<(u32, *mut u64, *mut bool, c_int)> {
    let mut et = 0u32;
    let mut el: *mut u64 = ptr::null_mut();
    let mut nulls: *mut bool = ptr::null_mut();
    let mut n: c_int = 0;
    let ok = unsafe {
        sift_pg_zones_eval_op(SiftPgZonesEvalOpArgs {
            op: 2,
            a0: ptr::null(),
            b0: ptr::null(),
            c0: ptr::addr_of_mut!(et).cast(),
            o0: 0,
            o1: 0,
            i0: 0,
            d0: d,
            out0: ptr::addr_of_mut!(el).cast(),
            out1: ptr::addr_of_mut!(nulls).cast(),
            out2: ptr::addr_of_mut!(n).cast(),
            err,
        })
    };
    if ok && !err_failed(err) {
        Some((et, el, nulls, n))
    } else {
        None
    }
}
#[inline]
unsafe fn text_datum_pg(
    d: u64,
    unambig_out: *mut bool,
    err: &mut SiftErrBuf,
) -> Option<(*const c_char, u32)> {
    let mut sptr: *const c_char = ptr::null();
    let mut slen = 0u32;
    unsafe {
        let _ = sift_pg_zones_eval_op(SiftPgZonesEvalOpArgs {
            op: 3,
            a0: ptr::null(),
            b0: ptr::null(),
            c0: ptr::null(),
            o0: 0,
            o1: 0,
            i0: 0,
            d0: d,
            out0: ptr::addr_of_mut!(sptr).cast(),
            out1: ptr::addr_of_mut!(slen).cast(),
            out2: unambig_out.cast(),
            err,
        });
    }
    if err_failed(err) {
        None
    } else {
        Some((sptr, slen))
    }
}
#[inline]
unsafe fn collation_eq_ok(collid: u32, err: &mut SiftErrBuf) -> bool {
    unsafe {
        sift_pg_zones_eval_op(SiftPgZonesEvalOpArgs {
            op: 4,
            a0: ptr::null(),
            b0: ptr::null(),
            c0: ptr::null(),
            o0: collid,
            o1: 0,
            i0: 0,
            d0: 0,
            out0: ptr::null_mut(),
            out1: ptr::null_mut(),
            out2: ptr::null_mut(),
            err,
        }) && !err_failed(err)
    }
}
#[inline]
unsafe fn lookup_btree_op(
    typid: u32,
    opno: u32,
    allow_ne: bool,
    err: &mut SiftErrBuf,
) -> Option<(c_int, u32, u32)> {
    let mut strategy: c_int = 0;
    let (mut lt, mut rt) = (0u32, 0u32);
    let ok = unsafe {
        sift_pg_zones_eval_op(SiftPgZonesEvalOpArgs {
            op: 1,
            a0: ptr::null(),
            b0: ptr::null(),
            c0: ptr::null(),
            o0: typid,
            o1: opno,
            i0: c_int::from(allow_ne),
            d0: 0,
            out0: ptr::addr_of_mut!(strategy).cast(),
            out1: ptr::addr_of_mut!(lt).cast(),
            out2: ptr::addr_of_mut!(rt).cast(),
            err,
        })
    };
    if ok && !err_failed(err) {
        Some((strategy, lt, rt))
    } else {
        None
    }
}
#[inline]
unsafe fn rel_att(
    in_p: *const CSiftAggInput,
    natts: c_int,
    varno: u32,
    varattno: i16,
    varlevelsup: u32,
) -> c_int {
    if varno != SIFT_AGG_BQ_RELID
        || varlevelsup != 0
        || varattno <= 0
        || vatt_is_json(c_int::from(varattno))
    {
        return 0;
    }
    if in_p.is_null() {
        return if c_int::from(varattno) <= natts {
            c_int::from(varattno)
        } else {
            0
        };
    }
    let col = index_col(unsafe { &*in_p }, varattno);
    if col < 0 { 0 } else { col + 1 }
}
#[inline]
unsafe fn scalar_att_leaf(schema: &SiftColSchema, first: *const c_int, att: c_int) -> c_int {
    if att <= 0 {
        return -1;
    }
    unsafe {
        let leaf = *first.add(att as usize);
        if leaf < 0 || leaf >= schema.ncols {
            return -1;
        }
        let d = &*schema.cols.add(leaf as usize);
        if d.lane != 0 || d.parent >= 0 || (!d.path.is_null() && *d.path != 0) || col_def_is_wide(d)
        {
            -1
        } else {
            leaf
        }
    }
}
#[inline]
fn str_has_upper_or_high(bytes: &[u8]) -> (bool, bool) {
    let (mut up, mut hi) = (false, false);
    for &b in bytes {
        if b >= 0x80 {
            hi = true;
        } else if b.is_ascii_uppercase() {
            up = true;
        }
    }
    (up, hi)
}
#[inline]
fn json_leaf_def(schema: &SiftColSchema, attno: i16, leaf_out: &mut c_int) -> *const SiftColDef {
    let lf = vatt_leaf(c_int::from(attno));
    *leaf_out = lf;
    if lf < 0 || lf >= schema.ncols {
        return ptr::null();
    }
    let d = unsafe { &*schema.cols.add(lf as usize) };
    if d.parent >= 0 || d.lane != 0 || col_def_is_wide(d) {
        ptr::null()
    } else {
        d
    }
}
unsafe fn extract_arr_pred<F>(
    d: u64,
    leaf: c_int,
    op: u32,
    collid: u32,
    exc_pass: bool,
    pred: *mut SiftColPred,
    err: *mut SiftErrBuf,
    mut fill_one: F,
) -> bool
where
    F: FnMut(u32, u64, *mut SiftColValue, &mut SiftErrBuf) -> Option<bool>,
{
    unsafe {
        let Some((et, el, nulls, n)) = deconstruct_arr_pg(d, &mut *err) else {
            return false;
        };
        let vals = host_alloc_in(
            ptr::null_mut(),
            (n.max(1) as usize) * size_of::<SiftColValue>(),
            8,
            true,
        )
        .cast::<SiftColValue>();
        let mut m: c_int = 0;
        for i in 0..(n.max(0) as usize) {
            if *nulls.add(i) {
                continue;
            }
            match fill_one(et, *el.add(i), vals.add(m as usize), &mut *err) {
                None => return false,
                Some(true) => m += 1,
                Some(false) => {}
            }
        }
        *pred = SiftColPred {
            col: leaf,
            op,
            nvals: m,
            vals,
            collid,
            exc_pass,
        };
        true
    }
}
struct ExtractIinPredArgs<'a0, 'a1> {
    spec: *const CSiftAggSpec,
    schema: &'a0 SiftColSchema,
    first: *const c_int,
    in_p: *const CSiftAggInput,
    natts: c_int,
    ci: &'a1 CF2ZoneClauseInfo,
    pred: *mut SiftColPred,
    err: *mut SiftErrBuf,
}
unsafe fn extract_iin_pred(
    ExtractIinPredArgs {
        spec,
        schema,
        first,
        in_p,
        natts,
        ci,
        pred,
        err,
    }: ExtractIinPredArgs<'_, '_>,
) -> bool {
    if (ci.kind != 1 && ci.kind != 2) || ci.opno != TEXT_EQUAL_OPERATOR || !ci.use_or {
        return false;
    }
    let is_arr = ci.kind == 2;
    if !ci.v_is[0] || !is_text_type(ci.v_ty[0]) {
        return false;
    }
    unsafe {
        let att = rel_att(in_p, natts, ci.v_no[0], ci.v_att[0], ci.v_sup[0]);
        let leaf = scalar_att_leaf(schema, first, att);
        if leaf < 0 || (*schema.cols.add(leaf as usize)).store != SIFT_COLS_STR {
            return false;
        }
        let (r_node, r_ty) = if ci.lower_side == 1 {
            (
                ci.rhs,
                if is_arr {
                    ci.rhs_elem_type
                } else {
                    ci.rhs_type
                },
            )
        } else {
            (ci.lhs, ci.lhs_type)
        };
        if !is_text_type(r_ty) {
            return false;
        }
        let (collid, opcoll) = (ci.lower_collid, ci.collid);
        if collid == 0
            || !sift_f2e_pg_collation_ascii_lower(collid, err)
            || err_failed(err)
            || opcoll == 0
            || !sift_f2e_pg_collation_deterministic(opcoll, err)
            || err_failed(err)
        {
            return false;
        }
        let Some((d, isnull)) = eval_const_pg(spec, r_node.cast(), &mut *err) else {
            return false;
        };
        if isnull {
            *pred = SiftColPred {
                col: leaf,
                op: SIFT_COL_CMP_IIN,
                nvals: 0,
                vals: ptr::null(),
                collid,
                exc_pass: false,
            };
            return true;
        }
        if !is_arr {
            let Some((sptr, slen)) = text_datum_pg(d, ptr::null_mut(), &mut *err) else {
                return false;
            };
            let bytes = core::slice::from_raw_parts(sptr.cast::<u8>(), slen as usize);
            let (up, hi) = str_has_upper_or_high(bytes);
            if hi {
                return false;
            }
            if up {
                *pred = SiftColPred {
                    col: leaf,
                    op: SIFT_COL_CMP_IIN,
                    nvals: 0,
                    vals: ptr::null(),
                    collid,
                    exc_pass: false,
                };
                return true;
            }
            let v = host_alloc_in(ptr::null_mut(), size_of::<SiftColValue>(), 8, true)
                .cast::<SiftColValue>();
            let copy =
                host_alloc_in(ptr::null_mut(), (slen as usize).max(1), 1, false).cast::<c_char>();
            ptr::copy_nonoverlapping(sptr, copy, slen as usize);
            (*v).v = SiftColValUnion { s: copy };
            (*v).len = slen;
            *pred = SiftColPred {
                col: leaf,
                op: SIFT_COL_CMP_IIN,
                nvals: 1,
                vals: v,
                collid,
                exc_pass: false,
            };
            return true;
        }
        extract_arr_pred(
            d,
            leaf,
            SIFT_COL_CMP_IIN,
            collid,
            false,
            pred,
            err,
            |_et, elem, dst, err| {
                let (sptr, slen) = text_datum_pg(elem, ptr::null_mut(), &mut *err)?;
                let bytes = core::slice::from_raw_parts(sptr.cast::<u8>(), slen as usize);
                let (up, hi) = str_has_upper_or_high(bytes);
                if hi {
                    return None;
                }
                if !up {
                    let copy = host_alloc_in(ptr::null_mut(), (slen as usize).max(1), 1, false)
                        .cast::<c_char>();
                    ptr::copy_nonoverlapping(sptr, copy, slen as usize);
                    (*dst).v = SiftColValUnion { s: copy };
                    (*dst).len = slen;
                    Some(true)
                } else {
                    Some(false)
                }
            },
        )
    }
}
struct ExtractColumnPredArgs<'a0, 'a1> {
    spec: *const CSiftAggSpec,
    schema: &'a0 SiftColSchema,
    first: *const c_int,
    in_p: *const CSiftAggInput,
    desc: *mut sift_abi::PgTupleDesc,
    natts: c_int,
    ci: &'a1 CF2ZoneClauseInfo,
    pred: *mut SiftColPred,
    err: *mut SiftErrBuf,
}
unsafe fn extract_column_pred(
    ExtractColumnPredArgs {
        spec,
        schema,
        first,
        in_p,
        desc,
        natts,
        ci,
        pred,
        err,
    }: ExtractColumnPredArgs<'_, '_>,
) -> bool {
    if (ci.kind != 1 && ci.kind != 2) || !ci.use_or {
        return false;
    }
    let arr = ci.kind == 2;
    let is_col_var = |idx: usize| -> bool {
        ci.v_is[idx]
            && ci.v_no[idx] == SIFT_AGG_BQ_RELID
            && ci.v_sup[idx] == 0
            && ci.v_att[idx] > 0
            && !vatt_is_json(c_int::from(ci.v_att[idx]))
            && (is_text_type(ci.v_ty[idx]) || ci.v_ty[idx] == NUMERICOID)
    };
    let (v_idx, r_node, opno) = if is_col_var(0) {
        (0usize, ci.rhs, ci.opno)
    } else if !arr && is_col_var(1) {
        (1usize, ci.lhs, ci.comm_opno)
    } else {
        return false;
    };
    if opno == 0 {
        return false;
    }
    unsafe {
        let att = rel_att(
            in_p,
            natts,
            ci.v_no[v_idx],
            ci.v_att[v_idx],
            ci.v_sup[v_idx],
        );
        let leaf = scalar_att_leaf(schema, first, att);
        if leaf < 0 {
            return false;
        }
        let is_txt = is_text_type(ci.v_ty[v_idx]);
        let Some((mut strategy, lt, rt)) = lookup_btree_op(
            if is_txt { TEXTOID } else { NUMERICOID },
            opno,
            false,
            &mut *err,
        ) else {
            return false;
        };
        if lt != rt
            || strategy < BT_LESS_STRATEGY
            || strategy > BT_GREATER_STRATEGY
            || (arr && strategy != BT_EQUAL_STRATEGY)
        {
            return false;
        }
        if is_txt {
            let ok_coll = if strategy == BT_EQUAL_STRATEGY {
                collation_eq_ok(ci.collid, &mut *err)
            } else {
                ci.collid != 0 && sift_f2e_pg_collate_is_c(ci.collid)
            };
            if err_failed(err) || !ok_coll {
                return false;
            }
        }
        let Some((d, isnull)) = eval_const_pg(spec, r_node.cast(), &mut *err) else {
            return false;
        };
        if isnull {
            return false;
        }
        let mut att16 = att as i16;
        if !sift_pg_zones_eval_op(SiftPgZonesEvalOpArgs {
            op: 5,
            a0: ptr::from_ref(schema).cast(),
            b0: first.cast(),
            c0: desc.cast(),
            o0: rt,
            o1: ci.collid,
            i0: if arr { SK_SEARCHARRAY } else { 0 },
            d0: d,
            out0: pred.cast(),
            out1: ptr::addr_of_mut!(att16).cast(),
            out2: ptr::addr_of_mut!(strategy).cast(),
            err: &mut *err,
        }) {
            return_on_error!(err, false);
            *pred = SiftColPred {
                col: leaf,
                op: SIFT_COL_CMP_IN,
                nvals: 0,
                vals: ptr::null(),
                collid: 0,
                exc_pass: false,
            };
        }
        (*pred).exc_pass = true;
        true
    }
}
struct JsonLeafValueArgs<'a0> {
    d: &'a0 SiftColDef,
    base: c_int,
    vartype: u32,
    ctype: u32,
    strategy: c_int,
    arr: bool,
    collid: u32,
    c_datum: u64,
    out: *mut SiftColValue,
    err: *mut SiftErrBuf,
}
unsafe fn json_leaf_value(
    JsonLeafValueArgs {
        d,
        base,
        vartype,
        ctype,
        strategy,
        arr,
        collid,
        c_datum,
        out,
        err,
    }: JsonLeafValueArgs<'_>,
) -> bool {
    unsafe {
        if base == SIFT_AGG_JTEXT_VATT && vartype == TEXTOID && d.store == SIFT_COLS_STR {
            if ctype != TEXTOID
                || strategy != BT_EQUAL_STRATEGY
                || !collation_eq_ok(collid, &mut *err)
            {
                return false;
            }
            let mut unambig = false;
            let Some((copy, len)) = text_datum_pg(c_datum, &mut unambig, &mut *err) else {
                return false;
            };
            (*out).v = SiftColValUnion { s: copy };
            (*out).len = len;
            return unambig;
        }
        if base == SIFT_AGG_JF8_VATT
            && ((vartype == FLOAT8OID && d.store == SIFT_COLS_F8)
                || (vartype == FLOAT4OID && d.store == SIFT_COLS_F4))
            && (ctype == FLOAT8OID || ctype == FLOAT4OID)
        {
            let _ = sift_r3_pred_key_value_try(ctype, -1, c_datum as usize, out, err);
            return_on_error!(err, false);
            return !arr || !(*out).v.f.is_nan();
        }
        if base == SIFT_AGG_JB_VATT
            && vartype == BOOLOID
            && ctype == BOOLOID
            && d.store == SIFT_COLS_INT
            && d.col_type == SIFT_COLT_BOOL
        {
            let _ = sift_r3_pred_key_value_try(ctype, -1, c_datum as usize, out, err);
            return !err_failed(err);
        }
        if (base == SIFT_AGG_JINT_VATT || base == SIFT_AGG_JHELD_VATT)
            && d.store == SIFT_COLS_INT
            && is_int_type(vartype)
            && is_int_type(ctype)
        {
            let _ = sift_r3_pred_key_value_try(ctype, -1, c_datum as usize, out, err);
            return !err_failed(err);
        }
        false
    }
}
unsafe fn extract_json_leaf_pred(
    spec: *const CSiftAggSpec,
    schema: &SiftColSchema,
    ci: &CF2ZoneClauseInfo,
    pred: *mut SiftColPred,
    err: *mut SiftErrBuf,
) -> bool {
    use sift_pg_f2_storage::consts::OPS;
    let is_jvar = |idx: usize| -> bool {
        ci.v_is[idx]
            && ci.v_no[idx] == SIFT_AGG_BQ_RELID
            && ci.v_sup[idx] == 0
            && vatt_is_json(c_int::from(ci.v_att[idx]))
            && !vatt_is_member(c_int::from(ci.v_att[idx]))
    };
    unsafe {
        if (ci.kind == 4 || ci.kind == 5) && is_jvar(0) {
            let neg = ci.kind == 4;
            let leaf = vatt_leaf(c_int::from(ci.v_att[0]));
            if leaf >= 0 && leaf < schema.ncols {
                let d = &*schema.cols.add(leaf as usize);
                if ci.v_ty[0] == BOOLOID
                    && c_int::from(ci.v_att[0]) - leaf == SIFT_AGG_JB_VATT
                    && d.store == SIFT_COLS_INT
                    && d.col_type == SIFT_COLT_BOOL
                    && d.parent < 0
                    && d.lane == 0
                {
                    let val = host_alloc_in(ptr::null_mut(), size_of::<SiftColValue>(), 8, true)
                        .cast::<SiftColValue>();
                    (*val).v = SiftColValUnion { i: i64::from(!neg) };
                    *pred = SiftColPred {
                        col: leaf,
                        op: SIFT_COL_CMP_EQ,
                        nvals: 1,
                        vals: val,
                        collid: 0,
                        exc_pass: true,
                    };
                    return true;
                }
            }
            return false;
        }
        if ci.kind == 3 {
            if !is_jvar(0) {
                return false;
            }
            let mut leaf: c_int = 0;
            if json_leaf_def(schema, ci.v_att[0], &mut leaf).is_null() {
                return false;
            }
            let base = c_int::from(ci.v_att[0]) - leaf;
            if !matches!(
                base,
                SIFT_AGG_JTEXT_VATT
                    | SIFT_AGG_JF8_VATT
                    | SIFT_AGG_JB_VATT
                    | SIFT_AGG_JINT_VATT
                    | SIFT_AGG_JHELD_VATT
            ) {
                return false;
            }
            *pred = SiftColPred {
                col: leaf,
                op: if ci.is_not_null {
                    SIFT_COL_CMP_NOTNULL
                } else {
                    SIFT_COL_CMP_ISNULL
                },
                nvals: 0,
                vals: ptr::null(),
                collid: 0,
                exc_pass: true,
            };
            return true;
        }
        if (ci.kind != 1 && ci.kind != 2) || !ci.use_or {
            return false;
        }
        let arr = ci.kind == 2;
        let (v_idx, r_node, r_ty, opno) = if is_jvar(0) {
            (0usize, ci.rhs, ci.rhs_type, ci.opno)
        } else if !arr && is_jvar(1) {
            (1usize, ci.lhs, ci.lhs_type, ci.comm_opno)
        } else {
            return false;
        };
        if opno == 0 {
            return false;
        }
        let mut leaf: c_int = 0;
        let d_ptr = json_leaf_def(schema, ci.v_att[v_idx], &mut leaf);
        if d_ptr.is_null() {
            return false;
        }
        let d = &*d_ptr;
        let base = c_int::from(ci.v_att[v_idx]) - leaf;
        let vtype = ci.v_ty[v_idx];
        let Some((strategy, _lt, _rt)) = lookup_btree_op(vtype, opno, !arr, &mut *err) else {
            return false;
        };
        if strategy <= 0
            || (strategy as usize) >= OPS.len()
            || (arr && strategy != BT_EQUAL_STRATEGY)
        {
            return false;
        }
        let Some((val, isnull)) = eval_const_pg(spec, r_node.cast(), &mut *err) else {
            return false;
        };
        if isnull {
            return false;
        }
        if !arr {
            let vals = host_alloc_in(ptr::null_mut(), size_of::<SiftColValue>(), 8, true)
                .cast::<SiftColValue>();
            if !json_leaf_value(JsonLeafValueArgs {
                d,
                base,
                vartype: vtype,
                ctype: r_ty,
                strategy,
                arr: false,
                collid: ci.collid,
                c_datum: val,
                out: vals,
                err,
            }) {
                return false;
            }
            *pred = SiftColPred {
                col: leaf,
                op: OPS[strategy as usize],
                nvals: 1,
                vals,
                collid: ci.collid,
                exc_pass: true,
            };
            return true;
        }
        extract_arr_pred(
            val,
            leaf,
            SIFT_COL_CMP_IN,
            ci.collid,
            true,
            pred,
            err,
            |et, elem, dst, err| {
                json_leaf_value(JsonLeafValueArgs {
                    d,
                    base,
                    vartype: vtype,
                    ctype: et,
                    strategy,
                    arr: true,
                    collid: ci.collid,
                    c_datum: elem,
                    out: dst,
                    err,
                })
                .then_some(true)
            },
        )
    }
}
struct AggExtPredsArgs<'a0> {
    spec: *const CSiftAggSpec,
    schema: *const SiftColSchema,
    first: *const c_int,
    in_p: *const CSiftAggInput,
    desc: *mut sift_abi::PgTupleDesc,
    out: *mut *mut SiftColPred,
    nout: &'a0 mut c_int,
    err: *mut SiftErrBuf,
}
unsafe fn agg_ext_preds(
    AggExtPredsArgs {
        spec,
        schema,
        first,
        in_p,
        desc,
        out,
        nout,
        err,
    }: AggExtPredsArgs<'_>,
) {
    unsafe {
        *out = ptr::null_mut();
        *nout = 0;
        let prune_n = (*spec).vqual_prune_n;
        if prune_n <= 0 {
            return;
        }
        let natts = *desc.cast::<c_int>();
        let preds = host_alloc_in(
            ptr::null_mut(),
            (prune_n as usize) * size_of::<SiftColPred>(),
            8,
            false,
        )
        .cast::<SiftColPred>();
        let mut n: c_int = 0;
        let sch = &*schema;
        for i in 0..(prune_n as usize) {
            let clause = pg_list_nth((*spec).vqual.cast(), i);
            let mut ci = CF2ZoneClauseInfo::default();
            sift_pg_zones_unpack_clause(clause.cast(), &mut ci, err);
            return_on_error!(err);
            let dst = preds.add(n as usize);
            let extracted = if ci.lower_side != 0 {
                extract_iin_pred(ExtractIinPredArgs {
                    spec,
                    schema: sch,
                    first,
                    in_p,
                    natts,
                    ci: &ci,
                    pred: dst,
                    err,
                })
            } else {
                extract_column_pred(ExtractColumnPredArgs {
                    spec,
                    schema: sch,
                    first,
                    in_p,
                    desc,
                    natts,
                    ci: &ci,
                    pred: dst,
                    err,
                }) || (!err_failed(err) && extract_json_leaf_pred(spec, sch, &ci, dst, err))
            };
            if extracted {
                n += 1;
            }
            return_on_error!(err);
        }
        *out = preds;
        *nout = n;
    }
}
pub unsafe extern "C" fn sift_f2_agg_ext_preds(
    spec: *const CSiftAggSpec,
    rel: *mut HostRel,
    schema: *const SiftColSchema,
    first: *const c_int,
    out: *mut *mut SiftColPred,
    nout: *mut c_int,
) {
    unsafe {
        pg_global::call(|eb| {
            let mut is_index = false;
            sift_pg_f2_storage::storage::col_delta::sift_cd_pg_rel_info(
                rel,
                ptr::null_mut(),
                &mut is_index,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
            );
            let mut meta = CF2ScanRelMeta::default();
            if sift_pg_scan_rel_meta(rel, !is_index, &mut meta, eb) && !err_failed(eb) {
                agg_ext_preds(AggExtPredsArgs {
                    spec,
                    schema,
                    first,
                    in_p: ptr::null(),
                    desc: meta.desc,
                    out,
                    nout: &mut *(nout),
                    err: eb,
                });
            }
            err_status(eb)
        });
    }
}
pub(crate) unsafe fn scan_set_ext_impl(
    scan: *mut sift_abi::HostIndexScan,
    spec: *const CSiftAggSpec,
    index: *mut HostRel,
    err: *mut SiftErrBuf,
) {
    unsafe {
        let mut in_b: Box<CSiftAggInput> = Box::new(core::mem::zeroed());
        let _ = sift_pg_zones_eval_op(SiftPgZonesEvalOpArgs {
            op: 6,
            a0: index.cast(),
            b0: ptr::null(),
            c0: ptr::null(),
            o0: 0,
            o1: 0,
            i0: 0,
            d0: 0,
            out0: (in_b.as_mut() as *mut CSiftAggInput as *mut u8).cast(),
            out1: ptr::null_mut(),
            out2: ptr::null_mut(),
            err: &mut *err,
        });
        return_on_error!(err);
        let mut meta = CF2ScanRelMeta::default();
        if !sift_pg_scan_rel_meta(index, false, &mut meta, err) || err_failed(err) {
            return;
        }
        let mut ext = ptr::null_mut();
        let mut next: c_int = 0;
        agg_ext_preds(AggExtPredsArgs {
            spec,
            schema: meta.schema,
            first: meta.first,
            in_p: in_b.as_ref(),
            desc: meta.desc,
            out: &mut ext,
            nout: &mut next,
            err,
        });
        if !err_failed(err) && next > 0 {
            scan_set_ext_preds_impl(scan, ext, next, ptr::null_mut());
            scan_set_ext_recheck_impl(scan);
        }
    }
}
