//! Submodule split from `jsonb.rs`.

use crate::hooks::agg_class_of_oid;
use crate::hooks::sift_rs_un_leaf_type;
use crate::hooks::{
    sift_agg_elem_vatt_col, sift_agg_elems_leaf, sift_agg_unnest_group_of,
    sift_agg_unnest_member_leaf, sift_rs_un_each_kind_slot, sift_rs_un_number_cast_read,
    sift_rs_un_present_leaf, sift_rs_un_seed_each, sift_rs_un_seed_object_keys,
    sift_rs_un_seed_unnest_array,
};
use crate::plan::abi::join::CSiftAggElemRte;
use crate::plan::abi::unnest::{
    F_TEXTEQ, SAGG_E_ELEMS_INT, SAGG_E_ELEMS_TEXT, SAGG_E_MEMBERS, SAGG_E_PATH, SAGG_E_RECORDSET,
    SAGG_SRC_ELEM, SAGG_V_CAST, SAGG_V_INT2, SAGG_V_NONE, SAGG_V_NUMBER, SAGG_V_RAW, SAGG_V_TEXT,
    SIFT_AGG_ELEM_PRESENT, SIFT_AGG_ELEM_VATT, SIFT_AGG_ORD_LEAF, SIFT_AGG_SCALE_DATUM,
    SIFT_COLD_ASTEXT, elem_ord_slot, ext_stream, ext_stream_mut,
};
use crate::plan::common::pg_call_ret;
use crate::plan::consts::{
    F_FLOAT8_JSONB, F_JSONB_EXTRACT_PATH_TEXT, F_JSONB_TYPEOF, SAGG_E_EACH, SAGG_E_EACH_TEXT,
    SAGG_E_OBJECT_KEYS, SAGG_E_UNNEST,
};
use crate::plan::unnest::elements::{members_column_inner, members_seed_inner};
use crate::plan::unnest::host::requests;
use crate::plan::unnest::host::{
    TAG_CASETESTEXPR, UNNEST_TAG_CASEEXPR as TAG_CASEEXPR,
    UNNEST_TAG_COERCEVIAIO as TAG_COERCEVIAIO, UNNEST_TAG_CONST as TAG_CONST,
    UNNEST_TAG_FUNCEXPR as TAG_FUNCEXPR, UNNEST_TAG_OPEXPR as TAG_OPEXPR,
    UNNEST_TAG_VAR as TAG_VAR, expr_type, get_opcode, lappend, list_len, list_make1, list_nth,
    list_nth_cell_ptr_addr, make_string_cstr, node_inspect, pg_copy, text_datum_to_cstr,
};
use crate::plan::unnest::host_plan::agg_plan_view;
use crate::plan::unnest::jsonb::{rte_column, seed_recordset, table_column};
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use sift_abi::agg::{SAGG_C_BOOL, SAGG_C_F64, SAGG_C_I32, SAGG_C_I64, SAGG_C_TEXT};
use sift_abi::pg::{FLOAT8OID, INT8OID, JSONBOID, NUMERICOID, TEXTOID};
use sift_host::SiftError;
use sift_pg_agg_abi::agg::{CSiftAggXElem, SIFT_AGG_XELEM_COLS};
use sift_pg_agg_abi::core_expr_str::CSiftAggCol;

pub unsafe fn unnest_member_type_inner(
    p: *mut c_void,
    rte: &CSiftAggElemRte,
    name: *const c_char,
    astext: &mut bool,
) -> Result<u32, SiftError> {
    let pv = agg_plan_view(p)?;
    // SAFETY: `pv` points to valid `AggPlan` fields.
    unsafe {
        let mut key: *const c_char = ptr::null();
        let att = if *pv.is_table {
            table_column(p, rte, &mut key)?
        } else {
            rte_column(p, rte, &mut key)? + 1
        };
        let r = &*pv.leaves;
        if att <= 0 || !*r.json.add(att as usize) {
            return Ok(0);
        }
        let group = sift_agg_unnest_group_of(pv.leaves, att, key);
        if group < 0 {
            return Ok(0);
        }
        let leaf = if !name.is_null() {
            sift_agg_unnest_member_leaf(pv.leaves, att, group, name)
        } else {
            sift_agg_elems_leaf(pv.leaves, att, group)
        };
        if leaf < 0 {
            return Ok(0);
        }
        let d = &*(*r.schema).cols.add(leaf as usize);
        *astext = (d.flags & SIFT_COLD_ASTEXT) != 0;
        Ok(sift_rs_un_leaf_type(
            u32::from(d.kind),
            i32::from(d.lane),
            u32::from(d.flags),
            u32::from(d.store),
            u32::from(d.col_type),
        ))
    }
}

pub unsafe fn unnest_doc_leaf_inner(
    p: *mut c_void,
    rte: &CSiftAggElemRte,
    leaf: &mut c_int,
) -> Result<bool, SiftError> {
    let pv = agg_plan_view(p)?;
    // SAFETY: `pv` points to valid `AggPlan` fields.
    unsafe {
        let mut key: *const c_char = ptr::null();
        let att = if !rte.key.is_null() && !*pv.is_table {
            rte_column(p, rte, &mut key)? + 1
        } else {
            0
        };
        *leaf = if !key.is_null() {
            sift_rs_un_present_leaf(pv.leaves, att)
        } else {
            -1
        };
        Ok(rte.key.is_null() || *leaf >= 0)
    }
}

unsafe fn fn_seed(
    p: *mut c_void,
    rte: &CSiftAggElemRte,
    e: &mut CSiftAggXElem,
    key: *const c_char,
    att: c_int,
    names: &mut *mut c_void,
) -> Result<bool, SiftError> {
    let pv = agg_plan_view(p)?;
    // SAFETY: `pv` points to valid `AggPlan` fields.
    unsafe {
        match rte.r#fn {
            SAGG_E_RECORDSET | SAGG_E_PATH => seed_recordset(p, e, rte, key, att, names),
            SAGG_E_UNNEST => Ok(sift_rs_un_seed_unnest_array(
                pv.leaves,
                e,
                rte.elem,
                att,
                *pv.is_table,
            )),
            SAGG_E_ELEMS_TEXT | SAGG_E_ELEMS_INT => {
                let mut r = requests::PlanAction::default();
                r.arg0 = pv.leaves.cast();
                r.arg1 = (e as *mut CSiftAggXElem).cast();
                r.arg2 = key.cast_mut().cast();
                r.arg3 = (names as *mut *mut c_void).cast();
                r.i32s[0] = att;
                Ok(r.execute(50)?.u64s[0] != 0)
            }
            SAGG_E_OBJECT_KEYS => {
                if !sift_rs_un_seed_object_keys(pv.leaves, e, key, att) {
                    return Ok(false);
                }
                *names = list_make1(make_string_cstr(c"jsonb_object_keys".as_ptr())?)?;
                Ok(true)
            }
            SAGG_E_MEMBERS => Ok(members_seed_inner(pv.leaves, e, key, att)),
            _ => Ok(sift_rs_un_seed_each(pv.leaves, e, key, att)),
        }
    }
}

pub unsafe fn unnest_elem_seed_inner(
    p: *mut c_void,
    rte: &CSiftAggElemRte,
    left: bool,
    e: &mut CSiftAggXElem,
    names: &mut *mut c_void,
) -> Result<bool, SiftError> {
    let pv = agg_plan_view(p)?;
    // SAFETY: `pv` points to valid `AggPlan` fields.
    unsafe {
        let mut key: *const c_char = ptr::null();
        let att = if *pv.is_table {
            table_column(p, rte, &mut key)?
        } else {
            rte_column(p, rte, &mut key)? + 1
        };
        let mut seed = CSiftAggXElem::zeroed();
        seed.r#fn = rte.r#fn;
        seed.attno = att;
        seed.r#type = if rte.r#fn == SAGG_E_UNNEST {
            rte.elem
        } else {
            expr_type(rte.array)?
        };
        seed.key = key.cast_mut();
        seed.left = left;
        *e = seed;
        *names = ptr::null_mut();
        if att <= 0 || (!(*pv.leaves).schema.is_null() && fn_seed(p, rte, e, key, att, names)?) {
            return Ok(att > 0);
        }
        *e = seed;
        *names = ptr::null_mut();
        if !*pv.is_table {
            return Ok(false);
        }
        let mut r = requests::PlanAction::default();
        r.arg0 = p;
        r.arg1 = (e as *mut CSiftAggXElem).cast();
        r.arg2 = (rte as *const CSiftAggElemRte).cast_mut().cast();
        r.arg3 = (names as *mut *mut c_void).cast();
        Ok(r.execute(51)?.u64s[0] != 0)
    }
}

pub unsafe fn unnest_seed_inner(
    p: *mut c_void,
    elem_rel: *mut c_void,
    rte: &CSiftAggElemRte,
    left: bool,
) -> Result<bool, SiftError> {
    let pv = agg_plan_view(p)?;
    // SAFETY: `pv` points to valid `AggPlan` fields.
    unsafe {
        let x = requests::PlanAction::default()
            .execute(24)?
            .arg0
            .cast::<sift_pg_agg_abi::agg::CSiftAggExt>();
        if !unnest_elem_seed_inner(p, rte, left, &mut (*x).elem, &mut (*x).elem_names)? {
            return Ok(false);
        }
        (*x).unnest = true;
        (*x).elem_array = if node_inspect(rte.array)?.tag == TAG_VAR {
            ptr::null_mut()
        } else {
            list_make1(pg_copy(rte.array)?)?
        };
        *pv.xseed = x;
        *pv.elem_rel = elem_rel;
        *pv.elem_ord_attno = rte.ord_attno;
        let bn = node_inspect(rte.base)?;
        let mut rr = requests::RelationPaths::default();
        rr.arg0 = *pv.rel;
        let relid = rr.execute()?.i32s[0];
        *pv.pair_doc = if !elem_rel.is_null() && !left && bn.tag == TAG_VAR && bn.i32s[0] == relid {
            bn.i32s[1] as i16
        } else {
            0
        };
        *pv.batch_ok = pv.jb_row_quals();
        Ok(true)
    }
}

/// Exported C-ABI replacement for `sift_agg_unnest_seed`.
///
/// # Safety
/// Pointers must be valid per `agg/unnest/jsonb.h`.
pub unsafe extern "C" fn sift_agg_unnest_seed(
    p: *mut c_void,
    elem_rel: *mut c_void,
    rte: *const CSiftAggElemRte,
    left: bool,
) -> bool {
    pg_call_ret(false, || {
        // SAFETY: `rte` is valid.
        unsafe { unnest_seed_inner(p, elem_rel, &*rte, left) }
    })
}

unsafe fn is_value_var(p: *mut c_void, n: *const c_void, typid: u32) -> Result<bool, SiftError> {
    let vn = node_inspect(n)?;
    if vn.tag != TAG_VAR || vn.i32s[2] != 0 || vn.i32s[1] != 2 || vn.u32s[0] != typid {
        return Ok(false);
    }
    let pv = agg_plan_view(p)?;
    // SAFETY: `pv.elem_rel` is valid.
    unsafe {
        let mut er = requests::RelationPaths::default();
        er.arg0 = *pv.elem_rel;
        Ok(vn.i32s[0] == er.execute()?.i32s[0])
    }
}

unsafe fn is_value_text(p: *mut c_void, n: *const c_void) -> Result<bool, SiftError> {
    let op = node_inspect(n)?;
    if op.tag != TAG_OPEXPR
        || get_opcode(op.u32s[0])? != F_JSONB_EXTRACT_PATH_TEXT
        || list_len(op.ptrs[0])? != 2
        // SAFETY: `p` is valid.
        || !unsafe { is_value_var(p, list_nth(op.ptrs[0], 0)?, JSONBOID)? }
    {
        return Ok(false);
    }
    let path = node_inspect(list_nth(op.ptrs[0], 1)?)?;
    if path.tag != TAG_CONST || path.i32s[2] != 0 {
        return Ok(false);
    }
    let mut ar = requests::Array::default();
    ar.i32s[0] = 0;
    ar.u64s[0] = path.u64s[0];
    Ok(ar.execute()?.i32s[0] == 0)
}

unsafe fn is_typeof_number(
    p: *mut c_void,
    arg: *const c_void,
    test: *const c_void,
) -> Result<bool, SiftError> {
    let op = node_inspect(test)?;
    if op.tag != TAG_OPEXPR || get_opcode(op.u32s[0])? != F_TEXTEQ || list_len(op.ptrs[0])? != 2 {
        return Ok(false);
    }
    let a0 = list_nth(op.ptrs[0], 0)?;
    let a1 = list_nth(op.ptrs[0], 1)?;
    let a0_is_c = node_inspect(a0)?.tag == TAG_CONST;
    let (mut l, r) = if a0_is_c { (a1, a0) } else { (a0, a1) };
    if !arg.is_null() {
        l = if node_inspect(l)?.tag == TAG_CASETESTEXPR {
            arg.cast_mut()
        } else {
            ptr::null_mut()
        };
    }
    let ln = node_inspect(l)?;
    let rn = node_inspect(r)?;
    if ln.tag != TAG_FUNCEXPR
        || ln.u32s[0] != F_JSONB_TYPEOF
        // SAFETY: `p` is valid.
        || !unsafe { is_value_var(p, list_nth(ln.ptrs[0], 0)?, JSONBOID)? }
        || rn.tag != TAG_CONST
        || rn.i32s[2] != 0
    {
        return Ok(false);
    }
    let s = text_datum_to_cstr(rn.u64s[0])?;
    // SAFETY: `s` is a valid C string.
    Ok(unsafe { CStr::from_ptr(s).to_bytes() } == b"number")
}

unsafe fn is_number_guard(p: *mut c_void, e: *const c_void) -> Result<bool, SiftError> {
    let c = node_inspect(e)?;
    if c.tag != TAG_CASEEXPR || list_len(c.ptrs[1])? != 1 {
        return Ok(false);
    }
    if !c.ptrs[2].is_null() {
        let def = node_inspect(c.ptrs[2])?;
        if def.tag != TAG_CONST || def.i32s[2] == 0 {
            return Ok(false);
        }
    }
    let w = node_inspect(list_nth(c.ptrs[1], 0)?)?;
    let cast = node_inspect(w.ptrs[1])?;
    // SAFETY: `p` is valid.
    unsafe {
        Ok(cast.tag == TAG_FUNCEXPR
            && cast.u32s[0] == F_FLOAT8_JSONB
            && is_value_var(p, list_nth(cast.ptrs[0], 0)?, JSONBOID)?
            && is_typeof_number(p, c.ptrs[0], w.ptrs[0])?)
    }
}

unsafe fn value_read(
    p: *mut c_void,
    el: &CSiftAggXElem,
    e: *const c_void,
) -> Result<u32, SiftError> {
    let en = node_inspect(e)?;
    let cast = if en.tag == TAG_FUNCEXPR {
        sift_rs_un_number_cast_read(en.u32s[0])
    } else {
        SAGG_V_NONE
    };
    let pv = agg_plan_view(p)?;
    // SAFETY: `pv` points to valid `AggPlan` fields.
    unsafe {
        if el.r#fn == SAGG_E_EACH && is_number_guard(p, e)? {
            return Ok(SAGG_V_NUMBER);
        }
        if el.r#fn == SAGG_E_EACH
            && cast != SAGG_V_NONE
            && is_value_var(p, list_nth(en.ptrs[0], 0)?, JSONBOID)?
        {
            return Ok(
                if cast == SAGG_V_CAST
                    || (!*pv.is_table && (el.vread == cast || el.col_type[1] == FLOAT8OID))
                {
                    cast
                } else {
                    SAGG_V_CAST
                },
            );
        }
        if en.tag == TAG_COERCEVIAIO {
            let ok = if el.r#fn == SAGG_E_EACH {
                is_value_text(p, en.ptrs[0])?
            } else {
                is_value_var(p, en.ptrs[0], TEXTOID)?
            };
            if ok {
                return Ok(SAGG_V_TEXT);
            }
        }
        Ok(
            if el.r#fn == SAGG_E_EACH_TEXT && is_value_var(p, e, TEXTOID)? {
                SAGG_V_RAW
            } else {
                SAGG_V_NONE
            },
        )
    }
}

unsafe fn present_column(p: *mut c_void, out: *mut CSiftAggCol) -> Result<bool, SiftError> {
    let pv = agg_plan_view(p)?;
    // SAFETY: `pv` points to valid `AggPlan` fields.
    unsafe {
        let x = &mut *(*pv.xseed);
        let stream = *pv.elem_stream;
        let names_ptr: *mut *mut c_void = if stream == 0 {
            &raw mut x.elem_names
        } else {
            list_nth_cell_ptr_addr(x.stream_names, stream - 1)?
        };
        let el = ext_stream_mut(x, stream);
        if el.r#fn != SAGG_E_RECORDSET || el.group_leaf < 0 || el.ncols == 0 {
            return Ok(false);
        }
        let mut at = 0usize;
        while (at as c_int) < el.ncols && !el.col_kind[at] {
            at += 1;
        }
        if at as c_int == el.ncols {
            if el.ncols as usize == SIFT_AGG_XELEM_COLS {
                return Ok(false);
            }
            el.col_leaf[at] = el.col_leaf[0];
            el.col_type[at] = INT8OID;
            el.col_kind[at] = true;
            el.ncols += 1;
            let n0 = node_inspect(list_nth(*names_ptr, 0)?)?.cstr;
            *names_ptr = lappend(*names_ptr, make_string_cstr(n0)?)?;
        }
        let mut col = CSiftAggCol::zeroed();
        col.attno = el.attno;
        col.typid = INT8OID;
        col.src = SAGG_SRC_ELEM;
        col.slot = at as c_int;
        *out = col;
        Ok(true)
    }
}

pub unsafe fn each_value_inner(p: *mut c_void, n: *const c_void) -> Result<bool, SiftError> {
    let pv = agg_plan_view(p)?;
    // SAFETY: `pv` points to valid `AggPlan` fields.
    unsafe {
        Ok(*pv.elem_stream == 0
            && (*(*pv.xseed)).elem.r#fn == SAGG_E_EACH
            && is_value_var(p, n, JSONBOID)?)
    }
}

/// Exported C-ABI replacement for `sift_agg_each_value_read`.
///
/// # Safety
/// Pointers must be valid per `agg/unnest/jsonb.h`.
pub unsafe extern "C" fn sift_agg_each_value_read(p: *const c_void, e: *const c_void) -> bool {
    pg_call_ret(false, || {
        let mp = p.cast_mut();
        let pv = agg_plan_view(mp)?;
        // SAFETY: `pv` points to valid `AggPlan` fields.
        unsafe {
            if (*pv.elem_rel).is_null() || (*pv.xseed).is_null() {
                return Ok(false);
            }
            let el = ext_stream(&*(*pv.xseed), *pv.elem_stream);
            if el.r#fn < SAGG_E_EACH || el.vread == SAGG_V_NONE {
                return Ok(false);
            }
            let en = node_inspect(e)?;
            if en.tag == TAG_VAR && en.i32s[1] != 2 {
                return Ok(false);
            }
            Ok(value_read(mp, el, e)? == el.vread && expr_type(e)? == el.col_type[1])
        }
    })
}

pub unsafe fn each_kind_slot_inner(p: *mut c_void, n: *const c_void) -> Result<c_int, SiftError> {
    // SAFETY: `p` is valid.
    unsafe {
        if !each_value_inner(p, n)? {
            return Ok(-1);
        }
        let pv = agg_plan_view(p)?;
        Ok(sift_rs_un_each_kind_slot(&mut (*(*pv.xseed)).elem))
    }
}

unsafe fn value_column(
    p: *mut c_void,
    e: *const c_void,
    out: *mut CSiftAggCol,
) -> Result<bool, SiftError> {
    let pv = agg_plan_view(p)?;
    // SAFETY: `pv` points to valid `AggPlan` fields.
    unsafe {
        let el = ext_stream_mut(&mut *(*pv.xseed), *pv.elem_stream);
        let read = value_read(p, el, e)?;
        if read == SAGG_V_NONE || (el.vread != SAGG_V_NONE && el.vread != read) {
            return Ok(false);
        }
        let typ = expr_type(e)?;
        if el.vread != SAGG_V_NONE && el.col_type[1] != typ {
            return Ok(false);
        }
        if typ == NUMERICOID && read == SAGG_V_TEXT && pv.jb_exact_values() {
            *pv.heap_rows = true;
        } else if read < SAGG_V_INT2 && typ != el.col_type[1] {
            return Ok(false);
        }
        el.vread = read;
        el.col_type[1] = typ;
        let mut col = CSiftAggCol::zeroed();
        col.attno = el.attno;
        col.typid = typ;
        col.scale = if typ == NUMERICOID {
            SIFT_AGG_SCALE_DATUM
        } else {
            0
        };
        col.src = SAGG_SRC_ELEM;
        col.slot = 1;
        *out = col;
        Ok(true)
    }
}

pub unsafe fn unnest_column_inner(
    p: *mut c_void,
    e: *const c_void,
    out: *mut CSiftAggCol,
) -> Result<bool, SiftError> {
    let pv = agg_plan_view(p)?;
    // SAFETY: `pv` points to valid `AggPlan` fields.
    unsafe {
        if (*pv.elem_rel).is_null() || (*pv.xseed).is_null() {
            return Ok(false);
        }
        let el = ext_stream(&*(*pv.xseed), *pv.elem_stream);
        let mut er = requests::RelationPaths::default();
        er.arg0 = *pv.elem_rel;
        let elem_relid = er.execute()?.i32s[0];
        let en = node_inspect(e)?;
        if en.tag == TAG_VAR && en.i32s[0] == elem_relid && en.i32s[1] == SIFT_AGG_ELEM_PRESENT {
            return present_column(p, out);
        }
        if en.tag == TAG_VAR && en.i32s[0] == elem_relid && en.i32s[1] >= SIFT_AGG_ELEM_VATT {
            *out = sift_agg_elem_vatt_col(en.i32s[1], en.u32s[0]);
            return Ok((*out).src == SAGG_SRC_ELEM
                && (*out).slot < el.ncols
                && el.col_type[(*out).slot as usize] == en.u32s[0]);
        }
        if *pv.elem_stream == 0
            && *pv.elem_ord_attno > 0
            && en.tag == TAG_VAR
            && en.i32s[0] == elem_relid
            && en.i32s[2] == 0
            && en.i32s[1] == *pv.elem_ord_attno
            && en.u32s[0] == INT8OID
        {
            let mut slot = elem_ord_slot(el);
            if slot < 0 {
                let mut_el = &mut (*(*pv.xseed)).elem;
                if mut_el.ncols as usize == SIFT_AGG_XELEM_COLS {
                    return Ok(false);
                }
                slot = mut_el.ncols;
                mut_el.ncols += 1;
                mut_el.col_leaf[slot as usize] = SIFT_AGG_ORD_LEAF;
                mut_el.col_type[slot as usize] = INT8OID;
                mut_el.col_kind[slot as usize] = false;
                if mut_el.r#fn < SAGG_E_EACH {
                    (*(*pv.xseed)).elem_names =
                        lappend((*(*pv.xseed)).elem_names, make_string_cstr(c"".as_ptr())?)?;
                }
            }
            let mut col = CSiftAggCol::zeroed();
            col.attno = el.attno;
            col.typid = INT8OID;
            col.src = SAGG_SRC_ELEM;
            col.slot = slot;
            *out = col;
            return Ok(true);
        }
        if el.r#fn == SAGG_E_MEMBERS {
            return members_column_inner(p, e, out);
        }
        if el.r#fn >= SAGG_E_EACH && (en.tag != TAG_VAR || en.i32s[1] == 2) {
            return value_column(p, e, out);
        }
        if en.tag != TAG_VAR
            || en.i32s[0] != elem_relid
            || en.i32s[2] != 0
            || en.i32s[1] < 1
            || en.i32s[1] > el.ncols
            || (el.r#fn >= SAGG_E_EACH && en.i32s[1] != 1)
        {
            return Ok(false);
        }
        let cls = agg_class_of_oid(en.u32s[0]);
        if !matches!(
            cls,
            SAGG_C_I32 | SAGG_C_I64 | SAGG_C_BOOL | SAGG_C_TEXT | SAGG_C_F64
        ) {
            return Ok(false);
        }
        let slot = if !(*pv.elem_map).is_null() {
            *(*pv.elem_map).add((en.i32s[1] - 1) as usize)
        } else {
            en.i32s[1] - 1
        };
        if agg_class_of_oid(el.col_type[slot as usize]) != cls
            || (cls == SAGG_C_I32 && el.col_type[slot as usize] != en.u32s[0])
        {
            return Ok(false);
        }
        let mut col = CSiftAggCol::zeroed();
        col.attno = el.attno;
        col.typid = en.u32s[0];
        col.src = SAGG_SRC_ELEM;
        col.slot = slot;
        *out = col;
        Ok(true)
    }
}

/// Exported C-ABI replacement for `sift_agg_unnest_column`.
///
/// # Safety
/// Pointers must be valid per `agg/plan/ffi.h`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_unnest_column(
    p: *mut c_void,
    e: *const c_void,
    out: *mut CSiftAggCol,
) -> bool {
    pg_call_ret(false, || {
        // SAFETY: valid pointers.
        unsafe { unnest_column_inner(p, e, out) }
    })
}
