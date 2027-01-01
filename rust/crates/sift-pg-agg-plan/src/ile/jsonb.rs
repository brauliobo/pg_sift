use super::jsonpath::JsonPathItem;
use super::native;
use sift_pg_sys::pg as sys;
use sift_pg_base::pg::borrow::{PgListRef, PgRef};
use super::safety::planned_expr_may_raise_after_impl;
use crate::abi::consts::{
    ACCESS_SHARE_LOCK, NO_LOCK, RTE_RELATION, SIFT_AGG_JB_VATT, SIFT_AGG_JF8_VATT, SIFT_AGG_JINT_VATT,
    SIFT_AGG_JMEMBER_VATT, SIFT_AGG_JPRES_VATT,
};
use crate::hooks::{pg_children_iter, pg_fields};
use crate::ile::leaf;
use crate::ile::pg::{
    MutAction, TAG_COERCE_VIA_IO, TAG_FUNCEXPR, TAG_VAR, copy_object, cstr_ref, list_append, list_append_int,
    node_tag, nodes_equal, tree_mutate, u64_ptr,
};
use crate::ile_pg_entry;
use crate::plan::bridge::ast::PgAstBridge;
use crate::plan::host::client::bitmap;
use crate::plan::host::pg::bms_free;
use crate::plan::join::pg::u64_p;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::PgList;
use sift_abi::pg::{FLOAT4OID, FLOAT8OID};
use sift_agg_vexpr::jsonb_check::{
    StripCheckedCtx, expr_typeof_checked, is_numeric_cast_type, query_has_jsonb_srf, rte_numeric_path_checked,
    strip_checked_srfs_query,
};
use sift_host::SiftError;
use sift_pg_agg_abi::agg::CSiftAggSpec;
use sift_pg_agg_abi::core_expr_str::CSiftAggCol;
use sift_pg_agg_exec::shared::fields;
use sift_pg_base::abi::consts::{SIFT_AGG_JVIRT_SPAN, SIFT_AGG_JVIRT_VATT};
use sift_pg_base::pg::planner;
use sift_pg_core::sys::crt::host_cb as native_ast;
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CExactQueryCx {
    pub target_relid: u32,
    pub ir: *mut c_void,
    pub ops: *const c_void,
    pub cs: *const c_void,
    pub stack: *mut PgList,
    pub allow_float_arith: bool,
    pub bad: bool,
}
use sift_plan_ir::ile_jsonb_records::{
    JPI_AND, JPI_ANY, JPI_ANY_ARRAY, JPI_ANY_KEY, JPI_BOOL, JPI_CURRENT, JPI_EQUAL, JPI_EXISTS, JPI_FILTER, JPI_GE,
    JPI_GREATER, JPI_IS_UNKNOWN, JPI_KEY, JPI_LE, JPI_LESS, JPI_NOT, JPI_NOT_EQUAL, JPI_NULL, JPI_NUMERIC, JPI_OR,
    JPI_ROOT, JPI_STARTS_WITH, JPI_STRING, JPI_TYPE,
};
fn jpi_raises(v: &JsonPathItem<'_>) -> Result<bool, SiftError> {
    match v.kind() {
        JPI_ROOT | JPI_CURRENT | JPI_KEY | JPI_ANY_ARRAY | JPI_ANY_KEY | JPI_ANY | JPI_NULL | JPI_STRING
        | JPI_NUMERIC | JPI_BOOL => {}
        JPI_AND | JPI_OR | JPI_EQUAL | JPI_NOT_EQUAL | JPI_LESS | JPI_GREATER | JPI_LE | JPI_GE | JPI_STARTS_WITH => {
            let (left, right) = v.args()?;
            if jpi_raises(&left)? || jpi_raises(&right)? {
                return Ok(true);
            }
        }
        JPI_NOT | JPI_IS_UNKNOWN | JPI_EXISTS | JPI_FILTER => {
            if jpi_raises(&v.arg()?)? {
                return Ok(true);
            }
        }
        _ => return Ok(true),
    }
    v.next()?.as_ref().map_or(Ok(false), jpi_raises)
}
pub fn jsp_raises_const(path: PgRef<'_, sys::Const>) -> Result<bool, SiftError> {
    JsonPathItem::lax(path)?.as_ref().map_or(Ok(true), jpi_raises)
}

fn current_type(item: &JsonPathItem<'_>) -> Result<bool, SiftError> {
    Ok(item.kind() == JPI_CURRENT && item.next()?.is_some_and(|next| next.kind() == JPI_TYPE && !next.has_next()))
}

fn type_cmp(cmp: &JsonPathItem<'_>, op: u64, want: &[u8]) -> Result<bool, SiftError> {
    if cmp.kind() != op {
        return Ok(false);
    }
    let (left, right) = cmp.args()?;
    for (test, value) in [(&left, &right), (&right, &left)] {
        if current_type(test)? && value.kind() == JPI_STRING && !value.has_next() {
            return Ok(value.bytes()? == want);
        }
    }
    Ok(false)
}

pub fn jp_const_numeric_impl(expr: Option<PgRef<'_, sys::Node>>, path: PgListRef<'_, sys::Node>) -> Result<bool, SiftError> {
    let Some(constant) = expr.and_then(PgRef::cast::<sys::Const>) else { return Ok(false) };
    let Some(mut item) = JsonPathItem::lax(constant)? else { return Ok(false) };
    let mut matched = 0;
    let mut next = loop {
        let Some(next) = item.next()? else { return Ok(false) };
        if next.kind() != JPI_KEY || matched == path.len() {
            break next;
        }
        let Some(name) = path.get(matched).and_then(PgRef::cast::<sys::String>).and_then(|s| s.sval()) else {
            return Ok(false);
        };
        if next.bytes()? != name.to_bytes() {
            return Ok(false);
        }
        matched += 1;
        item = next;
    };
    if next.kind() == JPI_ANY_KEY && (matched + 1 == path.len() || path.is_empty()) {
        let Some(filter) = next.next()? else { return Ok(false) };
        next = filter;
    } else if matched != path.len() || path.is_empty() {
        return Ok(false);
    }
    if next.kind() != JPI_FILTER || next.has_next() {
        return Ok(false);
    }
    let filter = next.arg()?;
    let (op, both) = match filter.kind() {
        JPI_AND => (JPI_NOT_EQUAL, filter),
        JPI_NOT => {
            let either = filter.arg()?;
            if either.kind() != JPI_OR {
                return Ok(false);
            }
            (JPI_EQUAL, either)
        }
        _ => return Ok(false),
    };
    let (left, right) = both.args()?;
    Ok((type_cmp(&left, op, b"number")? && type_cmp(&right, op, b"null")?)
        || (type_cmp(&left, op, b"null")? && type_cmp(&right, op, b"number")?))
}
fn numeric_cast_path(
    p: *mut sift_abi::PgNode,
    n: *mut sift_abi::PgNode,
    col: &mut CSiftAggCol,
) -> Result<bool, SiftError> {
    if !matches!(node_tag(n), TAG_COERCE_VIA_IO | TAG_FUNCEXPR) {
        return Ok(false);
    }
    let et = native_ast::expr_type(n.cast())? as u32;
    if !is_numeric_cast_type(et) {
        return Ok(false);
    }
    native::json_bool(2, p, n, ptr::from_mut(col).cast::<c_void>(), 0, 0, 0)
}
fn walk_fact_numeric_paths(
    p: *mut sift_abi::PgNode,
    n: *mut sift_abi::PgNode,
    leaves: &mut *mut sift_abi::PgBitmapset,
    found: &mut bool,
) -> Result<(), SiftError> {
    if n.is_null() {
        return Ok(());
    }
    let mut col = CSiftAggCol::default();
    if numeric_cast_path(p, n, &mut col)? {
        *leaves = native::change_ptr(*leaves, 2, (col.jleaf - 1) as i64 as u64, 0)?.cast();
        *found = true;
    }
    for ch in pg_children_iter(u64_p(n), 0, 0, false)? {
        walk_fact_numeric_paths(p, u64_ptr(ch), leaves, found)?;
    }
    Ok(())
}
fn clause_cost(
    root: sift_pg_base::pg::borrow::PgRef<'_, sift_pg_sys::pg::PlannerInfo>,
    clause: sift_pg_base::pg::borrow::PgRef<'_, sift_pg_sys::Node>,
) -> Result<f64, SiftError> {
    let (once, each_row) = planner::eval_cost(root, clause)?;
    Ok(once + each_row)
}
pub unsafe fn sift_agg_fact_numeric_paths(p: *mut c_void) -> Result<*mut c_void, sift_host::SiftError> {
    let pw = native::json_raw(0, p, 0, 0, 0, 0, 0)?;
    let p1 = native::json_raw(1, p, 0, 0, 0, 0, 0)?;
    if pw[2] == 0 || p1[1] == 0 || (pw[6] & 2) == 0 {
        return Ok(ptr::null_mut());
    }
    let root = u64_ptr::<c_void>(pw[0]);
    let rel = u64_ptr::<c_void>(pw[1]);
    let relid = pw[3] as u32;
    let ix = u64_ptr::<c_void>(pw[4]);
    let ops = crate::pg::node_ptr(pw[5]);
    let is_table = (pw[6] & 1) != 0;
    let rw = native::rel_info_raw(rel as *mut _)?;
    let br = u64_ptr::<c_void>(rw[6]);
    let (mut leaves_bms, mut min_cast_cost) = (ptr::null_mut(), 1e100f64);
    for item in unsafe { sift_pg_base::pg::ast::list_iter_ptr::<sift_abi::PgNode>((br).cast()) } {
        let riw = native::restriction_raw(item)?;
        if (riw[6] & 1) != 0 {
            continue;
        }
        let mut found = false;
        walk_fact_numeric_paths(p.cast(), u64_ptr(riw[0]), &mut leaves_bms, &mut found)?;
        if found {
            min_cast_cost = min_cast_cost.min(clause_cost(unsafe { planner::live(root)? }, unsafe {
                planner::live(crate::pg::node_ptr(riw[0]))?
            })?);
        }
    }
    if leaves_bms.is_null() {
        return Ok(ptr::null_mut());
    }
    if !ix.is_null() {
        let ixw = fields::index((ix).cast());
        let indpred = u64_ptr::<c_void>(ixw[1]);
        if !indpred.is_null() {
            if ixw[2] == 0 {
                bms_free(leaves_bms.cast())?;
                return Ok(ptr::null_mut());
            }
            for elem in unsafe { sift_pg_base::pg::ast::list_iter_ptr::<sift_abi::PgNode>((indpred).cast()) } {
                let pred = copy_object(elem)?;
                leaf::change_vars(pred, 1, rw[0])?;
                let mut matched = false;
                for item in unsafe { sift_pg_base::pg::ast::list_iter_ptr::<sift_abi::PgNode>((br).cast()) } {
                    let riw = native::restriction_raw(item)?;
                    if (riw[6] & 1) != 0
                        || native_ast::volatile((riw[0]) as *const _)? != 0
                        || planned_expr_may_raise_after_impl(root.cast(), u64_ptr(riw[0]), ptr::null_mut())?
                        || !nodes_equal(u64_ptr(riw[0]), pred)?
                    {
                        continue;
                    }
                    if clause_cost(unsafe { planner::live(root)? }, unsafe {
                        planner::live(crate::pg::node_ptr(riw[0]))?
                    })? < min_cast_cost
                    {
                        matched = true;
                        break;
                    }
                }
                if !matched {
                    bms_free(leaves_bms.cast())?;
                    return Ok(ptr::null_mut());
                }
            }
        }
    }
    let host = native::relation_ptr(12, u64::from(relid), ACCESS_SHARE_LOCK as u64)?;
    let mut out_l: *mut sift_abi::PgNode = ptr::null_mut();
    if native::json_bool(3, ops, 0, host, u64::from(is_table), leaves_bms, 0)? {
        let mut leaf = bitmap(leaves_bms).next(-1);
        while leaf >= 0 {
            out_l = list_append_int(out_l.cast(), leaf)?.cast();
            leaf = bitmap(leaves_bms).next(leaf);
        }
    }
    leaf::unlock_relation(host, NO_LOCK as u64)?;
    bms_free(leaves_bms.cast())?;
    Ok(out_l.cast())
}
fn guarded_numeric_path(spec: &CSiftAggSpec, c: &CSiftAggCol) -> Result<bool, SiftError> {
    if !is_numeric_cast_type(c.typid) || c.jleaf <= 0 || c.jtype {
        return Ok(false);
    }
    native::expression_bool(spec.exact_numeric_paths.cast(), 9, i64::from(c.jleaf - 1) as u64)
}
pub fn json_check_safe_impl(p: *const sift_abi::PgNode, col: &CSiftAggCol) -> Result<bool, SiftError> {
    unsafe {
        if p.is_null() {
            return Ok(false);
        }
        let pw = native::json_raw(0, p.cast_mut(), 0, 0, 0, 0, 0)?;
        if (pw[6] & 2) == 0 {
            return Ok(false);
        }
        let p1 = native::json_raw(1, p.cast_mut(), 0, 0, 0, 0, 0)?;
        let spec = &*u64_ptr::<CSiftAggSpec>(p1[0]);
        if guarded_numeric_path(spec, col)? {
            return Ok(true);
        }
        let schema = crate::pg::node_ptr(pw[7]);
        if (col.typid != FLOAT8OID && col.typid != FLOAT4OID) || schema.is_null() {
            return Ok(false);
        }
        let is_table = (pw[6] & 1) != 0;
        let ix = u64_ptr::<c_void>(pw[4]);
        let (mut heap_att, mut leaf) = (0i16, -1i32);
        let mut path: *mut PgList = ptr::null_mut();
        let ncols = native::json_raw(8, schema, 0, 0, 0, 0, 0)?[0] as i32;
        if col.jmember > 0 {
            if col.jleaf <= 0 || col.jleaf > ncols {
                return Ok(false);
            }
            leaf = col.jleaf - 1;
            path = native::json_ptr(4, p1[0], i64::from(col.jmember) as u64, 0, 0, 0, 0)?.cast();
            heap_att = if is_table {
                col.attno as i16
            } else {
                let iks = crate::pg::node_ptr(fields::index((ix).cast())[4]);
                ptr::read_unaligned(iks.cast::<i32>().add((col.attno - 1) as usize)) as i16
            };
        } else if col.jleaf > 0 && !col.jtype && col.jleaf <= ncols {
            let dw = native::json_raw(8, schema, (col.jleaf - 1) as u64, 0, 0, 0, 0)?;
            leaf = col.jleaf - 1;
            let d_att = dw[1] as i64 as i16;
            heap_att = if is_table {
                d_att
            } else {
                let iks = crate::pg::node_ptr(fields::index((ix).cast())[4]);
                ptr::read_unaligned(iks.cast::<i32>().add((d_att - 1) as usize)) as i16
            };
            if let Some(ps) = cstr_ref(u64_ptr(dw[3])) {
                if let Some(pos) = ps.find('.') {
                    let mut rest = ps[pos + 1..].as_bytes().to_vec();
                    rest.push(0);
                    let s = native::string_ptr(rest.as_ptr().cast())?;
                    path = list_append(ptr::null_mut(), s)?;
                }
            }
        }
        if path.is_null() || heap_att <= 0 {
            return Ok(false);
        }
        let rel_id = native::rel_info_raw((pw[1]) as *mut _)?[0];
        let rte = native::rte_ptr((pw[0]) as *mut _, rel_id)?;
        if (native_ast::rte_flags(rte.cast())? & 0xff) as u32 != RTE_RELATION {
            return Ok(false);
        }
        let mut h = PgAstBridge;
        if !rte_numeric_path_checked(&mut h, u64_p(rte), heap_att, u64_p(path))? {
            return Ok(false);
        }
        let host = native::relation_ptr(12, pw[3], ACCESS_SHARE_LOCK as u64)?;
        let paths_bms = native::change_ptr(i64::from(leaf) as u64, 1, 0, 0)?;
        let exact = native::json_bool(3, pw[5], 0, host, u64::from(is_table), paths_bms, 0)?;
        bms_free(paths_bms)?;
        leaf::unlock_relation(host, NO_LOCK as u64)?;
        Ok(exact)
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_json_check_safe(p: *const c_void, c: *const CSiftAggCol) -> bool {
    // SAFETY: C caller provides null or a live `CSiftAggCol`.
    ile_pg_entry!(false, { unsafe { c.as_ref() }.map_or(Ok(false), |col| json_check_safe_impl(p.cast(), col)) })
}
fn json_check_vatt_safe_impl(p: *const sift_abi::PgNode, attno: i32) -> Result<bool, SiftError> {
    if p.is_null() {
        return Ok(false);
    }
    let mut c = CSiftAggCol::default();
    let p1 = native::json_raw(1, p.cast_mut(), 0, 0, 0, 0, 0)?;
    if attno >= SIFT_AGG_JMEMBER_VATT {
        leaf::member_column(crate::pg::node_ptr(p1[0]), i64::from(attno) as u64, (&raw mut c).cast())?;
    } else if (SIFT_AGG_JF8_VATT..SIFT_AGG_JB_VATT).contains(&attno) {
        let leaf = (attno - SIFT_AGG_JVIRT_VATT) % SIFT_AGG_JVIRT_SPAN;
        let schema = crate::pg::node_ptr(native::json_raw(0, p.cast_mut(), 0, 0, 0, 0, 0)?[7]);
        if schema.is_null() || leaf < 0 {
            return Ok(false);
        }
        let dw = native::json_raw(8, schema, leaf as u64, 0, 0, 0, 0)?;
        if leaf >= dw[0] as i32 {
            return Ok(false);
        }
        leaf::virtual_column(i64::from(attno) as u64, dw[1], FLOAT8OID, 0, (&raw mut c).cast())?;
    } else {
        return Ok(false);
    }
    json_check_safe_impl(p, &c)
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_json_check_vatt_safe(p: *const c_void, attno: c_int) -> bool {
    ile_pg_entry!(false, { json_check_vatt_safe_impl(p.cast(), attno) })
}
pub fn quiet_param_impl(n: *const sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    native::parameter_ptr(
        0,
        1,
        native_ast::expr_type(n.cast())?,
        native_ast::typmod(n.cast())?,
        native_ast::collation(n.cast())?,
    )
}
pub unsafe fn sift_agg_quiet_param(n: *const c_void) -> Result<*mut c_void, sift_host::SiftError> {
    quiet_param_impl(n.cast()).map(|p| p.cast())
}
#[inline]
const fn vatt_raises(attno: i32) -> bool {
    (attno >= SIFT_AGG_JF8_VATT && attno < SIFT_AGG_JPRES_VATT) || attno >= SIFT_AGG_JINT_VATT
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_strip_safe_json_casts(p: *mut c_void, node: *mut c_void) -> *mut c_void {
    ile_pg_entry!(node, { strip_safe_json_casts(p.cast(), node.cast()).map(|n| n.cast()) })
}
pub(crate) fn strip_safe_json_casts(
    p: *mut sift_abi::PgNode,
    node: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    // SAFETY: a non-null `p` is the live plan being built.
    unsafe {
        if p.is_null() || node.is_null() {
            return Ok(node);
        }
        let spec_p = u64_ptr::<CSiftAggSpec>(native::json_raw(1, p, 0, 0, 0, 0, 0)?[0]);
        (tree_mutate(node.cast(), false, 0, |n| {
            match node_tag(n) {
                TAG_VAR => {
                    let vatt = i32::from(((pg_fields::var_info(n.cast()) >> 16) & 0xffff) as i16);
                    if (vatt >= SIFT_AGG_JMEMBER_VATT || vatt_raises(vatt))
                        && json_check_vatt_safe_impl(p.cast_const().cast(), vatt)?
                    {
                        return Ok(MutAction::Replace(quiet_param_impl(n)?));
                    }
                }
                TAG_FUNCEXPR | TAG_COERCE_VIA_IO => {
                    let spec = &*spec_p;
                    let mut col = CSiftAggCol::default();
                    if !spec.exact_numeric_paths.is_null()
                        && numeric_cast_path(p.cast(), n, &mut col)?
                        && guarded_numeric_path(spec, &col)?
                    {
                        return Ok(MutAction::Replace(quiet_param_impl(n)?));
                    }
                    let jv = native::json_ptr(7, p, n, 0, 0, 0, 0)?;
                    if node_tag(jv) == TAG_VAR {
                        let vatt = i32::from(((pg_fields::var_info(jv.cast()) >> 16) & 0xffff) as i16);
                        if json_check_vatt_safe_impl(p.cast_const().cast(), vatt)? {
                            return Ok(MutAction::Replace(quiet_param_impl(n)?));
                        }
                    }
                }
                _ => {}
            }
            Ok(MutAction::Recurse)
        }))
        .map(|p| p.cast())
    }
}
pub(crate) fn planned_expr_typeof_checked(
    root: *mut sift_abi::HostPlannerInfo,
    fact: *mut sift_abi::PgNode,
    fact_varno: u32,
    expr: u64,
    want: &str,
) -> Result<bool, SiftError> {
    let fact_relid = native::rel_info_raw(fact)?[0] as u32;
    expr_typeof_checked(&mut PgAstBridge, u64_p(root), fact_relid, fact_varno, expr, want)
}
pub unsafe fn sift_agg_has_jsonb_srf(q: *const c_void) -> bool {
    ile_pg_entry!(false, {
        let mut h = PgAstBridge;
        query_has_jsonb_srf(&mut h, u64_p(q))
    })
}
pub(crate) fn strip_srfs(
    q: *mut sift_abi::PgNode,
    stack: *mut sift_abi::PgNode,
    owner: *mut sift_abi::PgNode,
    body: *mut sift_abi::PgNode,
    cte_name: *mut sift_abi::PgNode,
) -> Result<(), sift_host::SiftError> {
    let cx = StripCheckedCtx { owner: u64_p(owner), body: u64_p(body), cte_name: u64_p(cte_name) };
    strip_checked_srfs_query(&mut PgAstBridge, u64_p(q), u64_p(stack), &cx)
}
