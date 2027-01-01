use super::elem_is_late;
use crate::hooks::{
    sift_agg_leaf_holds, sift_agg_leaf_oid, sift_agg_unnest_group_of, sift_agg_unnest_member_leaf,
    sift_rs_un_array_elem_type_ok, sift_rs_un_elem_null_cast_raises, sift_rs_un_members_cast_type_ok,
};
use crate::pg::{NodeOpt, PlanRootOpt};
use crate::plan::abi::rewrite::CAggPlan;
use crate::plan::abi::unnest::{
    INDEX_VAR, MCXT_ALLOC_ZERO, OID_ARRAY_CONTAINED_OP, OID_ARRAY_CONTAINS_OP, OID_ARRAY_OVERLAP_OP, SAGG_SRC_ELEM,
    SIFT_AGG_ELEM_VATT, SIFT_AGG_ORD_LEAF, SIFT_AGG_XPARTS, SIFT_VEC_ALIGN, SIFT_VEC_PAD, ext_stream, ext_stream_mut,
};
use crate::plan::common::pg_call_ret;
use crate::plan::consts::{F_COUNT_ANY, F_JSONB_OBJECT_FIELD_TEXT};
pub use crate::plan::unnest::elements_quals::{
    elem_qual_inner, unnest_elem_clause_exec_inner, unnest_elem_quals_inner,
};
use crate::plan::unnest::host::{
    UNNEST_TAG_AGGREF as TAG_AGGREF, UNNEST_TAG_COERCEVIAIO as TAG_COERCEVIAIO, UNNEST_TAG_CONST as TAG_CONST,
    UNNEST_TAG_NULLTEST as TAG_NULLTEST, UNNEST_TAG_OPEXPR as TAG_OPEXPR, UNNEST_TAG_SAOP as TAG_SAOP,
    UNNEST_TAG_VAR as TAG_VAR, requests,
};
use crate::plan::unnest::host::{
    cb_finish, expr_collation, expr_input_collation, expr_type, expr_typmod, get_element_type, get_opcode,
    get_typlenbyvalalign, lappend, list_first, list_len, list_make1, list_nth, make_const,
    make_string_cstr, make_var, mcxt_alloc_aligned, node_children, node_inspect, pg_equal, pg_globals, strip_relabel,
    text_datum_to_cstr,
};
use crate::plan::unnest::host_plan::agg_node_may_raise;
use crate::plan::unnest::jsonb_seed::unnest_column_inner;
use crate::plan::unnest::path_filter::unnest_cmp_pred_inner;
use crate::plan::unnest::rules::sift_agg_table_elem_type;
use core::ffi::{CStr, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::agg::{SCMP_EQ, SVEC_DATUM};
use sift_abi::pg::{FIRST_NORMAL_OID, TEXTOID};
use sift_abi::{PgNode, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_agg_abi::agg::{CSiftAggXElem, SIFT_AGG_XELEM_COLS};
use sift_pg_agg_abi::core_expr_str::CSiftAggCol;
use sift_pg_agg_abi::exec_unnest_leaf::CSiftAggLeaves;
use sift_pg_agg_abi::vector::{CSiftStrView, CSiftVec, CSiftVecParts};
use sift_pg_base::pg::McxtOps;
use sift_pg_base::pg::ast::list_iter_ptr;
use sift_pg_base::pg::borrow::{PgRef, PgRefOpt};
const ARRAY_DEFAULT_ELEMS: f64 = 10.0;
fn call_sides(e: NodeOpt<'_>) -> Result<Option<(*mut PgNode, *mut PgNode, bool)>, SiftError> {
    let en = node_inspect(e.as_ptr().cast())?;
    if en.tag != TAG_OPEXPR && en.tag != TAG_SAOP {
        return Ok(None);
    }
    if list_len(en.ptrs[0].cast())? != 2 {
        return Ok(None);
    }
    let l = strip_relabel(list_first(en.ptrs[0].cast())?.cast())?;
    let r = strip_relabel(list_nth(en.ptrs[0].cast(), 1)?.cast())?;
    if l.is_null() {
        return Ok(None);
    }
    let ln = node_inspect(l.cast())?;
    let rn = node_inspect(r.cast())?;
    let scalar = en.tag == TAG_SAOP;
    let opno = en.u32s[0];
    if scalar {
        if en.i32s[0] == 0 || ln.tag != TAG_CONST || rn.tag == TAG_CONST || opno >= FIRST_NORMAL_OID {
            return Ok(None);
        }
        if (crate::plan::host::pg::join_support(u64::from(opno), u64::from(ln.u32s[0]))?.flags & 2) == 0 {
            return Ok(None);
        }
        return Ok(Some((l.cast(), r.cast(), true)));
    }
    if opno != OID_ARRAY_CONTAINS_OP && opno != OID_ARRAY_CONTAINED_OP && opno != OID_ARRAY_OVERLAP_OP {
        return Ok(None);
    }
    let left = opno == OID_ARRAY_CONTAINED_OP || (opno == OID_ARRAY_OVERLAP_OP && ln.tag == TAG_CONST);
    let (c, arr, cn, an) = if left { (l, r, ln, rn) } else { (r, l, rn, ln) };
    if cn.tag == TAG_CONST && an.tag != TAG_CONST { Ok(Some((c.cast(), arr.cast(), false))) } else { Ok(None) }
}
fn collation_ok(e: NodeOpt<'_>) -> Result<bool, SiftError> {
    let coll = expr_input_collation(e)?;
    if coll == 0 {
        return Ok(true);
    }
    Ok(crate::plan::host::pg::deterministic(coll)? != 0)
}
fn const_values(c_ptr: NodeOpt<'_>, scalar: bool, elem: u32) -> Result<*mut sift_abi::PgList, SiftError> {
    let c = node_inspect(c_ptr.as_ptr().cast())?;
    if c.i32s[2] != 0 {
        return Ok(ptr::null_mut());
    }
    if scalar {
        return if c.u32s[0] == elem {
            list_make1(c_ptr.as_ptr().cast()).map(|p| p.cast())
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
    let dec = sift_pg_base::pg::planner::deconstruct(unsafe { sift_pg_base::pg::planner::live(ainfo.arg0)? })?;
    let n = dec.count;
    if n == 0 || n as usize > SIFT_AGG_XPARTS {
        return Ok(ptr::null_mut());
    }
    let (el, nl) = unsafe {
        (crate::guard::opt_slice::<u64>(dec.values.cast(), n as usize), crate::guard::opt_slice(dec.nulls, n as usize))
    };
    let mut out = ptr::null_mut();
    for (&is_null, &val) in nl.iter().zip(el) {
        if is_null {
            return Ok(ptr::null_mut());
        }
        let mc = make_const(elem, -1, 0, dec.len, val, false, dec.by_value)?;
        out = lappend(out, mc)?;
    }
    Ok(out.cast())
}
fn call_values(e: NodeOpt<'_>) -> Result<(*mut PgNode, *mut PgNode), SiftError> {
    let Some((c, arr, scalar)) = call_sides(e)? else {
        return Ok((ptr::null_mut(), ptr::null_mut()));
    };
    let elem = get_element_type(expr_type(arr)?)?;
    if !sift_rs_un_array_elem_type_ok(elem) || !collation_ok(e)? {
        return Ok((ptr::null_mut(), ptr::null_mut()));
    }
    Ok((const_values(unsafe { PgRef::from_raw(c.cast()) }, scalar, elem)?.cast(), arr))
}
pub fn array_test_call_inner(e: NodeOpt<'_>) -> Result<bool, SiftError> {
    Ok(!call_values(e)?.0.is_null())
}
pub fn array_test_array_inner(e: NodeOpt<'_>) -> Result<*const PgNode, SiftError> {
    let (vals, arr) = call_values(e)?;
    Ok(if vals.is_null() { ptr::null() } else { arr })
}
pub fn array_test_parts_inner(e: NodeOpt<'_>) -> Result<*mut PgNode, SiftError> {
    let (vals, _) = call_values(e)?;
    let mut preds = ptr::null_mut();
    for item in crate::plan::unnest::host::list_ptrs(vals.cast()) {
        let v = node_inspect(item)?;
        let pr = unnest_cmp_pred_inner(0, v.u32s[0], SCMP_EQ, v.u64s[0])?;
        preds = lappend(preds, pr)?;
    }
    let en = node_inspect(e.as_ptr().cast())?;
    let every = en.tag == TAG_OPEXPR && en.u32s[0] != OID_ARRAY_OVERLAP_OP;
    if !every {
        return if preds.is_null() { Ok(ptr::null_mut()) } else { list_make1(list_make1(preds)?) };
    }
    let mut parts = ptr::null_mut();
    for p in crate::plan::unnest::host::list_ptrs(preds.cast()) {
        parts = lappend(parts, list_make1(list_make1(p)?)?)?;
    }
    Ok(parts)
}
pub fn array_test_ops_inner(root: PlanRootOpt<'_>, e: NodeOpt<'_>) -> Result<f64, SiftError> {
    let (vals, arr) = call_values(e)?;
    let n = crate::plan::host::pg::variable_stats(root.as_ptr().cast(), arr, 1, ARRAY_DEFAULT_ELEMS)?.value;
    Ok(1.0 + n * f64::from(list_len(vals.cast())?))
}
pub unsafe fn members_seed_inner(r: &CSiftAggLeaves, e: &mut CSiftAggXElem, key: Option<&CStr>, att: c_int) -> bool {
    unsafe {
        let json = crate::guard::opt_slice(r.json, att as usize + 1);
        if !json[att as usize] {
            return false;
        }
        e.group_leaf = sift_agg_unnest_group_of(r, att, key.map_or(ptr::null(), CStr::as_ptr));
        if e.group_leaf < 0 {
            return false;
        }
        e.ncols = 0;
        true
    }
}
fn member_name_datum(p: &CAggPlan, n: NodeOpt<'_>) -> Result<Option<u64>, SiftError> {
    let ni = node_inspect(n.as_ptr().cast())?;
    if ni.tag != TAG_OPEXPR || list_len(ni.ptrs[0].cast())? != 2 || get_opcode(ni.u32s[0])? != F_JSONB_OBJECT_FIELD_TEXT
    {
        return Ok(None);
    }
    let (v, k) = (node_inspect(list_first(ni.ptrs[0].cast())?)?, node_inspect(list_nth(ni.ptrs[0].cast(), 1)?)?);
    let elem_relid = crate::plan::unnest::host::rel_paths(p.elem_rel.cast())?.i32s[0];
    if v.tag != TAG_VAR
        || k.tag != TAG_CONST
        || v.i32s[0] != elem_relid
        || v.i32s[2] != 0
        || v.i32s[1] != 1
        || k.i32s[2] != 0
        || k.u32s[0] != TEXTOID
    {
        return Ok(None);
    }
    Ok(Some(k.u64s[0]))
}
fn counts_nulls(n: *const PgNode, e: NodeOpt<'_>) -> Result<bool, SiftError> {
    let ni = node_inspect(n.cast())?;
    if ni.tag != TAG_AGGREF || ni.u32s[0] != F_COUNT_ANY || !ni.ptrs[3].is_null() || list_len(ni.ptrs[0].cast())? != 1 {
        return Ok(false);
    }
    let te = node_inspect(list_first(ni.ptrs[0].cast())?)?;
    pg_equal(te.ptrs[0].cast_const().cast(), e.as_ptr().cast())
}
fn null_reads_walk(n: *const PgNode, e: NodeOpt<'_>, nulls: &mut i32, values: &mut i32) -> Result<bool, SiftError> {
    if n.is_null() {
        return Ok(false);
    }
    let ni = node_inspect(n.cast())?;
    if (ni.tag == TAG_NULLTEST && pg_equal(ni.ptrs[0].cast_const().cast(), e.as_ptr().cast())?) || counts_nulls(n, e)? {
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
    if pg_equal(n.cast(), e.as_ptr().cast())? {
        *values += 1;
        return Ok(false);
    }
    if ni.tag == TAG_COERCEVIAIO
        && sift_rs_un_members_cast_type_ok(ni.u32s[0])
        && pg_equal(ni.ptrs[0].cast_const().cast(), e.as_ptr().cast())?
    {
        return Ok(false);
    }
    let kids = node_children(n.cast())?;
    for item in crate::plan::unnest::host::list_ptrs(kids.cast()) {
        if null_reads_walk(item.cast(), e, nulls, values)? {
            return Ok(true);
        }
    }
    Ok(false)
}
fn reads_nulls_only(root: PlanRootOpt<'_>, e: NodeOpt<'_>) -> Result<bool, SiftError> {
    let parse = crate::plan::unnest::host::planner_info(crate::pg::opt_abi(root))?.arg0;
    let qn = node_inspect(parse)?;
    let mut nulls = 0;
    let mut values = 0;
    let _ = null_reads_walk(qn.ptrs[2].cast(), e, &mut nulls, &mut values)?;
    let _ = null_reads_walk(qn.ptrs[3].cast(), e, &mut nulls, &mut values)?;
    let _ = null_reads_walk(qn.ptrs[0].cast(), e, &mut nulls, &mut values)?;
    Ok(nulls > 0 && values == 0)
}
pub unsafe fn members_column_inner(p: &CAggPlan, e: NodeOpt<'_>) -> Result<Option<CSiftAggCol>, SiftError> {
    unsafe {
        let x = &mut *p.xseed;
        let stream = p.elem_stream;
        let en = node_inspect(e.as_ptr().cast())?;
        let (mut typ, inner_e) = (TEXTOID, e.as_ptr().cast_const());
        let inner_e = if en.tag == TAG_COERCEVIAIO && sift_rs_un_members_cast_type_ok(en.u32s[0]) {
            typ = en.u32s[0];
            en.ptrs[0].cast_const()
        } else {
            inner_e.cast()
        };
        let Some(datum) = member_name_datum(p, PgRef::from_raw(inner_e.cast()))? else { return Ok(None) };
        let name = text_datum_to_cstr(datum)?;
        if name.is_null() {
            return Err(SiftError::invariant("missing member name"));
        }
        let name = CStr::from_ptr(name);
        let name_bytes = name.to_bytes();
        let names = if stream == 0 { x.elem_names.cast() } else { list_nth(x.stream_names.cast(), stream - 1)? };
        let el = ext_stream_mut(x, stream);
        let attno = el.attno;
        let mut at = 0usize;
        for i_item in list_iter_ptr::<PgNode>(names.cast()) {
            let ns = node_inspect(i_item)?.cstr;
            if el.col_leaf[at] != SIFT_AGG_ORD_LEAF
                && !el.col_kind[at]
                && sift_pg_base::cstr::cstr_bytes(ns) == name_bytes
                && el.col_type[at] == typ
            {
                break;
            }
            at += 1;
        }
        if at as i32 == el.ncols {
            let leaf = if el.group_leaf >= 0 {
                sift_agg_unnest_member_leaf(&p.leaves, el.attno, el.group_leaf, name)
            } else {
                -1
            };
            let column = (leaf >= 0).then(|| &(&*p.leaves.schema).cols()[leaf as usize]);
            let held = column.is_some_and(|col| sift_agg_leaf_holds(typ, -1, col));
            let is_table = p.is_table;
            let valid_type = if !held
                && let Some(col) = column
                && !is_table
                && typ == TEXTOID
                && reads_nulls_only(PgRef::from_raw(p.root), e)?
            {
                sift_agg_leaf_oid(col)
            } else {
                0
            };
            let mut eff_leaf = leaf;
            if is_table && !held {
                el.group_leaf = -1;
                eff_leaf = -1;
            }
            let ok_new = if el.group_leaf < 0 { sift_agg_table_elem_type(typ) } else { held || valid_type != 0 };
            if el.ncols as usize == SIFT_AGG_XELEM_COLS || !ok_new {
                return Ok(None);
            }
            el.col_leaf[at] = eff_leaf;
            el.col_type[at] = typ;
            el.col_kind[at] = false;
            el.col_valid_type[at] = valid_type;
            el.ncols += 1;
            let names = lappend(names, make_string_cstr(name)?)?;
            if stream == 0 {
                x.elem_names = names.cast();
            } else {
                crate::plan::host::client::list_replace(x.stream_names.cast(), (stream - 1).into(), names);
            }
        }
        Ok(Some(crate::plan::unnest::host::elem_col(attno, typ, at as i32)))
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
    let base_parts =
        CSiftVecParts { data: data.cast_mut(), valid: valid.cast_mut(), r#type: vtype, ..Default::default() };
    let empty = CSiftVec::empty_typed(vtype);
    pg_call_ret(empty, || unsafe {
        let e = &*e_ptr;
        let mut parts = base_parts;
        if e.col_valid_type[c as usize] != 0 {
            parts.data = (mcxt_alloc_aligned(
                Some(sift_pg_base::pg::McxtRef::from_raw(cx)),
                (n.max(1) as usize) * size_of::<CSiftStrView>() + SIFT_VEC_PAD,
                SIFT_VEC_ALIGN,
                MCXT_ALLOC_ZERO,
            )?)
            .cast();
        }
        if vtype == SVEC_DATUM {
            parts.typid = e.col_type[c as usize];
            let (len, byval, _) = get_typlenbyvalalign(parts.typid)?;
            parts.typlen = len;
            parts.typbyval = byval;
        }
        CSiftVec::from_parts(parts)
    })
}
pub fn elem_null_cast_raises_inner(e: &CSiftAggXElem, c: c_int) -> Result<bool, SiftError> {
    let (_, _, _, _, null_cast_raises) = pg_globals()?;
    Ok(sift_rs_un_elem_null_cast_raises(null_cast_raises, e.r#fn, c, e.vread))
}
pub unsafe fn sift_agg_elem_null_cast_raises(e: *const CSiftAggXElem, c: c_int) -> bool {
    pg_call_ret(false, || unsafe { elem_null_cast_raises_inner(&*e, c) })
}
pub unsafe fn col_late(p: &CAggPlan, slot: c_int) -> Result<bool, SiftError> {
    // SAFETY: caller provides a `CAggPlan` with an initialized `xseed`.
    let el = ext_stream(unsafe { &*p.xseed }, p.elem_stream);
    Ok(elem_is_late(el, slot))
}
pub unsafe fn elem_var(
    p: &mut CAggPlan,
    n: NodeOpt<'_>,
    late_ok: bool,
) -> Result<*mut sift_pg_sys::pg::Expr, SiftError> {
    if n.is_none() {
        return Ok(ptr::null_mut());
    }
    let Some(col) = (unsafe { unnest_column_inner(p, n)? }) else {
        return Ok(ptr::null_mut());
    };
    unsafe {
        if col.src != SAGG_SRC_ELEM || (!late_ok && col_late(p, col.slot)?) {
            return Ok(ptr::null_mut());
        }
    }
    make_var(
        INDEX_VAR as u32,
        SIFT_AGG_ELEM_VATT + col.slot,
        expr_type(n.as_ptr().cast())?,
        expr_typmod(n)?,
        expr_collation(n.as_ptr().cast())?,
        0,
    )
    .map(|p| p.cast())
}
struct ElemReadsCtx<'a> {
    p: &'a mut CAggPlan,
    in_short: c_int,
}
unsafe fn elem_reads_mut_node(n: NodeOpt<'_>, c: &mut ElemReadsCtx<'_>) -> Result<*mut PgNode, SiftError> {
    if n.is_none() || node_inspect(n.as_ptr().cast())?.tag == TAG_VAR {
        return Ok(n.as_ptr().cast());
    }
    let skip = c.in_short > 0 && !c.p.in_filter_case && agg_node_may_raise(n.as_ptr().cast())?;
    // SAFETY: `c.p` is a live `CAggPlan` during unnest planning.
    if !skip
        && let Some(col) = unsafe { unnest_column_inner(c.p, n)? }
        && col.src == SAGG_SRC_ELEM
    {
        let relid = crate::plan::unnest::host::rel_paths(c.p.elem_rel.cast())?.i32s[0] as u32;
        return make_var(
            relid,
            SIFT_AGG_ELEM_VATT + col.slot,
            expr_type(n.as_ptr().cast())?,
            expr_typmod(n)?,
            expr_collation(n.as_ptr().cast())?,
            0,
        );
    }
    let root = c.p.root;
    let in_short = &raw mut c.in_short;
    let mut mr = requests::Mutate::default();
    mr.i32s[0] = 2;
    mr.arg0 = n.as_ptr().cast();
    mr.arg1 = (elem_reads_mut_cb as *mut u8).cast();
    mr.arg2 = ptr::from_mut(c).cast();
    mr.arg3 = root;
    mr.arg4 = in_short.cast();
    Ok(mr.execute()?.arg0)
}
unsafe extern "C" fn elem_reads_mut_cb(
    n: *mut PgNode,
    ctx: *mut c_void,
    st: *mut SiftStatus,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    // SAFETY: `elem_reads_mut_node` passes `&mut ElemReadsCtx` as `ctx` for the mutation walk.
    unsafe {
        cb_finish(
            || elem_reads_mut_node(PgRef::from_raw(n.cast()), &mut *ctx.cast::<ElemReadsCtx<'_>>()).map(|p| p.cast()),
            n.cast(),
            st,
            err,
        )
    }
}
pub(crate) unsafe fn elem_reads_as_vars_impl(
    p: *mut CAggPlan,
    e: *mut sift_pg_sys::pg::Expr,
) -> Result<*mut sift_pg_sys::pg::Expr, SiftError> {
    // SAFETY: caller provides a live `CAggPlan`.
    unsafe {
        let p = &mut *p;
        if p.elem_rel.is_null() {
            return Ok(e);
        }
        let mut ctx = ElemReadsCtx { p, in_short: 0 };
        elem_reads_mut_node(PgRef::from_raw(e.cast()), &mut ctx).map(|p| p.cast())
    }
}
