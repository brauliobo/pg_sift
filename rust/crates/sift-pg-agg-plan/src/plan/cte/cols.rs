//! Safe Rust implementation of column resolution, derivations, table/index
//! schema setup, and refusal reporting (`plan_rewrites::cols`),
//! replacing `src/host_pg/agg_plan_pl_cols.c`.

#![cfg(feature = "host-pg")]

use super::leaf::{child, node_list};
use crate::pg::NodeOpt;
use crate::pg::borrow_node;
use crate::plan::bridge::pg_ast::{NodePtr, pg_equal};
use crate::plan::consts;
use crate::plan::cte::leaf::{
    FD_AGG_DIRECTARGS, FD_AGG_DISTINCT, FD_AGG_FILTER, FD_AGG_KIND, FD_AGG_ORDER, FD_AP_COLREL, FD_AP_ELEM_REL,
    FD_AP_GEN, FD_AP_GEN_LOADED, FD_AP_INDEX, FD_AP_IS_TABLE, FD_AP_MEMBERS, FD_AP_PG_DERIVE, FD_AP_REL, FD_AP_RELID,
    FD_AP_ROOT, FD_AP_SCH, FD_AP_SPEC, FD_AP_TAB_ATT, FD_AP_UNMATCHED_NULL, FD_AP_WHY, FD_AP_WHY_AT, FD_AP_XSEED,
    FD_COLREL_JSON, FD_EXT_DIM, FD_EXT_ELEM_FN, FD_EXT_JEXPR, FD_EXT_KEXPR, FD_EXT_NDIMS, FD_EXT_ON, FD_EXT_RESID,
    FD_EXT_SERIES_LO, FD_EXT_UNNEST, FD_IDXOPT_KEYS, FD_IDXOPT_NCOLS, FD_IDXOPT_PRS, FD_NTEST_ARG, FD_NTEST_ISROW,
    FD_REL_MAXATT, FD_REL_RELID, FD_REL_RELIDS, FD_SCH_NATTS, FD_SPEC_GEN_WRITTEN, FD_SPEC_GENREF, FD_SPEC_JMEMBERS,
    FD_XDIM_FIRST_ROW, FD_XDIM_MODE, FD_XDIM_PROBED, NK_CONST, NK_FUNC, NK_NULLTEST, NK_OP, NK_VAR, PG_AGGKIND_NORMAL,
    PL_IXPR_VATT, PL_JMEMBER_VATT, PL_JVIRT_VATT, PL_MAX_JMEMBERS, PL_SAGG_E_EACH, PL_SCALE_DATUM, PL_SVD_NUM_EXPR,
    arr_get, arr_set, fd_addr, fd_get, fd_ptr, fd_set, fd_set_ptr, node_tags, p_bms_members, p_lappend, p_list_len,
    p_list_nth, with_cstr,
};
use crate::plan::host::client::read;
use crate::plan::host::cte::expressions;
use crate::plan::host::scope::run;
use crate::plan::host::scope::shape::checks;
use crate::plan::host::{cte, inspect, pg, snapshot};
use crate::plan::join::pg::u64_p;
use core::ffi::c_void;
use core::ptr;
use sift_abi::PgNode;
use sift_pg_base::pg::borrow::PgListRef;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::zero::FromZeros;

use sift_abi::pg::{INT4OID, JSONBOID, NUMERICOID};
use sift_host::SiftError;

use crate::plan::rewrites::planner::add_derive_rs;
use sift_pg_agg_abi::core_expr_str::{CSiftAggCol, CSiftAggDerive};

use crate::plan::cte::tree::{WalkCtrl, make_var, mutate, walk_expr};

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
pub fn store_att(p: *mut PgNode, att: i32) -> i32 {
    let tab_att = fd_ptr(p, FD_AP_TAB_ATT);
    if !tab_att.is_null() && att > 0 { arr_get(tab_att, 2, (att - 1) as u64, true) as i32 } else { att }
}

pub fn host_att(p: *mut PgNode, attno: i16) -> i32 {
    if fd_get(p, FD_AP_IS_TABLE) != 0 {
        let natts = fd_get(fd_addr(p, FD_AP_SCH), FD_SCH_NATTS) as i32;
        return if attno > 0 && i32::from(attno) <= natts { i32::from(attno) } else { 0 };
    }
    let idx = fd_ptr(p, FD_AP_INDEX);
    if idx.is_null() || attno <= 0 {
        return 0;
    }
    let ncols = fd_get(idx, FD_IDXOPT_NCOLS) as usize;
    let keys = fd_ptr(idx, FD_IDXOPT_KEYS);
    for i in 0..ncols {
        if arr_get(keys, 4, i as u64, true) as i32 == i32::from(attno) {
            return (i + 1) as i32;
        }
    }
    0
}

fn unmatched_ns(p: NodeOpt<'_>, e: NodeOpt<'_>) -> Result<bool, SiftError> {
    let x = fd_ptr(p.node(), FD_AP_XSEED);
    if x.is_null() || fd_get(p.node(), FD_AP_UNMATCHED_NULL) != 0 {
        return Ok(false);
    }
    let ndims = fd_get(x, FD_EXT_NDIMS) as usize;
    let dim_base = fd_addr(x, FD_EXT_DIM);
    let dim_sz = (expressions::store_sizes()? >> 16) & 0xffff;
    for d in 0..ndims {
        let mode = fd_get(dim_base.wrapping_byte_add(d * dim_sz as usize), FD_XDIM_MODE);
        if run::native_kind(mode)? != 0 {
            let above = crate::plan::tail::rows_out::placeholder_above_join(e)?;
            return Ok(checks::nonstrict(above)? != 0);
        }
    }
    Ok(false)
}

fn index_expression_column(plan: NodeOpt<'_>, expr: NodeOpt<'_>, json_only: bool) -> Result<Option<i32>, SiftError> {
    let Some(index) = child(plan, FD_AP_INDEX) else { return Ok(None) };
    let expressions = node_list(child(Some(index), FD_IDXOPT_PRS));
    if expressions.is_empty() {
        return Ok(None);
    }
    let keys = fd_ptr(index.as_ptr(), FD_IDXOPT_KEYS);
    let mut entries = expressions.iter();
    for i in 0..fd_get(index.as_ptr(), FD_IDXOPT_NCOLS) {
        if arr_get(keys, 4, i, true) != 0 {
            continue;
        }
        let Some(key) = entries.next() else {
            return Err(SiftError::invalid("missing index expression"));
        };
        if !pg_equal(expr, key)? {
            continue;
        }
        if json_only {
            let json = fd_ptr(fd_ptr(plan.node(), FD_AP_COLREL), FD_COLREL_JSON);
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
    if mode == 0 && child(p, FD_AP_INDEX).is_none_or(|index| child(Some(index), FD_IDXOPT_PRS).is_none()) {
        return Ok(node);
    }
    if mode == 3 {
        return Ok(unsafe {
            borrow_node(crate::pg::node_ptr(cte::columns(&[6, u64_p(p.node()), u64_p(node.node()), 0, 0, 0, 0, 0])?[0]))
        });
    }
    mutate(node, None, |current| {
        let n = current.node();
        let (_, k, _) = node_tags(n);
        if mode == 0 {
            if k == NK_VAR {
                return Ok(Some(current));
            }
            if let Some(att) = index_expression_column(p, current, true)? {
                let relid = fd_get(fd_ptr(p.node(), FD_AP_REL), FD_REL_RELID) as u32;
                return Ok(Some(make_var(relid, (PL_IXPR_VATT + att) as i16, JSONBOID, -1, 0, 0)?));
            }
        } else if mode == 1 {
            if k == NK_FUNC || k == NK_OP {
                let mut col = zero_col();
                if expression_column(p, current, &mut col)? {
                    let relid = fd_get(fd_ptr(p.node(), FD_AP_REL), FD_REL_RELID) as u32;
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
        } else if mode == 2 && k == NK_NULLTEST && fd_get(n, FD_NTEST_ISROW) == 0 {
            let pr =
                crate::pg::node_ptr(cte::columns(&[4, u64_p(p.node()), 0, fd_get(n, FD_NTEST_ARG), 9, 0, 0, 0])?[0]);
            if !pr.is_null() {
                let nt = expressions::copy_node(current)?;
                fd_set_ptr(nt.node(), FD_NTEST_ARG, pr);
                return Ok(Some(nt));
            }
        }
        Ok(None)
    })
}

fn doc_check_rs(p: NodeOpt<'_>, node: NodeOpt<'_>, mode: i32) -> Result<bool, SiftError> {
    let relid = fd_get(fd_ptr(p.node(), FD_AP_REL), FD_REL_RELID) as u32;
    let is_tab = fd_get(p.node(), FD_AP_IS_TABLE) != 0;
    let jflags = expressions::json_features(p.node())?;
    walk_expr(node.node(), false, &mut |n| {
        if mode == 0 {
            let dc = cte::columns(&[4, u64_p(p.node()), 0, u64_p(n), 8, 0, 0, 0])?;
            let doc = crate::pg::node_ptr(dc[0]);
            let path = crate::pg::node_ptr(dc[1]);
            if doc.is_null() || read::var_no(doc) as u32 != relid || read::var_levelsup(doc) != 0 {
                return Ok(WalkCtrl::Recurse);
            }
            let vatt = read::var_attno(doc) as i32;
            if vatt >= PL_JMEMBER_VATT || (jflags & 16) == 0 || is_tab {
                return Ok(WalkCtrl::Skip);
            }
            let col = vatt - PL_IXPR_VATT;
            let idx = fd_ptr(p.node(), FD_AP_INDEX);
            let ncols = if !idx.is_null() { fd_get(idx, FD_IDXOPT_NCOLS) as i32 } else { 0 };
            let da = if !is_tab && col > 0 && col <= ncols { col } else { host_att(p.node(), vatt as i16) };
            let decl =
                !path.is_null() && run::path_declared(p.node(), store_att(p.node(), da) as i64 as u64, path)? != 0;
            return Ok(if !decl { WalkCtrl::Stop } else { WalkCtrl::Skip });
        }
        if node_tags(n).1 == NK_FUNC {
            let args = read::func_args(n).cast::<PgNode>();
            if p_list_len(args) == 1
                && checks::number_cast(read::func_id(n))? != 0
                && cte::columns(&[4, u64_p(p.node()), 0, u64_p(p_list_nth(args, 0)), 8, 0, 0, 0])?[0] != 0
            {
                return Ok(WalkCtrl::Stop);
            }
        }
        Ok(WalkCtrl::Recurse)
    })
}

pub fn plan_unnest_keys_rs(p: *mut PgNode) -> Result<bool, SiftError> {
    let x = fd_ptr(p, FD_AP_XSEED);
    Ok(!x.is_null() && fd_get(x, FD_EXT_UNNEST) != 0 && (expressions::json_features(p)? & 1) != 0)
}

pub fn load_generated_cols_rs<'pg>(p: NodeOpt<'pg>) -> Result<NodeOpt<'pg>, SiftError> {
    if fd_get(p.node(), FD_AP_GEN_LOADED) != 0 {
        return Ok(crate::plan::cte::leaf::child(p, FD_AP_GEN));
    }
    let relid = fd_get(p.node(), FD_AP_RELID);
    let rel = expressions::table_open(relid, sift_pg_base::pg::LockMode::NO_LOCK)?;
    let res = (|| -> Result<NodeOpt<'_>, SiftError> {
        let natts = inspect::relation_info(rel.cast_const()).natts as usize;
        let mp = expressions::attrmap(natts as u64)?;
        let attnums = run::attr_numbers(unsafe { PgRef::from_raw(mp) })?;
        let tab_att = fd_ptr(p.node(), FD_AP_TAB_ATT);
        for i in 1..=natts {
            arr_set(attnums, 2, (i - 1) as u64, if !tab_att.is_null() { 0 } else { i as u64 })?;
        }
        let prel = fd_ptr(p.node(), FD_AP_REL);
        if !tab_att.is_null() {
            let max_attr = fd_get(prel, FD_REL_MAXATT) as usize;
            for i in 1..=max_attr {
                let ta = arr_get(tab_att, 2, (i - 1) as u64, true) as i32;
                if ta > 0 {
                    arr_set(attnums, 2, (ta - 1) as u64, i as u64)?;
                }
            }
        }
        let mut gen_list = child(p, FD_AP_GEN);
        let rti = fd_get(prel, FD_REL_RELID) as u32;
        for i in 1..=natts {
            let mapped_att = arr_get(attnums, 2, (i - 1) as u64, true) as i16;
            if mapped_att == 0 {
                continue;
            }
            let ai = inspect::relation_attr(rel.cast_const(), i as i64);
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
        fd_set_ptr(p.node(), FD_AP_GEN, gen_list.node());
        fd_set(p.node(), FD_AP_GEN_LOADED, 1);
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
        checks::planned_raises(crate::pg::opt_abi(Some(root)), expr)?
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
    Ok(physical > 0 && run::leaf_holds(p, physical as u64, class.into())? != 0)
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
    let (p, e) = (plan.node(), expr.node());
    if expr.is_none()
        || node_tags(e).1 != NK_VAR
        || read::var_levelsup(e) != 0
        || read::var_no(e) as u32 != fd_get(fd_ptr(p, FD_AP_REL), FD_REL_RELID) as u32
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
                    cte::columns(&[3, u64_p(p), u64_p(ptr::from_mut(dst)), vatt as u64, 0, 0, 0, 0])?;
                    return Ok(true);
                } else if vatt >= PL_JVIRT_VATT {
                    return special_column(plan, expr, dst, 0);
                } else {
                    att = host_att(p, vatt as i16);
                }
                if !holds(p, att, agg_class(ty))? {
                    return Ok(false);
                }
                (ty, if ty == NUMERICOID { expressions::column_scale(p, att as u64)? as i32 } else { 0 })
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
    let e = if mode == 2 && child(plan, FD_AP_COLREL).is_some() { col_mut_rs(plan, expr, 0)? } else { expr };
    Ok(cte::columns(&[4, u64_p(plan.node()), u64_p(ptr::from_mut(dst)), u64_p(e.node()), mode, 0, 0, 0])?[0] != 0)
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
        if typid == NUMERICOID || !holds(plan.node(), att, class)? {
            return Ok(false);
        }
        *dst = CSiftAggCol { attno: att, typid, ..zero_col() };
        return Ok(true);
    }
    if fd_get(plan.node(), FD_AP_IS_TABLE) != 0 && node_tags(expr.node()).1 != NK_VAR {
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
    let p = plan.node();
    let b = u64_p(expr.node());
    let co_u = u64_p(ptr::from_mut(dst));
    let is_len_call = expr.is_some()
        && node_tags(expr.node()).1 == super::leaf::NK_FUNC
        && read::func_id(expr.node()) as u32 == consts::F_JSONB_ARRAY_LENGTH;
    let jfl = expressions::json_features(p)?;
    let mut path = ptr::null_mut::<PgNode>();
    let mut len = false;
    if is_len_call && (jfl & 4) != 0 {
        let a0 = p_list_nth(read::func_args(expr.node()).cast(), 0).cast::<c_void>();
        let dc = cte::columns(&[4, u64_p(p), 0, u64_p(a0), 8, 0, 0, 0])?;
        let doc = dc[0];
        path = crate::pg::node_ptr(dc[1]).cast();
        if doc != 0 && p_list_len(path.cast()) <= 1 {
            let s0 = if !path.is_null() { p_list_nth(path.cast(), 0).cast::<c_void>() } else { ptr::null_mut() };
            let dg = cte::columns(&[4, u64_p(p), 0, doc, 5, u64_p(s0), 0, 0])?;
            let grp = dg[2] as i64 as i32;
            if dg[0] != 0 && grp >= 0 {
                *dst = CSiftAggCol { attno: dg[1] as i32, typid: INT4OID, jleaf: grp + 1, ..zero_col() };
                len = true;
            }
        }
    }
    let matched = len
        || ((fd_get(p, FD_AP_MEMBERS) != 0 || (jfl & 2) != 0) && {
            let mm = cte::columns(&[4, u64_p(p), co_u, b, 4, 0, 0, 0])?;
            path = crate::pg::node_ptr(mm[1]).cast();
            mm[0] != 0
        });
    if !matched {
        return Ok(false);
    }
    let (lp, sk) = if !len {
        let li = cte::columns(&[4, u64_p(p), co_u, 0, 6, 0, 0, 0])?;
        (li[0] as u32, li[1])
    } else {
        ((-1i32) as u32, 0u64)
    };
    let plen = p_list_len(path.cast());
    let last_const = plen > 0 && node_tags(p_list_nth(path.cast(), plen - 1).cast()).1 == NK_CONST;
    let x = child(plan, FD_AP_XSEED);
    let unnest = x.is_some() && fd_get(x.node(), FD_EXT_UNNEST) != 0;
    if !rules::unnest_member_allowed(
        unnest,
        plan_unnest_keys_rs(p)?,
        len,
        last_const,
        dst.jsonb_cast,
        dst.typid,
        lp as i32,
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
    let spec = fd_addr(p, FD_AP_SPEC);
    let jmembers = fd_ptr(spec, FD_SPEC_JMEMBERS);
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
    let nj = p_lappend(jmembers, mem_node.node())?;
    fd_set_ptr(spec, FD_SPEC_JMEMBERS, nj);
    dst.jmember = p_list_len(nj) as i32;
    Ok(true)
}
pub(super) fn gen_raises(aggs: NodeOpt<'_>) -> Result<bool, SiftError> {
    for agg in node_list(aggs).iter() {
        let p = agg.node();
        let args = child(agg, sift_plan_ir::field_ids::FD_AGGREF_ARGS);
        let dargs = child(agg, FD_AGG_DIRECTARGS);
        let raises = checks::may_raise(args)? != 0
            || checks::may_raise(dargs)? != 0
            || checks::may_raise(child(agg, FD_AGG_FILTER))? != 0
            || checks::sort_raises(child(agg, FD_AGG_ORDER), args)? != 0
            || checks::sort_raises(child(agg, FD_AGG_DISTINCT), args)? != 0
            || (fd_get(p, FD_AGG_KIND) != PG_AGGKIND_NORMAL && dargs.is_some())
            || checks::transition_raises(agg)? != 0;
        if raises || read::agg_fnoid(p) as u32 >= FIRST_NORMAL_OID {
            return Ok(true);
        }
    }
    Ok(false)
}
pub(super) fn keeps_fact(owner: NodeOpt<'_>) -> Result<bool, SiftError> {
    let p = owner.node();
    let x = fd_ptr(p, FD_AP_XSEED);
    let je = child(child(owner, FD_AP_XSEED), FD_EXT_JEXPR);
    let rt = child(owner, FD_AP_ROOT);
    let jr = je.is_some() && if rt.is_some() { checks::virtual_opt(rt, je)? != 0 } else { checks::may_raise(je)? != 0 };
    let ok = (fd_get(x, FD_EXT_SERIES_LO) as i32) <= 0
        && fd_get(x, FD_EXT_RESID) == 0
        && fd_get(x, FD_EXT_KEXPR) == 0
        && !jr;
    if !ok {
        return Ok(false);
    }
    let spec = fd_addr(p, FD_AP_SPEC);
    for field in [FD_SPEC_GEN_WRITTEN, FD_SPEC_GENREF] {
        if gen_raises(unsafe { borrow_node(fd_ptr(spec, field)) })? {
            return Ok(false);
        }
    }
    let count = fd_get(x, FD_EXT_NDIMS);
    let mut dims = Vec::with_capacity(count as usize);
    for b in 0..count {
        let dim_sz = (expressions::store_sizes()? >> 16) & 0xffff;
        let dptr = fd_addr(x, FD_EXT_DIM).wrapping_byte_add((b * dim_sz) as usize);
        let on_val = arr_get(fd_addr(x, FD_EXT_ON), 8, b, false);
        dims.push((
            fd_get(dptr, FD_XDIM_MODE),
            on_val != 0,
            fd_get(dptr, FD_XDIM_FIRST_ROW) != 0,
            fd_get(dptr, FD_XDIM_PROBED) != 0,
        ));
    }
    Ok(rules::piped_dims_keep_fact(&dims))
}
fn join_derive_ok(plan: NodeOpt<'_>, expr: NodeOpt<'_>) -> Result<bool, SiftError> {
    let Some(seed) = child(plan, FD_AP_XSEED) else { return Ok(true) };
    if expressions::ext_piped(seed.as_ptr())? != 0 && !keeps_fact(plan)? {
        let raises = if let Some(root) = child(plan, FD_AP_ROOT) {
            checks::planned_raises(Some(root), expr)?
        } else {
            checks::may_raise(expr)?
        };
        if raises != 0 {
            return Ok(false);
        }
    }
    if unmatched_ns(plan, expr)? {
        return Ok(false);
    }
    let relid = fd_get(fd_ptr(plan.node(), FD_AP_REL), FD_REL_RELID) as u32;
    let elem = child(plan, FD_AP_ELEM_REL).map_or(0, |r| fd_get(r.as_ptr(), FD_REL_RELID) as u32);
    let vars = expressions::pull_vars(expr)?;
    let ok = node_list(vars).iter().all(|v| {
        let id = read::var_no(v.node()) as u32;
        id == relid || (elem != 0 && id == elem)
    });
    super::leaf::p_list_free(vars.node());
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
    let dp = ptr::from_mut(&mut d);
    if !postgres {
        if fd_get(p, FD_AP_PG_DERIVE) != 0 || !join_derive_ok(plan, e)? {
            return Ok(false);
        }
        let r = cte::columns(&[5, u64_p(p), u64_p(dp), u64_p(e.node()), 0, u64::from(key), 0, 0])?;
        if r[0] == 0 {
            return Ok(false);
        }
        let scale = if d.kind as u64 == PL_SVD_NUM_EXPR { d.aux as i32 } else { 0 };
        return commit_derive_col(ap, e, &d, r[1] as u32, scale, 0, dst);
    }
    let idx = fd_ptr(p, FD_AP_INDEX);
    if !idx.is_null() && !fd_ptr(idx, FD_IDXOPT_PRS).is_null() {
        e = col_mut_rs(plan, e, 1)?;
    }
    let x = fd_ptr(p, FD_AP_XSEED);
    if !fd_ptr(p, FD_AP_ELEM_REL).is_null() && !x.is_null() && (fd_get(x, FD_EXT_ELEM_FN) as i32) >= PL_SAGG_E_EACH {
        e = col_mut_rs(plan, e, 3)?;
    }
    if expressions::planner_enabled()? == 0 || !doc_check_rs(plan, e, 1)? {
        let sp = checks::tests_split(plan, e)?;
        let jv = crate::pg::node_ptr(cte::columns(&[4, u64_p(p), 0, u64_p(sp.node()), 7, 1, 0, 0])?[0]);
        let ev = checks::elem_reads(plan, unsafe { borrow_node(jv) })?;
        e = col_mut_rs(plan, ev, 2)?;
        if doc_check_rs(plan, e, 0)? {
            return Ok(false);
        }
    } else {
        return Ok(false);
    }
    if !join_derive_ok(plan, e)? {
        return Ok(fd_get(p, FD_AP_UNMATCHED_NULL) == 0
            && checks::placeholder_below(e)? == 0
            && cte::columns(&[4, u64_p(p), u64_p(ptr::from_mut(dst)), u64_p(e.node()), 3, u64::from(key), 0, 0])?[0]
                != 0);
    }
    let below = !pg_equal(e, crate::plan::tail::rows_out::placeholder_above_join(e)?)?;
    let ex = expressions::strip_below_join(e.node())?.cast::<PgNode>();
    let allow = !below && (key || !fd_ptr(p, FD_AP_XSEED).is_null());
    let r = cte::columns(&[5, u64_p(p), u64_p(dp), u64_p(ex), 1, u64::from(allow), 0, 0])?;
    if r[0] == 0 {
        return Ok(false);
    }
    let rt = r[1] as u32;
    let tf = checks::type_support(rt.into())?;
    let native = tf & 1 != 0;
    let dm = !key && !native && tf & 4 != 0;
    if !(native || dm || (key && tf & 10 == 10)) {
        return Ok(false);
    }
    let ex = unsafe { borrow_node(ex) };
    let coll = expressions::expression_info(ex)?[2] as u32;
    commit_derive_col(ap, ex, &d, rt, if dm { PL_SCALE_DATUM } else { 0 }, coll, dst)
}
pub(super) fn refused(plan: NodeOpt<'_>) -> Result<(), SiftError> {
    if expressions::arms_noted()? == 0 {
        return Ok(());
    }
    let p = plan.node();
    let wa = child(plan, FD_AP_WHY_AT);
    let mut dt = 0;
    if fd_get(p, FD_AP_WHY) == u64::from(AGG_REFUSE_WHERE) && wa.is_some() {
        // SAFETY: the refusal belongs to the current aggregate plan.
        let Some(ap) = (unsafe { p.cast::<CAggPlan>().as_ref() }) else { return Ok(()) };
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
            dt = u64_p(run::missing_column(inputs.base_entry().map_or(0, |r| r.relid()), unheld as i16)?)
        } else if expressions::volatile(wa)? != 0 {
            dt = u64_p(with_cstr(
                "the condition calls a volatile function, which PostgreSQL evaluates for every row",
                |s| expressions::copy_string(s.as_ptr().cast_mut().cast()),
            )?);
        }
    }
    if dt == 0 && wa.is_some() && checks::pgexpr_exec(wa)? == 0 {
        let vn_node = expressions::varnos(wa)?;

        let relids = child(child(plan, FD_AP_REL), FD_REL_RELIDS);
        if expressions::bitmap_subset(vn_node, relids)? != 0 {
            dt = cte::columns(&[7, u64_p(p), 1, 0, 0, 0, 0, 0])?[0];
        }
    }
    cte::columns(&[7, u64_p(p), 2, dt, 0, 0, 0, 0])?;
    Ok(())
}
pub(super) fn json_vars<'pg>(
    plan: NodeOpt<'pg>,
    mut e: NodeOpt<'pg>,
    values: bool,
    truth: bool,
) -> Result<u64, SiftError> {
    let p = plan.node();
    let x = fd_ptr(p, FD_AP_XSEED);
    let unnest = !x.is_null() && fd_get(x, FD_EXT_UNNEST) != 0;
    let skip = unnest && !plan_unnest_keys_rs(p)?;
    if skip && (truth || !values) {
        return Ok(u64_p(e.node()));
    }
    if !truth
        && values
        && !fd_ptr(p, FD_AP_ELEM_REL).is_null()
        && !x.is_null()
        && fd_get(x, FD_EXT_ELEM_FN) as i32 >= PL_SAGG_E_EACH
        && expressions::expression_info(e)?[0] as u32 == NUMERICOID
    {
        e = col_mut_rs(plan, e, 3)?;
    }
    if skip {
        return Ok(u64_p(e.node()));
    }
    if !unnest && !fd_ptr(p, FD_AP_COLREL).is_null() {
        e = col_mut_rs(plan, e, 0)?
    }
    Ok(cte::columns(&[4, u64_p(p), 0, u64_p(e.node()), 7, values.into(), truth.into(), 0])?[0])
}
pub use crate::plan::cte::cols_api::*;
