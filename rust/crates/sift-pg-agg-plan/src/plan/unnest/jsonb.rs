use crate::hooks::{sift_agg_leaf_holds, sift_agg_unnest_group_of, sift_agg_unnest_member_leaf};
use crate::ile::pg::{MutAction, tree_mutate};
use crate::pg::NodeOpt;
use crate::plan::abi::join::CSiftAggElemRte;
use crate::plan::abi::rewrite::CAggPlan;
use crate::plan::abi::unnest::{
    F_JSONB_ARRAY_ELEMENTS, F_JSONB_ARRAY_ELEMENTS_TEXT, F_JSONB_EACH, F_JSONB_EACH_TEXT, F_JSONB_OBJECT_KEYS,
    F_JSONB_TO_RECORDSET, SAGG_E_MEMBERS, SAGG_E_PATH, SAGG_E_RECORDSET,
};
use crate::plan::bridge::shells_spill::sift_agg_elems_rte;
use crate::plan::common::pg_call;
use crate::plan::consts::{
    F_JSONB_OBJECT_FIELD, F_UNNEST_ANYARRAY, SAGG_E_EACH, SAGG_E_EACH_TEXT, SAGG_E_OBJECT_KEYS, SAGG_E_UNNEST,
};
use crate::plan::host::client::{fd_get, fd_ptr};
use crate::plan::host::fields::*;
use crate::plan::qual::jsonb::eval::json_member;
use crate::plan::unnest::host::{
    TAG_VAR, check_stack_and_interrupts, get_element_type, get_opcode, lappend, lappend_int, lappend_oid, list_nth,
    list_ptrs, make_string_cstr, node_inspect, pg_equal, text_datum_to_cstr,
};
pub use crate::plan::unnest::jsonb_seed::{
    each_kind_slot_inner, each_value_inner, unnest_column_inner, unnest_doc_leaf_inner, unnest_elem_seed_inner,
    unnest_member_type_inner, unnest_seed_inner,
};
use crate::plan::unnest::{NodeList, PlanResult};
use core::ffi::{CStr, c_int};
use core::ptr;
use sift_abi::pg::{INT2OID, INT4OID, INT8OID, JSONBOID, TEXTOID, VARCHAROID};
use sift_pg_base::pg::borrow::{PgListRef, PgRefOpt};
use sift_pg_base::pg::pg_try_call;

use sift_host::SiftError;
use sift_pg_agg_abi::agg::{CSiftAggXElem, SIFT_AGG_XELEM_COLS};
use sift_pg_base::pg::{borrow::PgRef, exprs, planner};
use sift_pg_sys::pg::Expr;
use sift_pg_sys::{Node, pg};
fn unwrap_unnulled_phv(mut expr: Option<PgRef<'_, Node>>) -> PlanResult<Option<PgRef<'_, Node>>> {
    while let Some(phv) = expr.and_then(PgRef::cast::<pg::PlaceHolderVar>) {
        if phv.phlevelsup() != 0 || !phv.phnullingrels().is_empty() {
            break;
        }
        check_stack_and_interrupts()?;
        expr = phv.phexpr();
    }
    Ok(expr)
}
fn set_field(expr: PgRef<'_, Node>, out: &mut CSiftAggElemRte) -> PlanResult<()> {
    if expr.tag() == pg::NodeTag::T_SubscriptingRef {
        if let Some((base, key)) = json_member(crate::pg::opt_abi(Some(expr)), false)? {
            out.base = base.as_ptr().cast();
            out.key = key.as_ptr().cast()
        }
        return Ok(());
    }
    let Some(op) = expr.cast::<pg::OpExpr>() else { return Ok(()) };
    let args = op.args();
    if args.len() != 2 || get_opcode(op.opno())? != F_JSONB_OBJECT_FIELD {
        return Ok(());
    }
    let Some(key) =
        args.get(1).and_then(PgRef::cast::<pg::Const>).filter(|k| k.consttype() == TEXTOID).and_then(|k| k.value())
    else {
        return Ok(());
    };
    out.base = unwrap_unnulled_phv(args.get(0))?.map_or(ptr::null(), |n| n.as_ptr().cast());
    out.key = text_datum_to_cstr(key as u64)?.as_ptr();
    Ok(())
}
pub unsafe fn unnest_rte_col_inner(
    rte: &mut CSiftAggElemRte,
    name: &CStr,
    typid: u32,
    kind: bool,
) -> PlanResult<c_int> {
    unsafe {
        let target = name.to_bytes();
        let names = list_ptrs(rte.names.cast());
        let n = names.len() as c_int;
        let mut kinds = crate::plan::unnest::host::list_ints(rte.kinds.cast());
        for (at, (nm, typ)) in names.zip(crate::plan::unnest::host::list_oids(rte.types.cast())).enumerate() {
            let ns = node_inspect(PgRef::from_raw(nm))?.cstr;
            let cur = sift_pg_base::cstr::cstr_bytes(ns);
            let k = kinds.next().is_some_and(|v| v != 0);
            if cur == target && typ == typid && k == kind {
                return Ok(at as c_int);
            }
        }
        if n as usize == SIFT_AGG_XELEM_COLS {
            return Ok(-1);
        }
        rte.names = lappend(rte.names.cast(), make_string_cstr(name)?.as_ptr())?.cast();
        rte.types = lappend_oid(PgRef::from_raw(rte.types.cast()), typid)?.as_ptr().cast();
        rte.kinds = lappend_int(PgRef::from_raw(rte.kinds.cast()), i32::from(kind))?.as_ptr().cast();
        Ok(n)
    }
}
pub fn unnest_array_rte_inner(input: Option<PgRef<'_, Node>>, out: &mut CSiftAggElemRte) -> PlanResult<()> {
    let array = unwrap_unnulled_phv(input)?;
    *out = CSiftAggElemRte { r#fn: SAGG_E_PATH, elem: get_element_type(exprs::type_of(array)?)?, ..Default::default() };
    if let Some(array) = array {
        out.array = array.as_ptr().cast();
        out.base = out.array.cast();
        set_field(array, out)?;
    }
    Ok(())
}
pub unsafe extern "C" fn sift_agg_unnest_array_rte(array: *const Expr, out: *mut CSiftAggElemRte) {
    pg_call(|| unsafe { unnest_array_rte_inner(PgRef::from_raw(array.cast()), &mut *out) });
}
pub fn unnest_rte_function_inner(
    rtf: PgRef<'_, pg::RangeTblFunction>,
    input: Option<PgRef<'_, Node>>,
    out: &mut CSiftAggElemRte,
) -> PlanResult<bool> {
    let Some(v) = unwrap_unnulled_phv(input)? else { return Ok(false) };
    let Some(call) = rtf.funcexpr().and_then(PgRef::cast::<pg::FuncExpr>) else { return Ok(false) };
    let vartype = exprs::type_of(Some(v))?;
    let cols = rtf.funccolcount();
    *out = CSiftAggElemRte { array: v.as_ptr().cast(), base: v.as_ptr().cast(), ..Default::default() };
    if call.funcid() == F_UNNEST_ANYARRAY {
        out.r#fn = SAGG_E_UNNEST;
        out.elem = get_element_type(vartype)?;
        return Ok(cols == 1
            && call.funcresulttype() == out.elem
            && matches!(out.elem, TEXTOID | VARCHAROID | INT2OID | INT4OID | INT8OID));
    }
    set_field(v, out)?;
    match call.funcid() {
        F_JSONB_ARRAY_ELEMENTS_TEXT => {
            // SAFETY: `rtf` and `v` are live nodes and `out` is writable for this call.
            Ok(unsafe { pg_try_call(|| sift_agg_elems_rte(rtf.as_ptr().cast(), v.as_ptr().cast(), out)) }?)
        }
        F_JSONB_OBJECT_KEYS => {
            out.r#fn = SAGG_E_OBJECT_KEYS;
            Ok(vartype == JSONBOID && cols == 1)
        }
        F_JSONB_ARRAY_ELEMENTS => {
            out.r#fn = SAGG_E_MEMBERS;
            out.elem = get_element_type(vartype)?;
            Ok(vartype == JSONBOID && cols == 1)
        }
        F_JSONB_EACH | F_JSONB_EACH_TEXT => {
            out.r#fn = if call.funcid() == F_JSONB_EACH { SAGG_E_EACH } else { SAGG_E_EACH_TEXT };
            Ok(vartype == JSONBOID && cols == 2)
        }
        F_JSONB_TO_RECORDSET if vartype == JSONBOID && (1..=SIFT_AGG_XELEM_COLS as i32).contains(&cols) => {
            out.r#fn = SAGG_E_RECORDSET;
            out.names = rtf.funccolnames().as_ptr().cast();
            for (t, tm) in rtf.funccoltypes().iter().zip(rtf.funccoltypmods().iter()).take(cols as usize) {
                if tm != -1 {
                    return Ok(false);
                }
                out.types = lappend_oid(unsafe { PgRef::from_raw(out.types.cast()) }, t)?.as_ptr().cast();
            }
            Ok(true)
        }
        _ => Ok(false),
    }
}
pub(crate) fn unnest_array_ok_inner(
    root: PgRef<'_, pg::PlannerInfo>,
    fact: PgRef<'_, pg::RelOptInfo>,
    expr: Option<PgRef<'_, Node>>,
) -> PlanResult<bool> {
    let Some(expr) = expr else { return Ok(false) };
    if let Some(var) = expr.cast::<pg::Var>() {
        return Ok(var.varno() as u32 == fact.relid() && var.varlevelsup() == 0);
    }
    Ok(planner::varnos(Some(root), expr)?.iter().eq([fact.relid()]))
}
pub(crate) fn unnest_rte_joined_inner(
    root: PgRef<'_, Node>,
    fact: PgRef<'_, Node>,
    rel: PgRef<'_, Node>,
    out: &mut CSiftAggElemRte,
) -> PlanResult<bool> {
    let (Some(root), Some(fact), Some(rel)) =
        (root.cast::<pg::PlannerInfo>(), fact.cast::<pg::RelOptInfo>(), rel.cast::<pg::RelOptInfo>())
    else {
        return Ok(false);
    };
    if rel.reloptkind() != pg::RelOptKind::RELOPT_BASEREL || !rel.lateral_relids().iter().eq([fact.relid()]) {
        return Ok(false);
    }
    let Some(rte) = root.rte(rel.relid()) else { return Ok(false) };
    if rte.rtekind() != pg::RTEKind::RTE_FUNCTION || rte.functions().len() != 1 {
        return Ok(false);
    }
    let Some(rtf) = rte.functions().get(0).and_then(PgRef::cast::<pg::RangeTblFunction>) else { return Ok(false) };
    let Some(call) = rtf.funcexpr().and_then(PgRef::cast::<pg::FuncExpr>) else { return Ok(false) };
    let Some(arg) = call.args().get(0) else { return Ok(false) };
    if call.args().len() != 1
        || !unnest_array_ok_inner(root, fact, Some(arg))?
        || !unnest_rte_function_inner(rtf, Some(arg), out)?
    {
        return Ok(false);
    }
    if rte.funcordinality() && out.r#fn == SAGG_E_UNNEST {
        return Ok(false);
    }
    out.ord_attno = if rte.funcordinality() { rtf.funccolcount() + 1 } else { 0 };
    Ok(true)
}
pub fn unnest_exists_rte_inner(
    rte: PgRef<'_, pg::RangeTblEntry>,
    sp: PgRef<'_, pg::SubPlan>,
    out: &mut CSiftAggElemRte,
) -> PlanResult<bool> {
    if rte.rtekind() != pg::RTEKind::RTE_FUNCTION || rte.funcordinality() || rte.functions().len() != 1 {
        return Ok(false);
    }
    let Some(rtf) = rte.functions().get(0).and_then(PgRef::cast::<pg::RangeTblFunction>) else { return Ok(false) };
    let Some(call) = rtf.funcexpr().and_then(PgRef::cast::<pg::FuncExpr>).filter(|f| f.args().len() == 1) else {
        return Ok(false);
    };
    let Some(arg) = call.args().get(0) else { return Ok(false) };
    let mut ok = true;
    let array = tree_mutate(arg.as_ptr().cast(), false, 0, |n| {
        let Some(node) = n else { return Err(SiftError::invariant("the mutator visits a node")) };
        let Some(param) = node.cast::<pg::Param>() else { return Ok(MutAction::Recurse) };
        if let Some(value) = crate::ile::exists_plan::subplan_arg(sp, param) {
            return Ok(MutAction::replace(exprs::copy(value)?.as_ptr().cast()));
        }
        ok = false;
        Ok(MutAction::replace(node.as_ptr().cast()))
    })?;
    // SAFETY: the new expression belongs to the current planner context.
    Ok(ok && unnest_rte_function_inner(rtf, unsafe { PgRef::from_raw(array.cast()) }, out)?)
}
pub unsafe fn seed_recordset<'un>(
    p: &CAggPlan,
    e: &mut CSiftAggXElem,
    rte: &CSiftAggElemRte,
    key: Option<&CStr>,
    att: c_int,
    names: &mut NodeList<'un>,
) -> PlanResult<bool> {
    unsafe {
        let r = &p.leaves;
        let len = p.sch.natts as usize + 1;
        if !crate::guard::opt_slice(r.json, len)[att as usize] {
            return Ok(false);
        }
        e.group_leaf = sift_agg_unnest_group_of(&p.leaves, att, key.map_or(ptr::null(), CStr::as_ptr));
        if e.group_leaf < 0 {
            return Ok(false);
        }
        let first = crate::guard::opt_slice(r.first, len)[att as usize];
        let nleaves = crate::guard::opt_slice(r.nleaves, len)[att as usize];
        let schema = &*r.schema;
        for d in &schema.cols()[first as usize..(first + nleaves) as usize] {
            if i32::from(d.attno) == att && i32::from(d.parent) == e.group_leaf && !d.path.is_null() {
                if CStr::from_ptr(d.path).to_bytes().windows(4).any(|w| w == b"#key") {
                    return Ok(false);
                }
            }
        }
        let names_iter = list_ptrs(rte.names.cast());
        let n = names_iter.len() as c_int;
        let mut kinds = crate::plan::unnest::host::list_ints(rte.kinds.cast());
        for (c, (nm, t)) in names_iter.zip(crate::plan::unnest::host::list_oids(rte.types.cast())).enumerate() {
            let s = node_inspect(PgRef::from_raw(nm))?.cstr;
            let leaf = if s.is_null() {
                -1
            } else {
                sift_agg_unnest_member_leaf(&p.leaves, att, e.group_leaf, core::ffi::CStr::from_ptr(s))
            };
            let kind = kinds.next().is_some_and(|v| v != 0);
            if leaf < 0 || (!kind && !sift_agg_leaf_holds(t, -1, &schema.cols()[leaf as usize])) {
                return Ok(false);
            }
            e.col_leaf[c] = leaf;
            e.col_type[c] = t;
            e.col_kind[c] = kind;
            *names = PgListRef::from_raw(
                lappend(names.as_ptr().cast(), make_string_cstr(CStr::from_ptr(s))?.as_ptr())?.cast(),
            );
        }
        e.ncols = n;
        Ok(true)
    }
}
fn array_column(p: &CAggPlan, array: NodeOpt<'_>) -> PlanResult<c_int> {
    let ncols = fd_get(p.index.cast(), FD_INDEXOPTINFO_NCOLUMNS) as i32;
    let keys = fd_ptr(p.index.cast(), FD_INDEXOPTINFO_INDEXKEYS).cast::<i32>();
    let indexprs = fd_ptr(p.index.cast(), FD_INDEXOPTINFO_INDEXPRS);
    let an = node_inspect(array)?;
    let mut k = 0;
    let keys = unsafe { crate::guard::opt_slice(keys, ncols as usize) };
    for (i, &ik) in keys.iter().enumerate() {
        let matched = if ik != 0 {
            an.tag == TAG_VAR && ik == an.i32s[1]
        } else {
            p.has_jsonb()
                && an.tag != TAG_VAR
                && pg_equal(array, list_nth(unsafe { PgRef::from_raw(indexprs.cast()) }, k)?)?
        };
        if matched {
            return Ok(i as i32);
        }
        if ik == 0 {
            k += 1;
        }
    }
    Ok(-1)
}
pub unsafe fn rte_column<'a>(p: &CAggPlan, rte: &'a CSiftAggElemRte) -> PlanResult<(c_int, Option<&'a CStr>)> {
    if !p.is_table && rte.key.is_null() {
        return Ok((array_column(p, unsafe { PgRef::from_raw(rte.array.cast()) })? + 1, None));
    }
    let att = if p.is_table {
        let vn = node_inspect(unsafe { PgRef::from_raw(rte.base.cast()) })?;
        if vn.tag == TAG_VAR && (1..=p.sch.natts).contains(&vn.i32s[1]) { vn.i32s[1] } else { 0 }
    } else {
        let i = array_column(p, unsafe { PgRef::from_raw(rte.base.cast()) })?;
        if i < 0 {
            return Ok((array_column(p, unsafe { PgRef::from_raw(rte.array.cast()) })? + 1, None));
        }
        i + 1
    };
    // SAFETY: a present field key lives with the range table entry.
    Ok((att, (!rte.key.is_null()).then(|| unsafe { CStr::from_ptr(rte.key) })))
}
