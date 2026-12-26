//! Rust migration of `src/col/f2/agg/zones.c` (part 2):
//! extended (`lower(col)`, text/numeric, shredded JSONB leaf) predicate extraction.

use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::SiftErrBuf;
use sift_abi::col::{
    SIFT_COLOP_EQ, SIFT_COLOP_GE, SIFT_COLOP_GT, SIFT_COLOP_IIN, SIFT_COLOP_IN, SIFT_COLOP_ISNULL,
    SIFT_COLOP_LE, SIFT_COLOP_LT, SIFT_COLOP_NE, SIFT_COLOP_NOTNULL, SIFT_COLS_F4, SIFT_COLS_F8,
    SIFT_COLS_INT, SIFT_COLS_STR, SIFT_COLT_BOOL,
};
use sift_abi::pg::{
    BOOLOID, FLOAT4OID, FLOAT8OID, INT2OID, INT4OID, INT8OID, NUMERICOID, TEXTOID, VARCHAROID,
};

use super::agg_zones::{col_def_is_wide, index_col};
use crate::am_table_ffi::col_api::SiftColSchema;
use crate::f2_part_l0_ffi::zone_verdict::{SiftColDef, SiftColPred, SiftColValUnion, SiftColValue};
use crate::f2e_f2agg_ffi::host_alloc_in;
use crate::f2e_f2agg_ffi::scan_bridge::{scan_set_ext_preds_impl, scan_set_ext_recheck_impl};
use crate::f2e_f2agg_ffi::scan_fill_ffi::pg_scan_host::{
    CF2ScanRelMeta, CF2ZoneClauseInfo, pg_list_nth, sift_f2e_pg_collate_is_c,
    sift_f2e_pg_collation_ascii_lower, sift_f2e_pg_collation_deterministic, sift_pg_scan_rel_meta,
    sift_pg_zones_eval_op, sift_pg_zones_unpack_clause, sift_r3_pred_key_value_try,
};
use crate::r3_aex_ffi::agg_abi::CSiftAggSpec;
use crate::r3_apv_ffi::vexpr_plan_ffi::CSiftAggInput;
use crate::r3_f2_pc_ffi::pg_rs_call;
use crate::r3_f2as_ffi::{err_failed, err_status};

use crate::abi::SIFT_AGG_BQ_RELID;
#[allow(unused_imports)]
use crate::abi::consts::BT_GREATER_STRATEGY;
#[allow(unused_imports)]
use crate::abi::consts::BT_LESS_STRATEGY;
#[allow(unused_imports)]
use crate::abi::consts::TEXT_EQUAL_OPERATOR;
use crate::f2::agg::consts::BT_EQUAL_STRATEGY;
#[allow(unused_imports)]
use crate::f2::consts::SK_SEARCHARRAY;

#[allow(unused_imports)]
use crate::abi::consts::SIFT_AGG_JB_VATT;
#[allow(unused_imports)]
use crate::abi::consts::SIFT_AGG_JF8_VATT;
#[allow(unused_imports)]
use crate::abi::consts::SIFT_AGG_JHELD_VATT;
#[allow(unused_imports)]
use crate::abi::consts::SIFT_AGG_JINT_VATT;
#[allow(unused_imports)]
use crate::abi::consts::SIFT_AGG_JMEMBER_VATT;
#[allow(unused_imports)]
use crate::abi::consts::SIFT_AGG_JTEXT_VATT;
use crate::f2::agg::consts::SIFT_AGG_JVIRT_SPAN;
use crate::f2::agg::consts::SIFT_AGG_JVIRT_VATT;

#[inline]
const fn is_text_type(t: u32) -> bool {
    t == TEXTOID || t == VARCHAROID
}

#[inline]
const fn is_int_type(t: u32) -> bool {
    matches!(t, INT2OID | INT4OID | INT8OID)
}

#[inline]
const fn vatt_is_json(att: c_int) -> bool {
    att >= SIFT_AGG_JVIRT_VATT
}

#[inline]
const fn vatt_is_member(att: c_int) -> bool {
    att >= SIFT_AGG_JMEMBER_VATT
}

#[inline]
const fn vatt_leaf(att: c_int) -> c_int {
    (att - SIFT_AGG_JVIRT_VATT) % SIFT_AGG_JVIRT_SPAN
}

#[inline]
unsafe fn eval_const_pg(
    spec: *const CSiftAggSpec,
    node: *const c_void,
    err: *mut SiftErrBuf,
) -> Option<(u64, bool)> {
    let mut d = 0u64;
    let mut isnull = false;
    // SAFETY: guarded PG op 0 evaluates const or runtime param.
    let ok = unsafe {
        sift_pg_zones_eval_op(
            0,
            spec.cast(),
            node,
            ptr::null(),
            0,
            0,
            0,
            0,
            ptr::addr_of_mut!(d).cast(),
            ptr::addr_of_mut!(isnull).cast(),
            ptr::null_mut(),
            err,
        )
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
    err: *mut SiftErrBuf,
) -> Option<(u32, *mut u64, *mut bool, c_int)> {
    let mut et = 0u32;
    let mut el: *mut u64 = ptr::null_mut();
    let mut nulls: *mut bool = ptr::null_mut();
    let mut n: c_int = 0;
    // SAFETY: guarded PG op 2 deconstructs an array datum.
    let ok = unsafe {
        sift_pg_zones_eval_op(
            2,
            ptr::null(),
            ptr::null(),
            ptr::addr_of_mut!(et).cast(),
            0,
            0,
            0,
            d,
            ptr::addr_of_mut!(el).cast(),
            ptr::addr_of_mut!(nulls).cast(),
            ptr::addr_of_mut!(n).cast(),
            err,
        )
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
    err: *mut SiftErrBuf,
) -> Option<(*const c_char, u32)> {
    let mut sptr: *const c_char = ptr::null();
    let mut slen = 0u32;
    // SAFETY: guarded PG op 3 unpacks a text datum.
    unsafe {
        let _ = sift_pg_zones_eval_op(
            3,
            ptr::null(),
            ptr::null(),
            ptr::null(),
            0,
            0,
            0,
            d,
            ptr::addr_of_mut!(sptr).cast(),
            ptr::addr_of_mut!(slen).cast(),
            unambig_out.cast(),
            err,
        );
    }
    if err_failed(err) {
        None
    } else {
        Some((sptr, slen))
    }
}

#[inline]
unsafe fn collation_eq_ok(collid: u32, err: *mut SiftErrBuf) -> bool {
    // SAFETY: guarded PG op 4 checks equality collation safety.
    unsafe {
        sift_pg_zones_eval_op(
            4,
            ptr::null(),
            ptr::null(),
            ptr::null(),
            collid,
            0,
            0,
            0,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            err,
        ) && !err_failed(err)
    }
}

#[inline]
unsafe fn lookup_btree_op(
    typid: u32,
    opno: u32,
    allow_ne: bool,
    err: *mut SiftErrBuf,
) -> Option<(c_int, u32, u32)> {
    let mut strategy: c_int = 0;
    let mut lt = 0u32;
    let mut rt = 0u32;
    // SAFETY: guarded PG op 1 looks up btree opclass strategy & operand types.
    let ok = unsafe {
        sift_pg_zones_eval_op(
            1,
            ptr::null(),
            ptr::null(),
            ptr::null(),
            typid,
            opno,
            c_int::from(allow_ne),
            0,
            ptr::addr_of_mut!(strategy).cast(),
            ptr::addr_of_mut!(lt).cast(),
            ptr::addr_of_mut!(rt).cast(),
            err,
        )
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
    // SAFETY: `in_p` is valid.
    let col = index_col(unsafe { &*in_p }, varattno);
    if col < 0 { 0 } else { col + 1 }
}

#[inline]
unsafe fn scalar_att_leaf(schema: &SiftColSchema, first: *const c_int, att: c_int) -> c_int {
    if att <= 0 {
        return -1;
    }
    // SAFETY: `att` indexes `first` and `leaf` indexes `schema.cols`.
    unsafe {
        let leaf = *first.add(att as usize);
        if leaf < 0 || leaf >= schema.ncols {
            return -1;
        }
        let d = &*schema.cols.cast::<SiftColDef>().add(leaf as usize);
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
    let mut up = false;
    let mut hi = false;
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
unsafe fn json_leaf_def(
    schema: &SiftColSchema,
    attno: i16,
    leaf_out: &mut c_int,
) -> *const SiftColDef {
    let lf = vatt_leaf(c_int::from(attno));
    *leaf_out = lf;
    if lf < 0 || lf >= schema.ncols {
        return ptr::null();
    }
    // SAFETY: `lf` is in bounds of `schema.cols`.
    let d = unsafe { &*schema.cols.cast::<SiftColDef>().add(lf as usize) };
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
    F: FnMut(u32, u64, *mut SiftColValue, *mut SiftErrBuf) -> Option<bool>,
{
    // SAFETY: deconstructs array datum and allocates matching `SiftColValue` slots.
    unsafe {
        let Some((et, el, nulls, n)) = deconstruct_arr_pg(d, err) else {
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
            match fill_one(et, *el.add(i), vals.add(m as usize), err) {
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

#[allow(clippy::too_many_arguments)]
unsafe fn extract_iin_pred(
    spec: *const CSiftAggSpec,
    schema: &SiftColSchema,
    first: *const c_int,
    in_p: *const CSiftAggInput,
    natts: c_int,
    ci: &CF2ZoneClauseInfo,
    pred: *mut SiftColPred,
    err: *mut SiftErrBuf,
) -> bool {
    if (ci.kind != 1 && ci.kind != 2)
        || ci.opno != TEXT_EQUAL_OPERATOR
        || !ci.use_or
        || ci.lower_side == 0
    {
        return false;
    }
    let is_arr = ci.kind == 2;
    if !ci.v_is[0] || !is_text_type(ci.v_ty[0]) {
        return false;
    }
    // SAFETY: `schema`, `first` are valid.
    unsafe {
        let att = rel_att(in_p, natts, ci.v_no[0], ci.v_att[0], ci.v_sup[0]);
        let leaf = scalar_att_leaf(schema, first, att);
        if leaf < 0 || (*schema.cols.cast::<SiftColDef>().add(leaf as usize)).store != SIFT_COLS_STR
        {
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
        let Some((d, isnull)) = eval_const_pg(spec, r_node, err) else {
            return false;
        };
        if isnull {
            *pred = SiftColPred {
                col: leaf,
                op: SIFT_COLOP_IIN,
                nvals: 0,
                vals: ptr::null(),
                collid,
                exc_pass: false,
            };
            return true;
        }
        if !is_arr {
            let Some((sptr, slen)) = text_datum_pg(d, ptr::null_mut(), err) else {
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
                    op: SIFT_COLOP_IIN,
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
                op: SIFT_COLOP_IIN,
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
            SIFT_COLOP_IIN,
            collid,
            false,
            pred,
            err,
            |_et, elem, dst, err| {
                let (sptr, slen) = text_datum_pg(elem, ptr::null_mut(), err)?;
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

#[allow(clippy::too_many_arguments)]
unsafe fn extract_column_pred(
    spec: *const CSiftAggSpec,
    schema: &SiftColSchema,
    first: *const c_int,
    in_p: *const CSiftAggInput,
    desc: *mut c_void,
    natts: c_int,
    ci: &CF2ZoneClauseInfo,
    pred: *mut SiftColPred,
    err: *mut SiftErrBuf,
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
    // SAFETY: `schema`, `first`, `desc` are valid.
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
        let Some((mut strategy, lt, rt)) =
            lookup_btree_op(if is_txt { TEXTOID } else { NUMERICOID }, opno, false, err)
        else {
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
                collation_eq_ok(ci.collid, err)
            } else {
                ci.collid != 0 && sift_f2e_pg_collate_is_c(ci.collid)
            };
            if err_failed(err) || !ok_coll {
                return false;
            }
        }
        let Some((d, isnull)) = eval_const_pg(spec, r_node, err) else {
            return false;
        };
        if isnull {
            return false;
        }
        let mut att16 = att as i16;
        if !sift_pg_zones_eval_op(
            5,
            ptr::from_ref(schema).cast(),
            first.cast(),
            desc,
            rt,
            ci.collid,
            if arr { SK_SEARCHARRAY } else { 0 },
            d,
            pred.cast(),
            ptr::addr_of_mut!(att16).cast(),
            ptr::addr_of_mut!(strategy).cast(),
            err,
        ) {
            if err_failed(err) {
                return false;
            }
            *pred = SiftColPred {
                col: leaf,
                op: SIFT_COLOP_IN,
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

#[allow(clippy::too_many_arguments)]
unsafe fn json_leaf_value(
    d: &SiftColDef,
    base: c_int,
    vartype: u32,
    ctype: u32,
    strategy: c_int,
    arr: bool,
    collid: u32,
    c_datum: u64,
    out: *mut SiftColValue,
    err: *mut SiftErrBuf,
) -> bool {
    // SAFETY: `out` is writable.
    unsafe {
        if base == SIFT_AGG_JTEXT_VATT && vartype == TEXTOID && d.store == SIFT_COLS_STR {
            if ctype != TEXTOID || strategy != BT_EQUAL_STRATEGY || !collation_eq_ok(collid, err) {
                return false;
            }
            let mut unambig = false;
            let Some((copy, len)) = text_datum_pg(c_datum, &mut unambig, err) else {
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
            let _ = sift_r3_pred_key_value_try(ctype, -1, c_datum as usize, out.cast(), err);
            if err_failed(err) {
                return false;
            }
            return !arr || !(*out).v.f.is_nan();
        }
        if base == SIFT_AGG_JB_VATT
            && vartype == BOOLOID
            && ctype == BOOLOID
            && d.store == SIFT_COLS_INT
            && d.col_type == SIFT_COLT_BOOL
        {
            let _ = sift_r3_pred_key_value_try(ctype, -1, c_datum as usize, out.cast(), err);
            return !err_failed(err);
        }
        if (base == SIFT_AGG_JINT_VATT || base == SIFT_AGG_JHELD_VATT)
            && d.store == SIFT_COLS_INT
            && is_int_type(vartype)
            && is_int_type(ctype)
        {
            let _ = sift_r3_pred_key_value_try(ctype, -1, c_datum as usize, out.cast(), err);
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
    const OPS: [u32; 7] = [
        0,
        SIFT_COLOP_LT,
        SIFT_COLOP_LE,
        SIFT_COLOP_EQ,
        SIFT_COLOP_GE,
        SIFT_COLOP_GT,
        SIFT_COLOP_NE,
    ];
    let is_jvar = |idx: usize| -> bool {
        ci.v_is[idx]
            && ci.v_no[idx] == SIFT_AGG_BQ_RELID
            && ci.v_sup[idx] == 0
            && vatt_is_json(c_int::from(ci.v_att[idx]))
            && !vatt_is_member(c_int::from(ci.v_att[idx]))
    };
    // SAFETY: `schema` and `pred` are valid.
    unsafe {
        if (ci.kind == 4 || ci.kind == 5) && is_jvar(0) {
            let neg = ci.kind == 4;
            let leaf = vatt_leaf(c_int::from(ci.v_att[0]));
            if leaf >= 0 && leaf < schema.ncols {
                let d = &*schema.cols.cast::<SiftColDef>().add(leaf as usize);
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
                        op: SIFT_COLOP_EQ,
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
                    SIFT_COLOP_NOTNULL
                } else {
                    SIFT_COLOP_ISNULL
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
        let Some((strategy, _lt, _rt)) = lookup_btree_op(vtype, opno, !arr, err) else {
            return false;
        };
        if strategy <= 0
            || (strategy as usize) >= OPS.len()
            || (arr && strategy != BT_EQUAL_STRATEGY)
        {
            return false;
        }
        let Some((val, isnull)) = eval_const_pg(spec, r_node, err) else {
            return false;
        };
        if isnull {
            return false;
        }
        if !arr {
            let vals = host_alloc_in(ptr::null_mut(), size_of::<SiftColValue>(), 8, true)
                .cast::<SiftColValue>();
            if !json_leaf_value(
                d, base, vtype, r_ty, strategy, false, ci.collid, val, vals, err,
            ) {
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
            SIFT_COLOP_IN,
            ci.collid,
            true,
            pred,
            err,
            |et, elem, dst, err| {
                json_leaf_value(
                    d, base, vtype, et, strategy, true, ci.collid, elem, dst, err,
                )
                .then_some(true)
            },
        )
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn agg_ext_preds(
    spec: *const CSiftAggSpec,
    schema: *const SiftColSchema,
    first: *const c_int,
    in_p: *const CSiftAggInput,
    desc: *mut c_void,
    out: *mut *mut SiftColPred,
    nout: *mut c_int,
    err: *mut SiftErrBuf,
) {
    // SAFETY: `spec`, `schema`, `desc`, `out`, `nout` are valid.
    unsafe {
        *out = ptr::null_mut();
        *nout = 0;
        let prune_n = (*spec).vqual_prune_n;
        if prune_n <= 0 {
            return;
        }
        // `TupleDescData.natts` is at offset 0 of `TupleDescData`.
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
            let clause = pg_list_nth((*spec).vqual, i, err);
            let mut ci = CF2ZoneClauseInfo::default();
            sift_pg_zones_unpack_clause(clause, &mut ci, err);
            if err_failed(err) {
                return;
            }
            let dst = preds.add(n as usize);
            if extract_iin_pred(spec, sch, first, in_p, natts, &ci, dst, err)
                || (!err_failed(err)
                    && extract_column_pred(spec, sch, first, in_p, desc, natts, &ci, dst, err))
                || (!err_failed(err) && extract_json_leaf_pred(spec, sch, &ci, dst, err))
            {
                n += 1;
            }
            if err_failed(err) {
                return;
            }
        }
        *out = preds;
        *nout = n;
    }
}

/// Direct C-ABI export of `sift_f2_agg_ext_preds` (called by `f2as_arms_hooks.c`).
///
/// # Safety
/// All pointers must match `sift_f2_agg_ext_preds` in `col/f2/agg/scan_int.h`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_agg_ext_preds(
    spec: *const CSiftAggSpec,
    rel: *mut c_void,
    schema: *const SiftColSchema,
    first: *const c_int,
    out: *mut *mut SiftColPred,
    nout: *mut c_int,
) {
    // SAFETY: pushes `SiftFfiFrame` and rethrows PG errors cleanly.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            let mut is_index = false;
            crate::f2_storage::col_delta::sift_cd_pg_rel_info(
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
                agg_ext_preds(spec, schema, first, ptr::null(), meta.desc, out, nout, eb);
            }
            err_status(eb)
        });
    }
}

pub(crate) unsafe fn scan_set_ext_impl(
    scan: *mut c_void,
    spec: *const CSiftAggSpec,
    index: *mut c_void,
    err: *mut SiftErrBuf,
) {
    // SAFETY: `scan`, `spec`, `index` are valid.
    unsafe {
        let mut in_b: Box<CSiftAggInput> = Box::new(core::mem::zeroed());
        let _ = sift_pg_zones_eval_op(
            6,
            index,
            ptr::null(),
            ptr::null(),
            0,
            0,
            0,
            0,
            in_b.as_mut() as *mut CSiftAggInput as *mut c_void,
            ptr::null_mut(),
            ptr::null_mut(),
            err,
        );
        if err_failed(err) {
            return;
        }
        let mut meta = CF2ScanRelMeta::default();
        if !sift_pg_scan_rel_meta(index, false, &mut meta, err) || err_failed(err) {
            return;
        }
        let mut ext: *mut SiftColPred = ptr::null_mut();
        let mut next: c_int = 0;
        agg_ext_preds(
            spec,
            meta.schema,
            meta.first,
            in_b.as_ref(),
            meta.desc,
            &mut ext,
            &mut next,
            err,
        );
        if !err_failed(err) && next > 0 {
            scan_set_ext_preds_impl(scan, ext, next, ptr::null_mut());
            scan_set_ext_recheck_impl(scan);
        }
    }
}
