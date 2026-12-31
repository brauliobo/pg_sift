use crate::hooks::{
    agg_class_of_oid, sift_agg_elem_vatt_col, sift_agg_elems_leaf, sift_agg_unnest_group_of,
    sift_agg_unnest_member_leaf, sift_rs_un_each_kind_slot, sift_rs_un_leaf_type, sift_rs_un_number_cast_read,
    sift_rs_un_present_leaf, sift_rs_un_seed_each, sift_rs_un_seed_object_keys, sift_rs_un_seed_unnest_array,
};
use crate::plan::abi::join::CSiftAggElemRte;
use crate::plan::abi::rewrite::CAggPlan;
use crate::plan::abi::unnest::{
    F_TEXTEQ, SAGG_E_ELEMS_INT, SAGG_E_ELEMS_TEXT, SAGG_E_MEMBERS, SAGG_E_PATH, SAGG_E_RECORDSET, SAGG_SRC_ELEM,
    SAGG_V_CAST, SAGG_V_INT2, SAGG_V_NONE, SAGG_V_NUMBER, SAGG_V_RAW, SAGG_V_TEXT, SIFT_AGG_ELEM_PRESENT,
    SIFT_AGG_ELEM_VATT, SIFT_AGG_ORD_LEAF, SIFT_AGG_SCALE_DATUM, SIFT_COLD_ASTEXT, elem_ord_slot, ext_stream,
    ext_stream_mut,
};
use crate::plan::common::pg_call_ret;
use crate::plan::consts::{
    F_FLOAT8_JSONB, F_JSONB_EXTRACT_PATH_TEXT, F_JSONB_TYPEOF, SAGG_E_EACH, SAGG_E_EACH_TEXT, SAGG_E_OBJECT_KEYS,
    SAGG_E_UNNEST,
};
use crate::plan::unnest::elements::{members_column_inner, members_seed_inner};
use crate::plan::unnest::host::{TAG_CASETESTEXPR, requests};
use crate::plan::unnest::host::{
    UNNEST_TAG_CASEEXPR as TAG_CASEEXPR, UNNEST_TAG_COERCEVIAIO as TAG_COERCEVIAIO, UNNEST_TAG_CONST as TAG_CONST,
    UNNEST_TAG_FUNCEXPR as TAG_FUNCEXPR, UNNEST_TAG_OPEXPR as TAG_OPEXPR, UNNEST_TAG_VAR as TAG_VAR,
};
use crate::plan::unnest::host::{
    expr_type, get_opcode, lappend, list_first, list_len, list_make1, list_nth, list_nth_cell_ptr_addr,
    make_string_cstr, node_inspect, pg_copy, text_datum_to_cstr,
};
use crate::plan::unnest::jsonb::{rte_column, seed_recordset, table_column};
use crate::plan::views::UnnestLeavesView;
use core::ffi::{c_char, c_int};
use core::ptr;
use sift_abi::agg::{SAGG_C_BOOL, SAGG_C_F64, SAGG_C_I32, SAGG_C_I64, SAGG_C_TEXT};
use sift_abi::pg::{FLOAT8OID, INT8OID, JSONBOID, NUMERICOID, TEXTOID};
use sift_host::SiftError;
use sift_pg_agg_abi::agg::{CSiftAggXElem, SIFT_AGG_XELEM_COLS};
use sift_pg_agg_abi::core_expr_str::CSiftAggCol;
pub unsafe fn unnest_member_type_inner(
    p: &CAggPlan,
    rte: &CSiftAggElemRte,
    name: *const c_char,
    astext: &mut bool,
) -> Result<u32, SiftError> {
    unsafe {
        let mut key = ptr::null();
        let att = if p.is_table { table_column(p, rte, &mut key)? } else { rte_column(p, rte, &mut key)? + 1 };
        let leaves = UnnestLeavesView::new(&p.leaves);
        if att <= 0 || !leaves.is_json(att) {
            return Ok(0);
        }
        let group = sift_agg_unnest_group_of(&p.leaves, att, key);
        if group < 0 {
            return Ok(0);
        }
        let leaf = if !name.is_null() {
            sift_agg_unnest_member_leaf(&p.leaves, att, group, name)
        } else {
            sift_agg_elems_leaf(&p.leaves, att, group)
        };
        if leaf < 0 {
            return Ok(0);
        }
        let Some(d) = leaves.cols().get(leaf as usize) else {
            return Ok(0);
        };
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
pub unsafe fn unnest_doc_leaf_inner(p: &CAggPlan, rte: &CSiftAggElemRte, leaf: &mut c_int) -> Result<bool, SiftError> {
    unsafe {
        let mut key = ptr::null();
        let att = if !rte.key.is_null() && !p.is_table { rte_column(p, rte, &mut key)? + 1 } else { 0 };
        *leaf = if !key.is_null() { sift_rs_un_present_leaf(&p.leaves, att) } else { -1 };
        Ok(rte.key.is_null() || *leaf >= 0)
    }
}
fn fn_seed(
    p: &CAggPlan,
    rte: &CSiftAggElemRte,
    e: &mut CSiftAggXElem,
    key: *const c_char,
    att: c_int,
    names: &mut *mut sift_abi::PgList,
) -> Result<bool, SiftError> {
    unsafe {
        match rte.r#fn {
            SAGG_E_RECORDSET | SAGG_E_PATH => seed_recordset(p, e, rte, key, att, names),
            SAGG_E_UNNEST => Ok(sift_rs_un_seed_unnest_array(&p.leaves, e, rte.elem, att, p.is_table)),
            SAGG_E_ELEMS_TEXT | SAGG_E_ELEMS_INT => {
                let mut r = requests::PlanAction {
                    arg0: ptr::from_ref(&p.leaves).cast_mut().cast(),
                    arg1: core::ptr::from_mut(e).cast(),
                    arg2: key as *mut sift_abi::PgNode,
                    arg3: core::ptr::from_mut(names).cast(),
                    ..Default::default()
                };
                r.i32s[0] = att;
                Ok(r.execute(50)?.u64s[0] != 0)
            }
            SAGG_E_OBJECT_KEYS => {
                if !sift_rs_un_seed_object_keys(&p.leaves, e, key, att) {
                    return Ok(false);
                }
                *names = list_make1(make_string_cstr(c"jsonb_object_keys".as_ptr())?)?.cast();
                Ok(true)
            }
            SAGG_E_MEMBERS => Ok(members_seed_inner(&p.leaves, e, key, att)),
            _ => Ok(sift_rs_un_seed_each(&p.leaves, e, key, att)),
        }
    }
}
pub unsafe fn unnest_elem_seed_inner(
    p: &mut CAggPlan,
    rte: &CSiftAggElemRte,
    left: bool,
    e: &mut CSiftAggXElem,
    names: &mut *mut sift_abi::PgList,
) -> Result<bool, SiftError> {
    unsafe {
        let mut key = ptr::null();
        let att = if p.is_table { table_column(p, rte, &mut key)? } else { rte_column(p, rte, &mut key)? + 1 };
        let mut seed = CSiftAggXElem::zero();
        seed.r#fn = rte.r#fn;
        seed.attno = att;
        seed.r#type = if rte.r#fn == SAGG_E_UNNEST { rte.elem } else { expr_type(rte.array.cast())? };
        seed.key = key.cast_mut();
        seed.left = left;
        *e = seed;
        *names = ptr::null_mut();
        if att <= 0 || (UnnestLeavesView::new(&p.leaves).schema().is_some() && fn_seed(p, rte, e, key, att, names)?) {
            return Ok(att > 0);
        }
        *e = seed;
        *names = ptr::null_mut();
        if !p.is_table {
            return Ok(false);
        }
        let r = requests::PlanAction {
            arg0: ptr::from_mut(p).cast(),
            arg1: core::ptr::from_mut(e).cast(),
            arg2: core::ptr::from_ref(rte) as *mut sift_abi::PgNode,
            arg3: core::ptr::from_mut(names).cast(),
            ..Default::default()
        };
        Ok(r.execute(51)?.u64s[0] != 0)
    }
}
pub unsafe fn unnest_seed_inner(
    p: &mut CAggPlan,
    elem_rel: *mut sift_abi::PgNode,
    rte: &CSiftAggElemRte,
    left: bool,
) -> Result<bool, SiftError> {
    unsafe {
        let x = requests::PlanAction::default().execute(24)?.arg0.cast::<sift_pg_agg_abi::agg::CSiftAggExt>();
        let seed = &mut *x;
        if !unnest_elem_seed_inner(
            p,
            rte,
            left,
            &mut *(&raw mut seed.elem).cast(),
            &mut *(&raw mut seed.elem_names).cast(),
        )? {
            return Ok(false);
        }
        seed.unnest = true;
        seed.elem_array = if node_inspect(rte.array.cast())?.tag == TAG_VAR {
            ptr::null_mut()
        } else {
            list_make1(pg_copy(rte.array.cast())?)?.cast()
        };
        p.xseed = x;
        p.elem_rel = elem_rel.cast();
        p.elem_ord_attno = rte.ord_attno;
        let bn = node_inspect(rte.base.cast())?;
        let relid = crate::plan::unnest::host::rel_paths(p.rel.cast())?.i32s[0];
        p.pair_doc = if !elem_rel.is_null() && !left && bn.tag == TAG_VAR && bn.i32s[0] == relid {
            bn.i32s[1] as i16
        } else {
            0
        };
        p.batch_ok = p.jb_row_quals();
        Ok(true)
    }
}
pub unsafe extern "C" fn sift_agg_unnest_seed(
    p: *mut CAggPlan,
    elem_rel: *mut sift_abi::HostRelOptInfo,
    rte: *const CSiftAggElemRte,
    left: bool,
) -> bool {
    pg_call_ret(false, || unsafe { unnest_seed_inner(&mut *p, elem_rel.cast(), &*rte, left) })
}
fn is_value_var(p: &CAggPlan, n: *const sift_abi::PgNode, typid: u32) -> Result<bool, SiftError> {
    let vn = node_inspect(n.cast())?;
    if vn.tag != TAG_VAR || vn.i32s[2] != 0 || vn.i32s[1] != 2 || vn.u32s[0] != typid {
        return Ok(false);
    }
    {
        let mut er = requests::RelationPaths::default();
        er.arg0 = p.elem_rel.cast();
        Ok(vn.i32s[0] == er.execute()?.i32s[0])
    }
}
fn is_value_text(p: &CAggPlan, n: *const sift_abi::PgNode) -> Result<bool, SiftError> {
    let op = node_inspect(n.cast())?;
    if op.tag != TAG_OPEXPR
        || get_opcode(op.u32s[0])? != F_JSONB_EXTRACT_PATH_TEXT
        || list_len(op.ptrs[0].cast())? != 2
        || !is_value_var(p, list_first(op.ptrs[0].cast())?.cast(), JSONBOID)?
    {
        return Ok(false);
    }
    let path = node_inspect(list_nth(op.ptrs[0].cast(), 1)?)?;
    if path.tag != TAG_CONST || path.i32s[2] != 0 {
        return Ok(false);
    }
    let mut ar = requests::Array::default();
    ar.i32s[0] = 0;
    ar.u64s[0] = path.u64s[0];
    Ok(ar.execute()?.i32s[0] == 0)
}
fn is_typeof_number(
    p: &CAggPlan,
    arg: *const sift_abi::handles::Expr,
    test: *const sift_abi::PgNode,
) -> Result<bool, SiftError> {
    let op = node_inspect(test.cast())?;
    if op.tag != TAG_OPEXPR || get_opcode(op.u32s[0])? != F_TEXTEQ || list_len(op.ptrs[0].cast())? != 2 {
        return Ok(false);
    }
    let a0 = list_first(op.ptrs[0].cast())?;
    let a1 = list_nth(op.ptrs[0].cast(), 1)?;
    let a0_is_c = node_inspect(a0)?.tag == TAG_CONST;
    let (mut l, r) = if a0_is_c { (a1, a0) } else { (a0, a1) };
    if !arg.is_null() {
        l = if node_inspect(l)?.tag == TAG_CASETESTEXPR { arg as *mut sift_abi::PgNode } else { ptr::null_mut() };
    }
    let ln = node_inspect(l)?;
    let rn = node_inspect(r)?;
    if ln.tag != TAG_FUNCEXPR
        || ln.u32s[0] != F_JSONB_TYPEOF
        || !is_value_var(p, list_first(ln.ptrs[0].cast())?.cast(), JSONBOID)?
        || rn.tag != TAG_CONST
        || rn.i32s[2] != 0
    {
        return Ok(false);
    }
    let s = text_datum_to_cstr(rn.u64s[0])?;
    Ok(unsafe { sift_pg_base::cstr::cstr_bytes(s) } == b"number")
}
fn is_number_guard(p: &CAggPlan, e: *const sift_abi::PgNode) -> Result<bool, SiftError> {
    let c = node_inspect(e.cast())?;
    if c.tag != TAG_CASEEXPR || list_len(c.ptrs[1].cast())? != 1 {
        return Ok(false);
    }
    if !c.ptrs[2].is_null() {
        let def = node_inspect(c.ptrs[2].cast_const().cast())?;
        if def.tag != TAG_CONST || def.i32s[2] == 0 {
            return Ok(false);
        }
    }
    let w = node_inspect(list_first(c.ptrs[1].cast())?)?;
    let cast = node_inspect(w.ptrs[1].cast_const().cast())?;
    Ok(cast.tag == TAG_FUNCEXPR
        && cast.u32s[0] == F_FLOAT8_JSONB
        && is_value_var(p, list_first(cast.ptrs[0].cast())?.cast(), JSONBOID)?
        && is_typeof_number(p, c.ptrs[0].cast(), w.ptrs[0].cast())?)
}
fn value_read(p: &CAggPlan, el: &CSiftAggXElem, e: *const sift_abi::PgNode) -> Result<u32, SiftError> {
    let en = node_inspect(e.cast())?;
    let cast = if en.tag == TAG_FUNCEXPR { sift_rs_un_number_cast_read(en.u32s[0]) } else { SAGG_V_NONE };
    {
        if el.r#fn == SAGG_E_EACH && is_number_guard(p, e)? {
            return Ok(SAGG_V_NUMBER);
        }
        if el.r#fn == SAGG_E_EACH
            && cast != SAGG_V_NONE
            && is_value_var(p, list_first(en.ptrs[0].cast())?.cast(), JSONBOID)?
        {
            return Ok(if cast == SAGG_V_CAST || (!p.is_table && (el.vread == cast || el.col_type[1] == FLOAT8OID)) {
                cast
            } else {
                SAGG_V_CAST
            });
        }
        if en.tag == TAG_COERCEVIAIO {
            let ok = if el.r#fn == SAGG_E_EACH {
                is_value_text(p, en.ptrs[0].cast())?
            } else {
                is_value_var(p, en.ptrs[0].cast(), TEXTOID)?
            };
            if ok {
                return Ok(SAGG_V_TEXT);
            }
        }
        Ok(if el.r#fn == SAGG_E_EACH_TEXT && is_value_var(p, e, TEXTOID)? { SAGG_V_RAW } else { SAGG_V_NONE })
    }
}
fn present_column(p: &CAggPlan) -> Result<Option<CSiftAggCol>, SiftError> {
    unsafe {
        let Some(x) = p.xseed.as_mut() else {
            return Ok(None);
        };
        let stream = p.elem_stream;
        let names_ptr: *mut *mut sift_abi::PgNode = if stream == 0 {
            (&raw mut x.elem_names).cast()
        } else {
            list_nth_cell_ptr_addr(x.stream_names.cast(), stream - 1)?
        };
        let el = ext_stream_mut(x, stream);
        if el.r#fn != SAGG_E_RECORDSET || el.group_leaf < 0 || el.ncols == 0 {
            return Ok(None);
        }
        let mut at = 0usize;
        while (at as i32) < el.ncols && !el.col_kind[at] {
            at += 1;
        }
        if at as i32 == el.ncols {
            if el.ncols as usize == SIFT_AGG_XELEM_COLS {
                return Ok(None);
            }
            el.col_leaf[at] = el.col_leaf[0];
            el.col_type[at] = INT8OID;
            el.col_kind[at] = true;
            el.ncols += 1;
            let n0 = node_inspect(list_first((*names_ptr).cast())?)?.cstr;
            *names_ptr = lappend(*names_ptr, make_string_cstr(n0)?)?;
        }
        Ok(Some(crate::plan::unnest::host::elem_col(el.attno, INT8OID, at as i32)))
    }
}
pub unsafe fn each_value_inner(p: &CAggPlan, n: *const sift_abi::PgNode) -> Result<bool, SiftError> {
    unsafe {
        Ok(p.elem_stream == 0
            && !p.xseed.is_null()
            && (*p.xseed).elem.r#fn == SAGG_E_EACH
            && is_value_var(p, n.cast(), JSONBOID)?)
    }
}
pub unsafe extern "C" fn sift_agg_each_value_read(p: *const CAggPlan, e: *const sift_abi::PgNode) -> bool {
    pg_call_ret(false, || unsafe {
        let p = &mut *p.cast_mut();
        if p.elem_rel.is_null() || p.xseed.is_null() {
            return Ok(false);
        }
        let el = ext_stream(&*p.xseed, p.elem_stream);
        if el.r#fn < SAGG_E_EACH || el.vread == SAGG_V_NONE {
            return Ok(false);
        }
        let en = node_inspect(e.cast())?;
        if en.tag == TAG_VAR && en.i32s[1] != 2 {
            return Ok(false);
        }
        Ok(value_read(p, el, e)? == el.vread && expr_type(e.cast())? == el.col_type[1])
    })
}
pub unsafe fn each_kind_slot_inner(p: &CAggPlan, n: *const sift_abi::PgNode) -> Result<c_int, SiftError> {
    unsafe {
        if !each_value_inner(p, n)? {
            return Ok(-1);
        }
        Ok(sift_rs_un_each_kind_slot(&mut (*p.xseed).elem))
    }
}
fn value_column(p: &mut CAggPlan, e: *const sift_abi::handles::Expr) -> Result<Option<CSiftAggCol>, SiftError> {
    unsafe {
        let Some(x) = p.xseed.as_mut() else {
            return Ok(None);
        };
        let el = ext_stream_mut(x, p.elem_stream);
        let read = value_read(p, el, e.cast())?;
        if read == SAGG_V_NONE || (el.vread != SAGG_V_NONE && el.vread != read) {
            return Ok(None);
        }
        let typ = expr_type(e.cast())?;
        if el.vread != SAGG_V_NONE && el.col_type[1] != typ {
            return Ok(None);
        }
        if typ == NUMERICOID && read == SAGG_V_TEXT && p.jb_exact_values() {
            p.heap_rows = true;
        } else if read < SAGG_V_INT2 && typ != el.col_type[1] {
            return Ok(None);
        }
        el.vread = read;
        el.col_type[1] = typ;
        let mut col = CSiftAggCol { attno: el.attno, typid: typ, ..Default::default() };
        col.scale = if typ == NUMERICOID { SIFT_AGG_SCALE_DATUM } else { 0 };
        col.src = SAGG_SRC_ELEM;
        col.slot = 1;
        Ok(Some(col))
    }
}
pub unsafe fn unnest_column_inner(
    p: &mut CAggPlan,
    e: *const sift_abi::PgNode,
) -> Result<Option<CSiftAggCol>, SiftError> {
    unsafe {
        if p.elem_rel.is_null() || p.xseed.is_null() {
            return Ok(None);
        }
        let el = ext_stream(&*p.xseed, p.elem_stream);
        let elem_relid = crate::plan::unnest::host::rel_paths(p.elem_rel.cast())?.i32s[0];
        let en = node_inspect(e.cast())?;
        if en.tag == TAG_VAR && en.i32s[0] == elem_relid && en.i32s[1] == SIFT_AGG_ELEM_PRESENT {
            return present_column(p);
        }
        if en.tag == TAG_VAR && en.i32s[0] == elem_relid && en.i32s[1] >= SIFT_AGG_ELEM_VATT {
            let col = sift_agg_elem_vatt_col(en.i32s[1], en.u32s[0]);
            return Ok((col.src == SAGG_SRC_ELEM
                && col.slot < el.ncols
                && el.col_type[col.slot as usize] == en.u32s[0])
                .then_some(col));
        }
        if p.elem_stream == 0
            && p.elem_ord_attno > 0
            && en.tag == TAG_VAR
            && en.i32s[0] == elem_relid
            && en.i32s[2] == 0
            && en.i32s[1] == p.elem_ord_attno
            && en.u32s[0] == INT8OID
        {
            let attno = el.attno;
            let mut slot = elem_ord_slot(el);
            if slot < 0 {
                let seed = &mut *p.xseed;
                let mut_el = &mut seed.elem;
                if mut_el.ncols as usize == SIFT_AGG_XELEM_COLS {
                    return Ok(None);
                }
                slot = mut_el.ncols;
                mut_el.ncols += 1;
                mut_el.col_leaf[slot as usize] = SIFT_AGG_ORD_LEAF;
                mut_el.col_type[slot as usize] = INT8OID;
                mut_el.col_kind[slot as usize] = false;
                if mut_el.r#fn < SAGG_E_EACH {
                    seed.elem_names = lappend(seed.elem_names.cast(), make_string_cstr(c"".as_ptr())?)?.cast();
                }
            }
            return Ok(Some(crate::plan::unnest::host::elem_col(attno, INT8OID, slot)));
        }
        if el.r#fn == SAGG_E_MEMBERS {
            return members_column_inner(p, e);
        }
        if el.r#fn >= SAGG_E_EACH && (en.tag != TAG_VAR || en.i32s[1] == 2) {
            return value_column(p, e.cast());
        }
        if en.tag != TAG_VAR
            || en.i32s[0] != elem_relid
            || en.i32s[2] != 0
            || en.i32s[1] < 1
            || en.i32s[1] > el.ncols
            || (el.r#fn >= SAGG_E_EACH && en.i32s[1] != 1)
        {
            return Ok(None);
        }
        let cls = agg_class_of_oid(en.u32s[0]);
        if !matches!(cls, SAGG_C_I32 | SAGG_C_I64 | SAGG_C_BOOL | SAGG_C_TEXT | SAGG_C_F64) {
            return Ok(None);
        }
        let slot = if !p.elem_map.is_null() {
            crate::guard::opt_slice(p.elem_map, el.ncols as usize)[(en.i32s[1] - 1) as usize]
        } else {
            en.i32s[1] - 1
        };
        if agg_class_of_oid(el.col_type[slot as usize]) != cls
            || (cls == SAGG_C_I32 && el.col_type[slot as usize] != en.u32s[0])
        {
            return Ok(None);
        }
        Ok(Some(crate::plan::unnest::host::elem_col(el.attno, en.u32s[0], slot)))
    }
}
pub unsafe extern "C" fn sift_agg_unnest_column(
    p: *mut CAggPlan,
    e: *const sift_abi::handles::Expr,
    out: *mut CSiftAggCol,
) -> bool {
    pg_call_ret(false, || unsafe {
        let Some(col) = unnest_column_inner(&mut *p, e.cast())? else {
            return Ok(false);
        };
        *out = col;
        Ok(true)
    })
}
