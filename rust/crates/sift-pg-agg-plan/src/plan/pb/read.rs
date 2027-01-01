use super::backend::{self, query};
use super::misc_plan::is_agg_path_rs;
use super::{PathOpt, RelOpt, RootOpt, pg_lappend_ref, pg_list_free};
use crate::plan::consts::{BTREE_AM_OID, SIFT_SUBSELECT_RUN_OPS};
use crate::plan::host::pg;
use crate::plan::pb::core::snapshot_cost_params;
use sift_cost::{
    cached_probe_cost_exact as cached_probe_cost, collate_ops_exact as collate_ops, dim_seq_cost_exact as dim_seq_cost,
    dim_size_exceeds_fact, fetch_cost_exact as fetch_cost, native_btree_read_cost_exact as native_btree_read_cost,
    rel_read_cost_exact as rel_read_cost, scale_discount_exact as scale_discount,
};
use sift_host::SiftError;
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgRefOpt};
use sift_pg_sys::pg::{self as sys, NodeTag, RTEKind};
use sift_plan_ir::PgCostParams;
pub fn pg_cost_params() -> PgCostParams {
    PgCostParams::from(snapshot_cost_params())
}
pub fn clamp_row_est(nrows: f64) -> f64 {
    if nrows <= 1.0 { 1.0 } else { nrows.round() }
}
pub extern "C" fn sift_agg_fetch_cost(is_table: bool) -> f64 {
    fetch_cost(is_table, &pg_cost_params())
}
pub fn rel_read_cost_rs(rel: PgRef<'_, sys::RelOptInfo>) -> Result<f64, SiftError> {
    let p = pg_cost_params();
    let restrict = rel.baserestrictcost();
    let tc = pg::page_costs(rel.reltablespace().into())?;
    let (pages, tuples) = (f64::from(rel.pages()), rel.tuples());
    Ok(rel_read_cost(pages, tc.sequential, restrict.startup, tuples, restrict.per_tuple, &p))
}
/// The input of a path that only passes its rows on.
pub(super) fn subpath(path: PgRef<'_, sys::Path>) -> PathOpt<'_> {
    let node = path.node();
    match path.tag() {
        NodeTag::T_ProjectionPath => node.cast::<sys::ProjectionPath>()?.subpath(),
        NodeTag::T_SortPath => node.cast::<sys::SortPath>()?.subpath(),
        NodeTag::T_IncrementalSortPath => node.cast::<sys::IncrementalSortPath>()?.spath().subpath(),
        NodeTag::T_GatherPath => node.cast::<sys::GatherPath>()?.subpath(),
        NodeTag::T_GatherMergePath => node.cast::<sys::GatherMergePath>()?.subpath(),
        NodeTag::T_SubqueryScanPath => node.cast::<sys::SubqueryScanPath>()?.subpath(),
        NodeTag::T_AggPath => node.cast::<sys::AggPath>()?.subpath(),
        NodeTag::T_UniquePath => node.cast::<sys::UniquePath>()?.subpath(),
        NodeTag::T_LimitPath => node.cast::<sys::LimitPath>()?.subpath(),
        NodeTag::T_MemoizePath => node.cast::<sys::MemoizePath>()?.subpath(),
        NodeTag::T_MaterialPath => node.cast::<sys::MaterialPath>()?.subpath(),
        _ => None,
    }
}
fn index_qual_path(scan: PgRef<'_, sys::Path>) -> PathOpt<'_> {
    match scan.node().cast::<sys::BitmapHeapPath>() {
        Some(heap) => heap.bitmapqual(),
        None => Some(scan),
    }
}
fn index_path(path: PathOpt<'_>) -> Option<PgRef<'_, sys::IndexPath>> {
    path.and_then(|p| p.node().cast())
}
fn scan_collate_ops(scan: PgRef<'_, sys::Path>) -> Result<f64, SiftError> {
    let tuples = scan.parent().map_or(0.0, |r| r.tuples());
    let coll = index_path(index_qual_path(scan))
        .and_then(|r| r.indexinfo())
        .and_then(|index| index.key_collations().get(0))
        .unwrap_or(0);
    let non_c = coll != 0 && backend::sift_range::c_collation(coll.into())? == 0;
    Ok(collate_ops(non_c, tuples))
}
fn cached_index_cost(scan: PgRef<'_, sys::Path>, rows: f64, descents: f64) -> Result<f64, SiftError> {
    let p = pg_cost_params();
    let scan_total = scan.total_cost();
    if let Some(ip) = index_path(index_qual_path(scan)) {
        let oid = ip.indexinfo().map_or(0, |index| index.indexoid());
        if backend::sift_range::format_one_index(oid.into())? != 0 {
            return Ok(scan_total);
        }
    }
    let (pages, per_tuple) =
        scan.parent().map_or((0.0, 0.0), |rel| (f64::from(rel.pages()), rel.baserestrictcost().per_tuple));
    let extra = scan_collate_ops(scan)?;
    Ok(cached_probe_cost(pages, rows, descents, scan_total, extra, per_tuple, &p))
}
fn under_wrappers(mut p: PgRef<'_, sys::Path>) -> PgRef<'_, sys::Path> {
    for _ in 0..32 {
        let wrapper = matches!(
            p.tag(),
            NodeTag::T_LimitPath
                | NodeTag::T_ProjectionPath
                | NodeTag::T_SubqueryScanPath
                | NodeTag::T_SortPath
                | NodeTag::T_IncrementalSortPath
                | NodeTag::T_MemoizePath
        );
        match subpath(p).filter(|_| wrapper) {
            Some(inner) => p = inner,
            None => break,
        }
    }
    p
}
fn btree_scan_of(p: PgRef<'_, sys::Path>) -> Option<PgRef<'_, sys::IndexPath>> {
    index_path(index_qual_path(p)).filter(|ip| ip.indexinfo().is_some_and(|index| index.relam() == BTREE_AM_OID))
}
pub fn native_read_cost_rs(root: RootOpt<'_>, rel: PgRef<'_, sys::RelOptInfo>) -> Result<f64, SiftError> {
    let params = pg_cost_params();
    let tuples = rel.tuples();
    let cheapest = rel.cheapest_total_path();
    let mut best = cheapest.map_or(0.0, |r| r.total_cost());
    let Some(path) = cheapest.filter(|p| p.param_info().is_none()) else {
        return Ok(best);
    };
    let Some(ip) = btree_scan_of(path) else {
        return Ok(best);
    };
    let ix_pages = ip.indexinfo().map_or(0.0, |index| f64::from(index.pages()));
    let mut clauses = PgListRef::NIL;
    for clause in ip.indexclauses() {
        let rinfo = query::node_fields::restriction(clause);
        clauses = pg_lappend_ref(clauses, rinfo.map(PgRef::node))?;
    }
    let selectivity = pg::clauselist_selectivity(
        root.as_ptr().cast(),
        clauses.as_ptr().cast(),
        rel.relid().into(),
        0,
        core::ptr::null_mut(),
    )?;
    pg_list_free(clauses.as_ptr().cast())?;
    let rows = clamp_row_est(selectivity * tuples);
    let rel_pages = f64::from(rel.pages());
    let pages = pg::pages_fetched(rows, rel_pages, ix_pages, root.as_ptr().cast())?;
    let tc = pg::page_costs(rel.reltablespace().into())?;
    let extra = scan_collate_ops(path)?;
    let per_tuple = rel.baserestrictcost().per_tuple;
    best = native_btree_read_cost(best, rows, rel_pages, pages, tc.random, extra, per_tuple, &params);
    Ok(best)
}
fn param_keyed(scan: PgRef<'_, sys::Path>) -> Result<bool, SiftError> {
    if scan.param_info().is_some() {
        return Ok(true);
    }
    let Some(ip) = index_path(index_qual_path(scan)) else {
        return Ok(false);
    };
    for clause in ip.indexclauses() {
        let ids = backend::run::param_ids(query::node_fields::index_clause(clause).as_ptr().cast())?;
        if !ids.is_null() {
            return Ok(true);
        }
    }
    Ok(false)
}
fn in_list_keys(ip: PgRef<'_, sys::IndexPath>) -> Result<f64, SiftError> {
    let mut keys = 1.0f64;
    for clause in ip.indexclauses() {
        if let Some(saop) = query::node_fields::index_clause(clause).and_then(|c| c.cast::<sys::ScalarArrayOpExpr>()) {
            let count = backend::sift_range::const_array_len(saop.args().get(1).as_ptr().cast())?;
            keys *= (count as u32).max(1) as f64;
        }
    }
    Ok(keys)
}
pub fn probe_run_cost_rs(inner: PathOpt<'_>) -> Result<f64, SiftError> {
    let Some(inner) = inner.filter(|p| p.param_info().is_some()) else {
        return Ok(-1.0);
    };
    let scan = under_wrappers(inner);
    let Some(ip) = btree_scan_of(scan) else {
        return Ok(-1.0);
    };
    if !param_keyed(scan)? {
        return Ok(-1.0);
    }
    let descents = in_list_keys(ip)?;
    let gc = query::guc_costs();
    let (cpu_op, cpu_tup, cpu_idx) = (gc.operator_cost, gc.tuple_cost, gc.index_cost);
    let base = cached_index_cost(scan, inner.rows().min(scan.rows()), descents)?;
    Ok(base
        + if descents > 1.0 { descents * (cpu_idx + cpu_tup) } else { 0.0 }
        + if scan != inner { SIFT_SUBSELECT_RUN_OPS * cpu_op } else { 0.0 })
}
fn passed_on(child: PgRef<'_, sys::Path>) -> PathOpt<'_> {
    let wrapper = matches!(
        child.tag(),
        NodeTag::T_ProjectionPath
            | NodeTag::T_SortPath
            | NodeTag::T_GatherPath
            | NodeTag::T_GatherMergePath
            | NodeTag::T_SubqueryScanPath
            | NodeTag::T_AggPath
            | NodeTag::T_UniquePath
    );
    subpath(child).filter(|_| wrapper)
}
fn join_sides(path: PgRef<'_, sys::Path>) -> Option<(PathOpt<'_>, PathOpt<'_>)> {
    let node = path.node();
    let join = match path.tag() {
        NodeTag::T_NestPath => node.cast::<sys::NestPath>()?.jpath(),
        NodeTag::T_MergePath => node.cast::<sys::MergePath>()?.jpath(),
        NodeTag::T_HashPath => node.cast::<sys::HashPath>()?.jpath(),
        _ => return None,
    };
    Some((join.outerjoinpath(), join.innerjoinpath()))
}
fn whole_index_only(ip: PgRef<'_, sys::IndexPath>) -> bool {
    ip.path().pathtype() == NodeTag::T_IndexOnlyScan
        && ip.indexclauses().into_iter().all(|clause| query::node_fields::index_column(clause) != 0)
}
fn index_owned(ip: PgRef<'_, sys::IndexPath>) -> Result<bool, SiftError> {
    Ok(backend::sift_range::index_owned(ip.indexinfo().as_ptr().cast())? != 0)
}
fn rel_scannable(root: RootOpt<'_>, rel: PgRef<'_, sys::RelOptInfo>) -> Result<bool, SiftError> {
    let relid = rel.relid();
    let rte = root.filter(|root| (relid as i32) < root.simple_rel_array_size()).and_then(|root| root.rte(relid));
    if let Some(rte) = rte.filter(|rte| rte.rtekind() == RTEKind::RTE_RELATION) {
        return Ok(backend::sift_range::scannable(rte.relid().into())? != 0);
    }
    for index in rel.indexlist() {
        if backend::sift_range::index_owned(index.as_ptr().cast())? != 0 {
            return Ok(true);
        }
    }
    Ok(false)
}
pub fn dim_price(
    root: RootOpt<'_>,
    child: PathOpt<'_>,
    keyed: bool,
    fact_relid: u32,
    fact: RelOpt<'_>,
) -> Result<f64, SiftError> {
    let Some(child) = child else {
        return Ok(0.0);
    };
    let rel = child.parent();
    let (pathtype, par_workers) = (child.pathtype(), child.parallel_workers());
    let (child_rows, child_startup, child_total) = (child.rows(), child.startup_cost(), child.total_cost());
    if let Some(sub) = passed_on(child) {
        let sc = dim_price(root, Some(sub), keyed, fact_relid, fact)?;
        let sub_total = sub.total_cost();
        return Ok(scale_discount(child_total, sub_total, (sub_total - sc).max(0.0)));
    }
    let tag = child.tag();
    let merges = matches!(tag, NodeTag::T_MergePath | NodeTag::T_HashPath);
    let joins = tag == NodeTag::T_NestPath || (fact_relid == 0 && merges);
    if joins && let Some((outer, inner)) = join_sides(child) {
        let run = if tag == NodeTag::T_NestPath { probe_run_cost_rs(inner)? } else { -1.0 };
        let (outer_rows, outer_total) = outer.map_or((0.0, 0.0), |p| (p.rows(), p.total_cost()));
        if run >= 0.0 {
            let gc = query::guc_costs();
            let outer_price = dim_price(root, outer, keyed, fact_relid, fact)?;
            return Ok(outer_price + outer_rows * run + child_rows * gc.tuple_cost);
        }
        if fact_relid != 0 {
            return Ok(child_total);
        }
        let inner_total = inner.map_or(0.0, |r| r.total_cost());
        let oc = dim_price(root, outer, keyed, fact_relid, fact)?;
        let ic = dim_price(root, inner, keyed, fact_relid, fact)?;
        return Ok(scale_discount(
            child_total,
            outer_total + inner_total,
            (outer_total - oc).max(0.0) + (inner_total - ic).max(0.0),
        ));
    }
    let rel_id = rel.map_or(0, |r| r.relid());
    if (fact_relid != 0 && rel_id == fact_relid) || fact.is_some_and(|fact| rel_id == fact.relid()) {
        return Ok(child_total);
    }
    if let Some(custom) = child.node().cast::<sys::CustomPath>() {
        let own =
            if is_agg_path_rs(Some(child)) { backend::sift_range::unforced_cost(child_total)? } else { child_total };
        let paths = custom.custom_paths();
        if !paths.is_empty() {
            let (mut sum, mut raw) = (0.0, 0.0);
            for p in paths {
                let p = p.and_then(|p| p.cast::<sys::Path>());
                sum += dim_price(root, p, keyed, fact_relid, fact)?;
                raw += p.map_or(0.0, |r| r.total_cost());
            }
            return Ok(sum + (own - raw).max(0.0));
        }
        return Ok(own);
    }
    let unparameterized = child.param_info().is_none();
    if let Some(ip) = btree_scan_of(child).filter(|_| unparameterized) {
        let ik = in_list_keys(ip)?;
        if ik > 1.0 {
            if keyed {
                let ix_pages = ip.indexinfo().map_or(0.0, |index| f64::from(index.pages()));
                return cached_index_cost(child, child_rows, ik.min(ix_pages.max(1.0)));
            }
            return Ok(child_total);
        }
        if whole_index_only(ip) {
            return cached_index_cost(child, child_rows, 1.0);
        }
    }
    let owned_ios = pathtype == NodeTag::T_IndexOnlyScan
        && unparameterized
        && match index_path(Some(child)) {
            Some(ip) => index_owned(ip)?,
            None => false,
        };
    let Some(rel) = rel else {
        return Ok(child_total);
    };
    if pathtype != NodeTag::T_SeqScan && !owned_ios {
        return Ok(child_total);
    }
    let (rel_pages, rel_tuples) = (f64::from(rel.pages()), rel.tuples());
    if let Some(fact) = fact {
        let (fact_pages, fact_tuples) = (f64::from(fact.pages()), fact.tuples());
        if dim_size_exceeds_fact(rel_pages, rel_tuples, fact_pages, fact_tuples, rel_scannable(root, rel)?) {
            return Ok(child_total);
        }
    }
    if pathtype != NodeTag::T_SeqScan {
        return Ok(child_total.min(rel_read_cost_rs(rel)?));
    }
    let params = pg_cost_params();
    let div = if par_workers > 0 { backend::sift_range::participants(par_workers.into())? } else { 1.0 };
    let tc = pg::page_costs(rel.reltablespace().into())?;
    let per_tuple = rel.baserestrictcost().per_tuple;
    Ok(dim_seq_cost(child_total, child_startup, rel_tuples, per_tuple, rel_pages, tc.sequential, div, &params))
}
