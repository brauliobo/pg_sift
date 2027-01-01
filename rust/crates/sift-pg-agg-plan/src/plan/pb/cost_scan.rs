use super::backend::query;
use super::{
    PB_TAG_LIMIT_PATH as TAG_LIMIT_PATH, PB_TAG_PROJ_PATH as TAG_PROJ_PATH, PB_TAG_SORT_PATH as TAG_SORT_PATH, PathOpt,
    RelOpt, TAG_MATERIAL_PATH, TAG_SUBQUERY_PATH, TAG_UNIQUE_PATH, backend, bms_membership, node_tag, opt_abi,
    pg_expr_walk, sys_ref, tag_of,
};
use crate::pg::{PlanIndexOpt, PlanRelOpt, PlanRootOpt};
pub use crate::plan::abi::rewrite::CSiftAggCostIn;
use crate::plan::consts::{
    BMS_SINGLETON, BT_EQUAL_STRAT, FIRST_LOW_INVALID_HEAP_ATT, INDEX_VAR_WORD as INDEX_VAR, SAGG_SRC_ATTR,
    SAGG_SRC_DIM, SIFT_AGG_BQ_RELID_WORD as SIFT_AGG_BQ_RELID, SIFT_OPEN_OPS, SVD_PG_EXPR, TAG_FUNCEXPR, TAG_OPEXPR,
};
use crate::plan::host::pg;
use crate::plan::pb::core::{AggSpecExt, AggSpecRef, snapshot_cost_params};
use crate::plan::pb::read::subpath;
use core::ffi::c_void;
use core::ptr;
use sift_abi::PgNode;
use sift_abi::agg::{SAGG_COUNT_DISTINCT, SAGG_COUNT_STAR, SAGG_GROUPING, SAGG_SUM_DISTINCT};
use sift_cost::model::CostPair;
use sift_cost::{
    agg_scan_cost_exact, distinct_sort_cost, key_pg_ndv, open_cost_exact, topk_offset_cost, two_dim_floor_extra,
    two_shared_savings,
};
use sift_host::SiftError;
use sift_pg_agg_abi::agg::{CSiftAggSpec, CSiftAggXDim};
use sift_pg_agg_abi::core_expr_str::CSiftAggCol;
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgRefOpt, PgSet};
use sift_pg_sys::pg::{self as sys, Node, NodeTag};
use sift_plan_ir::PgCostParams;
pub extern "C" fn sift_agg_topk_offset_cost(n: f64, k: f64, page: f64) -> f64 {
    let p = PgCostParams::from(snapshot_cost_params());
    topk_offset_cost(n, k, page, &p)
}
pub(crate) fn scan_cost(i: &CSiftAggCostIn) -> CostPair {
    let p = PgCostParams::from(snapshot_cost_params());
    agg_scan_cost_exact(
        i.open,
        i.qual_row,
        i.tuples,
        i.rows,
        i.pages,
        i.f_prune,
        i.row_frac,
        i.groups,
        i.f_join,
        i.ncols_read,
        i.natts,
        &p,
    )
}
pub fn range_prune_rs(indexoid: u32, quals: PgListRef<'_, Node>) -> Result<f64, SiftError> {
    if quals.is_empty() {
        return Ok(1.0);
    }
    backend::sift_range::index_paths::range_prune(opt_abi(quals.node()), indexoid as u64)
}
pub fn key_pg_ndv_rs(relid: u32, is_table: bool, attno: i32, rows: f64) -> Result<f64, SiftError> {
    let (table, column) = if is_table {
        (u64::from(relid), i64::from(attno))
    } else {
        let index = pg::lookup_index(u64::from(relid), i64::from(attno))?;
        (index.relation, index.key)
    };
    if table == 0 || column <= 0 {
        return Ok(0.0);
    }
    let stats = pg::lookup_column_stats(table, column, 0)?;
    Ok(if stats.found != 0 { key_pg_ndv(stats.distinct_count, rows) } else { 0.0 })
}
const SIFT_DISTINCT_ROW_OPS: f64 = 3.0;
const SIFT_GEN_STATE_OPS: f64 = 3.5;
fn bms_add(set: PgSet<'_>, member: i32) -> Result<PgSet<'_>, SiftError> {
    let set = pg::bms_add_member(set.as_ptr().cast(), member.into())?;
    // SAFETY: PostgreSQL returns the set with the member, in the planner context.
    Ok(unsafe { PgSet::from_raw(set.cast()) })
}
fn bms_add_att(set: PgSet<'_>, attno: i32) -> Result<PgSet<'_>, SiftError> {
    if attno <= 0 { Ok(set) } else { bms_add(set, attno - FIRST_LOW_INVALID_HEAP_ATT) }
}
pub(super) fn bms_union<'a>(a: PgSet<'a>, b: PgSet<'a>) -> Result<PgSet<'a>, SiftError> {
    let union = pg::bms_union(a.as_ptr().cast(), b.as_ptr().cast())?;
    // SAFETY: PostgreSQL returns a new set in the planner context.
    Ok(unsafe { PgSet::from_raw(union.cast()) })
}
fn pull_attnos_into<'a>(clauses: *mut c_void, varno: u64, cols: PgSet<'a>) -> Result<PgSet<'a>, SiftError> {
    if clauses.is_null() {
        return Ok(cols);
    }
    let attrs = pg::ast_varattnos(clauses.cast(), varno)?;
    if attrs.is_null() {
        return Ok(cols);
    }
    let union = pg::bms_union(cols.as_ptr().cast(), attrs)?;
    // SAFETY: PostgreSQL returns a new set in the planner context.
    Ok(unsafe { PgSet::from_raw(union.cast()) })
}
pub(crate) fn spec_ncols_read_rs(sp: &CSiftAggSpec) -> Result<i32, SiftError> {
    let mut cols = PgSet::EMPTY;
    for &k in &*sp.keys {
        cols = bms_add_att(cols, k.attno)?;
    }
    for &ag in &*sp.calls {
        if ag.kind != SAGG_COUNT_STAR && ag.kind != SAGG_GROUPING {
            cols = bms_add_att(cols, ag.arg.attno)?;
            cols = bms_add_att(cols, ag.arg2.attno)?;
            for c in 0..(ag.nxcols.max(0) as usize) {
                cols = bms_add_att(cols, ag.xcol[c].attno)?;
            }
        }
    }
    cols = pull_attnos_into(sp.indexqual, INDEX_VAR, cols)?;
    cols = pull_attnos_into(sp.filter, INDEX_VAR, cols)?;
    let n = cols.iter().count() as i32;
    let _ = pg::bms_free(cols.as_ptr().cast());
    Ok(n)
}
/// The columns that a spec filters on, reads and groups by, and the cost of its expressions for each row.
pub(crate) struct SpecColumns<'a> {
    pub filter: PgSet<'a>,
    pub filter_leaves: PgSet<'a>,
    pub read: PgSet<'a>,
    pub measure_leaves: PgSet<'a>,
    pub keys: PgSet<'a>,
    pub derive_row: f64,
}
pub(crate) fn spec_cols_keys_derive_rs<'a>(
    root: PlanRootOpt<'a>,
    ix: PlanIndexOpt<'a>,
    spec: AggSpecRef<'a>,
) -> Result<SpecColumns<'a>, SiftError> {
    let sp = spec.get();
    let mut filter = pull_attnos_into(sp.indexqual, INDEX_VAR, PgSet::EMPTY)?;
    let mut filter_leaves = PgSet::EMPTY;
    filter = pull_attnos_into(sp.filter, INDEX_VAR, filter)?;
    let virt = pull_attnos_into(sp.vqual, SIFT_AGG_BQ_RELID, PgSet::EMPTY)?;
    let vatt_json_leaf = |att: i32| -> Result<Option<i32>, SiftError> {
        let vj = backend::sift_range::index_paths::json_leaf(spec.as_ptr() as *mut PgNode, i64::from(att))?;
        Ok((vj.is_json != 0).then_some((vj.leaf - 1) as i32))
    };
    let mut to_del: Vec<i32> = Vec::new();
    for a in filter {
        if let Some(leaf) = vatt_json_leaf(a as i32 + FIRST_LOW_INVALID_HEAP_ATT)? {
            filter_leaves = bms_add(filter_leaves, leaf)?;
            to_del.push(a as i32);
        }
    }
    if !to_del.is_empty() {
        let mut gone = PgSet::EMPTY;
        for m in to_del {
            gone = bms_add(gone, m)?;
        }
        let rest = pg::bms_del_members(filter.as_ptr().cast(), gone.as_ptr().cast())?;
        // SAFETY: PostgreSQL returns what is left of the set.
        filter = unsafe { PgSet::from_raw(rest.cast()) };
    }
    for a in virt {
        let att = a as i32 + FIRST_LOW_INVALID_HEAP_ATT;
        if let Some(leaf) = vatt_json_leaf(att)? {
            filter_leaves = bms_add(filter_leaves, leaf)?;
        } else if att > 0 {
            let ca = backend::sift_range::index_column(ix, att as i64, 0)?;
            if ca.column >= 0 {
                filter = bms_add_att(filter, (ca.column + 1) as i32)?;
            }
        }
    }
    let mut read = PgSet::EMPTY;
    let mut measure_leaves = PgSet::EMPTY;
    let nk = sp.keys.len();
    let na = sp.calls.len();
    for i in 0..(nk + na) {
        let c: CSiftAggCol = if i < nk { sp.keys[i] } else { sp.calls[i - nk].arg };
        if c.jleaf > 0 {
            measure_leaves = bms_add(measure_leaves, c.jleaf - 1)?;
        } else if c.attno > 0 {
            read = bms_add_att(read, c.attno)?;
        }
    }
    let mut keys = PgSet::EMPTY;
    for &k in &sp.keys[..nk] {
        if k.jleaf == 0 && k.attno > 0 {
            keys = bms_add_att(keys, k.attno)?;
        }
    }
    let gc = query::guc_costs();
    let cpu_op = gc.operator_cost;
    let mut per_row = 0.0f64;
    let mut pg_exprs = 0i32;
    for i in 0..(sp.nderive.max(0) as usize) {
        if sp.derive[i].kind == SVD_PG_EXPR {
            let pi = backend::sift_range::index_paths::expression_cost(
                crate::pg::opt_abi(root),
                spec.as_ptr() as *mut PgNode,
                read.as_ptr().cast(),
                i as i64,
            )?;
            per_row += pi.cost;
            // SAFETY: the expression cost returns the columns with those it reads.
            read = unsafe { PgSet::from_raw(pi.columns.cast()) };
            pg_exprs += 1;
        }
    }
    if let Some(ext) = spec.ext() {
        for elem in crate::plan::host::client::list_ptrs((ext.jexpr).cast()) {
            let va = backend::run::expression_vars(elem.cast())?;
            // SAFETY: the variables are a new list of nodes.
            for var in unsafe { PgListRef::<Node>::from_raw(va.cast()) }.of::<sys::Var>() {
                let idx = i32::from(var.varattno());
                if idx >= 1 && idx <= ext.nrcol {
                    let rc = ext.rcol[(idx - 1) as usize];
                    if rc.src == SAGG_SRC_ATTR && rc.jleaf == 0 && rc.attno > 0 {
                        read = bms_add_att(read, rc.attno)?;
                    }
                }
            }
        }
    }
    let derive_row = per_row + 2.0 * f64::from((pg_exprs - 1).max(0)) * cpu_op / sift_vec::VEC_LEN as f64;
    Ok(SpecColumns { filter, filter_leaves, read, measure_leaves, keys, derive_row })
}
pub(crate) fn quals_sel_rs(
    root: PlanRootOpt<'_>,
    quals: PgListRef<'_, Node>,
    var_relid: i32,
) -> Result<f64, SiftError> {
    let unest = quals.iter().filter(|q| {
        q.and_then(PgRef::cast::<sys::RestrictInfo>).is_none_or(|restriction| restriction.norm_selec() < 0.0)
    });
    let unest = unest.count() as u64;
    if unest > 0 {
        backend::sift_range::index_paths::note_qual_estimate(unest)?;
    }
    pg::clauselist_selectivity(root.as_ptr().cast(), quals.as_ptr().cast(), var_relid as i64, 0, core::ptr::null_mut())
}
pub(crate) fn aggs_row_cost_rs(root: PlanRootOpt<'_>, sp: &CSiftAggSpec) -> Result<f64, SiftError> {
    let gc = query::guc_costs();
    let cpu_op = gc.operator_cost;
    let mut per_tuple = 0.0f64;
    let mut ops = 0.0f64;
    for item in crate::plan::host::client::list_ptrs((sp.genref).cast()) {
        let ai = query::tail::aggref_info(item.cast());
        let agg = pg::lookup_aggregate(ai.function, root.as_ptr().cast())?;
        per_tuple += agg.cost;
        if agg.internal != 0 {
            ops += SIFT_GEN_STATE_OPS;
        }
    }
    for j in 0..sp.calls.len() {
        let kind = sp.calls[j].kind;
        if kind == SAGG_COUNT_DISTINCT || kind == SAGG_SUM_DISTINCT {
            ops += SIFT_DISTINCT_ROW_OPS;
        }
    }
    if !sp.ext.is_null() {
        let ext = unsafe { &*sp.ext };
        for je in crate::plan::host::client::list_ptrs((ext.jexpr).cast()) {
            let va = backend::run::expression_vars(je.cast())?;
            let mut has_dim = false;
            let va_iter = crate::plan::host::client::list_ptrs((va).cast());
            let nv = va_iter.len();
            for v in va_iter {
                let vi = query::var_info(v.cast());
                let idx = vi.attno as i32;
                if idx >= 1 && idx <= ext.nrcol && ext.rcol[(idx - 1) as usize].src == SAGG_SRC_DIM {
                    has_dim = true;
                    break;
                }
            }
            if has_dim {
                continue;
            }
            let qc = pg::qual_cost(je, root.as_ptr().cast(), 0)?;
            per_tuple += qc.per_tuple + (nv as f64) * cpu_op;
        }
    }
    Ok(per_tuple + ops * cpu_op)
}
pub(super) fn distinct_sort_cost_rs(root: PlanRootOpt<'_>, group_rows: f64) -> Result<f64, SiftError> {
    let p = PgCostParams::from(snapshot_cost_params());
    let pi = query::node_fields::aggregate_infos(crate::pg::opt_abi(root));
    let agginfos = pi;
    let mut seen: Vec<i32> = Vec::new();
    let mut cost = 0.0f64;
    for info in crate::plan::host::client::list_ptrs((agginfos).cast()) {
        let ai = query::node_fields::aggregate_info(unsafe { PgRef::from_raw(info) });
        let aref = ai.aggref;
        let transno = ai.transno as i32;
        let gi = query::tail::aggref_info(aref.cast());
        let presorted = (gi.flags & 4) != 0;
        if gi.distinct.is_null() || presorted || seen.contains(&transno) {
            continue;
        }
        seen.push(transno);
        let sa = pg::clause_selectivity(root.as_ptr().cast(), gi.filter, 0, 0, core::ptr::null_mut())?;
        cost += distinct_sort_cost(group_rows, sa, &p);
    }
    Ok(cost)
}
/// The path below the wrappers of the given kinds.
fn unwrapped<'a>(mut path: PathOpt<'a>, wrappers: &[u64]) -> PathOpt<'a> {
    while let Some(wrapper) = path.filter(|p| wrappers.contains(&tag_of(Some(*p)))) {
        path = subpath(wrapper);
    }
    path
}
fn cheap_native_path(rel: RelOpt<'_>, path: PathOpt<'_>, is_table: bool) -> Result<bool, SiftError> {
    let Some(path) = unwrapped(path, &[TAG_PROJ_PATH]) else {
        return Ok(false);
    };
    let allvis = rel.map_or(0.0, |rel| rel.allvisfrac());
    let node = path.node();
    if node.cast::<sys::BitmapHeapPath>().is_some() {
        return Ok(is_table || allvis >= 1.0);
    }
    let Some(ip) = node.cast::<sys::IndexPath>() else {
        return Ok(false);
    };
    if !is_table && path.pathtype() == NodeTag::T_IndexOnlyScan && allvis < 1.0 {
        return Ok(false);
    }
    let index = ip.indexinfo();
    let ow = backend::sift_range::index_paths::may_own(index.map_or(0, |index| index.relam()).into())?;
    if ow == 0 {
        return Ok(true);
    }
    let gc = query::guc_costs();
    let open = SIFT_OPEN_OPS * gc.operator_cost;
    let (startup, total) = (path.startup_cost(), path.total_cost());
    if startup.max(total - startup) >= open {
        return Ok(false);
    }
    for clause in ip.indexclauses() {
        let cl = query::node_fields::index_clause(clause);
        if let Some(op) = cl.and_then(PgRef::cast::<sys::OpExpr>).filter(|op| op.tag() == NodeTag::T_OpExpr) {
            let column = query::node_fields::index_column(clause) as usize;
            let opf = index.and_then(|index| index.key_opfamilies().get(column)).unwrap_or(0);
            if op.opno() != 0 && pg::operator_strategy(op.opno().into(), opf.into())? == BT_EQUAL_STRAT {
                return Ok(true);
            }
        }
    }
    Ok(false)
}
fn row_search_walk(node: super::Expr<'_>, match_op: u64, match_fn: u64, match_idx_fn: u64) -> Result<bool, SiftError> {
    if node.is_none() {
        return Ok(false);
    }
    let tag = node_tag(node.as_ptr().cast());
    if tag == TAG_OPEXPR {
        let oi = query::tail::op_func_info(node.as_ptr().cast());
        if oi.op_or_result_type == match_op {
            return Ok(true);
        }
    }
    if tag == TAG_FUNCEXPR {
        let fi = query::tail::op_func_info(node.as_ptr().cast());
        if fi.function == match_fn || fi.function == match_idx_fn {
            return Ok(true);
        }
    }
    pg_expr_walk(node, &mut |child| row_search_walk(child, match_op, match_fn, match_idx_fn))
}
pub(crate) fn open_cost_rs(
    root: PlanRootOpt<'_>,
    rel: PlanRelOpt<'_>,
    spec: &CSiftAggSpec,
    relid: u32,
    is_table: bool,
) -> Result<f64, SiftError> {
    let target = sys_ref(rel);
    let planner = sys_ref(root);
    let parse = planner.and_then(|p| p.parse());
    let cheapest = target.and_then(|rel| rel.cheapest_total_path());
    let startup = target.and_then(|rel| rel.cheapest_startup_path());
    let cheap_native = cheap_native_path(target, cheapest, is_table)?
        || (parse.is_some_and(|parse| parse.limit_count().is_some())
            && startup != cheapest
            && cheap_native_path(target, startup, is_table)?);
    let sp = backend::sift_range::index_paths::open_flags(root.as_ptr().cast(), ptr::from_ref(spec).cast_mut().cast())?;
    let has_route_sum = (sp.flags & 1) != 0;
    let is_unnest = (sp.flags & 2) != 0;
    let base_cached_ok = (sp.flags & 4) != 0;
    let is_map = (sp.flags & 8) != 0;
    let has_ext = (sp.flags & 16) != 0;
    let vqual = sp.quals;
    let cat = query::catalog_oids();
    let query_level = planner.map_or(0, |p| p.query_level());
    let targeted_open = has_route_sum || (query_level > 1 && is_unnest);
    let single_ok = query_level == 1
        && (sp.flags & 32) != 0 // boundParams == NULL && init_plans == NIL
        && bms_membership(planner.map_or(PgSet::EMPTY, |p| p.all_baserels()).as_ptr().cast()) == BMS_SINGLETON
        && !parse.is_some_and(|parse| parse.has_sub_links())
        && !has_ext
        && !cheap_native;
    let cached_ok = base_cached_ok
        && (targeted_open || single_ok)
        && !row_search_walk(unsafe { PgRef::from_raw(vqual.cast()) }, cat.match_op, cat.match_func, cat.match_index)?;
    let cached = if cached_ok {
        let co = backend::sift_range::index_paths::cached_open(relid as u64, u64::from(is_table))?;
        co != 0
    } else {
        false
    };
    let gc = query::guc_costs();
    Ok(open_cost_exact(cached, is_map, gc.operator_cost))
}
pub(super) fn two_shared_savings_rs(arm_paths: PgListRef<'_, Node>) -> f64 {
    if arm_paths.len() <= 1 {
        return 0.0;
    }
    let mut owns = Vec::with_capacity(arm_paths.len());
    for arm in arm_paths {
        let path = unwrapped(arm.and_then(PgRef::cast), &[TAG_SUBQUERY_PATH, TAG_PROJ_PATH]);
        let custom: Option<(PgRef<'_, sys::Path>, PgRef<'_, sys::CustomPath>)> =
            path.and_then(|p| Some((p, p.node().cast()?)));
        let Some((path, custom)) = custom else {
            continue;
        };
        if query::node_fields::sift_id_check(opt_abi(Some(path)), 8) == 0 || path.parallel_aware() {
            continue;
        }
        let children: f64 = custom
            .custom_paths()
            .iter()
            .map(|p| p.and_then(PgRef::cast::<sys::Path>).map_or(0.0, |p: PgRef<'_, sys::Path>| p.total_cost()))
            .sum();
        owns.push((path.total_cost() - children).max(0.0));
    }
    two_shared_savings(&owns)
}
pub(super) fn two_dim_cost_rs(arm_paths: PgListRef<'_, Node>) -> Result<f64, SiftError> {
    let params = PgCostParams::from(snapshot_cost_params());
    let mut extra = 0.0f64;
    for item in arm_paths.iter().flatten() {
        let path = unwrapped(item.cast(), &[TAG_SUBQUERY_PATH, TAG_PROJ_PATH]);
        let Some(path) = path.filter(|p| p.node().cast::<sys::CustomPath>().is_some()) else {
            continue;
        };
        let td = backend::sift_range::index_paths::dimension_paths(opt_abi(Some(path)))?;
        let ncand = td.count as usize;
        if ncand == 0 {
            continue;
        }
        let mut arm_extra = 0.0f64;
        for d in 0..ncand {
            let di = backend::sift_range::index_paths::dimension_at(td.spec.cast(), td.paths, d as i64)?;
            if di.found == 0 {
                continue;
            }
            // SAFETY: the custom path lists the live paths of its dimensions.
            let child = unsafe { PgRef::<sys::Path>::from_raw(di.path.cast()) };
            let scan = unwrapped(
                child,
                &[TAG_SUBQUERY_PATH, TAG_PROJ_PATH, TAG_UNIQUE_PATH, TAG_SORT_PATH, TAG_LIMIT_PATH, TAG_MATERIAL_PATH],
            );
            let Some(parent) = scan.filter(|s| s.pathtype() != NodeTag::T_Result).and_then(|s| s.parent()) else {
                continue;
            };
            if parent.tuples() <= 1000.0 {
                continue;
            }
            let lb = backend::sift_range::index_paths::relation_flag(parent.as_ptr().cast())?;
            let xd = unsafe { di.dimension.cast::<CSiftAggXDim>().as_ref() };
            if lb != 0 || xd.is_some_and(|xd| dim_has_lazy_btree_rs(parent, xd)) {
                continue;
            }
            let total = child.map_or(0.0, |child| child.total_cost());
            arm_extra += two_dim_floor_extra(f64::from(parent.pages()), parent.tuples(), total, &params);
        }
        backend::sift_range::index_paths::free_spec(td.spec.cast())?;
        if arm_extra > extra {
            extra = arm_extra;
        }
    }
    Ok(extra)
}
fn dim_has_lazy_btree_rs(rel: PgRef<'_, sys::RelOptInfo>, xd: &CSiftAggXDim) -> bool {
    if xd.nkeys <= 0 {
        return false;
    }
    let nk = xd.nkeys as usize;
    for k in 0..nk {
        if xd.kvarno[k] != 0 || xd.kres[k] != 0 || xd.kcol[k] <= 0 {
            return false;
        }
    }
    for ix in rel.indexlist().of::<sys::IndexOptInfo>() {
        let unmet = !ix.indpred().is_empty() && !ix.pred_ok();
        if ix.relam() != 403 || unmet || (ix.nkeycolumns() as usize) < nk {
            continue;
        }
        let keys = ix.key_columns();
        if keys.is_empty() {
            continue;
        }
        let mut used = 0u32;
        let mut matched = true;
        for k in 0..nk {
            let mut found = false;
            for c in 0..nk {
                if (used & (1u32 << c)) == 0 && keys.get(c) == Some(i32::from(xd.kcol[k])) {
                    used |= 1u32 << c;
                    found = true;
                    break;
                }
            }
            if !found {
                matched = false;
                break;
            }
        }
        if matched {
            return true;
        }
    }
    false
}
