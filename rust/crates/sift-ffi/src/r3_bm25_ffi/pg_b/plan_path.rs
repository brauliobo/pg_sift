//! BM25 index cost estimation, Sift BM25 Search / Count path costing & builders,
//! and CustomScan plan builders (migrated from `src/host_pg/bm25_plan_path.c`).

use core::ffi::c_void;
use core::ptr;

use sift_bm25::planner_cost::{
    ScanPathCostIn, bounds_tie, compute_count_path_costs, compute_keyed_path_costs,
    compute_push_window, compute_scan_path_costs, generic_query_sel as rs_generic_query_sel,
    scan_cost_docs_math, scan_workers_admit,
};
use sift_bm25::planner_math::compute_bm25_index_work;
use sift_bm25::planner_rules::plan_use_limit_params;
use sift_host::SiftError;

use super::plan_ast::{
    NT_OPEXPR, SIFT_ATTR_MAXCOLS, SIFT_MODE_COUNT, SIFT_MODE_RANKED, SIFT_NPRIV, SIFT_PRIV_GATE,
    SIFT_PRIV_GATE_TO, SIFT_PRIV_K, SIFT_PRIV_MODE, bms_is_singleton, copy_object, list_append,
    list_append_unique, list_concat, list_copy, list_copy_head, list_len, list_nth,
    make_float8_const, make_int4_const, make_int8_const, make_oid_const, node_inspect,
    planner_globals, rel_info, root_info,
};
use super::plan_attr::{FilterEst, filter_estimate, filter_plan_deps};
use super::plan_match::{
    KeyedOrder, cuts_from_above, is_partition, param_limits, reads_score_of, rel_secured,
    scan_limit, scan_match_clause, score_exprs, score_walker_collect,
};
use super::{Bm25PgCall, pg_op};

const PG_BLCKSZ_F64: f64 = sift_abi::pg::BLCKSZ as f64;
const UNKNOWN_QUERY_SEL: f64 = 0.1;
const SIFT_PAR_HIT_SIZE: f64 = 24.0;
const SIFT_TABLE_VET_OPS: f64 = 8.0;
const RELOPT_BASEREL: i64 = 0;

#[derive(Copy, Clone, Default)]
pub(crate) struct IndexWork {
    pub cost: f64,
    pub dict_cost: f64,
    pub pages: f64,
    pub est_docs: f64,
    pub est_postings: f64,
    pub known: bool,
}

#[derive(Copy, Clone, Default)]
pub(crate) struct ScanCost {
    pub idx: IndexWork,
    pub docs: f64,
    pub qual: f64,
    pub tuple: f64,
    pub page: f64,
    pub pass: f64,
}

#[derive(Copy, Clone, Default)]
pub(crate) struct ScanEst {
    pub sc: ScanCost,
    pub fe: FilterEst,
}

#[derive(Copy, Clone)]
pub(crate) struct ScanCand {
    pub index: *mut c_void,
    pub queries: *mut c_void,
    pub residual: *mut c_void,
    pub late_k: i64,
    pub late_rows: i64,
    pub attr: *mut c_void,
    pub attr_params: *mut c_void,
    pub attr_sel: f64,
    pub attr_all: bool,
    pub semi: *mut c_void,
    pub semi_rels: *mut c_void,
    pub ngroup_cols: usize,
    pub group_col: [i32; SIFT_ATTR_MAXCOLS],
    pub group_attno: [i16; SIFT_ATTR_MAXCOLS],
    pub group_type: [u32; SIFT_ATTR_MAXCOLS],
    pub group_exprs: *mut c_void,
}

impl Default for ScanCand {
    fn default() -> Self {
        Self {
            index: ptr::null_mut(),
            queries: ptr::null_mut(),
            residual: ptr::null_mut(),
            late_k: 0,
            late_rows: 0,
            attr: ptr::null_mut(),
            attr_params: ptr::null_mut(),
            attr_sel: 1.0,
            attr_all: false,
            semi: ptr::null_mut(),
            semi_rels: ptr::null_mut(),
            ngroup_cols: 0,
            group_col: [0; SIFT_ATTR_MAXCOLS],
            group_attno: [0; SIFT_ATTR_MAXCOLS],
            group_type: [0; SIFT_ATTR_MAXCOLS],
            group_exprs: ptr::null_mut(),
        }
    }
}

fn index_work(
    indexoid: u32,
    tablespace: u32,
    queries: *mut c_void,
) -> Result<IndexWork, SiftError> {
    if queries.is_null() {
        return Ok(IndexWork::default());
    }
    let r = pg_op(23, 0, |c| {
        c.u[0] = u64::from(indexoid);
        c.u[1] = u64::from(tablespace);
        c.p[0] = queries;
    })?;
    if !r.b[0] {
        return Ok(IndexWork::default());
    }
    let g = planner_globals()?;
    let iw = compute_bm25_index_work(
        r.f[0],
        r.f[1],
        r.f[2],
        r.f[3],
        r.u[2] as f64 / 1e6,
        g.cpu_operator_cost,
        PG_BLCKSZ_F64,
    );
    Ok(IndexWork {
        cost: iw.total_cost,
        dict_cost: iw.dict_cost,
        pages: iw.pages,
        est_docs: r.u[3] as f64 / 1e6,
        est_postings: r.f[2],
        known: true,
    })
}

pub(crate) fn dict_cost(index: *mut c_void, queries: *mut c_void) -> Result<f64, SiftError> {
    let idx = pg_op(21, 1, |c| {
        c.i[1] = 2;
        c.p[0] = index;
    })?;
    Ok(index_work(idx.u[0] as u32, idx.u[4] as u32, queries)?.dict_cost)
}

pub(crate) fn query_estimate(
    index: *mut c_void,
    queries: *mut c_void,
) -> Result<Option<(f64, f64, f64)>, SiftError> {
    let idx = pg_op(21, 1, |c| {
        c.i[1] = 2;
        c.p[0] = index;
    })?;
    let w = index_work(idx.u[0] as u32, idx.u[4] as u32, queries)?;
    Ok(w.known.then_some((w.est_docs, w.est_postings, w.dict_cost)))
}

fn qual_query_exprs(path: *mut c_void) -> Result<*mut c_void, SiftError> {
    let pi = node_inspect(path)?;
    let mut queries = ptr::null_mut();
    let nic = list_len(pi.p[2])?;
    for i in 0..nic {
        let ic = pg_op(21, 1, |c| {
            c.i[1] = 7;
            c.p[0] = list_nth(pi.p[2], i).unwrap_or(ptr::null_mut());
        })?;
        let nq = list_len(ic.p[1])?;
        for j in 0..nq {
            let clause = node_inspect(list_nth(ic.p[1], j)?)?.p[1];
            let ci = node_inspect(clause)?;
            if ci.i[1] != NT_OPEXPR {
                return Ok(ptr::null_mut());
            }
            queries = list_append(queries, list_nth(ci.p[1], 1)?)?;
        }
    }
    Ok(queries)
}

pub(crate) fn amcostestimate(c: &mut Bm25PgCall) -> Result<(), SiftError> {
    let root = c.p[0];
    let path = c.p[1];
    let loop_count = c.f[0];
    let pi = node_inspect(path)?;
    let ii = pi.p[1];
    let idx = pg_op(21, 1, |x| {
        x.i[1] = 2;
        x.p[0] = ii;
    })?;
    let pre = pg_op(23, 1, |x| {
        x.p[0] = root;
        x.p[1] = path;
        x.p[2] = ii;
        x.f[0] = loop_count;
    })?;
    if pre.b[0] {
        c.f = pre.f;
        c.u[0] = pre.u[0];
        return Ok(());
    }
    if pre.b[1] {
        c.f[0] = 1e30;
        c.f[1] = 1e30;
        c.f[2] = 1.0;
        c.f[3] = 0.0;
        c.u[0] = (idx.u[3].max(1) as f64).to_bits();
        return Ok(());
    }
    let queries = if idx.i[2] > 1 {
        ptr::null_mut()
    } else {
        qual_query_exprs(path)?
    };
    let w = index_work(idx.u[0] as u32, idx.u[4] as u32, queries)?;
    let (startup, total, pages) = if w.known {
        (w.cost, w.cost, w.pages)
    } else {
        (pre.f[0], pre.f[1], f64::from_bits(pre.u[0]))
    };
    c.f[0] = startup;
    c.f[1] = total;
    c.f[2] = pre.f[2];
    c.f[3] = 0.0;
    c.u[0] = pages.to_bits();
    Ok(())
}

fn generic_query_sel(indexoid: u32, nqueries: i32) -> Result<f64, SiftError> {
    let r = pg_op(23, 2, |c| c.u[0] = u64::from(indexoid))?;
    Ok(rs_generic_query_sel(
        r.b[0], r.u[1], r.u[2], r.u[3], nqueries,
    ))
}

fn scan_cost_docs(
    root: *mut c_void,
    rel: *mut c_void,
    cand: &ScanCand,
    docs: f64,
    sc: &mut ScanCost,
) -> Result<(), SiftError> {
    let r = pg_op(23, 3, |c| {
        c.p[0] = root;
        c.p[1] = rel;
        c.p[2] = cand.index;
        c.f[0] = docs;
    })?;
    let (d, p, t) = scan_cost_docs_math(
        docs,
        r.f[0],
        r.f[1],
        r.u[0] as f64,
        r.f[2],
        r.f[3],
        f64::from_bits(r.u[1]),
        f64::from_bits(r.u[2]),
        sc.qual,
    );
    sc.docs = d;
    sc.page = p;
    sc.tuple = t;
    Ok(())
}

fn scan_cost(
    root: *mut c_void,
    rel: *mut c_void,
    cand: &ScanCand,
    ranked: bool,
) -> Result<ScanCost, SiftError> {
    let mut sc = ScanCost::default();
    let secured = rel_secured(root, rel)?;
    let idx = pg_op(21, 1, |c| {
        c.i[1] = 2;
        c.p[0] = cand.index;
    })?;
    if !secured {
        sc.idx = index_work(idx.u[0] as u32, idx.u[4] as u32, cand.queries)?;
    }
    let meta = pg_op(23, 4, |c| {
        c.p[0] = root;
        c.p[1] = rel;
        c.p[2] = cand.residual;
    })?;
    sc.qual = meta.f[0];
    let rel_tuples = meta.f[1];
    let rel_rows = meta.f[2];
    let fallback_sel = if secured {
        UNKNOWN_QUERY_SEL
    } else {
        generic_query_sel(idx.u[0] as u32, list_len(cand.queries)? as i32)?
    };
    let docs_in = if sc.idx.known {
        sc.idx.est_docs
    } else {
        rel_tuples * fallback_sel
    };
    scan_cost_docs(root, rel, cand, docs_in, &mut sc)?;
    sc.pass = if sc.idx.known {
        (rel_rows / sc.docs).min(1.0)
    } else {
        meta.f[3]
    };
    if ranked && (!cand.attr.is_null() || !cand.semi.is_null()) && cand.attr_sel < 1.0 {
        sc.pass = (sc.pass / cand.attr_sel.max(1e-9)).min(1.0);
    }
    Ok(sc)
}

pub(crate) fn any_list_too_long(
    root: *mut c_void,
    cand: &ScanCand,
    sc: &ScanCost,
) -> Result<bool, SiftError> {
    let has_arr = pg_op(23, 5, |c| c.p[0] = cand.queries)?.b[0];
    if !has_arr {
        return Ok(false);
    }
    let k = scan_limit(root, false)?;
    let rows = if k > 0 {
        sc.docs.min(k as f64)
    } else {
        sc.docs
    };
    let g = planner_globals()?;
    let lim = pg_op(23, 6, |_| {})?.i[1] as f64;
    Ok(rows > (f64::from(g.work_mem) / 4096.0).max(1.0) * lim)
}

fn make_path(
    heapoid: u32,
    parent: *mut c_void,
    cand: &ScanCand,
    mode: i32,
    k: i64,
    flags: u32,
    is_count: bool,
    ko: Option<&KeyedOrder>,
) -> Result<*mut c_void, SiftError> {
    let idx = pg_op(21, 1, |c| {
        c.i[1] = 2;
        c.p[0] = cand.index;
    })?;
    let mut priv_l = ptr::null_mut();
    priv_l = list_append(priv_l, make_oid_const(idx.u[0] as u32)?)?;
    priv_l = list_append(priv_l, make_int4_const(mode)?)?;
    priv_l = list_append(
        priv_l,
        make_int8_const(if cand.late_k > 0 { cand.late_k } else { k })?,
    )?;
    priv_l = list_append(priv_l, make_oid_const(heapoid)?)?;
    priv_l = list_append(priv_l, make_float8_const(0.0)?)?;
    priv_l = list_append(priv_l, make_float8_const(f64::INFINITY)?)?;
    let late_i = if ko.is_some() || cand.late_k <= 0 {
        0
    } else {
        cand.late_rows.min(i64::from(i32::MAX)) as i32
    };
    priv_l = list_append(priv_l, make_int4_const(late_i)?)?;
    priv_l = list_append(priv_l, ko.map_or(ptr::null_mut(), |x| x.keyops))?;
    priv_l = list_append(priv_l, cand.attr)?;
    priv_l = list_append(priv_l, cand.semi)?;
    priv_l = list_append(priv_l, make_int4_const(0)?)?;
    priv_l = list_append(priv_l, make_int4_const(0)?)?;
    priv_l = list_append(priv_l, cand.queries)?;
    priv_l = list_append(priv_l, ko.map_or(ptr::null_mut(), |x| x.exprs))?;
    priv_l = list_append(priv_l, cand.attr_params)?;
    Ok(pg_op(23, 7, |c| {
        c.p[0] = parent;
        c.p[1] = priv_l;
        c.u[0] = u64::from(flags);
        c.b[0] = is_count;
    })?
    .p[2])
}

pub(crate) fn late_quals(
    root: *mut c_void,
    rel: *mut c_void,
    cand: &ScanCand,
    sc: &ScanCost,
    k: i64,
) -> Result<bool, SiftError> {
    if k <= 0
        || cand.residual.is_null()
        || cand.attr_all
        || !sc.idx.known
        || rel_secured(root, rel)?
    {
        return Ok(false);
    }
    let pages = pg_op(21, 0, |c| {
        c.i[1] = 1;
        c.p[0] = rel;
    })?
    .u[0] as f64;
    Ok(bounds_tie(pages, sc.docs) > 0.2)
}

fn scan_workers(
    rel: *mut c_void,
    cand: &ScanCand,
    sc: &ScanCost,
    mode: i32,
    k: i64,
) -> Result<i32, SiftError> {
    let g = planner_globals()?;
    let ri = pg_op(21, 0, |c| {
        c.i[1] = 1;
        c.p[0] = rel;
    })?;
    if !g.parallel_scan
        || !ri.b[0]
        || ri.i[2] != RELOPT_BASEREL
        || g.max_parallel_workers_per_gather <= 0
    {
        return Ok(0);
    }
    let computed = pg_op(23, 8, |c| {
        c.p[0] = rel;
        c.p[1] = cand.index;
    })?
    .i[1] as i32;
    Ok(scan_workers_admit(
        ri.u[0] as f64,
        ri.f[0],
        ri.f[1],
        ri.i[3] as i32,
        computed,
        sc.idx.known,
        sc.idx.cost,
        sc.idx.dict_cost,
        sc.docs,
        sc.tuple,
        g.parallel_setup_cost,
        mode,
        k,
    ))
}

pub(crate) fn scan_est(
    root: *mut c_void,
    rel: *mut c_void,
    cand: &ScanCand,
    mode: i32,
    filter: *mut c_void,
) -> Result<ScanEst, SiftError> {
    let sc = scan_cost(root, rel, cand, mode == SIFT_MODE_RANKED)?;
    let fe = if mode == SIFT_MODE_RANKED && !filter.is_null() {
        filter_estimate(root, rel, filter)?
    } else {
        FilterEst {
            cost: 0.0,
            sel: 1.0,
            start: 0.0,
            span: 1.0,
        }
    };
    Ok(ScanEst { sc, fe })
}

fn path_cost_in(
    rel: *mut c_void,
    cand: &ScanCand,
    est: &ScanEst,
    mode: i32,
    k: i64,
    push: bool,
    nworkers: i32,
) -> Result<ScanPathCostIn, SiftError> {
    let g = planner_globals()?;
    let ri = pg_op(21, 0, |c| {
        c.i[1] = 1;
        c.p[0] = rel;
    })?;
    let div = pg_op(23, 9, |c| c.i[1] = i64::from(nworkers))?.f[0];
    Ok(ScanPathCostIn {
        mode,
        k,
        push,
        nworkers,
        divisor: div,
        rel_pages: ri.u[0] as f64,
        rel_rows: ri.f[2],
        idx_known: est.sc.idx.known,
        idx_cost: est.sc.idx.cost,
        idx_dict_cost: est.sc.idx.dict_cost,
        docs: est.sc.docs,
        tuple_cost: est.sc.tuple,
        pass: est.sc.pass,
        has_attr_or_semi: !cand.attr.is_null() || !cand.semi.is_null(),
        attr_sel: cand.attr_sel,
        fe_sel: est.fe.sel,
        fe_cost: est.fe.cost,
        fe_start: est.fe.start,
        fe_span: est.fe.span,
        cpu_operator_cost: g.cpu_operator_cost,
        cpu_tuple_cost: g.cpu_tuple_cost,
    })
}

#[allow(clippy::too_many_arguments)]
fn scan_path(
    root: *mut c_void,
    rel: *mut c_void,
    cand: &ScanCand,
    est: &ScanEst,
    mode: i32,
    k: i64,
    pathkeys: *mut c_void,
    filter: *mut c_void,
    push: bool,
    nworkers: i32,
) -> Result<*mut c_void, SiftError> {
    let mut plain = *cand;
    if push || nworkers > 0 {
        plain.late_k = 0;
    }
    let heapoid = pg_op(23, 10, |c| {
        c.p[0] = root;
        c.p[1] = rel;
    })?
    .u[0] as u32;
    let cp = make_path(heapoid, rel, &plain, mode, k, 4, false, None)?;
    let cin = path_cost_in(rel, cand, est, mode, k, push, nworkers)?;
    let (rows, startup, total) = compute_scan_path_costs(&cin);
    let g = planner_globals()?;
    let ri = rel_info(rel, 1)?;
    let all_baserels = root_info(root)?.p[1];
    let filter_psafe = !push || node_inspect(filter)?.b[0];
    let psafe = g.parallel_scan
        && ri.b[0]
        && filter_psafe
        && !(mode == SIFT_MODE_RANKED && (is_partition(rel)? || !bms_is_singleton(all_baserels)?));
    let cpaths = if mode == SIFT_MODE_RANKED && push {
        list_append(ptr::null_mut(), filter)?
    } else {
        ptr::null_mut()
    };
    let _ = pg_op(23, 11, |c| {
        c.p[0] = cp;
        c.p[1] = pathkeys;
        c.p[2] = cpaths;
        c.f[0] = rows;
        c.f[1] = startup;
        c.f[2] = total;
        c.b[0] = psafe;
        c.b[1] = nworkers > 0;
        c.i[1] = i64::from(nworkers);
    })?;
    Ok(cp)
}

pub(crate) fn cheaper(a: *mut c_void, b: *mut c_void) -> Result<bool, SiftError> {
    if b.is_null() {
        return Ok(true);
    }
    let g = planner_globals()?;
    let cost_of = |p: *mut c_void| -> Result<f64, SiftError> {
        let pi = node_inspect(p)?;
        let k_c = node_inspect(list_nth(pi.p[2], SIFT_PRIV_K as usize)?)?;
        let hinted = (k_c.u[1] as i64) > 0;
        Ok(if hinted && pi.i[3] == 0 {
            pi.f[1] + pi.f[0] * g.cpu_tuple_cost
        } else {
            pi.f[2]
        })
    };
    Ok(cost_of(a)? < cost_of(b)?)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn add_scan_paths(
    root: *mut c_void,
    rel: *mut c_void,
    cand: &ScanCand,
    est: &ScanEst,
    mode: i32,
    k: i64,
    pathkeys: *mut c_void,
    filter: *mut c_void,
    push: bool,
    parallel: bool,
    only_best: bool,
    best: &mut *mut c_void,
    best_partial: &mut *mut c_void,
) -> Result<(), SiftError> {
    let cp = scan_path(root, rel, cand, est, mode, k, pathkeys, filter, push, 0)?;
    if cheaper(cp, *best)? {
        *best = cp;
    }
    if !only_best {
        let _ = pg_op(23, 12, |c| {
            c.p[0] = rel;
            c.p[1] = cp;
            c.b[0] = false;
        })?;
    }
    let qpk = pg_op(21, 1, |c| {
        c.i[1] = 0;
        c.p[0] = root;
    })?
    .p[6];
    let shared_hits = if mode != SIFT_MODE_RANKED {
        0.0
    } else if list_len(qpk)? > 1 {
        (k as f64).max(est.sc.docs)
    } else {
        k as f64
    };
    let g = planner_globals()?;
    let rel_tuples = pg_op(21, 0, |c| {
        c.i[1] = 1;
        c.p[0] = rel;
    })?
    .f[0];
    let fits =
        shared_hits.min(rel_tuples.max(1.0)) * SIFT_PAR_HIT_SIZE <= f64::from(g.work_mem) * 512.0;
    let filter_psafe = !push || node_inspect(filter)?.b[0];
    let nworkers = if parallel && fits && filter_psafe {
        scan_workers(rel, cand, &est.sc, mode, k)?
    } else {
        0
    };
    if nworkers > 0 {
        let pcp = scan_path(
            root, rel, cand, est, mode, k, pathkeys, filter, push, nworkers,
        )?;
        if cheaper(pcp, *best_partial)? {
            *best_partial = pcp;
        }
        if !only_best {
            let _ = pg_op(23, 12, |c| {
                c.p[0] = rel;
                c.p[1] = pcp;
                c.b[0] = true;
            })?;
        }
    }
    Ok(())
}

pub(crate) fn keyed_path(
    root: *mut c_void,
    rel: *mut c_void,
    cand: &ScanCand,
    est: &ScanEst,
    ko: &KeyedOrder,
    k: i64,
) -> Result<*mut c_void, SiftError> {
    let g = planner_globals()?;
    let ri = rel_info(rel, 1)?;
    let tfrac = root_info(root)?.f[1];
    let Some((startup, total)) = compute_keyed_path_costs(
        tfrac,
        k,
        list_len(ko.exprs)? as i32,
        ri.u[0] as f64,
        est.sc.idx.cost,
        est.sc.docs,
        est.sc.tuple,
        f64::from(g.work_mem),
        g.cpu_operator_cost,
        g.cpu_tuple_cost,
    ) else {
        return Ok(ptr::null_mut());
    };
    let heapoid = pg_op(23, 10, |c| {
        c.p[0] = root;
        c.p[1] = rel;
    })?
    .u[0] as u32;
    let cp = make_path(heapoid, rel, cand, SIFT_MODE_RANKED, k, 4, false, Some(ko))?;
    let _ = pg_op(23, 11, |c| {
        c.p[0] = cp;
        c.p[1] = ko.pathkeys;
        c.p[2] = ptr::null_mut();
        c.f[0] = ri.f[2];
        c.f[1] = startup;
        c.f[2] = total;
        c.b[0] = false;
        c.b[1] = false;
        c.i[1] = 0;
    })?;
    Ok(cp)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn unknown_query_path(
    root: *mut c_void,
    rel: *mut c_void,
    cand: &ScanCand,
    est: &ScanEst,
    k: i64,
    pathkeys: *mut c_void,
    filter: *mut c_void,
    parallel: bool,
    best: &mut *mut c_void,
    best_partial: &mut *mut c_void,
) -> Result<(), SiftError> {
    let def = ScanEst {
        sc: scan_cost(root, rel, cand, false)?,
        fe: FilterEst {
            cost: 0.0,
            sel: 1.0,
            start: 0.0,
            span: 1.0,
        },
    };
    let rel_tuples = pg_op(21, 0, |c| {
        c.i[1] = 1;
        c.p[0] = rel;
    })?
    .f[0];
    let base = path_cost_in(rel, cand, est, SIFT_MODE_RANKED, k, false, 0)?;
    let win = if filter.is_null() {
        None
    } else {
        let mut cb_err: Option<SiftError> = None;
        let w = compute_push_window(&base, rel_tuples, |docs| {
            let mut sc = est.sc;
            match scan_cost_docs(root, rel, cand, docs, &mut sc) {
                Ok(()) => (sc.docs, sc.tuple),
                Err(e) => {
                    cb_err = Some(e);
                    (docs, sc.tuple)
                }
            }
        });
        if let Some(e) = cb_err {
            return Err(e);
        }
        w
    };
    let Some((from, to)) = win else {
        return add_scan_paths(
            root,
            rel,
            cand,
            &def,
            SIFT_MODE_RANKED,
            k,
            pathkeys,
            filter,
            false,
            parallel,
            true,
            best,
            best_partial,
        );
    };
    let cp = scan_path(
        root,
        rel,
        cand,
        &def,
        SIFT_MODE_RANKED,
        k,
        pathkeys,
        filter,
        false,
        0,
    )?;
    let priv_l = node_inspect(cp)?.p[2];
    let _ = pg_op(23, 13, |c| {
        c.p[0] = cp;
        c.p[1] = filter;
        c.p[2] = list_nth(priv_l, SIFT_PRIV_GATE as usize).unwrap_or(ptr::null_mut());
        c.p[3] = list_nth(priv_l, SIFT_PRIV_GATE_TO as usize).unwrap_or(ptr::null_mut());
        c.f[0] = from;
        c.f[1] = to;
    })?;
    if cheaper(cp, *best)? {
        *best = cp;
    }
    Ok(())
}

pub(crate) fn count_path(
    root: *mut c_void,
    input_rel: *mut c_void,
    output_rel: *mut c_void,
    cand: &ScanCand,
    heapoid: u32,
    nworkers: i32,
) -> Result<*mut c_void, SiftError> {
    let sc = scan_cost(root, input_rel, cand, false)?;
    let g = planner_globals()?;
    let mut groups = 1.0f64;
    let mut glist = ptr::null_mut();
    if cand.ngroup_cols > 0 {
        groups = pg_op(23, 14, |c| {
            c.p[0] = root;
            c.p[1] = cand.group_exprs;
            c.f[0] = sc.docs;
        })?
        .f[0];
        if groups * ((cand.ngroup_cols as f64) * 8.0 + 24.0) > f64::from(g.work_mem) * 512.0 {
            return Ok(ptr::null_mut());
        }
        for i in 0..cand.ngroup_cols {
            glist = list_append(glist, make_int4_const(cand.group_col[i])?)?;
            glist = list_append(glist, make_int4_const(i32::from(cand.group_attno[i]))?)?;
            glist = list_append(glist, make_oid_const(cand.group_type[i])?)?;
        }
    }
    let cp = make_path(heapoid, output_rel, cand, SIFT_MODE_COUNT, 0, 0, true, None)?;
    let actual_res = pg_op(23, 15, |c| c.p[0] = cand.residual)?.p[1];
    let mut priv_l = node_inspect(cp)?.p[2];
    priv_l = list_append(priv_l, actual_res)?;
    priv_l = list_append(priv_l, glist)?;
    let in_ri = pg_op(21, 0, |c| {
        c.i[1] = 1;
        c.p[0] = input_rel;
    })?;
    let out_ri = pg_op(21, 0, |c| {
        c.i[1] = 1;
        c.p[0] = output_rel;
    })?;
    let div = pg_op(23, 9, |c| c.i[1] = i64::from(nworkers))?.f[0];
    let is_sift_tbl = pg_op(23, 16, |c| c.u[0] = u64::from(heapoid))?.b[0];
    let (startup, total) = compute_count_path_costs(
        nworkers,
        div,
        sc.idx.known,
        sc.idx.cost,
        sc.idx.dict_cost,
        sc.docs,
        sc.page,
        in_ri.u[0] as f64,
        in_ri.f[1],
        is_sift_tbl,
        SIFT_TABLE_VET_OPS,
        !cand.attr.is_null(),
        cand.attr_sel,
        cand.ngroup_cols as i32,
        groups,
        g.cpu_operator_cost,
        g.cpu_tuple_cost,
    );
    let _ = pg_op(23, 17, |c| {
        c.p[0] = cp;
        c.p[1] = priv_l;
        c.f[0] = groups;
        c.f[1] = startup;
        c.f[2] = total;
        c.b[0] = g.parallel_scan && out_ri.b[0];
        c.b[1] = nworkers > 0;
        c.i[1] = i64::from(nworkers);
    })?;
    Ok(cp)
}

pub(crate) fn add_parallel_count(
    root: *mut c_void,
    input_rel: *mut c_void,
    output_rel: *mut c_void,
    cand: &ScanCand,
    heapoid: u32,
) -> Result<(), SiftError> {
    let sc = scan_cost(root, input_rel, cand, false)?;
    let nworkers = scan_workers(input_rel, cand, &sc, SIFT_MODE_COUNT, 0)?;
    if nworkers == 0 {
        return Ok(());
    }
    let cp = count_path(root, input_rel, output_rel, cand, heapoid, nworkers)?;
    if cp.is_null() {
        return Ok(());
    }
    let _ = pg_op(23, 18, |c| {
        c.p[0] = root;
        c.p[1] = output_rel;
        c.p[2] = cp;
        c.i[1] = i64::from(nworkers);
    })?;
    Ok(())
}

pub(crate) use super::plan_build::{plan_count, plan_scan, score_outputs};

pub(crate) fn dispatch_entry(id: i32, c: &mut Bm25PgCall) -> Result<(), SiftError> {
    match id {
        86 => amcostestimate(c),
        87 => {
            c.f[0] = dict_cost(c.p[0], c.p[1])?;
            Ok(())
        }
        88 => {
            if let Some((docs, post, dict)) = query_estimate(c.p[0], c.p[1])? {
                c.b[0] = true;
                c.f[0] = docs;
                c.f[1] = post;
                c.f[2] = dict;
            } else {
                c.b[0] = false;
            }
            Ok(())
        }
        89 => {
            c.p[2] = score_outputs(c.p[0], c.p[1], c.p[2])?;
            Ok(())
        }
        90 => {
            c.p[6] = plan_scan(c.p[0], c.p[1], c.p[2], c.p[3], c.p[4], c.p[5])?;
            Ok(())
        }
        91 => {
            c.p[6] = plan_count(c.p[0], c.p[2], c.p[3])?;
            Ok(())
        }
        _ => Err(SiftError::Invariant {
            msg: format!("unknown plan_path entry id {id}"),
        }),
    }
}

#[allow(dead_code)]
fn _use_imports() -> (*mut c_void, *mut c_void) {
    (list_append_unique as *mut c_void, list_copy as *mut c_void)
}
