//! Replaces `src/host_pg/plan_bridge_read.c`:
//! cached dimension read pricing, native probe costing, and equivalent-plan
//! cost comparison backed by `sift-cost` and `sift-planner`.

use super::backend;
use super::backend::query;
use crate::plan::pb::leaf_helpers::{pb_op_run, pb_op1};
use core::ffi::c_void;
use core::ptr;

use sift_cost::{
    cached_probe_cost_exact as cached_probe_cost, collate_ops_exact as collate_ops,
    dim_seq_cost_exact as dim_seq_cost, dim_size_exceeds_fact, fetch_cost_exact as fetch_cost,
    native_btree_read_cost_exact as native_btree_read_cost, rel_read_cost_exact as rel_read_cost,
    scale_discount_exact as scale_discount,
};
use sift_host::SiftError;
use sift_plan_ir::PgCostParams;

use super::core_bridge::snapshot_cost_params;
use super::misc_plan::is_agg_path_rs;
use super::{
    PB_TAG_AGG_PATH as TAG_AGG_PATH, PB_TAG_BITMAP_HEAP_PATH as TAG_BITMAP_HEAP_PATH,
    PB_TAG_CUSTOM_PATH as TAG_CUSTOM_PATH, PB_TAG_GATHER_MERGE_PATH as TAG_GATHER_MERGE_PATH,
    PB_TAG_HASH_PATH as TAG_HASH_PATH, PB_TAG_INCSORT_PATH as TAG_INCSORT_PATH,
    PB_TAG_INDEX_ONLY_SCAN as TAG_INDEX_ONLY_SCAN, PB_TAG_INDEX_PATH as TAG_INDEX_PATH,
    PB_TAG_LIMIT_PATH as TAG_LIMIT_PATH, PB_TAG_MEMOIZE_PATH as TAG_MEMOIZE_PATH,
    PB_TAG_MERGE_PATH as TAG_MERGE_PATH, PB_TAG_NEST_PATH as TAG_NEST_PATH,
    PB_TAG_PROJ_PATH as TAG_PROJ_PATH, PB_TAG_SAOP as TAG_SAOP, PB_TAG_SEQ_SCAN as TAG_SEQ_SCAN,
    PB_TAG_SORT_PATH as TAG_SORT_PATH, SiftPbLeafArgs, TAG_GATHER_PATH, TAG_SUBQUERY_PATH,
    TAG_UNIQUE_PATH, bms_is_empty, list_len, list_nth, node_tag, pg_lappend, pg_list_free,
};

use crate::plan::consts::{
    BTREE_AM_OID, RTE_RELATION_WORD as RTE_RELATION, SIFT_SUBSELECT_RUN_OPS,
};

pub fn pg_cost_params() -> PgCostParams {
    PgCostParams::from(snapshot_cost_params())
}

pub fn clamp_row_est(nrows: f64) -> f64 {
    if nrows <= 1.0 { 1.0 } else { nrows.round() }
}

/// Direct C-ABI replacement for `sift_agg_fetch_cost`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_agg_fetch_cost(is_table: bool) -> f64 {
    fetch_cost(is_table, &pg_cost_params())
}

pub fn rel_read_cost_rs(rel: *const c_void) -> Result<f64, SiftError> {
    let p = pg_cost_params();
    let ri = query::rel_info(rel.cast_mut());
    let pages = ri.pages as f64;
    let tblspc = ri.tablespace;
    let tuples = ri.tuples;
    let restrict_startup = ri.startup_cost;
    let restrict_per_tuple = ri.tuple_cost;

    let tc = pb_op_run(
        backend::core_ops::tail::selectivity,
        SiftPbLeafArgs::default().with_u(&[0, tblspc]),
    )?;
    let spc_seq = tc.d[1];
    Ok(rel_read_cost(
        pages,
        spc_seq,
        restrict_startup,
        tuples,
        restrict_per_tuple,
        &p,
    ))
}

fn index_qual_path(scan: *const c_void) -> *const c_void {
    if node_tag(scan) == TAG_BITMAP_HEAP_PATH {
        let pe = query::tail::path_extra(scan.cast_mut());
        pe.outer
    } else {
        scan
    }
}

fn scan_collate_ops(scan: *const c_void) -> Result<f64, SiftError> {
    let q = index_qual_path(scan);
    let pi = query::tail::path_info(scan.cast_mut());
    let parent = pi.parent;
    let ri = query::rel_info(parent);
    let tuples = ri.tuples;

    let coll = if node_tag(q) == TAG_INDEX_PATH {
        let pe = query::tail::path_extra(q.cast_mut());
        let ii = query::index_info(pe.outer);
        ii.collation as u32 // indexcollations[0]
    } else {
        0
    };
    let non_c = if coll != 0 {
        let mut ca = SiftPbLeafArgs::default();
        ca.u[0] = 8; // sift_collate_is_c(coll)
        ca.u[1] = coll as u64;
        backend::sift_range::op_sift_call(&mut ca)?;
        ca.u[0] == 0
    } else {
        false
    };
    Ok(collate_ops(non_c, tuples))
}

fn cached_index_cost(scan: *const c_void, rows: f64, descents: f64) -> Result<f64, SiftError> {
    let p = pg_cost_params();
    let pi = query::tail::path_info(scan.cast_mut());
    let parent = pi.parent;
    let scan_total = pi.total;
    let q = index_qual_path(scan);
    if node_tag(q) == TAG_INDEX_PATH {
        let pe = query::tail::path_extra(q.cast_mut());
        let ii = query::index_info(pe.outer);
        let idx_oid = ii.oid;
        let mut fa = SiftPbLeafArgs::default();
        fa.u[0] = 9; // sift_tbl_is_f1_oid(IndexGetRelation(idx_oid, false))
        fa.u[1] = idx_oid;
        backend::sift_range::op_sift_call(&mut fa)?;
        if fa.u[0] != 0 {
            return Ok(scan_total);
        }
    }
    let ri = query::rel_info(parent);
    let pages = ri.pages as f64;
    let per_tuple = ri.tuple_cost;
    let extra = scan_collate_ops(scan)?;
    Ok(cached_probe_cost(
        pages, rows, descents, scan_total, extra, per_tuple, &p,
    ))
}

fn under_wrappers(mut p: *const c_void) -> *const c_void {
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

fn btree_scan_of(p: *const c_void) -> *const c_void {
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

pub fn native_read_cost_rs(root: *mut c_void, rel: *const c_void) -> Result<f64, SiftError> {
    let params = pg_cost_params();
    let ri = query::rel_info(rel.cast_mut());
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

        let mut clauses: *mut c_void = ptr::null_mut();
        for i in 0..list_len(indexclauses) {
            let ic = list_nth(indexclauses, i);
            let mi = query::node_fields::restriction(ic);
            clauses = pg_lappend(clauses, mi)?;
        }
        let mut sa = SiftPbLeafArgs::default();
        sa.u[0] = 1; // clauselist_selectivity(root, clauses, relid, JOIN_INNER, NULL)
        sa.p[0] = root;
        sa.p[1] = clauses;
        sa.i[0] = relid as i64;
        backend::core_ops::tail::selectivity(&mut sa)?;
        let sel = sa.d[0];
        pg_list_free(clauses)?;
        let rows = clamp_row_est(sel * tuples);

        let mut ipf = SiftPbLeafArgs::default();
        ipf.u[0] = 2; // index_pages_fetched(rows, rel_pages, ix_pages, root)
        ipf.p[0] = root;
        ipf.d[0] = rows;
        ipf.d[1] = rel_pages;
        ipf.d[2] = ix_pages;
        backend::core_ops::tail::selectivity(&mut ipf)?;
        let pages = ipf.d[0];

        let mut tc = SiftPbLeafArgs::default();
        tc.u[0] = 0;
        tc.u[1] = tblspc;
        backend::core_ops::tail::selectivity(&mut tc)?;
        let spc_random = tc.d[0];
        let extra = scan_collate_ops(p)?;
        best = native_btree_read_cost(
            best, rows, rel_pages, pages, spc_random, extra, per_tuple, &params,
        );
    }
    Ok(best)
}

fn param_keyed(scan: *const c_void) -> Result<bool, SiftError> {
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
        let ex = pb_op1(backend::core_ops::expr_extract, 3, mi)?;
        if !bms_is_empty(ex.p[0]) {
            return Ok(true);
        }
    }
    Ok(false)
}

fn in_list_keys(ip: *const c_void) -> Result<f64, SiftError> {
    let mut keys = 1.0f64;
    let pe = query::tail::path_extra(ip.cast_mut());
    let indexclauses = pe.inner;
    for i in 0..list_len(indexclauses) {
        let ic = list_nth(indexclauses, i);
        let mi = query::node_fields::index_clause(ic);
        let cl = mi;
        if node_tag(cl) == TAG_SAOP {
            let oi = query::tail::op_func_info(cl);
            let ca = pb_op1(backend::sift_range::op_sift_call, 10, list_nth(oi.args, 1))?;
            keys *= (ca.u[0] as u32).max(1) as f64;
        }
    }
    Ok(keys)
}

pub fn probe_run_cost_rs(inner: *const c_void) -> Result<f64, SiftError> {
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
    let cpu_op = gc.operator_cost;
    let cpu_tup = gc.tuple_cost;
    let cpu_idx = gc.index_cost;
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

fn passed_on(child: *const c_void) -> *const c_void {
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

fn whole_index_only(ip: *const c_void) -> bool {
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

fn rel_scannable(root: *const c_void, rel: *const c_void) -> Result<bool, SiftError> {
    let ri = query::rel_info(rel.cast_mut());
    let relid = ri.relid as i64;
    if !root.is_null() && relid > 0 {
        let pi = query::planner_info(root.cast_mut());
        if relid < pi.array_size {
            let rta = query::planner_rt(root.cast_mut(), relid as u64);
            let rti = query::rte_info(rta);
            if rti.kind == RTE_RELATION {
                let mut ca = SiftPbLeafArgs::default();
                ca.u[0] = 11; // sift_agg_rel_scannable(rte->relid)
                ca.u[1] = rti.relid;
                backend::sift_range::op_sift_call(&mut ca)?;
                return Ok(ca.u[0] != 0);
            }
        }
    }
    let indexlist = ri.indexes;
    for i in 0..list_len(indexlist) {
        let ca = pb_op1(
            backend::sift_range::op_sift_call,
            12,
            list_nth(indexlist, i),
        )?;
        if ca.u[0] != 0 {
            return Ok(true);
        }
    }
    Ok(false)
}

pub fn dim_price(
    root: *const c_void,
    child: *const c_void,
    keyed: bool,
    fact_relid: u32,
    fact: *const c_void,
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

    let ri = query::rel_info(rel);
    let rel_id = ri.relid as u32;
    if (fact_relid != 0 && rel_id == fact_relid)
        || (!fact.is_null() && {
            let fri = query::rel_info(fact.cast_mut());
            rel_id == fri.relid as u32
        })
    {
        return Ok(child_total);
    }

    if tag == TAG_CUSTOM_PATH {
        let own = if is_agg_path_rs(child) {
            let mut ua = SiftPbLeafArgs::default();
            ua.u[0] = 13; // sift_agg_unforced(child_total)
            ua.d[0] = child_total;
            backend::sift_range::op_sift_call(&mut ua)?;
            ua.d[0]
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
            let ca = pb_op1(backend::sift_range::op_sift_call, 12, pe.outer)?;
            ca.u[0] != 0
        };
    if pathtype != TAG_SEQ_SCAN && !owned_ios {
        return Ok(child_total);
    }
    let rel_pages = ri.pages as f64;
    let rel_tuples = ri.tuples;
    if !fact.is_null() {
        let fri = query::rel_info(fact.cast_mut());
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
        let mut pa = SiftPbLeafArgs::default();
        pa.u[0] = 14; // sift_agg_par_participants(par_workers)
        pa.i[0] = par_workers as i64;
        backend::sift_range::op_sift_call(&mut pa)?;
        pa.d[0]
    } else {
        1.0
    };
    let mut tc = SiftPbLeafArgs::default();
    tc.u[0] = 0;
    tc.u[1] = ri.tablespace;
    backend::core_ops::tail::selectivity(&mut tc)?;
    Ok(dim_seq_cost(
        child_total,
        child_startup,
        rel_tuples,
        ri.tuple_cost,
        rel_pages,
        tc.d[1],
        div,
        &params,
    ))
}
