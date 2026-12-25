//! Replaces `src/host_pg/plan_bridge_read.c`:
//! cached dimension read pricing, native probe costing, and equivalent-plan
//! cost comparison backed by `sift-cost` and `sift-planner`.

use core::ffi::c_void;
use core::ptr;

use sift_cost::{
    PlanCostSummary, cached_probe_cost_exact as cached_probe_cost,
    collate_ops_exact as collate_ops, dim_seq_cost_exact as dim_seq_cost, dim_size_exceeds_fact,
    fetch_cost_exact as fetch_cost, native_btree_read_cost_exact as native_btree_read_cost,
    plan_cached_probe_cost_exact as plan_cached_probe_cost, plan_equiv_cost, plan_no_costlier,
    plan_no_costlier_plain, rel_read_cost_exact as rel_read_cost,
    scale_discount_exact as scale_discount,
};
use sift_host::SiftError;
use sift_plan_ir::{PathCost, PgCostParams};

use super::core_bridge::snapshot_cost_params;
use super::misc_plan::{has_agg_spec_rs, is_agg_path_rs};
use super::{
    PB_CALL_DIM_COST, PB_CALL_NATIVE_READ_COST, PB_CALL_PROBE_RUN_COST, PB_CALL_READ_COST,
    PB_CALL_REL_READ_COST, PB_CALL_SCOPE_JOIN_COST, PBO_CAT_OID, PBO_EXPR_EXTRACT, PBO_MEM,
    PBO_PLAN_QUAL_SEL, PBO_SELECTIVITY, PBO_SIFT_PLAN_CALL, PBO_SYSCACHE, PBQ_GUC_COSTS,
    PBQ_INDEX_INFO, PBQ_MISC_NODE_INFO, PBQ_OP_FUNC_INFO, PBQ_PATH_EXTRA, PBQ_PATH_INFO,
    PBQ_PLAN_EXTRA, PBQ_PLAN_INFO, PBQ_PLANNER_INFO, PBQ_PLANNER_RT, PBQ_PSTMT_INFO, PBQ_REL_INFO,
    PBQ_REL_LISTS, PBQ_RTE_INFO, PBQ_VAR_INFO, SiftPbLeafArgs, TAG_AGG, TAG_AGG_PATH, TAG_APPEND,
    TAG_BITMAP_HEAP_PATH, TAG_BITMAP_HEAP_SCAN, TAG_BITMAP_INDEX_SCAN, TAG_CTE_SCAN,
    TAG_CUSTOM_PATH, TAG_CUSTOM_SCAN, TAG_FUNCTION_SCAN, TAG_GATHER_MERGE_PATH, TAG_GATHER_PATH,
    TAG_HASH, TAG_HASH_PATH, TAG_HASHJOIN, TAG_INCSORT_PATH, TAG_INDEX_ONLY_SCAN, TAG_INDEX_PATH,
    TAG_INDEX_SCAN, TAG_LIMIT, TAG_LIMIT_PATH, TAG_MATERIAL, TAG_MEMOIZE, TAG_MEMOIZE_PATH,
    TAG_MERGE_APPEND, TAG_MERGE_PATH, TAG_MERGEJOIN, TAG_NEST_PATH, TAG_NESTLOOP, TAG_OPEXPR,
    TAG_PROJ_PATH, TAG_RESULT, TAG_SAOP, TAG_SEQ_SCAN, TAG_SORT, TAG_SORT_PATH, TAG_SUBQUERY_PATH,
    TAG_SUBQUERY_SCAN, TAG_UNIQUE, TAG_UNIQUE_PATH, TAG_VAR, bms_is_empty, list_len, list_nth,
    node_tag, pb_op, pb_q, pg_cat_oid, pg_lappend, pg_list_free, pg_mcxt_delete, pg_mcxt_switch,
};

const BTREE_AM_OID: u32 = 403;
const SIFT_SUBSELECT_RUN_OPS: f64 = 60.0;
const OUTER_VAR: u32 = (-2i32) as u32;
const INNER_VAR: u32 = (-1i32) as u32;
const JOIN_INNER: u64 = 0;
const JOIN_SEMI: u64 = 4;
const RTE_RELATION: u64 = 0;
const RTE_FUNCTION: u64 = 3;
const F_JSONB_EACH: u64 = 3208;
const F_JSONB_EACH_TEXT: u64 = 3932;
const F_JSONB_ARRAY_ELEMENTS: u64 = 3219;
const F_JSONB_ARRAY_ELEMENTS_TEXT: u64 = 3465;
const F_JSONB_TO_RECORDSET: u64 = 3491;

pub(crate) fn pg_cost_params() -> PgCostParams {
    PgCostParams::from(snapshot_cost_params())
}

pub(crate) fn clamp_row_est(nrows: f64) -> f64 {
    if nrows <= 1.0 { 1.0 } else { nrows.round() }
}

/// Direct C-ABI replacement for `sift_agg_fetch_cost`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_agg_fetch_cost(is_table: bool) -> f64 {
    fetch_cost(is_table, &pg_cost_params())
}

pub(crate) fn rel_read_cost_rs(rel: *const c_void) -> Result<f64, SiftError> {
    let p = pg_cost_params();
    let ri = super::pb_q1(PBQ_REL_INFO, rel.cast_mut());
    let pages = ri.u[3] as f64;
    let tblspc = ri.u[4];
    let tuples = ri.d[0];
    let restrict_startup = ri.d[3];
    let restrict_per_tuple = ri.d[4];

    let mut tc = SiftPbLeafArgs::default();
    tc.u[0] = 0; // get_tablespace_page_costs
    tc.u[1] = tblspc;
    pb_op(PBO_SELECTIVITY, &mut tc)?;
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
        let pe = super::pb_q1(PBQ_PATH_EXTRA, scan.cast_mut());
        pe.p[0]
    } else {
        scan
    }
}

fn scan_collate_ops(scan: *const c_void) -> Result<f64, SiftError> {
    let q = index_qual_path(scan);
    let pi = super::pb_q1(PBQ_PATH_INFO, scan.cast_mut());
    let parent = pi.p[0];
    let ri = super::pb_q1(PBQ_REL_INFO, parent);
    let tuples = ri.d[0];

    let coll = if node_tag(q) == TAG_INDEX_PATH {
        let pe = super::pb_q1(PBQ_PATH_EXTRA, q.cast_mut());
        let mut ii = SiftPbLeafArgs::default();
        ii.p[0] = pe.p[0]; // indexinfo
        pb_q(PBQ_INDEX_INFO, &mut ii);
        ii.u[4] as u32 // indexcollations[0]
    } else {
        0
    };
    let non_c = if coll != 0 {
        let mut ca = SiftPbLeafArgs::default();
        ca.u[0] = 8; // sift_collate_is_c(coll)
        ca.u[1] = coll as u64;
        pb_op(PBO_SIFT_PLAN_CALL, &mut ca)?;
        ca.u[0] == 0
    } else {
        false
    };
    Ok(collate_ops(non_c, tuples))
}

fn cached_index_cost(scan: *const c_void, rows: f64, descents: f64) -> Result<f64, SiftError> {
    let p = pg_cost_params();
    let pi = super::pb_q1(PBQ_PATH_INFO, scan.cast_mut());
    let parent = pi.p[0];
    let scan_total = pi.d[2];
    let q = index_qual_path(scan);
    if node_tag(q) == TAG_INDEX_PATH {
        let pe = super::pb_q1(PBQ_PATH_EXTRA, q.cast_mut());
        let ii = super::pb_q1(PBQ_INDEX_INFO, pe.p[0]);
        let idx_oid = ii.u[0];
        let mut fa = SiftPbLeafArgs::default();
        fa.u[0] = 9; // sift_tbl_is_f1_oid(IndexGetRelation(idx_oid, false))
        fa.u[1] = idx_oid;
        pb_op(PBO_SIFT_PLAN_CALL, &mut fa)?;
        if fa.u[0] != 0 {
            return Ok(scan_total);
        }
    }
    let ri = super::pb_q1(PBQ_REL_INFO, parent);
    let pages = ri.u[3] as f64;
    let per_tuple = ri.d[4];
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
                let pe = super::pb_q1(PBQ_PATH_EXTRA, p.cast_mut());
                p = pe.p[0];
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
    let pe = super::pb_q1(PBQ_PATH_EXTRA, q.cast_mut());
    let ii = super::pb_q1(PBQ_INDEX_INFO, pe.p[0]);
    if (ii.u[1] as u32) == BTREE_AM_OID {
        q
    } else {
        ptr::null()
    }
}

pub(crate) fn native_read_cost_rs(root: *mut c_void, rel: *const c_void) -> Result<f64, SiftError> {
    let params = pg_cost_params();
    let ri = super::pb_q1(PBQ_REL_INFO, rel.cast_mut());
    let relid = ri.u[1];
    let rel_pages = ri.u[3] as f64;
    let tblspc = ri.u[4];
    let tuples = ri.d[0];
    let per_tuple = ri.d[4];
    let p = ri.p[5]; // cheapest_total_path
    let pi = super::pb_q1(PBQ_PATH_INFO, p);
    let mut best = pi.d[2];
    let ip = if pi.p[1].is_null() {
        btree_scan_of(p)
    } else {
        ptr::null()
    };
    if !ip.is_null() {
        let pe = super::pb_q1(PBQ_PATH_EXTRA, ip.cast_mut());
        let indexinfo = pe.p[0];
        let indexclauses = pe.p[1];
        let ii = super::pb_q1(PBQ_INDEX_INFO, indexinfo);
        let ix_pages = ii.u[2] as f64;

        let mut clauses: *mut c_void = ptr::null_mut();
        for i in 0..list_len(indexclauses) {
            let ic = list_nth(indexclauses, i);
            let mi = super::pb_q_sub(PBQ_MISC_NODE_INFO, ic, 0);
            clauses = pg_lappend(clauses, mi.p[0])?;
        }
        let mut sa = SiftPbLeafArgs::default();
        sa.u[0] = 1; // clauselist_selectivity(root, clauses, relid, JOIN_INNER, NULL)
        sa.p[0] = root;
        sa.p[1] = clauses;
        sa.i[0] = relid as i64;
        pb_op(PBO_SELECTIVITY, &mut sa)?;
        let sel = sa.d[0];
        pg_list_free(clauses)?;
        let rows = clamp_row_est(sel * tuples);

        let mut ipf = SiftPbLeafArgs::default();
        ipf.u[0] = 2; // index_pages_fetched(rows, rel_pages, ix_pages, root)
        ipf.p[0] = root;
        ipf.d[0] = rows;
        ipf.d[1] = rel_pages;
        ipf.d[2] = ix_pages;
        pb_op(PBO_SELECTIVITY, &mut ipf)?;
        let pages = ipf.d[0];

        let mut tc = SiftPbLeafArgs::default();
        tc.u[0] = 0;
        tc.u[1] = tblspc;
        pb_op(PBO_SELECTIVITY, &mut tc)?;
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
    let pi = super::pb_q1(PBQ_PATH_INFO, scan.cast_mut());
    if !pi.p[1].is_null() {
        return Ok(true);
    }
    if node_tag(q) != TAG_INDEX_PATH {
        return Ok(false);
    }
    let pe = super::pb_q1(PBQ_PATH_EXTRA, q.cast_mut());
    let indexclauses = pe.p[1];
    for i in 0..list_len(indexclauses) {
        let ic = list_nth(indexclauses, i);
        let mi = super::pb_q_sub(PBQ_MISC_NODE_INFO, ic, 1);
        let ex = super::pb_op1(PBO_EXPR_EXTRACT, 3, mi.p[0])?;
        if !bms_is_empty(ex.p[0]) {
            return Ok(true);
        }
    }
    Ok(false)
}

fn in_list_keys(ip: *const c_void) -> Result<f64, SiftError> {
    let mut keys = 1.0f64;
    let pe = super::pb_q1(PBQ_PATH_EXTRA, ip.cast_mut());
    let indexclauses = pe.p[1];
    for i in 0..list_len(indexclauses) {
        let ic = list_nth(indexclauses, i);
        let mi = super::pb_q_sub(PBQ_MISC_NODE_INFO, ic, 1);
        let cl = mi.p[0];
        if node_tag(cl) == TAG_SAOP {
            let oi = super::pb_q1(PBQ_OP_FUNC_INFO, cl);
            let ca = super::pb_op1(PBO_SIFT_PLAN_CALL, 10, list_nth(oi.p[0], 1))?;
            keys *= (ca.u[0] as u32).max(1) as f64;
        }
    }
    Ok(keys)
}

pub(crate) fn probe_run_cost_rs(inner: *const c_void) -> Result<f64, SiftError> {
    let scan = under_wrappers(inner);
    let ipi = super::pb_q1(PBQ_PATH_INFO, inner.cast_mut());
    if ipi.p[1].is_null() {
        return Ok(-1.0);
    }
    let ip = btree_scan_of(scan);
    if ip.is_null() || !param_keyed(scan)? {
        return Ok(-1.0);
    }
    let spi = super::pb_q1(PBQ_PATH_INFO, scan.cast_mut());
    let descents = in_list_keys(ip)?;
    let gc = super::pb_q0(PBQ_GUC_COSTS);
    let cpu_op = gc.d[0];
    let cpu_tup = gc.d[1];
    let cpu_idx = gc.d[2];
    let base = cached_index_cost(scan, ipi.d[0].min(spi.d[0]), descents)?;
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
            let pe = super::pb_q1(PBQ_PATH_EXTRA, child.cast_mut());
            pe.p[0]
        }
        _ => ptr::null(),
    }
}

fn whole_index_only(ip: *const c_void) -> bool {
    let pi = super::pb_q1(PBQ_PATH_INFO, ip.cast_mut());
    if pi.u[0] != TAG_INDEX_ONLY_SCAN {
        return false;
    }
    let pe = super::pb_q1(PBQ_PATH_EXTRA, ip.cast_mut());
    let indexclauses = pe.p[1];
    for i in 0..list_len(indexclauses) {
        let ic = list_nth(indexclauses, i);
        let mut mi = SiftPbLeafArgs::default();
        mi.p[0] = ic;
        mi.u[0] = 2; // IndexClause.indexcol
        if pb_q(PBQ_MISC_NODE_INFO, &mut mi) == 0 {
            return false;
        }
    }
    true
}

fn rel_scannable(root: *const c_void, rel: *const c_void) -> Result<bool, SiftError> {
    let ri = super::pb_q1(PBQ_REL_INFO, rel.cast_mut());
    let relid = ri.u[1] as i64;
    if !root.is_null() && relid > 0 {
        let pi = super::pb_q1(PBQ_PLANNER_INFO, root.cast_mut());
        if relid < pi.i[0] {
            let rta = super::pb_q_sub(PBQ_PLANNER_RT, root.cast_mut(), relid as u64);
            let rti = super::pb_q1(PBQ_RTE_INFO, rta.p[0]);
            if rti.u[0] == RTE_RELATION {
                let mut ca = SiftPbLeafArgs::default();
                ca.u[0] = 11; // sift_agg_rel_scannable(rte->relid)
                ca.u[1] = rti.u[3];
                pb_op(PBO_SIFT_PLAN_CALL, &mut ca)?;
                return Ok(ca.u[0] != 0);
            }
        }
    }
    let indexlist = ri.p[4];
    for i in 0..list_len(indexlist) {
        let ca = super::pb_op1(PBO_SIFT_PLAN_CALL, 12, list_nth(indexlist, i))?;
        if ca.u[0] != 0 {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(crate) fn dim_price(
    root: *const c_void,
    child: *const c_void,
    keyed: bool,
    fact_relid: u32,
    fact: *const c_void,
) -> Result<f64, SiftError> {
    let pi = super::pb_q1(PBQ_PATH_INFO, child.cast_mut());
    let rel = pi.p[0];
    let param_info = pi.p[1];
    let pathtype = pi.u[0];
    let par_workers = pi.i[0] as i32;
    let child_rows = pi.d[0];
    let child_startup = pi.d[1];
    let child_total = pi.d[2];

    let sub = passed_on(child);
    if !sub.is_null() {
        let sc = dim_price(root, sub, keyed, fact_relid, fact)?;
        let spi = super::pb_q1(PBQ_PATH_INFO, sub.cast_mut());
        let sub_total = spi.d[2];
        return Ok(scale_discount(
            child_total,
            sub_total,
            (sub_total - sc).max(0.0),
        ));
    }

    let tag = node_tag(child);
    if tag == TAG_NEST_PATH || (fact_relid == 0 && (tag == TAG_MERGE_PATH || tag == TAG_HASH_PATH))
    {
        let pe = super::pb_q1(PBQ_PATH_EXTRA, child.cast_mut());
        let outer = pe.p[0];
        let inner = pe.p[1];
        let run = if tag == TAG_NEST_PATH {
            probe_run_cost_rs(inner)?
        } else {
            -1.0
        };
        let opi = super::pb_q1(PBQ_PATH_INFO, outer);
        if run >= 0.0 {
            let gc = super::pb_q0(PBQ_GUC_COSTS);
            return Ok(dim_price(root, outer, keyed, fact_relid, fact)?
                + opi.d[0] * run
                + child_rows * gc.d[1]);
        }
        if fact_relid != 0 {
            return Ok(child_total);
        }
        let ipi = super::pb_q1(PBQ_PATH_INFO, inner);
        let oc = dim_price(root, outer, keyed, fact_relid, fact)?;
        let ic = dim_price(root, inner, keyed, fact_relid, fact)?;
        return Ok(scale_discount(
            child_total,
            opi.d[2] + ipi.d[2],
            (opi.d[2] - oc).max(0.0) + (ipi.d[2] - ic).max(0.0),
        ));
    }

    let ri = super::pb_q1(PBQ_REL_INFO, rel);
    let rel_id = ri.u[1] as u32;
    if (fact_relid != 0 && rel_id == fact_relid)
        || (!fact.is_null() && {
            let fri = super::pb_q1(PBQ_REL_INFO, fact.cast_mut());
            rel_id == fri.u[1] as u32
        })
    {
        return Ok(child_total);
    }

    if tag == TAG_CUSTOM_PATH {
        let own = if is_agg_path_rs(child) {
            let mut ua = SiftPbLeafArgs::default();
            ua.u[0] = 13; // sift_agg_unforced(child_total)
            ua.d[0] = child_total;
            pb_op(PBO_SIFT_PLAN_CALL, &mut ua)?;
            ua.d[0]
        } else {
            child_total
        };
        let pe = super::pb_q1(PBQ_PATH_EXTRA, child.cast_mut());
        let cpaths = pe.p[0];
        if !cpaths.is_null() {
            let (mut sum, mut raw) = (0.0, 0.0);
            for i in 0..list_len(cpaths) {
                let p = list_nth(cpaths, i);
                sum += dim_price(root, p, keyed, fact_relid, fact)?;
                let cpi = super::pb_q1(PBQ_PATH_INFO, p);
                raw += cpi.d[2];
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
                let pe = super::pb_q1(PBQ_PATH_EXTRA, ip.cast_mut());
                let ii = super::pb_q1(PBQ_INDEX_INFO, pe.p[0]);
                return cached_index_cost(child, child_rows, ik.min((ii.u[2] as f64).max(1.0)));
            }
            return Ok(child_total);
        }
        if whole_index_only(ip) {
            return cached_index_cost(child, child_rows, 1.0);
        }
    }

    let owned_ios =
        pathtype == TAG_INDEX_ONLY_SCAN && param_info.is_null() && tag == TAG_INDEX_PATH && {
            let pe = super::pb_q1(PBQ_PATH_EXTRA, child.cast_mut());
            let ca = super::pb_op1(PBO_SIFT_PLAN_CALL, 12, pe.p[0])?;
            ca.u[0] != 0
        };
    if pathtype != TAG_SEQ_SCAN && !owned_ios {
        return Ok(child_total);
    }
    let rel_pages = ri.u[3] as f64;
    let rel_tuples = ri.d[0];
    if !fact.is_null() {
        let fri = super::pb_q1(PBQ_REL_INFO, fact.cast_mut());
        if dim_size_exceeds_fact(
            rel_pages,
            rel_tuples,
            fri.u[3] as f64,
            fri.d[0],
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
        pb_op(PBO_SIFT_PLAN_CALL, &mut pa)?;
        pa.d[0]
    } else {
        1.0
    };
    let mut tc = SiftPbLeafArgs::default();
    tc.u[0] = 0;
    tc.u[1] = ri.u[4];
    pb_op(PBO_SELECTIVITY, &mut tc)?;
    Ok(dim_seq_cost(
        child_total,
        child_startup,
        rel_tuples,
        ri.d[4],
        rel_pages,
        tc.d[1],
        div,
        &params,
    ))
}
