use super::agg_zones::{col_def_is_wide, index_col};
use crate::common::call_eb;
use crate::consts::BT_EQUAL_STRATEGY;
use crate::scan::fill::pg_scan::{
    CF2ZoneClauseInfo, sift_f2e_pg_collate_is_c, sift_f2e_pg_collation_ascii_lower,
    sift_f2e_pg_collation_deterministic, sift_pg_scan_rel_meta, sift_pg_zones_unpack_clause,
    sift_r3_pred_key_value_try, zones_init_input,
};
use crate::scan::fill::{ScanSchema, pg_scan::CF2ScanRelMeta};
use crate::scan::layout::scan_state;
use core::ffi::{c_char, c_int};
use core::ptr;
use sift_abi::HostRel;
use sift_abi::col::{
    SIFT_COL_CMP_EQ, SIFT_COL_CMP_IIN, SIFT_COL_CMP_IN, SIFT_COL_CMP_ISNULL, SIFT_COL_CMP_NOTNULL, SIFT_COLS_F4,
    SIFT_COLS_F8, SIFT_COLS_INT, SIFT_COLS_STR, SIFT_COLT_BOOL,
};
use sift_abi::pg::{BOOLOID, FLOAT4OID, FLOAT8OID, INT2OID, INT4OID, INT8OID, NUMERICOID, TEXTOID, VARCHAROID};
use sift_host::SiftError;
use sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftAggSpec;
use sift_pg_agg_plan::plan::expr::lower::CSiftAggInput;
use sift_pg_base::abi::SIFT_AGG_BQ_RELID;
use sift_pg_base::abi::consts::{
    BT_GREATER_STRATEGY, BT_LESS_STRATEGY, SIFT_AGG_JB_VATT, SIFT_AGG_JF8_VATT, SIFT_AGG_JHELD_VATT,
    SIFT_AGG_JINT_VATT, SIFT_AGG_JTEXT_VATT, TEXT_EQUAL_OPERATOR,
};
use sift_pg_base::pg::error::pg_try;
use sift_pg_base::pg::gateway::palloc_aligned_in_checked;
use sift_pg_base::pg::mem::alloc_typed;
use sift_pg_f2_storage::consts::SK_SEARCHARRAY;
use sift_pg_f2_storage::storage::l0::zone_verdict::{SiftColDef, SiftColPred, SiftColValUnion, SiftColValue};
use sift_pg_f2_storage::storage::leaf;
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
crate::scan::pg_safe_fns! {
    eval_const_pg(spec: &CSiftAggSpec, node: Option<&sift_abi::PgNode>) -> Result<Option<(u64, bool)>, SiftError> => {
    let mut a = leaf::preaggregate::F2AggEvalConstOrRuntime::new(
        crate::common::host_arg(spec),
        node.map_or(ptr::null_mut(), |node| node.as_ptr()),
    );
    pg_try(|eb| { a.call(eb) })?;
    Ok(a.flag0.then_some((a.value0, a.flag1)))
    };
}
crate::scan::pg_safe_fns! {
    text_datum_pg(d: u64, check: bool) -> Result<(ptr::NonNull<c_char>, u32, bool), SiftError> => {
    let mut a = leaf::primitives::AggJsonTextUnambiguous::new(4, d, check);
    pg_try(|eb| { a.call(eb) })?;
    let text = ptr::NonNull::new(a.arg0.cast()).ok_or_else(|| SiftError::invariant("missing text datum"))?;
    Ok((text, a.oid0, a.flag1))
    };
}
crate::scan::pg_safe_fns! {
    lower_value(d: u64, dst: &mut SiftColValue) -> Result<Option<bool>, SiftError> => {
        let (text, len, _) = text_datum_pg(d, false)?;
        let bytes = crate::guard::opt_slice(text.as_ptr().cast::<u8>(), len as usize);
        let (upper, high) = str_has_upper_or_high(bytes);
        if high {
            return Ok(None);
        }
        if upper {
            return Ok(Some(false));
        }
        let copy = palloc_aligned_in_checked(ptr::null_mut(), bytes.len().max(1), 1, false)?.cast::<c_char>();
        sift_pg_base::guard::copy_opt(text.as_ptr(), copy, bytes.len());
        dst.v = SiftColValUnion { s: copy };
        dst.len = len;
        Ok(Some(true))
    };
}
crate::scan::pg_safe_fns! {
    collation_eq_ok(collid: u32) -> Result<bool, SiftError> => {
    let mut a = leaf::primitives::TextBytesEqual { oid1: collid, ..Default::default() };
    pg_try(|eb| { a.call(eb) })?;
    Ok(a.flag0)
    };
}
crate::scan::pg_safe_fns! {
    lookup_btree_op(typid: u32, opno: u32, allow_ne: bool) -> Result<Option<(c_int, u32, u32)>, SiftError> => {
    let mut a = leaf::primitives::AggQualPrivateStrategy3011::new(11, typid, opno, allow_ne);
    pg_try(|eb| { a.call(eb) })?;
    Ok(a.flag0.then_some((a.index0, a.oid0, a.oid1)))
    };
}
#[inline]
fn rel_att(input: Option<&CSiftAggInput>, natts: c_int, varno: u32, varattno: i16, varlevelsup: u32) -> c_int {
    if varno != SIFT_AGG_BQ_RELID || varlevelsup != 0 || varattno <= 0 || vatt_is_json(c_int::from(varattno)) {
        return 0;
    }
    let Some(input) = input else {
        return if c_int::from(varattno) <= natts { c_int::from(varattno) } else { 0 };
    };
    let col = index_col(input, varattno);
    if col < 0 { 0 } else { col + 1 }
}
crate::scan::pg_safe_fns! {
    scalar_att_leaf(schema: &ScanSchema<'_>, att: c_int) -> c_int => {
    let Some(leaf) = schema.first_leaf(att) else { return -1 };
    let Some(d) = schema.def(leaf) else { return -1 };
    if d.lane != 0 || d.parent >= 0 || !{ d.path_bytes() }.is_empty() || col_def_is_wide(d) { -1 } else { leaf }
    };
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
fn json_leaf_def(cols: &[SiftColDef], attno: i16) -> Option<(c_int, &SiftColDef)> {
    let leaf = vatt_leaf(c_int::from(attno));
    let d = cols.get(leaf as usize)?;
    (d.parent < 0 && d.lane == 0 && !col_def_is_wide(d)).then_some((leaf, d))
}
fn extract_arr_pred<F>(
    d: u64,
    leaf: c_int,
    op: u32,
    collid: u32,
    exc_pass: bool,
    mut fill_one: F,
) -> Result<Option<SiftColPred>, SiftError>
where
    F: FnMut(u32, u64, &mut SiftColValue) -> Result<Option<bool>, SiftError>,
{
    unsafe {
        let mut arr = leaf::primitives::DatumGetArrayTypeP { value0: d, ..Default::default() };
        pg_try(|eb| arr.call(eb))?;
        let n = arr.index0.max(0) as usize;
        let el: &[u64] = crate::guard::opt_slice(arr.arg0.cast(), n);
        let nulls = crate::guard::opt_slice(arr.arg1.cast::<bool>(), n);
        let vals = alloc_typed::<SiftColValue>(n.max(1), true)?;
        let mut m: c_int = 0;
        for (i, &is_null) in nulls.iter().enumerate() {
            if is_null {
                continue;
            }
            match fill_one(arr.oid0, el[i], &mut crate::guard::opt_slice_mut(vals, m as usize + 1)[m as usize])? {
                None => return Ok(None),
                Some(true) => m += 1,
                Some(false) => {}
            }
        }
        Ok(Some(SiftColPred { col: leaf, op, nvals: m, vals, collid, exc_pass }))
    }
}
fn extract_iin_pred(
    spec: &CSiftAggSpec,
    schema: &ScanSchema<'_>,
    in_p: Option<&CSiftAggInput>,
    natts: c_int,
    ci: &CF2ZoneClauseInfo,
) -> Result<Option<SiftColPred>, SiftError> {
    if (ci.kind != 1 && ci.kind != 2) || ci.opno != TEXT_EQUAL_OPERATOR || !ci.use_or {
        return Ok(None);
    }
    let is_arr = ci.kind == 2;
    if !ci.v_is[0] || !is_text_type(ci.v_ty[0]) {
        return Ok(None);
    }
    unsafe {
        let att = rel_att(in_p, natts, ci.v_no[0], ci.v_att[0], ci.v_sup[0]);
        let leaf = scalar_att_leaf(schema, att);
        if leaf < 0 || schema.defs()[leaf as usize].store != SIFT_COLS_STR {
            return Ok(None);
        }
        let (r_node, r_ty) = if ci.lower_side == 1 {
            (ci.rhs, if is_arr { ci.rhs_elem_type } else { ci.rhs_type })
        } else {
            (ci.lhs, ci.lhs_type)
        };
        if !is_text_type(r_ty) {
            return Ok(None);
        }
        let (collid, opcoll) = (ci.lower_collid, ci.collid);
        if collid == 0
            || !call_eb(|eb| sift_f2e_pg_collation_ascii_lower(collid, eb))?
            || opcoll == 0
            || !call_eb(|eb| sift_f2e_pg_collation_deterministic(opcoll, eb))?
        {
            return Ok(None);
        }
        let Some((d, isnull)) = eval_const_pg(spec, r_node.cast::<sift_abi::PgNode>().as_ref())? else {
            return Ok(None);
        };
        if isnull {
            return Ok(Some(SiftColPred {
                col: leaf,
                op: SIFT_COL_CMP_IIN,
                nvals: 0,
                vals: ptr::null(),
                collid,
                exc_pass: false,
            }));
        }
        if is_arr {
            return extract_arr_pred(d, leaf, SIFT_COL_CMP_IIN, collid, false, |_, elem, dst| lower_value(elem, dst));
        }
        let vals = alloc_typed::<SiftColValue>(1, true)?;
        let Some(keep) = lower_value(d, &mut *vals)? else { return Ok(None) };
        Ok(Some(SiftColPred {
            col: leaf,
            op: SIFT_COL_CMP_IIN,
            nvals: i32::from(keep),
            vals: if keep { vals } else { ptr::null() },
            collid,
            exc_pass: false,
        }))
    }
}
fn extract_column_pred(
    spec: &CSiftAggSpec,
    schema: &ScanSchema<'_>,
    in_p: Option<&CSiftAggInput>,
    meta: &CF2ScanRelMeta,
    natts: c_int,
    ci: &CF2ZoneClauseInfo,
) -> Result<Option<SiftColPred>, SiftError> {
    if (ci.kind != 1 && ci.kind != 2) || !ci.use_or {
        return Ok(None);
    }
    let arr = ci.kind == 2;
    let is_col_var = |idx: usize| {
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
        return Ok(None);
    };
    if opno == 0 {
        return Ok(None);
    }
    unsafe {
        let att = rel_att(in_p, natts, ci.v_no[v_idx], ci.v_att[v_idx], ci.v_sup[v_idx]);
        let leaf = scalar_att_leaf(schema, att);
        if leaf < 0 {
            return Ok(None);
        }
        let is_txt = is_text_type(ci.v_ty[v_idx]);
        let Some((strategy, lt, rt)) = lookup_btree_op(if is_txt { TEXTOID } else { NUMERICOID }, opno, false)? else {
            return Ok(None);
        };
        if lt != rt
            || strategy < BT_LESS_STRATEGY
            || strategy > BT_GREATER_STRATEGY
            || (arr && strategy != BT_EQUAL_STRATEGY)
        {
            return Ok(None);
        }
        if is_txt {
            let ok_coll = if strategy == BT_EQUAL_STRATEGY {
                collation_eq_ok(ci.collid)?
            } else {
                ci.collid != 0 && sift_f2e_pg_collate_is_c(ci.collid)
            };
            if !ok_coll {
                return Ok(None);
            }
        }
        let Some((d, isnull)) = eval_const_pg(spec, r_node.cast::<sift_abi::PgNode>().as_ref())? else {
            return Ok(None);
        };
        if isnull {
            return Ok(None);
        }
        let empty =
            SiftColPred { col: leaf, op: SIFT_COL_CMP_IN, nvals: 0, vals: ptr::null(), collid: 0, exc_pass: false };
        let mut pred = empty;
        let mut ckp = leaf::preaggregate::ColKeyPreds {
            oid1: rt,
            oid2: ci.collid,
            index1: if arr { SK_SEARCHARRAY } else { 0 },
            index2: i32::from(att as i16),
            index3: strategy,
            value0: d,
            arg0: crate::common::host_arg(meta.schema),
            arg1: meta.first.cast_mut(),
            arg2: meta.desc.cast(),
            arg3: ptr::from_mut(&mut pred).cast(),
            ..Default::default()
        };
        pg_try(|eb| ckp.call(eb))?;
        if !ckp.flag0 {
            pred = empty;
        }
        pred.exc_pass = true;
        Ok(Some(pred))
    }
}
crate::scan::pg_safe_fns! {
    json_leaf_value(d: &SiftColDef, base: c_int, vartype: u32, ctype: u32, strategy: c_int, arr: bool, collid: u32, c_datum: u64, out: &mut SiftColValue,) -> Result<bool, SiftError> => {
        if base == SIFT_AGG_JTEXT_VATT && vartype == TEXTOID && d.store == SIFT_COLS_STR {
            if ctype != TEXTOID || strategy != BT_EQUAL_STRATEGY || !collation_eq_ok(collid)? {
                return Ok(false);
            }
            let (copy, len, unambig) = text_datum_pg(c_datum, true)?;
            out.v = SiftColValUnion { s: copy.as_ptr() };
            out.len = len;
            return Ok(unambig);
        }
        let float = base == SIFT_AGG_JF8_VATT
            && ((vartype == FLOAT8OID && d.store == SIFT_COLS_F8) || (vartype == FLOAT4OID && d.store == SIFT_COLS_F4))
            && (ctype == FLOAT8OID || ctype == FLOAT4OID);
        let boolean = base == SIFT_AGG_JB_VATT
            && vartype == BOOLOID
            && ctype == BOOLOID
            && d.store == SIFT_COLS_INT
            && d.col_type == SIFT_COLT_BOOL;
        let integer = (base == SIFT_AGG_JINT_VATT || base == SIFT_AGG_JHELD_VATT)
            && d.store == SIFT_COLS_INT
            && is_int_type(vartype)
            && is_int_type(ctype);
        if float || boolean || integer {
            *out = sift_r3_pred_key_value_try(ctype, -1, c_datum as usize)?;
            return Ok(!float || !arr || !out.v.f.is_nan());
        }
        Ok(false)
    };
}
fn extract_json_leaf_pred(
    spec: &CSiftAggSpec,
    schema: &SiftColSchema,
    ci: &CF2ZoneClauseInfo,
) -> Result<Option<SiftColPred>, SiftError> {
    use sift_pg_f2_storage::consts::OPS;
    let is_jvar = |idx: usize| {
        ci.v_is[idx]
            && ci.v_no[idx] == SIFT_AGG_BQ_RELID
            && ci.v_sup[idx] == 0
            && vatt_is_json(c_int::from(ci.v_att[idx]))
            && !vatt_is_member(c_int::from(ci.v_att[idx]))
    };
    unsafe {
        let cols = schema.cols();
        if (ci.kind == 4 || ci.kind == 5) && is_jvar(0) {
            let neg = ci.kind == 4;
            let leaf = vatt_leaf(c_int::from(ci.v_att[0]));
            if let Some(d) = cols.get(leaf as usize) {
                if ci.v_ty[0] == BOOLOID
                    && c_int::from(ci.v_att[0]) - leaf == SIFT_AGG_JB_VATT
                    && d.store == SIFT_COLS_INT
                    && d.col_type == SIFT_COLT_BOOL
                    && d.parent < 0
                    && d.lane == 0
                {
                    let val = alloc_typed::<SiftColValue>(1, true)?;
                    (*val).v = SiftColValUnion { i: i64::from(!neg) };
                    return Ok(Some(SiftColPred {
                        col: leaf,
                        op: SIFT_COL_CMP_EQ,
                        nvals: 1,
                        vals: val,
                        collid: 0,
                        exc_pass: true,
                    }));
                }
            }
            return Ok(None);
        }
        if ci.kind == 3 {
            if !is_jvar(0) {
                return Ok(None);
            }
            let Some((leaf, _)) = json_leaf_def(cols, ci.v_att[0]) else {
                return Ok(None);
            };
            let base = c_int::from(ci.v_att[0]) - leaf;
            if !matches!(
                base,
                SIFT_AGG_JTEXT_VATT | SIFT_AGG_JF8_VATT | SIFT_AGG_JB_VATT | SIFT_AGG_JINT_VATT | SIFT_AGG_JHELD_VATT
            ) {
                return Ok(None);
            }
            return Ok(Some(SiftColPred {
                col: leaf,
                op: if ci.is_not_null { SIFT_COL_CMP_NOTNULL } else { SIFT_COL_CMP_ISNULL },
                nvals: 0,
                vals: ptr::null(),
                collid: 0,
                exc_pass: true,
            }));
        }
        if (ci.kind != 1 && ci.kind != 2) || !ci.use_or {
            return Ok(None);
        }
        let arr = ci.kind == 2;
        let (v_idx, r_node, r_ty, opno) = if is_jvar(0) {
            (0usize, ci.rhs, ci.rhs_type, ci.opno)
        } else if !arr && is_jvar(1) {
            (1usize, ci.lhs, ci.lhs_type, ci.comm_opno)
        } else {
            return Ok(None);
        };
        if opno == 0 {
            return Ok(None);
        }
        let Some((leaf, d)) = json_leaf_def(cols, ci.v_att[v_idx]) else {
            return Ok(None);
        };
        let base = c_int::from(ci.v_att[v_idx]) - leaf;
        let vtype = ci.v_ty[v_idx];
        let Some((strategy, _lt, _rt)) = lookup_btree_op(vtype, opno, !arr)? else {
            return Ok(None);
        };
        if strategy <= 0 || (strategy as usize) >= OPS.len() || (arr && strategy != BT_EQUAL_STRATEGY) {
            return Ok(None);
        }
        let Some((val, isnull)) = eval_const_pg(spec, r_node.cast::<sift_abi::PgNode>().as_ref())? else {
            return Ok(None);
        };
        if isnull {
            return Ok(None);
        }
        if !arr {
            let vals = alloc_typed::<SiftColValue>(1, true)?;
            if !json_leaf_value(d, base, vtype, r_ty, strategy, false, ci.collid, val, &mut *vals)? {
                return Ok(None);
            }
            return Ok(Some(SiftColPred {
                col: leaf,
                op: OPS[strategy as usize],
                nvals: 1,
                vals,
                collid: ci.collid,
                exc_pass: true,
            }));
        }
        extract_arr_pred(val, leaf, SIFT_COL_CMP_IN, ci.collid, true, |et, elem, dst| {
            Ok(json_leaf_value(d, base, vtype, et, strategy, true, ci.collid, elem, dst)?.then_some(true))
        })
    }
}
crate::scan::pg_safe_fns! {
    pub(crate) agg_ext_preds<'a>(spec: &'a CSiftAggSpec, rel: &HostRel, in_p: Option<&CSiftAggInput>,) -> Result<&'a [SiftColPred], SiftError> => {
        let prune_n = spec.vqual_prune_n;
        if prune_n <= 0 {
            return Ok(&[]);
        }
        let meta = sift_pg_scan_rel_meta(rel.as_ptr(), in_p.is_none())?;
        let schema = ScanSchema::from_meta(&meta);
        let natts = meta.natts as c_int;
        let preds = alloc_typed::<SiftColPred>(prune_n as usize, false)?;
        let mut n: c_int = 0;

        for clause in
            sift_pg_base::pg::ast::list_iter_ptr::<core::ffi::c_void>(spec.vqual.cast()).take(prune_n as usize)
        {
            let ci = sift_pg_zones_unpack_clause(clause.cast::<sift_abi::PgNode>().as_ref())?;
            let extracted = if ci.lower_side != 0 {
                extract_iin_pred(spec, &schema, in_p, natts, &ci)?
            } else if let Some(pred) = extract_column_pred(spec, &schema, in_p, &meta, natts, &ci)? {
                Some(pred)
            } else {
                extract_json_leaf_pred(spec, &*meta.schema, &ci)?
            };
            if let Some(pred) = extracted {
                crate::guard::opt_slice_mut(preds, n as usize + 1)[n as usize] = pred;
                n += 1;
            }
        }
        Ok(crate::guard::opt_slice(preds, n as usize))
    };
}
crate::scan::pg_safe_fns! {
    pub(crate) scan_set_ext_impl(scan: &sift_abi::HostIndexScan, spec: &CSiftAggSpec, index: &HostRel,) -> Result<(), SiftError> => {
        let mut in_b: Box<CSiftAggInput> = Box::new(sift_pg_base::zero::FromZeros::new_zeroed());
        let _ = zones_init_input(index.as_ptr().cast(), ptr::null(), ptr::from_mut(in_b.as_mut()).cast(), None, None)?;
        let ext = agg_ext_preds(spec, index, Some(&in_b))?;
        if !ext.is_empty() {
            let state = scan_state(scan);
            state.ext_preds.set(ext.as_ptr().cast_mut());
            state.n_ext_preds.set(ext.len() as c_int);
            state.bridge_parts_skipped.set(ptr::null_mut());
            state.ext_recheck.set(true);
        }
        Ok(())
    };
}
