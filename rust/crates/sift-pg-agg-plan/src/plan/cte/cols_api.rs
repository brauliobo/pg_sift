#![cfg(feature = "host-pg")]
use crate::pg::NodeOpt;
use crate::pg::borrow_node;
use crate::plan::abi::rewrite::CAggPlan;
use crate::plan::host::pg as host_pg;

use crate::plan::cte::cols::{col_mut_rs, host_att, store_att, zero_col};
use crate::plan::cte::leaf::{
    FD_AP_COLREL, FD_AP_ELEM_REL, FD_AP_INDEX, FD_AP_IS_TABLE, FD_AP_OPS, FD_AP_PAIR_DOC, FD_AP_REL, FD_AP_SCH,
    FD_AP_TAB_ATT, FD_AP_XSEED, FD_COLREL_FIRST, FD_COLREL_JSON, FD_COLREL_NLEAVES, FD_COLREL_SCHEMA, FD_COLREL_STALE,
    FD_EXT_ELEM_ATTNO, FD_EXT_ELEM_KEY, FD_EXT_ELEM_LEFT, FD_EXT_ELEM_SEMI, FD_EXT_UNNEST, FD_IDXOPT_KEYS,
    FD_IDXOPT_OPFAM, FD_REL_MAXATT, FD_REL_NOTNULL, FD_REL_RELID, FD_SCH_ATT_FIRST, FD_SCH_ATT_NLEAVES,
    FD_SCH_ATT_OPFAM, FD_SCH_ATTS, FD_SCH_LEAVES, FD_SCH_NATTS, NK_VAR, PL_MAX_TUPLE_ATTR, arr_get, arr_set, fd_addr,
    fd_get, fd_ptr, fd_set, fd_set_ptr, node_tags, p_bms_add,
};
use crate::plan::host::client::read;
use crate::plan::host::cte::expressions;
use crate::plan::host::pg;
use crate::plan::host::scope::run;
use crate::plan::host::scope::shape;
use crate::plan::host::scope::shape::checks;
use crate::plan::join::pg::u64_p;
use crate::plan::rewrites::planner::remap_parent_schema_rs;
use core::ptr;
use sift_abi::PgNode;
use sift_abi::pg::{
    BOOLOID, DATEOID, FLOAT4OID, FLOAT8OID, INT2OID, INT4OID, INT8OID, JSONBOID, NUMERICOID, TEXTOID, TIMESTAMPOID,
    TIMESTAMPTZOID,
};
use sift_host::SiftError;
use sift_pg_agg_abi::core_expr_str::CSiftAggCol;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_sys::pg::Node;

use super::cols::{self, ColumnKind};
fn fast_plain_var_col(p: NodeOpt<'_>, e: NodeOpt<'_>, dst: &mut CSiftAggCol) -> Result<bool, SiftError> {
    if e.is_none() || node_tags(e.as_ptr()).1 != NK_VAR || fd_ptr(p.as_ptr(), FD_AP_OPS).is_null() {
        return Ok(false);
    }
    let relid = fd_get(fd_ptr(p.as_ptr(), FD_AP_REL), FD_REL_RELID) as u32;
    let attno = read::var_attno(e.as_ptr()) as i16;
    if read::var_no(e.as_ptr()) as u32 != relid
        || read::var_levelsup(e.as_ptr()) != 0
        || attno <= 0
        || attno > PL_MAX_TUPLE_ATTR
    {
        return Ok(false);
    }
    let typid = read::var_type(e.as_ptr()) as u32;
    if !matches!(
        typid,
        INT2OID
            | INT4OID
            | INT8OID
            | FLOAT4OID
            | FLOAT8OID
            | BOOLOID
            | DATEOID
            | TIMESTAMPOID
            | TIMESTAMPTZOID
            | TEXTOID
    ) {
        return Ok(false);
    }
    let att = host_att(p.as_ptr(), attno);
    let cls = checks::type_class(u64::from(typid))?;
    let satt = if att > 0 { store_att(p.as_ptr(), att) } else { 0 };
    if att <= 0 || satt <= 0 || run::leaf_holds(p.as_ptr(), satt as u64, cls)? == 0 {
        return Ok(false);
    }
    *dst = CSiftAggCol { attno: att, typid, scale: 0, ..zero_col() };
    Ok(true)
}
fn run_col_or_var(
    p: *mut PgNode,
    e: *mut PgNode,
    co: &mut CSiftAggCol,
    f: impl FnOnce(NodeOpt<'_>, NodeOpt<'_>, &mut CSiftAggCol) -> Result<bool, SiftError>,
) -> Result<bool, SiftError> {
    let (p, e) = unsafe { (borrow_node(p), borrow_node(e)) };
    Ok(fast_plain_var_col(p, e, co)? || f(p, e, co)?)
}
pub fn plan_column_rs(p: *mut PgNode, e: *mut PgNode, num_ok: bool, co: &mut CSiftAggCol) -> Result<bool, SiftError> {
    run_col_or_var(p, e, co, |p, e, co| cols::column(p, e, ColumnKind::Native(num_ok), co))
}
pub fn plan_read_column_rs(
    p: *mut PgNode,
    e: *mut PgNode,
    num_ok: bool,
    co: &mut CSiftAggCol,
) -> Result<bool, SiftError> {
    run_col_or_var(p, e, co, |p, e, co| cols::read_column(p, e, num_ok, false, co))
}
pub fn read_of_rs(p: *mut PgNode, e: *mut PgNode, num_ok: bool, co: &mut CSiftAggCol) -> Result<bool, SiftError> {
    run_col_or_var(p, e, co, |p, e, co| cols::read_column(p, e, num_ok, true, co))
}
pub fn member_vatt_rs(plan: NodeOpt<'_>, expr: NodeOpt<'_>) -> Result<(i32, u32), SiftError> {
    let flag = shape::unnest_test_vatt(plan, expr)?;
    if flag != 0 {
        return Ok((flag, BOOLOID));
    }
    let mut col = zero_col();
    if !cols::member(plan, expr, &mut col)? {
        return Ok((0, 0));
    }
    Ok((crate::plan::host::inlines::sift_agg_col_input_attno(ptr::from_ref(&col).cast()) as i32, col.typid))
}
pub fn plan_json_vars_or_test_rs(p: *mut PgNode, e: u64, values: bool, is_test: bool) -> Result<u64, SiftError> {
    let (plan, expr) = unsafe { (borrow_node(p), borrow_node(crate::pg::node_ptr(e))) };
    Ok(u64_p(json_expression(plan, expr, values, is_test)?.as_ptr()))
}
pub(crate) fn json_expression<'a>(
    plan: NodeOpt<'_>,
    expr: NodeOpt<'a>,
    values: bool,
    is_test: bool,
) -> Result<NodeOpt<'a>, SiftError> {
    if expr.is_none() || checks::has_jsonb(u64_p(expr.as_ptr()))? == 0 {
        return expressions::copy_node(expr);
    }
    // SAFETY: the rewritten expression lives in the input expression's planner context.
    unsafe { Ok(borrow_node(cols::json_vars(plan, expr, values, is_test)?)) }
}
pub fn doc_nulls_as_presence_rs(p: *mut PgNode, e: u64) -> Result<u64, SiftError> {
    let (plan, expr) = unsafe { (borrow_node(p), borrow_node(crate::pg::node_ptr(e))) };
    let result = if expr.is_none() || checks::has_jsonb(e)? == 0 {
        expressions::copy_node(expr)?
    } else {
        col_mut_rs(plan, expr, 2)?
    };
    Ok(u64_p(result.as_ptr()))
}
pub fn plan_rows_notnull_rs(p: *mut PgNode) -> Result<*mut PgNode, SiftError> {
    let x = fd_ptr(p, FD_AP_XSEED);
    let att = if !fd_ptr(p, FD_AP_ELEM_REL).is_null()
        && !x.is_null()
        && fd_get(x, FD_EXT_UNNEST) != 0
        && fd_get(p, FD_AP_IS_TABLE) == 0
        && fd_get(x, FD_EXT_ELEM_LEFT) == 0
        && fd_get(x, FD_EXT_ELEM_SEMI) == 0
        && fd_get(x, FD_EXT_ELEM_KEY) != 0
    {
        let eatt = fd_get(x, FD_EXT_ELEM_ATTNO) as usize;
        let keys = fd_ptr(fd_ptr(p, FD_AP_INDEX), FD_IDXOPT_KEYS);
        arr_get(keys, 4, eatt.saturating_sub(1) as u64, true) as i32
    } else {
        0
    };
    let pair_doc = fd_get(p, FD_AP_PAIR_DOC) as i32;
    let mut nn = fd_ptr(fd_ptr(p, FD_AP_REL), FD_REL_NOTNULL).cast::<PgNode>();
    if att > 0 || pair_doc > 0 {
        nn = expressions::bitmap_copy(unsafe { borrow_node(nn) })?.as_ptr();
    }
    if att > 0 {
        nn = p_bms_add(nn, att)?;
    }
    if pair_doc > 0 {
        nn = p_bms_add(nn, pair_doc)?;
    }
    Ok(nn)
}
pub fn plan_opfamily_rs(p: *mut PgNode, att: i32) -> u32 {
    if fd_get(p, FD_AP_IS_TABLE) != 0 {
        let of = fd_ptr(fd_addr(p, FD_AP_SCH), FD_SCH_ATT_OPFAM);
        arr_get(of, 4, att as u64, false) as u32
    } else {
        let of = fd_ptr(fd_ptr(p, FD_AP_INDEX), FD_IDXOPT_OPFAM);
        arr_get(of, 4, (att - 1) as u64, false) as u32
    }
}
pub fn plan_table_rs(p: *mut PgNode, relid: u32) -> Result<bool, SiftError> {
    let ops = checks::store_ops(u64::from(relid), 1)?;
    fd_set_ptr(p, FD_AP_OPS, ops);
    let is_tab = !ops.is_null() && run::load_schema(p, u64::from(relid), 1)? != 0;
    fd_set(p, FD_AP_IS_TABLE, u64::from(is_tab));
    let sch = fd_addr(p, FD_AP_SCH);
    let tab_att = fd_ptr(p, FD_AP_TAB_ATT);
    if is_tab && !tab_att.is_null() {
        let own_natts = fd_get(sch, FD_SCH_NATTS) as i32;
        let own_atts = fd_ptr(sch, FD_SCH_ATTS);
        let own_first = fd_ptr(sch, FD_SCH_ATT_FIRST);
        let own_nleaves = fd_ptr(sch, FD_SCH_ATT_NLEAVES);
        let own_opfam = fd_ptr(sch, FD_SCH_ATT_OPFAM);
        let na = fd_get(fd_ptr(p, FD_AP_REL), FD_REL_MAXATT) as i32;
        let att_sz = expressions::store_sizes()? & 0xffff;
        let as_ptr = if own_atts.is_null() {
            ptr::null_mut()
        } else {
            expressions::alloc_zero((na.max(1) as u64) * att_sz)?.cast::<PgNode>()
        };
        let n = na.max(0) as usize;
        let slots = own_natts.max(0) as usize + 1;
        // The table map has one entry per parent column. Schema arrays also include slot zero.
        let (map, first, leaves, families) = unsafe {
            (
                crate::guard::opt_slice(tab_att.cast(), n),
                crate::guard::opt_slice(own_first.cast(), slots),
                crate::guard::opt_slice(own_nleaves.cast(), slots),
                crate::guard::opt_slice(own_opfam.cast(), slots),
            )
        };
        sift_pg_base::pg::mcxt::with_current(|memory| {
            let (pf, pnl, pof) = remap_parent_schema_rs(memory, map, first, leaves, families)?;
            fd_set_ptr(sch, FD_SCH_ATT_FIRST, pf.as_mut_ptr());
            fd_set_ptr(sch, FD_SCH_ATT_NLEAVES, pnl.as_mut_ptr());
            fd_set_ptr(sch, FD_SCH_ATT_OPFAM, pof.as_mut_ptr());
            Ok::<_, sift_host::SiftError>(())
        })?;
        if !as_ptr.is_null() {
            for (i, &ta) in map.iter().enumerate() {
                if ta > 0 {
                    host_pg::cte_copy_att(as_ptr, i as i64, own_atts.cast(), i64::from(ta - 1))?;
                }
            }
        }
        fd_set(sch, FD_SCH_NATTS, na as i64 as u64);
        fd_set_ptr(sch, FD_SCH_ATTS, as_ptr);
    } else if is_tab && fd_get(sch, FD_SCH_LEAVES) != 0 && (expressions::json_features(p)? & 32) != 0 {
        let natts = fd_get(sch, FD_SCH_NATTS) as usize;
        let js = expressions::alloc_zero((natts + 1) as u64)?;
        for a in 1..=natts {
            let ty = pg::attribute_type(u64::from(relid), a as i64)? as u32;
            arr_set(js, 1, a as u64, u64::from(ty == JSONBOID))?;
        }
        run::set_plan_leaves(
            p,
            fd_ptr(sch, FD_SCH_LEAVES),
            fd_ptr(sch, FD_SCH_ATT_FIRST),
            fd_ptr(sch, FD_SCH_ATT_NLEAVES),
            js,
        );
    }
    host_pg::cte_test_inval(relid, ptr::null_mut())?;
    Ok(is_tab)
}
pub fn plan_index_rs(p: *mut PgNode, irel: *mut PgNode) -> Result<(), SiftError> {
    let colrel = expressions::index_relation(irel)?;
    fd_set_ptr(p, FD_AP_COLREL, colrel);
    if !colrel.is_null() {
        run::set_plan_leaves(
            p,
            fd_ptr(colrel, FD_COLREL_SCHEMA),
            fd_ptr(colrel, FD_COLREL_FIRST),
            fd_ptr(colrel, FD_COLREL_NLEAVES),
            fd_ptr(colrel, FD_COLREL_JSON),
        );
    }
    let irid = expressions::relation_oid(irel)?;
    let ops = if !colrel.is_null() && fd_get(colrel, FD_COLREL_STALE) != 0 {
        ptr::null_mut::<PgNode>()
    } else {
        checks::store_ops(irid, 0)?.cast()
    };
    fd_set_ptr(p, FD_AP_OPS, ops);
    if !ops.is_null() && run::load_schema(p, irid, 0)? == 0 {
        fd_set_ptr(p, FD_AP_OPS, ptr::null_mut::<PgNode>());
    }
    host_pg::cte_test_inval(0, irel)?;
    Ok(())
}
pub(crate) fn read_numeric_path_rs(
    ap: &mut CAggPlan,
    expr: Option<PgRef<'_, Node>>,
    co: &mut CSiftAggCol,
) -> Result<bool, SiftError> {
    if !ap.numeric_paths || expressions::json_features(ptr::from_mut(ap).cast())? & 8 == 0 {
        return Ok(false);
    }
    let Some(expr) = expr else { return Ok(false) };
    let node = crate::pg::opt_abi(Some(expr));
    if expressions::expression_info(node)?[0] as u32 != NUMERICOID {
        return Ok(false);
    }
    let plan = unsafe { borrow_node(ptr::from_mut(ap).cast::<PgNode>()) };
    let ex = if ap.colrel.is_null() { node } else { col_mut_rs(plan, node, 0)? };
    Ok(shape::json_read_column(plan, ex, true, co)? || shape::json_map_member(plan, node, true, co)?.is_some())
}
pub fn plan_doc_column_rs(p: *mut PgNode, e: u64, co: &mut CSiftAggCol) -> Result<bool, SiftError> {
    let (plan, expr) = unsafe { (borrow_node(p), borrow_node(crate::pg::node_ptr(e))) };
    Ok(e != 0 && checks::has_jsonb(e)? != 0 && cols::column(plan, expr, ColumnKind::Document, co)?)
}
pub fn plan_expr_column_rs(p: *mut PgNode, e: u64, co: &mut CSiftAggCol) -> Result<bool, SiftError> {
    let (plan, expr) = unsafe { (borrow_node(p), borrow_node(crate::pg::node_ptr(e))) };
    cols::expression_column(plan, expr, co)
}
pub fn resolve_column_rs(
    p: NodeOpt<'_>,
    e: NodeOpt<'_>,
    num_ok: bool,
    datum: bool,
    co: &mut CSiftAggCol,
) -> Result<bool, SiftError> {
    if datum
        && (cols::column(p, e, ColumnKind::Datum, co)?
            || (e.is_some()
                && checks::has_jsonb(u64_p(e.as_ptr()))? != 0
                && cols::column(p, e, ColumnKind::Document, co)?))
    {
        return Ok(true);
    }
    Ok(fast_plain_var_col(p, e, co)?
        || cols::column(p, e, ColumnKind::Native(num_ok), co)?
        || (datum && cols::special_column(p, e, co, 1)?)
        || cols::special_column(p, e, co, 10)?)
}
pub fn gen_raises_rs(aggs: *mut PgNode) -> Result<bool, SiftError> {
    cols::gen_raises(unsafe { borrow_node(aggs) })
}
pub(crate) fn derived_col_rs(
    ap: &mut CAggPlan,
    expr: Option<PgRef<'_, Node>>,
    key: bool,
    co: &mut CSiftAggCol,
) -> Result<bool, SiftError> {
    let Some(expr) = expr else { return Ok(false) };
    cols::derive(ap, crate::pg::opt_abi(Some(expr)), key, false, co)
}
pub fn pg_derived_col_rs(p: *mut PgNode, e: *mut PgNode, key: bool, co: &mut CSiftAggCol) -> Result<bool, SiftError> {
    if e.is_null() {
        return Ok(false);
    }
    let (plan, expr) = unsafe { (&mut *p.cast::<CAggPlan>(), borrow_node(e)) };
    cols::derive(plan, expr, key, true, co)
}
pub fn single_refused_rs(p: *mut PgNode) -> Result<(), SiftError> {
    cols::refused(unsafe { borrow_node(p) })
}

use sift_pg_base::pg::borrow::PgRefOpt;
