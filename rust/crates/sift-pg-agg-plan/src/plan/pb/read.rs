use super::backend;
use super::backend::query;
use super::misc_plan::is_agg_path_rs;
use super::{
    PB_TAG_AGG_PATH as TAG_AGG_PATH, PB_TAG_BITMAP_HEAP_PATH as TAG_BITMAP_HEAP_PATH,
    PB_TAG_CUSTOM_PATH as TAG_CUSTOM_PATH, PB_TAG_GATHER_MERGE_PATH as TAG_GATHER_MERGE_PATH,
    PB_TAG_HASH_PATH as TAG_HASH_PATH, PB_TAG_INCSORT_PATH as TAG_INCSORT_PATH,
    PB_TAG_INDEX_ONLY_SCAN as TAG_INDEX_ONLY_SCAN, PB_TAG_INDEX_PATH as TAG_INDEX_PATH,
    PB_TAG_LIMIT_PATH as TAG_LIMIT_PATH, PB_TAG_MEMOIZE_PATH as TAG_MEMOIZE_PATH,
    PB_TAG_MERGE_PATH as TAG_MERGE_PATH, PB_TAG_NEST_PATH as TAG_NEST_PATH,
    PB_TAG_PROJ_PATH as TAG_PROJ_PATH, PB_TAG_SAOP as TAG_SAOP, PB_TAG_SEQ_SCAN as TAG_SEQ_SCAN,
    PB_TAG_SORT_PATH as TAG_SORT_PATH, TAG_GATHER_PATH, TAG_SUBQUERY_PATH, TAG_UNIQUE_PATH,
    bms_is_empty, list_len, list_nth, node_tag, pg_lappend, pg_list_free,
};
use crate::plan::consts::{
    BTREE_AM_OID, RTE_RELATION_WORD as RTE_RELATION, SIFT_SUBSELECT_RUN_OPS,
};
use crate::plan::host::pg;
use crate::plan::pb::core::snapshot_cost_params;
use core::ptr;
use sift_cost::{
    DimSeqCostExactArgs, NativeBtreeReadCostExactArgs,
    cached_probe_cost_exact as cached_probe_cost, collate_ops_exact as collate_ops,
    dim_seq_cost_exact as dim_seq_cost, dim_size_exceeds_fact, fetch_cost_exact as fetch_cost,
    native_btree_read_cost_exact as native_btree_read_cost, rel_read_cost_exact as rel_read_cost,
    scale_discount_exact as scale_discount,
};
use sift_host::SiftError;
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
pub fn rel_read_cost_rs(rel: *const sift_abi::HostRelOptInfo) -> Result<f64, SiftError> {
    let p = pg_cost_params();
    let ri = query::rel_info(rel.cast_mut().cast());
    let pages = ri.pages as f64;
    let tblspc = ri.tablespace;
    let tuples = ri.tuples;
    let restrict_startup = ri.startup_cost;
    let restrict_per_tuple = ri.tuple_cost;
    let tc = pg::page_costs(tblspc)?;
    let spc_seq = tc.sequential;
    Ok(rel_read_cost(
        pages,
        spc_seq,
        restrict_startup,
        tuples,
        restrict_per_tuple,
        &p,
    ))
}
fn index_qual_path(scan: *const sift_abi::PgNode) -> *const sift_abi::PgNode {
    if node_tag(scan) == TAG_BITMAP_HEAP_PATH {
        let pe = query::tail::path_extra(scan.cast_mut());
        pe.outer
    } else {
        scan
    }
}
fn scan_collate_ops(scan: *const sift_abi::PgNode) -> Result<f64, SiftError> {
    let q = index_qual_path(scan);
    let pi = query::tail::path_info(scan.cast_mut());
    let parent = pi.parent;
    let ri = query::rel_info(parent.cast());
    let tuples = ri.tuples;
    let coll = if node_tag(q) == TAG_INDEX_PATH {
        let pe = query::tail::path_extra(q.cast_mut());
        let ii = query::index_info(pe.outer);
        ii.collation as u32 // indexcollations[0]
    } else {
        0
    };
    let non_c = if coll != 0 {
        let ca = backend::sift_range::c_collation(coll as u64)?;
        ca == 0
    } else {
        false
    };
    Ok(collate_ops(non_c, tuples))
}
fn cached_index_cost(
    scan: *const sift_abi::PgNode,
    rows: f64,
    descents: f64,
) -> Result<f64, SiftError> {
    let p = pg_cost_params();
    let pi = query::tail::path_info(scan.cast_mut());
    let (parent, scan_total) = (pi.parent, pi.total);
    let q = index_qual_path(scan);
    if node_tag(q) == TAG_INDEX_PATH {
        let pe = query::tail::path_extra(q.cast_mut());
        let ii = query::index_info(pe.outer);
        let idx_oid = ii.oid;
        let fa = backend::sift_range::format_one_index(idx_oid)?;
        if fa != 0 {
            return Ok(scan_total);
        }
    }
    let ri = query::rel_info(parent.cast());
    let (pages, per_tuple) = (ri.pages as f64, ri.tuple_cost);
    let extra = scan_collate_ops(scan)?;
    Ok(cached_probe_cost(
        pages, rows, descents, scan_total, extra, per_tuple, &p,
    ))
}
fn under_wrappers(mut p: *const sift_abi::PgNode) -> *const sift_abi::PgNode {
    for _ in 0..32 {
        match node_tag(p) {
            TAG_LIMIT_PATH | TAG_PROJ_PATH | TAG_SUBQUERY_PATH | TAG_SORT_PATH
            | TAG_INCSORT_PATH | TAG_MEMOIZE_PATH => {
                let pe = query::tail::path_extra(p.cast_mut());
                p = pe.outer;
            }
            _ => return p,
        }
    }
    p
}
fn btree_scan_of(p: *const sift_abi::PgNode) -> *const sift_abi::PgNode {
    let q = index_qual_path(p);
    if node_tag(q) != TAG_INDEX_PATH {
        return ptr::null();
    }
    let pe = query::tail::path_extra(q.cast_mut());
    let ii = query::index_info(pe.outer);
    if (ii.am as u32) == BTREE_AM_OID {
        q
    } else {
        ptr::null()
    }
}
pub fn native_read_cost_rs(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *const sift_abi::HostRelOptInfo,
) -> Result<f64, SiftError> {
    let params = pg_cost_params();
    let ri = query::rel_info(rel.cast_mut().cast());
    let relid = ri.relid;
    let rel_pages = ri.pages as f64;
    let tblspc = ri.tablespace;
    let tuples = ri.tuples;
    let per_tuple = ri.tuple_cost;
    let p = ri.cheapest; // cheapest_total_path
    let pi = query::tail::path_info(p);
    let mut best = pi.total;
    let ip = if pi.params.is_null() {
        btree_scan_of(p)
    } else {
        ptr::null()
    };
    if !ip.is_null() {
        let pe = query::tail::path_extra(ip.cast_mut());
        let indexinfo = pe.outer;
        let indexclauses = pe.inner;
        let ii = query::index_info(indexinfo);
        let ix_pages = ii.pages as f64;
        let mut clauses: *mut sift_abi::PgList = ptr::null_mut();
        for i in 0..list_len(indexclauses) {
            let ic = list_nth(indexclauses, i);
            let mi = query::node_fields::restriction(ic);
            clauses = pg_lappend(clauses.cast(), mi)?.cast();
        }
        let sa = pg::clauselist_selectivity(
            root.cast(),
            clauses.cast(),
            relid as i64,
            0,
            core::ptr::null_mut(),
        )?;
        let sel = sa;
        pg_list_free(clauses)?;
        let rows = clamp_row_est(sel * tuples);
        let ipf = pg::pages_fetched(rows, rel_pages, ix_pages, root.cast())?;
        let pages = ipf;
        let tc = pg::page_costs(tblspc)?;
        let spc_random = tc.random;
        let extra = scan_collate_ops(p)?;
        best = native_btree_read_cost(NativeBtreeReadCostExactArgs {
            best,
            rows,
            rel_pages,
            pages_fetched: pages,
            spc_random,
            extra_ops: extra,
            per_row_qual: per_tuple,
            params: &params,
        });
    }
    Ok(best)
}
fn param_keyed(scan: *const sift_abi::PgNode) -> Result<bool, SiftError> {
    let q = index_qual_path(scan);
    let pi = query::tail::path_info(scan.cast_mut());
    if !pi.params.is_null() {
        return Ok(true);
    }
    if node_tag(q) != TAG_INDEX_PATH {
        return Ok(false);
    }
    let pe = query::tail::path_extra(q.cast_mut());
    let indexclauses = pe.inner;
    for i in 0..list_len(indexclauses) {
        let ic = list_nth(indexclauses, i);
        let mi = query::node_fields::index_clause(ic);
        let ex = backend::run::param_ids(mi)?;
        if !bms_is_empty(ex.cast()) {
            return Ok(true);
        }
    }
    Ok(false)
}
fn in_list_keys(ip: *const sift_abi::PgNode) -> Result<f64, SiftError> {
    let mut keys = 1.0f64;
    let pe = query::tail::path_extra(ip.cast_mut());
    let indexclauses = pe.inner;
    for i in 0..list_len(indexclauses) {
        let ic = list_nth(indexclauses, i);
        let mi = query::node_fields::index_clause(ic);
        let cl = mi;
        if node_tag(cl) == TAG_SAOP {
            let oi = query::tail::op_func_info(cl);
            let ca = backend::sift_range::const_array_len(list_nth(oi.args, 1))?;
            keys *= (ca as u32).max(1) as f64;
        }
    }
    Ok(keys)
}
pub fn probe_run_cost_rs(inner: *const sift_abi::PgNode) -> Result<f64, SiftError> {
    let scan = under_wrappers(inner);
    let ipi = query::tail::path_info(inner.cast_mut());
    if ipi.params.is_null() {
        return Ok(-1.0);
    }
    let ip = btree_scan_of(scan);
    if ip.is_null() || !param_keyed(scan)? {
        return Ok(-1.0);
    }
    let spi = query::tail::path_info(scan.cast_mut());
    let descents = in_list_keys(ip)?;
    let gc = query::guc_costs();
    let (cpu_op, cpu_tup, cpu_idx) = (gc.operator_cost, gc.tuple_cost, gc.index_cost);
    let base = cached_index_cost(scan, ipi.rows.min(spi.rows), descents)?;
    Ok(base
        + if descents > 1.0 {
            descents * (cpu_idx + cpu_tup)
        } else {
            0.0
        }
        + if scan != inner {
            SIFT_SUBSELECT_RUN_OPS * cpu_op
        } else {
            0.0
        })
}
fn passed_on(child: *const sift_abi::PgNode) -> *const sift_abi::PgNode {
    match node_tag(child) {
        TAG_PROJ_PATH
        | TAG_SORT_PATH
        | TAG_GATHER_PATH
        | TAG_GATHER_MERGE_PATH
        | TAG_SUBQUERY_PATH
        | TAG_AGG_PATH
        | TAG_UNIQUE_PATH => {
            let pe = query::tail::path_extra(child.cast_mut());
            pe.outer
        }
        _ => ptr::null(),
    }
}
fn whole_index_only(ip: *const sift_abi::PgNode) -> bool {
    let pi = query::tail::path_info(ip.cast_mut());
    if pi.tag != TAG_INDEX_ONLY_SCAN {
        return false;
    }
    let pe = query::tail::path_extra(ip.cast_mut());
    let indexclauses = pe.inner;
    for i in 0..list_len(indexclauses) {
        let ic = list_nth(indexclauses, i);
        if query::node_fields::index_column(ic) == 0 {
            return false;
        }
    }
    true
}
fn rel_scannable(
    root: *const sift_abi::HostPlannerInfo,
    rel: *const sift_abi::HostRelOptInfo,
) -> Result<bool, SiftError> {
    let ri = query::rel_info(rel.cast_mut().cast());
    let relid = ri.relid as i64;
    if !root.is_null() && relid > 0 {
        let pi = query::planner_info(root.cast_mut());
        if relid < pi.array_size {
            let rta = query::planner_rt(root.cast_mut(), relid as u64);
            let rti = query::rte_info(rta);
            if rti.kind == RTE_RELATION {
                let ca = backend::sift_range::scannable(rti.relid)?;
                return Ok(ca != 0);
            }
        }
    }
    let indexlist = ri.indexes;
    for i in 0..list_len(indexlist) {
        let ca = backend::sift_range::index_owned(list_nth(indexlist, i))?;
        if ca != 0 {
            return Ok(true);
        }
    }
    Ok(false)
}
pub fn dim_price(
    root: *const sift_abi::HostPlannerInfo,
    child: *const sift_abi::PgNode,
    keyed: bool,
    fact_relid: u32,
    fact: *const sift_abi::HostRelOptInfo,
) -> Result<f64, SiftError> {
    let pi = query::tail::path_info(child.cast_mut());
    let rel = pi.parent;
    let param_info = pi.params;
    let pathtype = pi.tag;
    let par_workers = pi.workers as i32;
    let child_rows = pi.rows;
    let child_startup = pi.startup;
    let child_total = pi.total;
    let sub = passed_on(child);
    if !sub.is_null() {
        let sc = dim_price(root, sub, keyed, fact_relid, fact)?;
        let spi = query::tail::path_info(sub.cast_mut());
        let sub_total = spi.total;
        return Ok(scale_discount(
            child_total,
            sub_total,
            (sub_total - sc).max(0.0),
        ));
    }
    let tag = node_tag(child);
    if tag == TAG_NEST_PATH || (fact_relid == 0 && (tag == TAG_MERGE_PATH || tag == TAG_HASH_PATH))
    {
        let pe = query::tail::path_extra(child.cast_mut());
        let outer = pe.outer;
        let inner = pe.inner;
        let run = if tag == TAG_NEST_PATH {
            probe_run_cost_rs(inner)?
        } else {
            -1.0
        };
        let opi = query::tail::path_info(outer);
        if run >= 0.0 {
            let gc = query::guc_costs();
            return Ok(dim_price(root, outer, keyed, fact_relid, fact)?
                + opi.rows * run
                + child_rows * gc.tuple_cost);
        }
        if fact_relid != 0 {
            return Ok(child_total);
        }
        let ipi = query::tail::path_info(inner);
        let oc = dim_price(root, outer, keyed, fact_relid, fact)?;
        let ic = dim_price(root, inner, keyed, fact_relid, fact)?;
        return Ok(scale_discount(
            child_total,
            opi.total + ipi.total,
            (opi.total - oc).max(0.0) + (ipi.total - ic).max(0.0),
        ));
    }
    let ri = query::rel_info(rel.cast());
    let rel_id = ri.relid as u32;
    if (fact_relid != 0 && rel_id == fact_relid)
        || (!fact.is_null() && {
            let fri = query::rel_info(fact.cast_mut().cast());
            rel_id == fri.relid as u32
        })
    {
        return Ok(child_total);
    }
    if tag == TAG_CUSTOM_PATH {
        let own = if is_agg_path_rs(child) {
            let ua = backend::sift_range::unforced_cost(child_total)?;
            ua
        } else {
            child_total
        };
        let pe = query::tail::path_extra(child.cast_mut());
        let cpaths = pe.outer;
        if !cpaths.is_null() {
            let (mut sum, mut raw) = (0.0, 0.0);
            for i in 0..list_len(cpaths) {
                let p = list_nth(cpaths, i);
                sum += dim_price(root, p, keyed, fact_relid, fact)?;
                let cpi = query::tail::path_info(p);
                raw += cpi.total;
            }
            return Ok(sum + (own - raw).max(0.0));
        }
        return Ok(own);
    }
    let ip = if param_info.is_null() {
        btree_scan_of(child)
    } else {
        ptr::null()
    };
    if !ip.is_null() {
        let ik = in_list_keys(ip)?;
        if ik > 1.0 {
            if keyed {
                let pe = query::tail::path_extra(ip.cast_mut());
                let ii = query::index_info(pe.outer);
                return cached_index_cost(child, child_rows, ik.min((ii.pages as f64).max(1.0)));
            }
            return Ok(child_total);
        }
        if whole_index_only(ip) {
            return cached_index_cost(child, child_rows, 1.0);
        }
    }
    let owned_ios =
        pathtype == TAG_INDEX_ONLY_SCAN && param_info.is_null() && tag == TAG_INDEX_PATH && {
            let pe = query::tail::path_extra(child.cast_mut());
            let ca = backend::sift_range::index_owned(pe.outer)?;
            ca != 0
        };
    if pathtype != TAG_SEQ_SCAN && !owned_ios {
        return Ok(child_total);
    }
    let rel_pages = ri.pages as f64;
    let rel_tuples = ri.tuples;
    if !fact.is_null() {
        let fri = query::rel_info(fact.cast_mut().cast());
        if dim_size_exceeds_fact(
            rel_pages,
            rel_tuples,
            fri.pages as f64,
            fri.tuples,
            rel_scannable(root, rel)?,
        ) {
            return Ok(child_total);
        }
    }
    if pathtype != TAG_SEQ_SCAN {
        return Ok(child_total.min(rel_read_cost_rs(rel)?));
    }
    let params = pg_cost_params();
    let div = if par_workers > 0 {
        let pa = backend::sift_range::participants(par_workers as i64)?;
        pa
    } else {
        1.0
    };
    let tc = pg::page_costs(ri.tablespace)?;
    Ok(dim_seq_cost(DimSeqCostExactArgs {
        total_cost: child_total,
        startup_cost: child_startup,
        tuples: rel_tuples,
        per_tuple: ri.tuple_cost,
        pages: rel_pages,
        spc_seq: tc.sequential,
        div,
        params: &params,
    }))
}
