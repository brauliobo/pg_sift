#![cfg(feature = "host-pg")]
use super::cols::{self, ColumnKind, column_plan};
use crate::pg::{NodeOpt, borrow_node, node_ptr, opt_abi};
use crate::plan::abi::rewrite::{CAggPlan, CSiftAggLeaves};
use crate::plan::cte::cols::{col_mut_rs, host_att, store_att, zero_col};
use crate::plan::cte::leaf::{NK_VAR, PL_MAX_TUPLE_ATTR, arr_get, arr_set, node_tags, p_bms_add};
use crate::plan::host::client::read;
use crate::plan::host::cte::expressions;
use crate::plan::host::pg as host_pg;
use crate::plan::host::pg;
use crate::plan::host::scope::shape::checks;
use crate::plan::host::scope::{run, shape};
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
use sift_pg_base::pg::borrow::{PgRef, PgRefOpt};
use sift_pg_sys::pg::Node;
fn fast_plain_var_col(p: NodeOpt<'_>, e: NodeOpt<'_>, dst: &mut CSiftAggCol) -> Result<bool, SiftError> {
    let owner = p.as_ptr();
    let Some(ap) = column_plan(&owner) else { return Ok(false) };
    if e.is_none() || node_tags(e.as_ptr()).1 != NK_VAR || ap.ops.is_null() {
        return Ok(false);
    }
    let relid = ap.inputs().base.map_or(0, |r| r.relid());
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
    if att <= 0 || satt <= 0 || run::leaf_holds(unsafe { PgRef::from_raw(p.as_ptr().cast()) }, satt as u64, cls)? == 0 {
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
    Ok((
        crate::plan::host::inlines::sift_agg_col_input_attno(unsafe { PgRef::from_raw((ptr::from_ref(&col)).cast()) })
            as i32,
        col.typid,
    ))
}
fn column_inputs(p: &*mut PgNode, e: u64) -> (NodeOpt<'_>, NodeOpt<'_>) {
    unsafe { (borrow_node(*p), borrow_node(node_ptr(e))) }
}
pub fn plan_json_vars_or_test_rs(p: *mut PgNode, e: u64, values: bool, is_test: bool) -> Result<u64, SiftError> {
    let (plan, expr) = column_inputs(&p, e);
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
    let (plan, expr) = column_inputs(&p, e);
    let result = if expr.is_none() || checks::has_jsonb(e)? == 0 {
        expressions::copy_node(expr)?
    } else {
        col_mut_rs(plan, expr, 2)?
    };
    Ok(u64_p(result.as_ptr()))
}
pub fn plan_rows_notnull_rs(p: *mut PgNode) -> Result<*mut PgNode, SiftError> {
    let ap = column_plan(&p).ok_or_else(|| SiftError::invariant("missing column plan"))?;
    let inputs = ap.inputs();
    let att = if !ap.elem_rel.is_null()
        && !ap.is_table
        && let Some(x) = ap.seed()
        && x.unnest
        && !x.elem.left
        && !x.elem.semi
        && !x.elem.key.is_null()
    {
        let eatt = x.elem.attno as usize;
        inputs
            .source_index
            .map_or(0, |idx| arr_get(idx.indexkeys().cast(), 4, eatt.saturating_sub(1) as u64, true) as i32)
    } else {
        0
    };
    let pair_doc = i32::from(ap.pair_doc);
    let attrs = inputs.base.and_then(|r| crate::plan::fields::set_node(r.notnullattnums()));
    let mut nn = if att > 0 || pair_doc > 0 { expressions::bitmap_copy(attrs)? } else { attrs }.as_ptr();
    if att > 0 {
        nn = p_bms_add(nn, att)?;
    }
    if pair_doc > 0 {
        nn = p_bms_add(nn, pair_doc)?;
    }
    Ok(nn)
}
pub fn plan_opfamily_rs(p: *mut PgNode, att: i32) -> u32 {
    let Some(ap) = column_plan(&p) else { return 0 };
    if ap.is_table {
        let of = ap.sch.att_opfamily.cast_mut().cast();
        arr_get(of, 4, att as u64, false) as u32
    } else {
        ap.inputs().source_index.map_or(0, |idx| arr_get(idx.opfamily().cast(), 4, (att - 1) as u64, false) as u32)
    }
}
pub fn plan_table_rs(p: *mut PgNode, relid: u32) -> Result<bool, SiftError> {
    let ops = checks::store_ops(u64::from(relid), 1)?.as_ptr().cast::<PgNode>();
    let plan = p.cast::<CAggPlan>();
    unsafe { (*plan).ops = ops.cast() };
    let is_tab = !ops.is_null() && run::load_schema(unsafe { &mut *plan }, u64::from(relid), 1)? != 0;
    let ap = unsafe { &mut *plan };
    ap.is_table = is_tab;
    let tab_att = ap.tab_att;
    if is_tab && !tab_att.is_null() {
        let na = ap.inputs().base.map_or(0, |rel| i32::from(rel.max_attr()));
        let sch = &mut ap.sch;
        let own_natts = sch.natts;
        let own_atts = sch.atts;
        let own_first = sch.att_first;
        let own_nleaves = sch.att_nleaves;
        let own_opfam = sch.att_opfamily;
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
            sch.att_first = pf.as_mut_ptr();
            sch.att_nleaves = pnl.as_mut_ptr();
            sch.att_opfamily = pof.as_mut_ptr();
            Ok::<_, sift_host::SiftError>(())
        })?;
        if !as_ptr.is_null() {
            for (i, &ta) in map.iter().enumerate() {
                if ta > 0 {
                    host_pg::cte_copy_att(as_ptr, i as i64, own_atts.cast(), i64::from(ta - 1))?;
                }
            }
        }
        sch.natts = na;
        sch.atts = as_ptr.cast();
    } else if is_tab && !ap.sch.leaves.is_null() {
        let sch = &ap.sch;
        let natts = sch.natts as usize;
        if (expressions::json_features(ap)? & 32) != 0 {
            let js = expressions::alloc_zero((natts + 1) as u64)?;
            for a in 1..=natts {
                let ty = pg::attribute_type(u64::from(relid), a as i64)? as u32;
                arr_set(js, 1, a as u64, u64::from(ty == JSONBOID))?;
            }
            ap.leaves = CSiftAggLeaves {
                schema: sch.leaves.cast(),
                first: sch.att_first,
                nleaves: sch.att_nleaves,
                json: js.cast(),
            };
        }
    }
    host_pg::cte_test_inval(relid, ptr::null_mut())?;
    Ok(is_tab)
}
pub fn plan_index_rs(p: *mut PgNode, irel: *mut PgNode) -> Result<(), SiftError> {
    let colrel = expressions::index_relation(irel)?;
    let plan = p.cast::<CAggPlan>();
    unsafe { (*plan).colrel = colrel.cast() };
    let colrel = unsafe { colrel.cast::<sift_pg_col::am::index_options::CSiftColRel>().as_ref() };
    if let Some(cr) = colrel {
        unsafe {
            (*plan).leaves = CSiftAggLeaves {
                schema: cr.schema.cast(),
                first: cr.first.cast(),
                nleaves: cr.nleaves.cast(),
                json: cr.json.cast(),
            }
        };
    }
    let irid = crate::plan::host::inspect::relation_info(unsafe { sift_pg_base::pg::planner::live(irel)? }).oid;
    let ops = if colrel.is_some_and(|cr| cr.stale) {
        ptr::null_mut::<PgNode>()
    } else {
        checks::store_ops(irid, 0)?.as_ptr().cast()
    };
    unsafe { (*plan).ops = ops.cast() };
    if !ops.is_null() && run::load_schema(unsafe { &mut *plan }, irid, 0)? == 0 {
        unsafe { (*plan).ops = ptr::null() };
    }
    host_pg::cte_test_inval(0, irel)?;
    Ok(())
}
pub(crate) fn read_numeric_path_rs(
    ap: &mut CAggPlan,
    expr: Option<PgRef<'_, Node>>,
    co: &mut CSiftAggCol,
) -> Result<bool, SiftError> {
    if !ap.numeric_paths || expressions::json_features(ap)? & 8 == 0 {
        return Ok(false);
    }
    let Some(expr) = expr else { return Ok(false) };
    let node = opt_abi(Some(expr));
    if expressions::expression_info(node)?[0] as u32 != NUMERICOID {
        return Ok(false);
    }
    let plan = unsafe { borrow_node(ptr::from_mut(ap).cast::<PgNode>()) };
    let ex = if ap.colrel.is_null() { node } else { col_mut_rs(plan, node, 0)? };
    Ok(shape::json_read_column(plan, ex, true, co)? || shape::json_map_member(plan, node, true, co)?.is_some())
}
pub fn plan_doc_column_rs(p: *mut PgNode, e: u64, co: &mut CSiftAggCol) -> Result<bool, SiftError> {
    let (plan, expr) = column_inputs(&p, e);
    Ok(e != 0 && checks::has_jsonb(e)? != 0 && cols::column(plan, expr, ColumnKind::Document, co)?)
}
pub fn plan_expr_column_rs(p: *mut PgNode, e: u64, co: &mut CSiftAggCol) -> Result<bool, SiftError> {
    let (plan, expr) = column_inputs(&p, e);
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
    cols::derive(ap, opt_abi(Some(expr)), key, false, co)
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
