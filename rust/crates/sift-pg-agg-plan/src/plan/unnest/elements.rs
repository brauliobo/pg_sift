use crate::hooks::{
    sift_agg_elem_late, sift_agg_leaf_holds, sift_agg_leaf_oid, sift_agg_unnest_group_of,
    sift_agg_unnest_member_leaf, sift_rs_un_array_elem_type_ok, sift_rs_un_elem_null_cast_raises,
    sift_rs_un_members_cast_type_ok,
};
use crate::plan::abi::join::CSiftAggElemRte;
use crate::plan::abi::unnest::{
    INDEX_VAR, MCXT_ALLOC_ZERO, OID_ARRAY_CONTAINED_OP, OID_ARRAY_CONTAINS_OP,
    OID_ARRAY_OVERLAP_OP, SAGG_E_MEMBERS, SAGG_SRC_ELEM, SIFT_AGG_ELEM_VATT, SIFT_AGG_ORD_LEAF,
    SIFT_AGG_XPARTS, SIFT_VEC_ALIGN, SIFT_VEC_PAD, ext_stream, ext_stream_mut,
};
use crate::plan::common::pg_call_ret;
use crate::plan::consts::{F_COUNT_ANY, F_JSONB_OBJECT_FIELD_TEXT};
pub use crate::plan::unnest::elements_quals::{
    UnnestElemClauseExecInnerArgs, elem_qual_inner, unnest_elem_clause_exec_inner,
    unnest_elem_quals_inner,
};
use crate::plan::unnest::host::UNNEST_TAG_AGGREF as TAG_AGGREF;
use crate::plan::unnest::host::UNNEST_TAG_COERCEVIAIO as TAG_COERCEVIAIO;
use crate::plan::unnest::host::UNNEST_TAG_CONST as TAG_CONST;
use crate::plan::unnest::host::UNNEST_TAG_NULLTEST as TAG_NULLTEST;
use crate::plan::unnest::host::UNNEST_TAG_OPEXPR as TAG_OPEXPR;
use crate::plan::unnest::host::UNNEST_TAG_SAOP as TAG_SAOP;
use crate::plan::unnest::host::UNNEST_TAG_VAR as TAG_VAR;
use crate::plan::unnest::host::requests;
use crate::plan::unnest::host::{
    cb_finish, deconstruct_array_datum, expr_collation, expr_input_collation, expr_type,
    expr_typmod, get_element_type, get_opcode, get_typlenbyvalalign, lappend, list_len, list_make1,
    list_nth, list_nth_cell_ptr_addr, make_const, make_string_cstr, make_var, mcxt_alloc_aligned,
    node_children, node_inspect, pg_equal, pg_globals, strip_relabel, text_datum_to_cstr,
};
use crate::plan::unnest::host_plan::{agg_node_may_raise, agg_plan_view, rel_info};
use crate::plan::unnest::jsonb::unnest_array_rte_inner;
use crate::plan::unnest::jsonb_seed::unnest_column_inner;
use crate::plan::unnest::path_filter::unnest_cmp_pred_inner;
use crate::plan::unnest::rules::sift_agg_table_elem_type;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::agg::{SCMP_EQ, SVEC_DATUM};
use sift_abi::pg::{FIRST_NORMAL_OID, JSONBOID, TEXTOID};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_agg_abi::agg::{CSiftAggXElem, SIFT_AGG_XELEM_COLS};
use sift_pg_agg_abi::core_expr_str::CSiftAggCol;
use sift_pg_agg_abi::exec_unnest_leaf::CSiftAggLeaves;
use sift_pg_agg_abi::vector::{CSiftStrView, CSiftVec};
const ARRAY_DEFAULT_ELEMS: f64 = 10.0;
fn call_sides(
    e: *const sift_abi::PgNode,
) -> Result<Option<(*mut sift_abi::PgNode, *mut sift_abi::PgNode, bool)>, SiftError> {
    let en = node_inspect(e.cast())?;
    if en.tag != TAG_OPEXPR && en.tag != TAG_SAOP {
        return Ok(None);
    }
    if list_len(en.ptrs[0].cast())? != 2 {
        return Ok(None);
    }
    let l = strip_relabel(list_nth(en.ptrs[0].cast(), 0)?.cast())?;
    let r = strip_relabel(list_nth(en.ptrs[0].cast(), 1)?.cast())?;
    if l.is_null() {
        return Ok(None);
    }
    let ln = node_inspect(l.cast())?;
    let rn = node_inspect(r.cast())?;
    let scalar = en.tag == TAG_SAOP;
    let opno = en.u32s[0];
    if scalar {
        if en.i32s[0] == 0 || ln.tag != TAG_CONST || rn.tag == TAG_CONST || opno >= FIRST_NORMAL_OID
        {
            return Ok(None);
        }
        let mut mr = requests::JoinSupport::default();
        mr.u32s[0] = opno;
        mr.u32s[1] = ln.u32s[0];
        if mr.execute()?.u64s[0] == 0 {
            return Ok(None);
        }
        return Ok(Some((l.cast(), r.cast(), true)));
    }
    if opno != OID_ARRAY_CONTAINS_OP
        && opno != OID_ARRAY_CONTAINED_OP
        && opno != OID_ARRAY_OVERLAP_OP
    {
        return Ok(None);
    }
    let left =
        opno == OID_ARRAY_CONTAINED_OP || (opno == OID_ARRAY_OVERLAP_OP && ln.tag == TAG_CONST);
    let (c, arr, cn, an) = if left { (l, r, ln, rn) } else { (r, l, rn, ln) };
    if cn.tag == TAG_CONST && an.tag != TAG_CONST {
        Ok(Some((c.cast(), arr.cast(), false)))
    } else {
        Ok(None)
    }
}
fn collation_ok(e: *const sift_abi::PgNode) -> Result<bool, SiftError> {
    let coll = expr_input_collation(e.cast())?;
    if coll == 0 {
        return Ok(true);
    }
    let mut r = requests::Deterministic::default();
    r.u32s[0] = coll;
    Ok(r.execute()?.u64s[0] != 0)
}
fn const_values(
    c_ptr: *mut sift_abi::PgNode,
    scalar: bool,
    elem: u32,
) -> Result<*mut sift_abi::PgList, SiftError> {
    let c = node_inspect(c_ptr.cast())?;
    if c.i32s[2] != 0 {
        return Ok(ptr::null_mut());
    }
    if scalar {
        return if c.u32s[0] == elem {
            list_make1(c_ptr.cast()).map(|p| p.cast())
        } else {
            Ok(ptr::null_mut())
        };
    }
    let mut ar = requests::Array::default();
    ar.i32s[0] = 0;
    ar.u64s[0] = c.u64s[0];
    let ainfo = ar.execute()?;
    if ainfo.i32s[0] != 1 || ainfo.u32s[0] != elem {
        return Ok(ptr::null_mut());
    }
    let (dec, len, byval) = deconstruct_array_datum(ainfo.arg0, elem)?;
    let n = dec.i32s[0];
    if n == 0 || n as usize > SIFT_AGG_XPARTS {
        return Ok(ptr::null_mut());
    }
    let el = dec.arg0.cast::<u64>();
    let nl = dec.arg1.cast::<bool>();
    let mut out = ptr::null_mut();
    for i in 0..n as usize {
        let (is_null, val) = unsafe { (*nl.add(i), *el.add(i)) };
        if is_null {
            return Ok(ptr::null_mut());
        }
        let mc = make_const(elem, -1, 0, i32::from(len), val, false, byval)?;
        out = lappend(out, mc)?;
    }
    Ok(out.cast())
}
fn call_values(
    e: *const sift_abi::PgNode,
) -> Result<(*mut sift_abi::PgNode, *mut sift_abi::PgNode), SiftError> {
    let Some((c, arr, scalar)) = call_sides(e.cast())? else {
        return Ok((ptr::null_mut(), ptr::null_mut()));
    };
    let elem = get_element_type(expr_type(arr)?)?;
    if !sift_rs_un_array_elem_type_ok(elem) || !collation_ok(e.cast())? {
        return Ok((ptr::null_mut(), ptr::null_mut()));
    }
    Ok((const_values(c.cast(), scalar, elem)?.cast(), arr))
}
pub fn array_test_call_inner(e: *const sift_abi::PgNode) -> Result<bool, SiftError> {
    Ok(!call_values(e)?.0.is_null())
}
pub fn array_test_array_inner(
    e: *const sift_abi::PgNode,
) -> Result<*const sift_abi::PgNode, SiftError> {
    let (vals, arr) = call_values(e)?;
    Ok(if vals.is_null() { ptr::null() } else { arr })
}
pub fn array_test_parts_inner(
    e: *const sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let (vals, _) = call_values(e.cast())?;
    let mut preds = ptr::null_mut();
    for i in 0..list_len(vals.cast())? {
        let v = node_inspect(list_nth(vals.cast(), i)?)?;
        let pr = unnest_cmp_pred_inner(0, v.u32s[0], SCMP_EQ, v.u64s[0])?;
        preds = lappend(preds, pr)?;
    }
    let en = node_inspect(e.cast())?;
    let every = en.tag == TAG_OPEXPR && en.u32s[0] != OID_ARRAY_OVERLAP_OP;
    if !every {
        return if preds.is_null() {
            Ok(ptr::null_mut())
        } else {
            list_make1(list_make1(preds)?)
        };
    }
    let mut parts = ptr::null_mut();
    for i in 0..list_len(preds.cast())? {
        let p = list_nth(preds.cast(), i)?;
        parts = lappend(parts, list_make1(list_make1(p)?)?)?;
    }
    Ok(parts)
}
pub fn array_test_ops_inner(
    root: *mut sift_abi::HostPlannerInfo,
    e: *const sift_abi::PgNode,
) -> Result<f64, SiftError> {
    let (vals, arr) = call_values(e)?;
    let mut sr = requests::VariableStats::default();
    sr.arg0 = root.cast();
    sr.arg1 = arr;
    sr.f64s[0] = ARRAY_DEFAULT_ELEMS;
    let n = sr.execute()?.f64s[0];
    Ok(1.0 + n * f64::from(list_len(vals.cast())?))
}
pub fn members_rte_inner(
    rtf: *const sift_abi::PgNode,
    v: *const sift_abi::PgNode,
    out: &mut CSiftAggElemRte,
) -> Result<bool, SiftError> {
    unnest_array_rte_inner(v, out)?;
    out.r#fn = SAGG_E_MEMBERS;
    let rt = node_inspect(rtf.cast())?;
    Ok(expr_type(v)? == JSONBOID && rt.i32s[0] == 1)
}
pub unsafe fn members_seed_inner(
    r: *const CSiftAggLeaves,
    e: &mut CSiftAggXElem,
    key: *const c_char,
    att: c_int,
) -> bool {
    unsafe {
        if !*(*r).json.add(att as usize) {
            return false;
        }
        e.group_leaf = sift_agg_unnest_group_of(r, att, key);
        if e.group_leaf < 0 {
            return false;
        }
        e.ncols = 0;
        true
    }
}
fn member_name(
    p: *mut crate::plan::abi::rewrite::CAggPlan,
    n: *const sift_abi::PgNode,
) -> Result<*mut c_char, SiftError> {
    let ni = node_inspect(n.cast())?;
    if ni.tag != TAG_OPEXPR
        || list_len(ni.ptrs[0].cast())? != 2
        || get_opcode(ni.u32s[0])? != F_JSONB_OBJECT_FIELD_TEXT
    {
        return Ok(ptr::null_mut());
    }
    let (v, k) = (
        node_inspect(list_nth(ni.ptrs[0].cast(), 0)?)?,
        node_inspect(list_nth(ni.ptrs[0].cast(), 1)?)?,
    );
    let pv = agg_plan_view(p);
    let elem_relid = unsafe { rel_info((*pv.elem_rel).cast())?.i32s[0] };
    if v.tag != TAG_VAR
        || k.tag != TAG_CONST
        || v.i32s[0] != elem_relid
        || v.i32s[2] != 0
        || v.i32s[1] != 1
        || k.i32s[2] != 0
        || k.u32s[0] != TEXTOID
    {
        return Ok(ptr::null_mut());
    }
    text_datum_to_cstr(k.u64s[0])
}
fn counts_nulls(n: *const sift_abi::PgNode, e: *const sift_abi::PgNode) -> Result<bool, SiftError> {
    let ni = node_inspect(n.cast())?;
    if ni.tag != TAG_AGGREF
        || ni.u32s[0] != F_COUNT_ANY
        || !ni.ptrs[3].is_null()
        || list_len(ni.ptrs[0].cast())? != 1
    {
        return Ok(false);
    }
    let te = node_inspect(list_nth(ni.ptrs[0].cast(), 0)?)?;
    pg_equal(te.ptrs[0].cast_const().cast(), e.cast())
}
fn null_reads_walk(
    n: *const sift_abi::PgNode,
    e: *const sift_abi::PgNode,
    nulls: &mut i32,
    values: &mut i32,
) -> Result<bool, SiftError> {
    if n.is_null() {
        return Ok(false);
    }
    let ni = node_inspect(n.cast())?;
    if (ni.tag == TAG_NULLTEST && pg_equal(ni.ptrs[0].cast_const().cast(), e.cast())?)
        || counts_nulls(n, e)?
    {
        *nulls += 1;
        if ni.tag == TAG_AGGREF {
            if !ni.ptrs[1].is_null() {
                let _ = null_reads_walk(ni.ptrs[1].cast(), e, nulls, values)?;
            }
            if !ni.ptrs[2].is_null() {
                let _ = null_reads_walk(ni.ptrs[2].cast(), e, nulls, values)?;
            }
        }
        return Ok(false);
    }
    if pg_equal(n.cast(), e.cast())? {
        *values += 1;
        return Ok(false);
    }
    if ni.tag == TAG_COERCEVIAIO
        && sift_rs_un_members_cast_type_ok(ni.u32s[0])
        && pg_equal(ni.ptrs[0].cast_const().cast(), e.cast())?
    {
        return Ok(false);
    }
    let kids = node_children(n.cast())?;
    for i in 0..list_len(kids.cast())? {
        if null_reads_walk(list_nth(kids.cast(), i)?.cast(), e, nulls, values)? {
            return Ok(true);
        }
    }
    Ok(false)
}
fn reads_nulls_only(
    root: *mut sift_abi::HostPlannerInfo,
    e: *const sift_abi::PgNode,
) -> Result<bool, SiftError> {
    let mut pr = requests::PlannerInfo::default();
    pr.arg0 = root.cast();
    let parse = pr.execute()?.arg0;
    let qn = node_inspect(parse)?;
    let mut nulls = 0;
    let mut values = 0;
    let _ = null_reads_walk(qn.ptrs[2].cast(), e, &mut nulls, &mut values)?;
    let _ = null_reads_walk(qn.ptrs[3].cast(), e, &mut nulls, &mut values)?;
    let _ = null_reads_walk(qn.ptrs[0].cast(), e, &mut nulls, &mut values)?;
    Ok(nulls > 0 && values == 0)
}
pub unsafe fn members_column_inner(
    p: *mut sift_abi::PgNode,
    e: *const sift_abi::PgNode,
    out: *mut CSiftAggCol,
) -> Result<bool, SiftError> {
    let pv = agg_plan_view(p.cast());
    unsafe {
        let x = &mut *(*pv.xseed);
        let stream = *pv.elem_stream;
        let en = node_inspect(e.cast())?;
        let (mut typ, inner_e) = (TEXTOID, e);
        let inner_e = if en.tag == TAG_COERCEVIAIO && sift_rs_un_members_cast_type_ok(en.u32s[0]) {
            typ = en.u32s[0];
            en.ptrs[0].cast_const()
        } else {
            inner_e.cast()
        };
        let name = member_name(p.cast(), inner_e.cast())?;
        if name.is_null() {
            return Ok(false);
        }
        let name_bytes = CStr::from_ptr(name).to_bytes();
        let names_ptr: *mut *mut sift_abi::PgNode = if stream == 0 {
            (&raw mut x.elem_names).cast()
        } else {
            list_nth_cell_ptr_addr(x.stream_names.cast(), stream - 1)?
        };
        let el = ext_stream_mut(x, stream);
        let mut at = 0usize;
        let nlen = list_len((*names_ptr).cast())?;
        for i in 0..nlen {
            let ns = node_inspect(list_nth((*names_ptr).cast(), i)?)?.cstr;
            if el.col_leaf[at] != SIFT_AGG_ORD_LEAF
                && !el.col_kind[at]
                && CStr::from_ptr(ns).to_bytes() == name_bytes
                && el.col_type[at] == typ
            {
                break;
            }
            at += 1;
        }
        if at as i32 == el.ncols {
            let leaf = if el.group_leaf >= 0 {
                sift_agg_unnest_member_leaf(pv.leaves, el.attno, el.group_leaf, name)
            } else {
                -1
            };
            let schema = (*pv.leaves).schema;
            let held = leaf >= 0 && sift_agg_leaf_holds(typ, -1, (*schema).cols.add(leaf as usize));
            let is_table = *pv.is_table;
            let valid_type = if !held
                && leaf >= 0
                && !is_table
                && typ == TEXTOID
                && reads_nulls_only(*pv.root, e.cast())?
            {
                sift_agg_leaf_oid((*schema).cols.add(leaf as usize))
            } else {
                0
            };
            let mut eff_leaf = leaf;
            if is_table && !held {
                el.group_leaf = -1;
                eff_leaf = -1;
            }
            let ok_new = if el.group_leaf < 0 {
                sift_agg_table_elem_type(typ)
            } else {
                held || valid_type != 0
            };
            if el.ncols as usize == SIFT_AGG_XELEM_COLS || !ok_new {
                return Ok(false);
            }
            el.col_leaf[at] = eff_leaf;
            el.col_type[at] = typ;
            el.col_kind[at] = false;
            el.col_valid_type[at] = valid_type;
            el.ncols += 1;
            *names_ptr = lappend(*names_ptr, make_string_cstr(name)?)?;
        }
        let mut col = CSiftAggCol::default();
        col.attno = el.attno;
        col.typid = typ;
        col.src = SAGG_SRC_ELEM;
        col.slot = at as i32;
        *out = col;
        Ok(true)
    }
}
pub unsafe extern "C" fn sift_agg_elem_col_vec(
    e_ptr: *const CSiftAggXElem,
    c: c_int,
    vtype: u32,
    data: *const u8,
    valid: *const u64,
    n: u32,
    cx: *mut sift_abi::HostMemCtx,
) -> CSiftVec {
    let empty = CSiftVec {
        data: data.cast_mut(),
        valid: valid.cast_mut(),
        r#type: vtype,
        ..crate::plan::group::genkeys::EMPTY_KEY_VECTOR
    };
    pg_call_ret(empty, || unsafe {
        let e = &*e_ptr;
        let mut v = empty;
        if e.col_valid_type[c as usize] != 0 {
            v.data = (mcxt_alloc_aligned(
                cx,
                (n.max(1) as usize) * size_of::<CSiftStrView>() + SIFT_VEC_PAD,
                SIFT_VEC_ALIGN,
                MCXT_ALLOC_ZERO,
            )?)
            .cast();
        }
        if vtype == SVEC_DATUM {
            v.typid = e.col_type[c as usize];
            let (len, byval, _) = get_typlenbyvalalign(v.typid)?;
            v.typlen = len;
            v.typbyval = byval;
        }
        Ok(v)
    })
}
pub fn elem_null_cast_raises_inner(e: &CSiftAggXElem, c: c_int) -> Result<bool, SiftError> {
    let (_, _, _, _, null_cast_raises) = pg_globals()?;
    Ok(sift_rs_un_elem_null_cast_raises(
        null_cast_raises,
        e.r#fn,
        c,
        e.vread,
    ))
}
pub unsafe fn sift_agg_elem_null_cast_raises(e: *const CSiftAggXElem, c: c_int) -> bool {
    pg_call_ret(false, || unsafe { elem_null_cast_raises_inner(&*e, c) })
}
pub unsafe fn col_late(
    p: *mut crate::plan::abi::rewrite::CAggPlan,
    slot: c_int,
) -> Result<bool, SiftError> {
    let pv = agg_plan_view(p);
    unsafe {
        let el = ext_stream(&*(*pv.xseed), *pv.elem_stream);
        Ok(sift_agg_elem_late(el, slot))
    }
}
pub unsafe fn elem_var(
    p: *mut crate::plan::abi::rewrite::CAggPlan,
    n: *const sift_abi::PgNode,
    late_ok: bool,
) -> Result<*mut sift_abi::handles::Expr, SiftError> {
    if n.is_null() {
        return Ok(ptr::null_mut());
    }
    let mut col = CSiftAggCol::default();
    unsafe {
        if !unnest_column_inner(p, n.cast(), &mut col)?
            || col.src != SAGG_SRC_ELEM
            || (!late_ok && col_late(p, col.slot)?)
        {
            return Ok(ptr::null_mut());
        }
    }
    make_var(
        INDEX_VAR as u32,
        SIFT_AGG_ELEM_VATT + col.slot,
        expr_type(n.cast())?,
        expr_typmod(n.cast())?,
        expr_collation(n.cast())?,
        0,
    )
    .map(|p| p.cast())
}
#[repr(C)]
struct ElemReadsCtx {
    p: *mut c_void,
    in_short: c_int,
}
unsafe extern "C" fn elem_reads_mut_cb(
    n: *mut sift_abi::PgNode,
    ctx: *mut c_void,
    st: *mut SiftStatus,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    unsafe {
        let res = (|| -> Result<*mut sift_abi::PgNode, SiftError> {
            if n.is_null() || node_inspect(n.cast())?.tag == TAG_VAR {
                return Ok(n.cast());
            }
            let c = &mut *ctx.cast::<ElemReadsCtx>();
            let pv = agg_plan_view(c.p.cast());
            let skip = c.in_short > 0 && !*pv.in_filter_case && agg_node_may_raise(n.cast())?;
            let mut col = CSiftAggCol::default();
            if !skip && unnest_column_inner(c.p.cast(), n, &mut col)? && col.src == SAGG_SRC_ELEM {
                let mut er = requests::RelationPaths::default();
                er.arg0 = (*pv.elem_rel).cast();
                let relid = er.execute()?.i32s[0] as u32;
                return make_var(
                    relid,
                    SIFT_AGG_ELEM_VATT + col.slot,
                    expr_type(n.cast())?,
                    expr_typmod(n.cast())?,
                    expr_collation(n.cast())?,
                    0,
                );
            }
            let mut mr = requests::Mutate::default();
            mr.i32s[0] = 2;
            mr.arg0 = n.cast();
            mr.arg1 = (elem_reads_mut_cb as *mut u8).cast();
            mr.arg2 = ctx.cast();
            mr.arg3 = *pv.root;
            mr.arg4 = (&raw mut c.in_short).cast();
            Ok(mr.execute()?.arg0)
        })();
        cb_finish((res).map(|p| p.cast()), n.cast(), st, err)
    }
}
pub unsafe extern "C" fn sift_agg_elem_reads_as_vars(
    p: *mut crate::plan::abi::rewrite::CAggPlan,
    e: *mut sift_abi::handles::Expr,
) -> *mut sift_abi::handles::Expr {
    pg_call_ret(e, || {
        let pv = agg_plan_view(p);
        if unsafe { (*pv.elem_rel).is_null() } {
            return Ok(e);
        }
        let mut ctx = ElemReadsCtx {
            p: p.cast(),
            in_short: 0,
        };
        let mut st = SiftStatus::Ok;
        let mut eb = SiftErrBuf::default();
        let out = unsafe { elem_reads_mut_cb(e.cast(), (&raw mut ctx).cast(), &mut st, &mut eb) };
        if st != SiftStatus::Ok {
            return Err(crate::guard::err_from_buf(st, &eb));
        }
        Ok(out.cast())
    })
}
