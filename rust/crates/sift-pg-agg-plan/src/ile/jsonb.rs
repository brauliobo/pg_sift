use super::jsonpath::PathItem;
use super::key_rels::Expr;
use super::native;
use super::safety::planned_expr_may_raise_after_impl;
use crate::abi::consts::{
    ACCESS_SHARE_LOCK, NO_LOCK, RTE_RELATION, SIFT_AGG_JB_VATT, SIFT_AGG_JF8_VATT, SIFT_AGG_JINT_VATT,
    SIFT_AGG_JMEMBER_VATT, SIFT_AGG_JPRES_VATT,
};
use crate::hooks::pg_fields;
use crate::ile::leaf;
use crate::ile::pg::{
    MutAction, TAG_COERCE_VIA_IO, TAG_FUNCEXPR, TAG_VAR, list_append, list_append_int, node_tag, nodes_equal,
    tree_mutate, u64_ptr,
};
use crate::ile_pg_entry;
use crate::pg::{NodeOpt, PlanRootOpt};
use crate::plan::abi::rewrite::CAggPlan;
use crate::plan::bridge::ast::PgAstBridge;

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
use sift_pg_base::pg::borrow::{PgIntList, PgSet};
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgRefOpt};
use sift_pg_base::pg::planner;
use sift_pg_core::sys::crt::host_cb as native_ast;
use sift_pg_sys::pg as sys;
use sift_plan_ir::ile_jsonb_records::{
    JPI_AND, JPI_ANY, JPI_ANY_ARRAY, JPI_ANY_KEY, JPI_BOOL, JPI_CURRENT, JPI_EQUAL, JPI_EXISTS, JPI_FILTER, JPI_GE,
    JPI_GREATER, JPI_IS_UNKNOWN, JPI_KEY, JPI_LE, JPI_LESS, JPI_NOT, JPI_NOT_EQUAL, JPI_NULL, JPI_NUMERIC, JPI_OR,
    JPI_ROOT, JPI_STARTS_WITH, JPI_STRING, JPI_TYPE,
};
fn jpi_raises(v: &PathItem<'_>) -> Result<bool, SiftError> {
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
    PathItem::lax(path)?.as_ref().map_or(Ok(true), jpi_raises)
}

fn current_type(item: &PathItem<'_>) -> Result<bool, SiftError> {
    Ok(item.kind() == JPI_CURRENT && item.next()?.is_some_and(|next| next.kind() == JPI_TYPE && !next.has_next()))
}

fn type_cmp(cmp: &PathItem<'_>, op: u64, want: &[u8]) -> Result<bool, SiftError> {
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

pub fn jp_const_numeric_impl(
    expr: Option<PgRef<'_, sys::Node>>,
    path: PgListRef<'_, sys::Node>,
) -> Result<bool, SiftError> {
    let Some(constant) = expr.and_then(PgRef::cast::<sys::Const>) else { return Ok(false) };
    let Some(mut item) = PathItem::lax(constant)? else { return Ok(false) };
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
fn numeric_cast_path(p: &CAggPlan, n: Expr<'_>, col: &mut CSiftAggCol) -> Result<bool, SiftError> {
    if !matches!(node_tag(n), TAG_COERCE_VIA_IO | TAG_FUNCEXPR) {
        return Ok(false);
    }
    let et = native_ast::expr_type(n.as_ptr().cast())? as u32;
    if !is_numeric_cast_type(et) {
        return Ok(false);
    }
    native::json_bool(2, ptr::from_ref(p), n.as_ptr(), ptr::from_mut(col).cast::<c_void>(), 0, 0, 0)
}
fn walk_fact_numeric_paths(
    p: &CAggPlan,
    n: Expr<'_>,
    leaves: &mut PgSet<'_>,
    found: &mut bool,
) -> Result<(), SiftError> {
    if n.is_none() {
        return Ok(());
    }
    let mut col = CSiftAggCol::default();
    if numeric_cast_path(p, n, &mut col)? {
        let next = native::change_ptr(leaves.as_ptr(), 2, (col.jleaf - 1) as i64 as u64, 0)?;
        *leaves = unsafe { PgSet::from_raw(next.cast()) };
        *found = true;
    }
    for ch in crate::plan::cte::tree::walk_children(crate::pg::opt_abi(n), false, 0)? {
        walk_fact_numeric_paths(p, crate::pg::tagged(ch), leaves, found)?;
    }
    Ok(())
}
fn clause_cost(
    root: PgRef<'_, sift_pg_sys::pg::PlannerInfo>,
    clause: PgRef<'_, sift_pg_sys::Node>,
) -> Result<f64, SiftError> {
    let (once, each_row) = planner::eval_cost(root, clause)?;
    Ok(once + each_row)
}
pub fn sift_agg_fact_numeric_paths(p: &CAggPlan) -> Result<PgIntList<'_>, SiftError> {
    let pw = native::json_raw(0, ptr::from_ref(p), 0, 0, 0, 0, 0)?;
    let p1 = native::json_raw(1, ptr::from_ref(p), 0, 0, 0, 0, 0)?;
    if pw[2] == 0 || p1[1] == 0 || (pw[6] & 2) == 0 {
        return Ok(PgIntList::NIL);
    }
    let root = u64_ptr::<c_void>(pw[0]);
    let rel = u64_ptr::<c_void>(pw[1]);
    let relid = pw[3] as u32;
    let ix = u64_ptr::<c_void>(pw[4]);
    let ops = crate::pg::node_ptr(pw[5]);
    let is_table = (pw[6] & 1) != 0;
    let rw = native::rel_info_raw(rel as *mut _)?;
    let br = u64_ptr::<c_void>(rw[6]);
    let (mut leaves_bms, mut min_cast_cost) = (PgSet::EMPTY, 1e100f64);
    for item in crate::plan::host::client::list_ptrs(br.cast()) {
        let riw = native::restriction_raw(item)?;
        if (riw[6] & 1) != 0 {
            continue;
        }
        let mut found = false;
        walk_fact_numeric_paths(p, crate::pg::planner_node(&crate::pg::node_ptr(riw[0])), &mut leaves_bms, &mut found)?;
        if found {
            min_cast_cost = min_cast_cost.min(clause_cost(unsafe { planner::live(root)? }, unsafe {
                planner::live(crate::pg::node_ptr(riw[0]))?
            })?);
        }
    }
    if leaves_bms.is_empty() {
        return Ok(PgIntList::NIL);
    }
    if !ix.is_null() {
        let ixw = fields::index((ix).cast());
        let indpred = u64_ptr::<c_void>(ixw[1]);
        if !indpred.is_null() {
            if ixw[2] == 0 {
                bms_free(leaves_bms.as_ptr().cast())?;
                return Ok(PgIntList::NIL);
            }
            for elem in crate::plan::host::client::list_ptrs(indpred.cast()) {
                let pred = crate::plan::host::pg::ast_copy(elem)?;
                leaf::change_vars(pred, 1, rw[0])?;
                let mut matched = false;
                for item in crate::plan::host::client::list_ptrs(br.cast()) {
                    let riw = native::restriction_raw(item)?;
                    if (riw[6] & 1) != 0
                        || native_ast::volatile((riw[0]) as *const _)? != 0
                        || planned_expr_may_raise_after_impl(
                            crate::pg::required_node(&root.cast())?,
                            crate::pg::planner_node(&u64_ptr(riw[0])),
                            None,
                        )?
                        || !nodes_equal(crate::pg::planner_node(&u64_ptr(riw[0])), crate::pg::planner_node(&pred))?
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
                    bms_free(leaves_bms.as_ptr().cast())?;
                    return Ok(PgIntList::NIL);
                }
            }
        }
    }
    let host = native::relation_ptr(12, u64::from(relid), ACCESS_SHARE_LOCK as u64)?;
    let mut out_l = PgIntList::NIL;
    if native::json_bool(3, ops, 0, host, u64::from(is_table), leaves_bms.as_ptr(), 0)? {
        for leaf in leaves_bms.iter() {
            out_l = list_append_int(out_l, leaf as i32)?;
        }
    }
    leaf::unlock_relation(host, NO_LOCK as u64)?;
    bms_free(leaves_bms.as_ptr().cast())?;
    Ok(out_l)
}
fn guarded_numeric_path(spec: &CSiftAggSpec, c: &CSiftAggCol) -> Result<bool, SiftError> {
    if !is_numeric_cast_type(c.typid) || c.jleaf <= 0 || c.jtype {
        return Ok(false);
    }
    native::expression_bool(spec.exact_numeric_paths.cast(), 9, i64::from(c.jleaf - 1) as u64)
}
pub fn json_check_safe_impl(p: &CAggPlan, col: &CSiftAggCol) -> Result<bool, SiftError> {
    unsafe {
        let pw = native::json_raw(0, ptr::from_ref(p), 0, 0, 0, 0, 0)?;
        if (pw[6] & 2) == 0 {
            return Ok(false);
        }
        let p1 = native::json_raw(1, ptr::from_ref(p), 0, 0, 0, 0, 0)?;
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
            if let Some(ps) = crate::guard::opt_cstr(u64_ptr(dw[3])) {
                if let Some(pos) = ps.find('.') {
                    let s = crate::pg::node_ptr(crate::plan::bridge::pg::make_string_node(ps[pos + 1..].as_bytes())?);
                    path = list_append(PgListRef::NIL, PgRef::from_raw(s.cast()))?.as_ptr().cast();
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
    ile_pg_entry!(false, {
        unsafe { p.cast::<CAggPlan>().as_ref().zip(c.as_ref()) }
            .map_or(Ok(false), |(plan, col)| json_check_safe_impl(plan, col))
    })
}
fn json_check_vatt_safe_impl(p: &CAggPlan, attno: i32) -> Result<bool, SiftError> {
    let mut c = CSiftAggCol::default();
    let p1 = native::json_raw(1, ptr::from_ref(p), 0, 0, 0, 0, 0)?;
    if attno >= SIFT_AGG_JMEMBER_VATT {
        leaf::member_column(crate::pg::node_ptr(p1[0]), i64::from(attno) as u64, (&raw mut c).cast())?;
    } else if (SIFT_AGG_JF8_VATT..SIFT_AGG_JB_VATT).contains(&attno) {
        let leaf = (attno - SIFT_AGG_JVIRT_VATT) % SIFT_AGG_JVIRT_SPAN;
        let schema = crate::pg::node_ptr(native::json_raw(0, ptr::from_ref(p), 0, 0, 0, 0, 0)?[7]);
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
    ile_pg_entry!(false, {
        unsafe { p.cast::<CAggPlan>().as_ref() }.map_or(Ok(false), |plan| json_check_vatt_safe_impl(plan, attno))
    })
}
pub fn quiet_param_impl(n: Expr<'_>) -> Result<Expr<'_>, SiftError> {
    let raw = n.as_ptr().cast();
    let param = native::parameter_ptr(
        0,
        1,
        native_ast::expr_type(raw)?,
        native_ast::typmod(raw)?,
        native_ast::collation(raw)?,
    )?;
    Ok(unsafe { PgRef::from_raw(param.cast()) })
}
#[inline]
const fn vatt_raises(attno: i32) -> bool {
    (attno >= SIFT_AGG_JF8_VATT && attno < SIFT_AGG_JPRES_VATT) || attno >= SIFT_AGG_JINT_VATT
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_strip_safe_json_casts(p: *mut c_void, node: *mut c_void) -> *mut c_void {
    ile_pg_entry!(node, {
        unsafe { strip_safe_json_casts(p.cast::<CAggPlan>().as_ref(), PgRef::from_raw(node.cast())) }
            .map(|n| n.as_ptr().cast())
    })
}
pub(crate) fn strip_safe_json_casts<'a>(p: Option<&CAggPlan>, node: Expr<'a>) -> Result<Expr<'a>, SiftError> {
    // SAFETY: a non-null `p` is the live plan being built.
    unsafe {
        let (Some(p), Some(root)) = (p, node) else { return Ok(node) };
        let spec_p = u64_ptr::<CSiftAggSpec>(native::json_raw(1, ptr::from_ref(p), 0, 0, 0, 0, 0)?[0]);
        tree_mutate(Some(root), false, 0, |n| {
            match node_tag(n) {
                TAG_VAR => {
                    let vatt = i32::from(((pg_fields::var_info(n.as_ptr().cast()) >> 16) & 0xffff) as i16);
                    if (vatt >= SIFT_AGG_JMEMBER_VATT || vatt_raises(vatt)) && json_check_vatt_safe_impl(p, vatt)? {
                        return Ok(MutAction::Replace(quiet_param_impl(n)?));
                    }
                }
                TAG_FUNCEXPR | TAG_COERCE_VIA_IO => {
                    let spec = &*spec_p;
                    let mut col = CSiftAggCol::default();
                    if !spec.exact_numeric_paths.is_null()
                        && numeric_cast_path(p, n, &mut col)?
                        && guarded_numeric_path(spec, &col)?
                    {
                        return Ok(MutAction::Replace(quiet_param_impl(n)?));
                    }
                    let jv = native::json_ptr(7, ptr::from_ref(p), n.as_ptr(), 0, 0, 0, 0)?;
                    if node_tag(crate::pg::planner_node(&jv)) == TAG_VAR {
                        let vatt = i32::from(((pg_fields::var_info(jv.cast()) >> 16) & 0xffff) as i16);
                        if json_check_vatt_safe_impl(p, vatt)? {
                            return Ok(MutAction::Replace(quiet_param_impl(n)?));
                        }
                    }
                }
                _ => {}
            }
            Ok(MutAction::Recurse)
        })
    }
}
pub(crate) fn planned_expr_typeof_checked(
    root: PlanRootOpt<'_>,
    fact: NodeOpt<'_>,
    fact_varno: u32,
    expr: u64,
    want: &str,
) -> Result<bool, SiftError> {
    let fact_relid = native::rel_info_raw(fact.as_ptr())?[0] as u32;
    expr_typeof_checked(&mut PgAstBridge, u64_p(root.as_ptr()), fact_relid, fact_varno, expr, want)
}
pub fn sift_agg_has_jsonb_srf(q: NodeOpt<'_>) -> bool {
    ile_pg_entry!(false, {
        let mut h = PgAstBridge;
        query_has_jsonb_srf(&mut h, u64_p(q.as_ptr()))
    })
}
pub(crate) fn strip_srfs(
    q: NodeOpt<'_>,
    stack: NodeOpt<'_>,
    owner: NodeOpt<'_>,
    body: NodeOpt<'_>,
    cte_name: NodeOpt<'_>,
) -> Result<(), sift_host::SiftError> {
    let cx = StripCheckedCtx {
        owner: u64_p(owner.as_ptr()),
        body: u64_p(body.as_ptr()),
        cte_name: u64_p(cte_name.as_ptr()),
    };
    strip_checked_srfs_query(&mut PgAstBridge, u64_p(q.as_ptr()), u64_p(stack.as_ptr()), &cx)
}
