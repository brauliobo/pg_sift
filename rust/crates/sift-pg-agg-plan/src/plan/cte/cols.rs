//! Safe Rust implementation of column resolution, derivations, table/index
//! schema setup, and refusal reporting (`plan_rewrites::cols`),
//! replacing `src/host_pg/agg_plan_pl_cols.c`.

#![cfg(feature = "host-pg")]

use super::leaf::node_list;
use crate::pg::{NodeOpt, borrow_node, opt_abi, planner_node};
use crate::plan::bridge::pg_ast::pg_equal;
use crate::plan::consts;
use crate::plan::cte::leaf::{
    NK_CONST, NK_FUNC, NK_NULLTEST, NK_OP, NK_VAR, PG_AGGKIND_NORMAL, PL_IXPR_VATT, PL_JMEMBER_VATT, PL_JVIRT_VATT,
    PL_MAX_JMEMBERS, PL_SAGG_E_EACH, PL_SCALE_DATUM, PL_SVD_NUM_EXPR, arr_get, arr_set, node_tags, p_bms_members,
    p_lappend, p_list_len, p_list_nth, with_cstr,
};
use crate::plan::cte::tree::{WalkCtrl, make_var, mutate, walk_expr};
use crate::plan::fields::{child, list_node, set_fields, set_node, typed};
use crate::plan::host::client::read;
use crate::plan::host::cte::expressions;
use crate::plan::host::pg as host_pg;
use crate::plan::host::scope::shape::checks;
use crate::plan::host::scope::{run, shape};
use crate::plan::host::{inspect, pg, snapshot};
use crate::plan::rewrites::planner::add_derive_rs;
use core::ptr;
use sift_abi::PgNode;
use sift_abi::pg::{INT4OID, JSONBOID, NUMERICOID};
use sift_host::SiftError;
use sift_pg_agg_abi::core_expr_str::{CSiftAggCol, CSiftAggDerive};
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgRefOpt};
use sift_pg_base::zero::FromZeros;
use sift_pg_sys::pg as sys;

#[inline]
pub fn zero_col() -> CSiftAggCol {
    // SAFETY: `CSiftAggCol` is a POD `#[repr(C)]` struct where all-zeroes is valid.
    FromZeros::new_zeroed()
}

#[inline]
fn zero_derive() -> CSiftAggDerive {
    // SAFETY: `CSiftAggDerive` is a POD `#[repr(C)]` struct where all-zeroes is valid.
    FromZeros::new_zeroed()
}

#[inline]
pub(super) fn column_plan(p: &*mut PgNode) -> Option<&CAggPlan> {
    unsafe { p.cast::<CAggPlan>().as_ref() }
}

pub fn store_att(p: *mut PgNode, att: i32) -> i32 {
    let Some(ap) = column_plan(&p) else { return att };
    let tab_att = ap.tab_att.cast_mut().cast::<PgNode>();
    if !tab_att.is_null() && att > 0 { arr_get(tab_att, 2, (att - 1) as u64, true) as i32 } else { att }
}

pub fn host_att(p: *mut PgNode, attno: i16) -> i32 {
    let Some(ap) = column_plan(&p) else { return 0 };
    if ap.is_table {
        let natts = ap.sch.natts;
        return if attno > 0 && i32::from(attno) <= natts { i32::from(attno) } else { 0 };
    }
    let Some(idx) = ap.inputs().source_index else { return 0 };
    if attno <= 0 {
        return 0;
    }
    let ncols = idx.ncolumns() as usize;
    let keys = idx.indexkeys().cast();
    for i in 0..ncols {
        if arr_get(keys, 4, i as u64, true) as i32 == i32::from(attno) {
            return (i + 1) as i32;
        }
    }
    0
}

fn unmatched_ns(p: NodeOpt<'_>, e: NodeOpt<'_>) -> Result<bool, SiftError> {
    let owner = p.as_ptr();
    let Some(ap) = column_plan(&owner) else { return Ok(false) };
    let Some(seed) = ap.seed() else { return Ok(false) };
    if ap.unmatched_null {
        return Ok(false);
    }
    unmatched_expr(seed, e)
}

fn unmatched_expr(seed: &sift_pg_agg_abi::agg::CSiftAggExt, expr: NodeOpt<'_>) -> Result<bool, SiftError> {
    Ok(seed.dim[..seed.ndims as usize].iter().any(|d| run::native_kind(d.mode.into()))
        && checks::nonstrict(crate::plan::tail::rows_out::placeholder_above_join(expr)?)? != 0)
}

fn index_expression_column(plan: NodeOpt<'_>, expr: NodeOpt<'_>, json_only: bool) -> Result<Option<i32>, SiftError> {
    let owner = plan.as_ptr();
    let Some(ap) = column_plan(&owner) else { return Ok(None) };
    let Some(index) = ap.inputs().source_index else { return Ok(None) };
    let expressions = index.indexprs();
    if expressions.is_empty() {
        return Ok(None);
    }
    let keys = index.indexkeys().cast();
    let mut entries = expressions.iter();
    for i in 0..index.ncolumns() as u64 {
        if arr_get(keys, 4, i, true) != 0 {
            continue;
        }
        let Some(key) = entries.next() else { return Err(SiftError::invalid("missing index expression")) };
        if !pg_equal(expr, opt_abi(key))? {
            continue;
        }
        if json_only {
            let Some(cr) = (unsafe { ap.colrel.cast::<sift_pg_col::am::index_options::CSiftColRel>().as_ref() }) else {
                return Ok(None);
            };
            let json = cr.json.cast();
            if arr_get(json, 1, i + 1, false) == 0 {
                continue;
            }
        }
        return Ok((!unmatched_ns(plan, expr)?).then_some((i + 1) as i32));
    }
    Ok(None)
}

pub fn col_mut_rs<'pg>(p: NodeOpt<'pg>, node: NodeOpt<'pg>, mode: i32) -> Result<NodeOpt<'pg>, SiftError> {
    if node.is_none() {
        return Ok(None);
    }
    let owner = p.as_ptr();
    let Some(ap) = column_plan(&owner) else { return Ok(node) };
    let inputs = ap.inputs();
    let relid = inputs.base.map_or(0, |r| r.relid());
    if mode == 0 && inputs.source_index.is_none_or(|idx| idx.indexprs().is_empty()) {
        return Ok(node);
    }
    if mode == 3 {
        let rewritten = host_pg::cte_unnest_elems(p, node)?;
        return Ok(unsafe { borrow_node(rewritten) });
    }
    mutate(node, None, |current| {
        let n = current.as_ptr();
        let (_, k, _) = node_tags(n);
        if mode == 0 {
            if k == NK_VAR {
                return Ok(Some(current));
            }
            if let Some(att) = index_expression_column(p, current, true)? {
                return Ok(Some(make_var(relid, (PL_IXPR_VATT + att) as i16, JSONBOID, -1, 0, 0)?));
            }
        } else if mode == 1 {
            if k == NK_FUNC || k == NK_OP {
                let mut col = zero_col();
                if expression_column(p, current, &mut col)? {
                    let ti = expressions::expression_info(current)?;
                    let v = make_var(
                        relid,
                        (PL_IXPR_VATT + col.attno) as i16,
                        ti[0] as u32,
                        ti[1] as i32,
                        ti[2] as u32,
                        0,
                    )?;
                    return Ok(Some(v));
                }
            }
        } else if mode == 2 && k == NK_NULLTEST && !planner_node::<sys::NullTest>(&n).is_some_and(|v| v.argisrow()) {
            let pr = shape::doc_present_var(p, child!(current, NullTest, arg))?.as_ptr().cast::<PgNode>();
            if !pr.is_null() {
                let nt = expressions::copy_node(current)?;
                set_fields!(nt.as_ptr(), NullTest, arg = pr.cast());
                return Ok(Some(nt));
            }
        }
        Ok(None)
    })
}

fn doc_check_rs(p: NodeOpt<'_>, node: NodeOpt<'_>, mode: i32) -> Result<bool, SiftError> {
    let owner = p.as_ptr();
    let ap = column_plan(&owner).ok_or_else(|| SiftError::invariant("missing column plan"))?;
    let inputs = ap.inputs();
    let relid = inputs.base.map_or(0, |r| r.relid());
    let is_tab = ap.is_table;
    let jflags = expressions::json_features(ap)?;
    walk_expr(node.as_ptr(), false, &mut |n| {
        if mode == 0 {
            let (doc, path) = shape::doc_chain(unsafe { borrow_node(n) })?;
            let doc = doc.cast_mut();
            if doc.is_null() || read::var_no(doc) as u32 != relid || read::var_levelsup(doc) != 0 {
                return Ok(WalkCtrl::Recurse);
            }
            let vatt = read::var_attno(doc) as i32;
            if vatt >= PL_JMEMBER_VATT || (jflags & 16) == 0 || is_tab {
                return Ok(WalkCtrl::Skip);
            }
            let col = vatt - PL_IXPR_VATT;
            let ncols = inputs.source_index.map_or(0, |idx| idx.ncolumns());
            let da = if !is_tab && col > 0 && col <= ncols { col } else { host_att(p.as_ptr(), vatt as i16) };
            let decl = if let Some(path) = unsafe { PgRef::from_raw(path) } {
                run::path_declared(ap, store_att(p.as_ptr(), da) as i64 as u64, path)? != 0
            } else {
                false
            };
            return Ok(if !decl { WalkCtrl::Stop } else { WalkCtrl::Skip });
        }
        if node_tags(n).1 == NK_FUNC {
            let args = read::func_args(planner_node(&n)).cast::<PgNode>();
            if p_list_len(args) == 1
                && checks::number_cast(read::func_id(planner_node(&n)))? != 0
                && !shape::doc_chain(unsafe { borrow_node(p_list_nth(args, 0)) })?.0.is_null()
            {
                return Ok(WalkCtrl::Stop);
            }
        }
        Ok(WalkCtrl::Recurse)
    })
}

pub fn plan_unnest_keys_rs(p: *mut PgNode) -> Result<bool, SiftError> {
    let Some(ap) = column_plan(&p) else { return Ok(false) };
    Ok(ap.seed().is_some_and(|x| x.unnest) && (expressions::json_features(ap)? & 1) != 0)
}

pub fn load_generated_cols_rs<'pg>(p: NodeOpt<'pg>) -> Result<NodeOpt<'pg>, SiftError> {
    let owner = p.as_ptr();
    let ap = column_plan(&owner).ok_or_else(|| SiftError::invariant("missing column plan"))?;
    let generated = unsafe { PgRef::from_raw(ap.generated.cast()) };
    if ap.generated_loaded {
        return Ok(generated);
    }
    let relid = u64::from(ap.relid);
    let rel = expressions::table_open(relid, sift_pg_base::pg::LockMode::NO_LOCK)?;
    let res = (|| -> Result<NodeOpt<'_>, SiftError> {
        let natts = inspect::relation_info(unsafe { sift_pg_base::pg::planner::live(rel)? }).natts as usize;
        let mp = expressions::attrmap(natts as u64)?;
        let attnums = run::attr_numbers(unsafe { PgRef::from_raw(mp) })?.as_ptr().cast::<PgNode>();
        let tab_att = ap.tab_att.cast_mut().cast::<PgNode>();
        for i in 1..=natts {
            arr_set(attnums, 2, (i - 1) as u64, if !tab_att.is_null() { 0 } else { i as u64 })?;
        }
        let base = ap.inputs().base;
        if !tab_att.is_null() {
            let max_attr = base.map_or(0, |v| v.max_attr() as usize);
            for i in 1..=max_attr {
                let ta = arr_get(tab_att, 2, (i - 1) as u64, true) as i32;
                if ta > 0 {
                    arr_set(attnums, 2, (ta - 1) as u64, i as u64)?;
                }
            }
        }
        let mut gen_list = generated;
        let rti = base.map_or(0, |v| v.relid());
        for i in 1..=natts {
            let mapped_att = arr_get(attnums, 2, (i - 1) as u64, true) as i16;
            if mapped_att == 0 {
                continue;
            }
            let ai = inspect::relation_attr(unsafe { sift_pg_base::pg::planner::live(rel)? }, i as i64);
            if ai.flags & 4 == 0 {
                continue;
            }
            let ex = expressions::column_default(rel, i as u64)?;
            let ats = pg::ast_varattnos(ex, 1)?;
            let first_low = consts::FIRST_LOW_INVALID_HEAP_ATT;
            let mut ok = true;
            for k in p_bms_members(unsafe { borrow_node(ats) }) {
                let att = (k as i32) + first_low;
                if att <= 0 || arr_get(attnums, 2, (att - 1) as u64, true) == 0 {
                    ok = false;
                    break;
                }
            }
            if !ok {
                continue;
            }
            let me = pg::ast_map_attnos(ex, mp, 0, 1, 0)?;
            pg::ast_change_vars(me, 1, u64::from(rti), 0)?;
            let v = make_var(rti, mapped_att, ai.ty as u32, ai.typmod as i32, ai.collation as u32, 0)?;
            gen_list = expressions::append(
                gen_list,
                crate::plan::bridge::pg_ast::pg_list_from([unsafe { borrow_node(me) }, v])?,
            )?;
        }
        let dest = unsafe { &mut *p.as_ptr().cast::<crate::plan::abi::rewrite::CAggPlan>() };
        dest.generated = gen_list.as_ptr().cast();
        dest.generated_loaded = true;
        Ok(gen_list)
    })();
    let _ = pg::table_close(rel, sift_pg_base::pg::LockMode::NO_LOCK);
    res
}

fn commit_derive_col(
    ap: &mut crate::plan::abi::rewrite::CAggPlan,
    expr: NodeOpt<'_>,
    d: &CSiftAggDerive,
    rt: u32,
    scale: i32,
    collid: u32,
    dst: &mut CSiftAggCol,
) -> Result<bool, SiftError> {
    let max_d = snapshot::plan_limits().derived as i32;
    let at = add_derive_rs(&mut ap.spec, d, max_d);
    if at == 0 {
        return Ok(false);
    }
    let raises = if let Some(root) = ap.inputs().planner {
        checks::planned_raises(opt_abi(Some(root)), expr)?
    } else {
        checks::may_raise(expr)?
    };
    if raises != 0 {
        ap.derive_raises = true;
    }
    *dst = CSiftAggCol { attno: d.src.attno, typid: rt, scale, derive: at, collid, ..zero_col() };
    Ok(true)
}

use crate::plan::abi::rewrite::{AGG_REFUSE_WHERE, CAggPlan, agg_class};
use crate::plan::host::rewrite::catalog;
use sift_abi::pg::{BOOLOID, FIRST_NORMAL_OID};
use sift_planner::plan_rewrites::cols::{
    self as rules, SAGG_C_DATUM, SAGG_C_NONE, SIFT_AGG_XFLAG_VATT, SIFT_AGG_XTESTS,
};

fn holds(p: *mut PgNode, att: i32, class: u32) -> Result<bool, SiftError> {
    if att <= 0 || class == 0 {
        return Ok(false);
    }
    let physical = store_att(p, att);
    Ok(physical > 0 && run::leaf_holds(unsafe { PgRef::from_raw(p.cast()) }, physical as u64, class.into())? != 0)
}
#[derive(Clone, Copy)]
pub(super) enum ColumnKind {
    Native(bool),
    Datum,
    Document,
}
pub(super) fn column(
    plan: NodeOpt<'_>,
    expr: NodeOpt<'_>,
    kind: ColumnKind,
    dst: &mut CSiftAggCol,
) -> Result<bool, SiftError> {
    let (p, e) = (plan.as_ptr(), expr.as_ptr());
    if expr.is_none()
        || node_tags(e).1 != NK_VAR
        || read::var_levelsup(e) != 0
        || read::var_no(e) as u32
            != column_plan(&p)
                .ok_or_else(|| SiftError::invariant("missing column plan"))?
                .inputs()
                .base
                .map_or(0, |r| r.relid())
    {
        return Ok(false);
    }
    let vartype = expressions::expression_info(expr)?[0] as u32;
    let vatt = read::var_attno(e) as i16;
    let att;
    let (typid, scale) = match kind {
        ColumnKind::Datum | ColumnKind::Document => {
            let json = matches!(kind, ColumnKind::Document);
            att = host_att(p, vatt);
            if json != (vartype == JSONBOID)
                || (!json && crate::plan::node::datum::type_native(vartype)?)
                || !holds(p, att, SAGG_C_DATUM.into())?
            {
                return Ok(false);
            }
            (vartype, if json { 0 } else { rules::SIFT_AGG_SCALE_DATUM })
        }
        ColumnKind::Native(numeric_ok) => {
            let ty = catalog::type_base(vartype.into())?.0 as u32;
            if ty == NUMERICOID && (!numeric_ok || vartype != NUMERICOID) {
                return Ok(false);
            }
            let vatt = i32::from(vatt);
            if (SIFT_AGG_XFLAG_VATT..SIFT_AGG_XFLAG_VATT + SIFT_AGG_XTESTS).contains(&vatt) {
                att = vatt;
                (BOOLOID, 0)
            } else {
                if vatt > PL_IXPR_VATT && vatt <= PL_IXPR_VATT + rules::INDEX_MAX_KEYS {
                    if ty == NUMERICOID {
                        return Ok(false);
                    }
                    att = vatt - PL_IXPR_VATT;
                } else if vatt >= PL_JMEMBER_VATT {
                    host_pg::cte_member_col(plan, vatt, ptr::from_mut(dst).cast())?;
                    return Ok(true);
                } else if vatt >= PL_JVIRT_VATT {
                    return special_column(plan, expr, dst, 0);
                } else {
                    att = host_att(p, vatt as i16);
                }
                if !holds(p, att, agg_class(ty))? {
                    return Ok(false);
                }
                (ty, if ty == NUMERICOID { expressions::column_scale(plan, att as u64)? as i32 } else { 0 })
            }
        }
    };
    *dst = CSiftAggCol { attno: att, typid, scale, ..zero_col() };
    Ok(true)
}
pub(super) fn special_column(
    plan: NodeOpt<'_>,
    expr: NodeOpt<'_>,
    dst: &mut CSiftAggCol,
    mode: u64,
) -> Result<bool, SiftError> {
    let e = if mode == 2 && column_plan(&plan.as_ptr()).is_some_and(|ap| !ap.colrel.is_null()) {
        col_mut_rs(plan, expr, 0)?
    } else {
        expr
    };
    match mode {
        0 => shape::json_type_column(plan, e, dst),
        1 => shape::star_or_unnest_column(plan, e, dst),
        2 => shape::json_read_column(plan, e, false, dst),
        10 => shape::unnest_column(plan, e, dst),
        _ => Ok(false),
    }
}
pub(super) fn expression_column(
    plan: NodeOpt<'_>,
    expr: NodeOpt<'_>,
    dst: &mut CSiftAggCol,
) -> Result<bool, SiftError> {
    if expr.is_none() {
        return Ok(false);
    }
    let typid = expressions::expression_info(expr)?[0] as u32;
    let class = agg_class(typid);
    if class != u32::from(SAGG_C_NONE)
        && let Some(att) = index_expression_column(plan, expr, false)?
    {
        if typid == NUMERICOID || !holds(plan.as_ptr(), att, class)? {
            return Ok(false);
        }
        *dst = CSiftAggCol { attno: att, typid, ..zero_col() };
        return Ok(true);
    }
    if column_plan(&plan.as_ptr()).is_some_and(|ap| ap.is_table) && node_tags(expr.as_ptr()).1 != NK_VAR {
        for pair in node_list(load_generated_cols_rs(plan)?).iter() {
            let pair = node_list(pair);
            if pg_equal(expr, pair.get(0))? && !unmatched_ns(plan, expr)? {
                return column(plan, pair.get(1), ColumnKind::Native(false), dst);
            }
        }
    }
    Ok(false)
}
pub(super) fn read_column(
    plan: NodeOpt<'_>,
    expr: NodeOpt<'_>,
    numeric: bool,
    extended: bool,
    dst: &mut CSiftAggCol,
) -> Result<bool, SiftError> {
    Ok(column(plan, expr, ColumnKind::Native(numeric), dst)?
        || (extended
            && (expression_column(plan, expr, dst)?
                || special_column(plan, expr, dst, 2)?
                || member(plan, expr, dst)?))
        || column(plan, expr, ColumnKind::Datum, dst)?
        || special_column(plan, expr, dst, 1)?)
}
pub(super) fn member(plan: NodeOpt<'_>, expr: NodeOpt<'_>, dst: &mut CSiftAggCol) -> Result<bool, SiftError> {
    let p = plan.as_ptr();
    let is_len_call = expr.is_some()
        && node_tags(expr.as_ptr()).1 == super::leaf::NK_FUNC
        && read::func_id(crate::pg::tagged(expr).and_then(|node| node.cast())) as u32 == consts::F_JSONB_ARRAY_LENGTH;
    let ap = column_plan(&p).ok_or_else(|| SiftError::invariant("missing column plan"))?;
    let jfl = expressions::json_features(ap)?;
    let mut path = ptr::null_mut::<PgNode>();
    let mut len = false;
    if is_len_call && (jfl & 4) != 0 {
        let a0 = p_list_nth(read::func_args(crate::pg::tagged(expr).and_then(|node| node.cast())).cast(), 0);
        let (doc, doc_path) = shape::doc_chain(unsafe { borrow_node(a0) })?;
        path = doc_path;
        if !doc.is_null() && p_list_len(path.cast()) <= 1 {
            let s0 = if !path.is_null() { p_list_nth(path.cast(), 0) } else { ptr::null_mut() };
            if let Some((att, grp)) = shape::doc_unnest_group(plan, unsafe { PgRef::from_raw(doc.cast()) }, unsafe {
                PgRef::from_raw(s0.cast())
            })? && grp >= 0
            {
                *dst = CSiftAggCol { attno: att, typid: INT4OID, jleaf: grp + 1, ..zero_col() };
                len = true;
            }
        }
    }
    let matched = len
        || ((ap.members || (jfl & 2) != 0)
            && if let Some(mm_path) = shape::json_map_member(plan, expr, false, dst)? {
                path = mm_path;
                true
            } else {
                false
            });
    if !matched {
        return Ok(false);
    }
    let (lp, sk) = if !len { shape::json_rel_leaf(plan, dst)? } else { (-1, 0) };
    let plen = p_list_len(path.cast());
    let last_const = plen > 0 && node_tags(p_list_nth(path.cast(), plen - 1).cast()).1 == NK_CONST;
    let unnest = ap.seed().is_some_and(|x| x.unnest);
    if !rules::unnest_member_allowed(
        unnest,
        plan_unnest_keys_rs(p)?,
        len,
        last_const,
        dst.jsonb_cast,
        dst.typid,
        lp,
        sk,
    ) {
        return Ok(false);
    }
    if path.is_null() && !len {
        return Ok(true);
    }
    let head = crate::plan::bridge::pg_ast::pg_list_from([
        expressions::make_integer(dst.attno as u64)?,
        expressions::make_integer((dst.jleaf - 1) as u64)?,
        expressions::make_integer(dst.typid.into())?,
    ])?;
    let mem_node = expressions::concat(head, unsafe { borrow_node(path) })?;
    let jmembers = ap.spec.jmembers.cast::<PgNode>();
    let members = unsafe { PgListRef::<PgNode>::from_raw(jmembers.cast()) };
    for (idx, kn) in members.iter().enumerate() {
        if pg_equal(kn, mem_node)? {
            dst.jmember = (idx + 1) as i32;
            return Ok(true);
        }
    }
    if members.len() >= PL_MAX_JMEMBERS {
        return Ok(false);
    }
    let nj = p_lappend(jmembers, mem_node.as_ptr())?;
    unsafe { (*p.cast::<CAggPlan>()).spec.jmembers = nj.cast() };
    dst.jmember = p_list_len(nj) as i32;
    Ok(true)
}
pub(super) fn gen_raises(aggs: NodeOpt<'_>) -> Result<bool, SiftError> {
    for agg in node_list(aggs).iter() {
        let p = agg.as_ptr();
        let pg_agg = typed::<sys::Aggref>(agg);
        let args = pg_agg.and_then(|v| list_node(v.args()));
        let dargs = pg_agg.and_then(|v| list_node(v.aggdirectargs()));
        let raises = checks::may_raise(args)? != 0
            || checks::may_raise(dargs)? != 0
            || checks::may_raise(opt_abi(pg_agg.and_then(|v| v.aggfilter())))? != 0
            || checks::sort_raises(pg_agg.and_then(|v| list_node(v.aggorder())), args)? != 0
            || checks::sort_raises(pg_agg.and_then(|v| list_node(v.aggdistinct())), args)? != 0
            || (planner_node::<sys::Aggref>(&p).map_or(0, |v| v.aggkind() as u8 as u64) != PG_AGGKIND_NORMAL
                && dargs.is_some())
            || checks::transition_raises(agg)? != 0;
        if raises || read::agg_fnoid(planner_node(&p)) as u32 >= FIRST_NORMAL_OID {
            return Ok(true);
        }
    }
    Ok(false)
}
pub(crate) fn keeps_fact(plan: &CAggPlan, seed: &sift_pg_agg_abi::agg::CSiftAggExt) -> Result<bool, SiftError> {
    let root = opt_abi(plan.inputs().planner);
    let join = unsafe { borrow_node(seed.jexpr) };
    let raises = join.is_some()
        && if root.is_some() { checks::virtual_opt(root, join)? != 0 } else { checks::may_raise(join)? != 0 };
    if seed.series.lo > 0 || !seed.resid.is_null() || !seed.kexpr.is_null() || raises {
        return Ok(false);
    }
    for aggs in [plan.spec.gen_written, plan.spec.genref] {
        if gen_raises(unsafe { borrow_node(aggs) })? {
            return Ok(false);
        }
    }
    let dims = seed.dim[..seed.ndims as usize]
        .iter()
        .zip(&seed.on)
        .map(|(d, on)| (u64::from(d.mode), !on.is_null(), d.first_row, d.probed));
    Ok(rules::piped_dims_keep_fact(dims))
}
fn join_derive_ok(plan: &CAggPlan, expr: NodeOpt<'_>) -> Result<bool, SiftError> {
    let Some(seed) = plan.seed() else { return Ok(true) };
    let inputs = plan.inputs();
    if (seed.ndims > 0 || seed.series.lo > 0) && !keeps_fact(plan, seed)? {
        let raises = if inputs.planner.is_some() {
            checks::planned_raises(opt_abi(inputs.planner), expr)?
        } else {
            checks::may_raise(expr)?
        };
        if raises != 0 {
            return Ok(false);
        }
    }
    if !plan.unmatched_null && unmatched_expr(seed, expr)? {
        return Ok(false);
    }
    let relid = inputs.base.ok_or_else(|| SiftError::invariant("missing projection relation"))?.relid();
    let elem = inputs.element.map_or(0, |r| r.relid());
    let vars = expressions::pull_vars(expr)?;
    let ok = node_list(vars).iter().all(|v| {
        let id = read::var_no(v.as_ptr()) as u32;
        id == relid || (elem != 0 && id == elem)
    });
    super::leaf::p_list_free(vars.as_ptr());
    Ok(ok)
}
pub(super) fn derive(
    ap: &mut CAggPlan,
    mut e: NodeOpt<'_>,
    key: bool,
    postgres: bool,
    dst: &mut CSiftAggCol,
) -> Result<bool, SiftError> {
    let p = ptr::from_mut(ap).cast::<PgNode>();
    let plan = unsafe { borrow_node(p) };
    let mut d = zero_derive();
    if !postgres {
        if ap.pg_derive || !join_derive_ok(ap, e)? {
            return Ok(false);
        }
        let Some(rtype) = run::derive_column(plan, e, &mut d, false, key)? else {
            return Ok(false);
        };
        let scale = if d.kind as u64 == PL_SVD_NUM_EXPR { d.aux as i32 } else { 0 };
        return commit_derive_col(ap, e, &d, rtype, scale, 0, dst);
    }
    if ap.inputs().source_index.is_some_and(|idx| !idx.indexprs().is_empty()) {
        e = col_mut_rs(plan, e, 1)?;
    }
    if !ap.elem_rel.is_null() && ap.seed().is_some_and(|x| x.elem.r#fn as i32 >= PL_SAGG_E_EACH) {
        e = col_mut_rs(plan, e, 3)?;
    }
    if expressions::planner_enabled()? == 0 || !doc_check_rs(plan, e, 1)? {
        let sp = checks::tests_split(plan, e)?;
        let jv = shape::json_vars(plan, sp, true, false)?.as_ptr();
        let ev = checks::elem_reads(plan, unsafe { borrow_node(jv) })?;
        e = col_mut_rs(plan, ev, 2)?;
        if doc_check_rs(plan, e, 0)? {
            return Ok(false);
        }
    } else {
        return Ok(false);
    }
    if !join_derive_ok(ap, e)? {
        return Ok(!ap.unmatched_null
            && checks::placeholder_below(e)? == 0
            && shape::joined_column(plan, e, key, dst)?);
    }
    let below = !pg_equal(e, crate::plan::tail::rows_out::placeholder_above_join(e)?)?;
    let ex = expressions::strip_below_join(e.as_ptr())?.cast::<PgNode>();
    // SAFETY: `ex` is the expression just stripped, live in the planner context.
    let ex = unsafe { borrow_node(ex) };
    let allow = !below && (key || !ap.xseed.is_null());
    let Some(rt) = run::derive_column(plan, ex, &mut d, true, allow)? else {
        return Ok(false);
    };
    let tf = checks::type_support(rt.into())?;
    let native = tf & 1 != 0;
    let dm = !key && !native && tf & 4 != 0;
    if !(native || dm || (key && tf & 10 == 10)) {
        return Ok(false);
    }
    let coll = expressions::expression_info(ex)?[2] as u32;
    commit_derive_col(ap, ex, &d, rt, if dm { PL_SCALE_DATUM } else { 0 }, coll, dst)
}
pub(super) fn refused(plan: NodeOpt<'_>) -> Result<(), SiftError> {
    if expressions::arms_noted()? == 0 {
        return Ok(());
    }
    let p = plan.as_ptr();
    let Some(ap) = column_plan(&p) else { return Ok(()) };
    let wa = unsafe { PgRef::from_raw(ap.why_at) };
    let mut dt = ptr::null_mut::<PgNode>();
    if ap.why == AGG_REFUSE_WHERE && wa.is_some() {
        let inputs = ap.inputs();
        let relid = inputs.base.map_or(0, |r| r.relid());
        let mut unheld = 0;
        super::tree::visit_nodes(wa, None, |node, kind| {
            if kind == super::leaf::NK_QUERY {
                return Ok(WalkCtrl::Skip);
            }
            if kind != NK_VAR {
                return Ok(WalkCtrl::Recurse);
            }
            let v = crate::plan::bridge::pg_ast::var_fields(node);
            if v.varno == relid && v.levelsup == 0 && v.varattno > 0 && host_att(p, v.varattno) == 0 {
                unheld = v.varattno;
                return Ok(WalkCtrl::Stop);
            }
            Ok(WalkCtrl::Skip)
        })?;
        if unheld > 0 {
            dt = run::missing_column(inputs.base_entry().map_or(0, |r| r.relid()), unheld as i16)?
                .as_ptr()
                .cast::<PgNode>()
        } else if expressions::volatile(wa)? != 0 {
            dt = with_cstr("the condition calls a volatile function, which PostgreSQL evaluates for every row", |s| {
                expressions::copy_string(s.as_ptr().cast_mut().cast())
            })?
            .cast();
        }
    }
    if dt.is_null() && wa.is_some() && checks::pgexpr_exec(wa)? == 0 {
        let vn_node = expressions::varnos(wa)?;

        let relids = ap.inputs().base.and_then(|r| set_node(r.relids()));
        if expressions::bitmap_subset(vn_node, relids)? != 0 {
            dt = shape::why_text(plan)?.as_ptr().cast::<PgNode>();
        }
    }
    // SAFETY: `dt` is null or one of the NUL-terminated texts made above.
    shape::refuse_single(plan, unsafe { borrow_node(dt) })?;
    Ok(())
}
pub(super) fn json_vars<'pg>(
    plan: NodeOpt<'pg>,
    mut e: NodeOpt<'pg>,
    values: bool,
    truth: bool,
) -> Result<*mut PgNode, SiftError> {
    let p = plan.as_ptr();
    let ap = column_plan(&p).ok_or_else(|| SiftError::invariant("missing column plan"))?;
    let x = ap.seed();
    let unnest = x.is_some_and(|x| x.unnest);
    let skip = unnest && !plan_unnest_keys_rs(p)?;
    if skip && (truth || !values) {
        return Ok(e.as_ptr());
    }
    if !truth
        && values
        && !ap.elem_rel.is_null()
        && x.is_some_and(|x| x.elem.r#fn as i32 >= PL_SAGG_E_EACH)
        && expressions::expression_info(e)?[0] as u32 == NUMERICOID
    {
        e = col_mut_rs(plan, e, 3)?;
    }
    if skip {
        return Ok(e.as_ptr());
    }
    if !unnest && !ap.colrel.is_null() {
        e = col_mut_rs(plan, e, 0)?
    }
    shape::json_vars(plan, e, values, truth).map(|n| n.as_ptr())
}
pub use crate::plan::cte::cols_api::*;
