//! BM25 index cost estimation, Sift BM25 Search / Count path costing & builders,
//! and CustomScan plan builders (migrated from `src/host_pg/bm25_plan_path.c`).

use crate::planner_maintenance::hook_dispatch;
use crate::planner_maintenance::host;
use crate::planner_maintenance::planner;
use crate::planner_maintenance::planner_costs;
use core::ffi::c_void;
use core::ptr;
use sift_pg_base::sys::pg_layout;

use sift_bm25::planner_cost::{
    ScanPathCostIn, bounds_tie, compute_count_path_costs, compute_keyed_path_costs,
    compute_push_window, compute_scan_path_costs, generic_query_sel as rs_generic_query_sel,
    scan_cost_docs_math, scan_workers_admit,
};
use sift_bm25::planner_math::compute_bm25_index_work;
use sift_host::SiftError;

use crate::planner_maintenance::plan::ast::NT_OPEXPR;
use crate::planner_maintenance::plan::ast::SIFT_ATTR_MAXCOLS;
use crate::planner_maintenance::plan::ast::SIFT_MODE_COUNT;
use crate::planner_maintenance::plan::ast::SIFT_MODE_RANKED;
use crate::planner_maintenance::plan::ast::SIFT_PRIV_GATE;
use crate::planner_maintenance::plan::ast::SIFT_PRIV_GATE_TO;
use crate::planner_maintenance::plan::ast::SIFT_PRIV_K;
use crate::planner_maintenance::plan::ast::bms_is_singleton;
use crate::planner_maintenance::plan::ast::list_append;
use crate::planner_maintenance::plan::ast::list_len;
use crate::planner_maintenance::plan::ast::list_nth;
use crate::planner_maintenance::plan::ast::make_float8_const;
use crate::planner_maintenance::plan::ast::make_int4_const;
use crate::planner_maintenance::plan::ast::make_int8_const;
use crate::planner_maintenance::plan::ast::make_oid_const;
use crate::planner_maintenance::plan::ast::node_inspect;
use crate::planner_maintenance::plan::ast::planner_globals;
use crate::planner_maintenance::plan::ast::root_info;
use crate::planner_maintenance::plan::attr::FilterEst;
use crate::planner_maintenance::plan::attr::filter_estimate;
use crate::planner_maintenance::plan_match::KeyedOrder;
use crate::planner_maintenance::plan_match::is_partition;
use crate::planner_maintenance::plan_match::rel_secured;
use crate::planner_maintenance::plan_match::scan_limit;

const PG_BLCKSZ_F64: f64 = sift_abi::pg::BLCKSZ as f64;
const UNKNOWN_QUERY_SEL: f64 = 0.1;
const SIFT_PAR_HIT_SIZE: f64 = 24.0;
const SIFT_TABLE_VET_OPS: f64 = 8.0;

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
    pub index: *mut sift_abi::HostIndexOptInfo,
    pub queries: *mut sift_abi::PgList,
    pub residual: *mut sift_abi::PgList,
    pub late_k: i64,
    pub late_rows: i64,
    pub attr: *mut sift_abi::PgList,
    pub attr_params: *mut sift_abi::PgList,
    pub attr_sel: f64,
    pub attr_all: bool,
    pub semi: *mut sift_abi::PgList,
    pub semi_rels: *mut sift_abi::PgBitmapset,
    pub ngroup_cols: usize,
    pub group_col: [i32; SIFT_ATTR_MAXCOLS],
    pub group_attno: [i16; SIFT_ATTR_MAXCOLS],
    pub group_type: [u32; SIFT_ATTR_MAXCOLS],
    pub group_exprs: *mut sift_abi::PgList,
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
    queries: *mut sift_abi::PgList,
) -> Result<IndexWork, SiftError> {
    if queries.is_null() {
        return Ok(IndexWork::default());
    }
    let r = planner::estimate_src(queries, u64::from(indexoid), u64::from(tablespace))?;
    if !r.valid {
        return Ok(IndexWork::default());
    }
    let g = planner_globals();
    let iw = compute_bm25_index_work(
        r.terms,
        r.range_terms,
        r.postings,
        r.random_cost,
        r.seq_cost as f64 / 1e6,
        g.cpu_operator_cost,
        PG_BLCKSZ_F64,
    );
    Ok(IndexWork {
        cost: iw.total_cost,
        dict_cost: iw.dict_cost,
        pages: iw.pages,
        est_docs: r.docs as f64 / 1e6,
        est_postings: r.postings,
        known: true,
    })
}

pub(crate) fn dict_cost(
    index: *mut sift_abi::HostIndexOptInfo,
    queries: *mut sift_abi::PgList,
) -> Result<f64, SiftError> {
    let idx = crate::planner_maintenance::plan::ast::idx_info(index);
    Ok(index_work(idx.oid as u32, idx.tablespace as u32, queries)?.dict_cost)
}

pub(crate) fn query_estimate(
    index: *mut sift_abi::HostIndexOptInfo,
    queries: *mut sift_abi::PgList,
) -> Result<Option<(f64, f64, f64)>, SiftError> {
    let idx = crate::planner_maintenance::plan::ast::idx_info(index);
    let w = index_work(idx.oid as u32, idx.tablespace as u32, queries)?;
    Ok(w.known.then_some((w.est_docs, w.est_postings, w.dict_cost)))
}

fn qual_query_exprs(path: *mut sift_abi::PgNode) -> Result<*mut sift_abi::PgList, SiftError> {
    let pi = node_inspect(path);
    let mut queries = ptr::null_mut();
    let nic = list_len(pi.detail.cast());
    for i in 0..nic {
        let ic =
            crate::planner_maintenance::plan::ast::index_clause_info(list_nth(pi.detail.cast(), i));
        let nq = list_len(ic.quals);
        for j in 0..nq {
            let clause = node_inspect(list_nth(ic.quals, j)).child;
            let ci = node_inspect(clause);
            if ci.tag != NT_OPEXPR {
                return Ok(ptr::null_mut());
            }
            queries = list_append(queries, list_nth(ci.child.cast(), 1))?;
        }
    }
    Ok(queries)
}

pub(crate) fn amcostestimate(
    root: *mut sift_abi::HostPlannerInfo,
    path: *mut sift_abi::PgNode,
    loop_count: f64,
) -> Result<[f64; 5], SiftError> {
    let pi = node_inspect(path);
    let ii = pi.child;
    let idx = crate::planner_maintenance::plan::ast::idx_info(ii.cast());
    let pre = planner_costs::amcost_est(root, path, ii.cast(), loop_count)?;
    if pre.quarantine {
        return Ok([
            pre.startup,
            pre.total,
            pre.selectivity,
            pre.correlation,
            f64::from_bits(pre.pages),
        ]);
    }
    if pre.other {
        return Ok([1e30, 1e30, 1.0, 0.0, idx.pages.max(1) as f64]);
    }
    let queries = if idx.nkeys > 1 {
        ptr::null_mut()
    } else {
        qual_query_exprs(path)?
    };
    let w = index_work(idx.oid as u32, idx.tablespace as u32, queries)?;
    let (startup, total, pages) = if w.known {
        (w.cost, w.cost, w.pages)
    } else {
        (pre.startup, pre.total, f64::from_bits(pre.pages))
    };
    Ok([startup, total, pre.selectivity, 0.0, pages])
}

fn generic_query_sel(indexoid: u32, nqueries: i32) -> Result<f64, SiftError> {
    let r = planner::corpus_stats(u64::from(indexoid))?;
    Ok(rs_generic_query_sel(
        r.valid, r.docs, r.length, r.bytes, nqueries,
    ))
}

fn scan_cost_docs(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::HostRelOptInfo,
    cand: &ScanCand,
    docs: f64,
    sc: &mut ScanCost,
) -> Result<(), SiftError> {
    let r = planner_costs::fetch_pages_cost(root, rel.cast(), cand.index, docs)?;
    let (d, p, t) = scan_cost_docs_math(
        docs,
        r.rows,
        r.tuples,
        r.pages as f64,
        r.fetched,
        r.random_cost,
        f64::from_bits(r.seq_cost),
        f64::from_bits(r.fetch_cost),
        sc.qual,
    );
    sc.docs = d;
    sc.page = p;
    sc.tuple = t;
    Ok(())
}

fn scan_cost(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::HostRelOptInfo,
    cand: &ScanCand,
    ranked: bool,
) -> Result<ScanCost, SiftError> {
    let mut sc = ScanCost::default();
    let secured = rel_secured(root, rel)?;
    let idx = crate::planner_maintenance::plan::ast::idx_info(cand.index);
    if !secured {
        sc.idx = index_work(idx.oid as u32, idx.tablespace as u32, cand.queries)?;
    }
    let meta = host::clause_cost(root, rel.cast(), cand.residual)?;
    sc.qual = meta.per_tuple;
    let rel_tuples = meta.tuples;
    let rel_rows = meta.rows;
    let fallback_sel = if secured {
        UNKNOWN_QUERY_SEL
    } else {
        generic_query_sel(idx.oid as u32, list_len(cand.queries) as i32)?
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
        meta.selectivity
    };
    if ranked && (!cand.attr.is_null() || !cand.semi.is_null()) && cand.attr_sel < 1.0 {
        sc.pass = (sc.pass / cand.attr_sel.max(1e-9)).min(1.0);
    }
    Ok(sc)
}

pub(crate) fn any_list_too_long(
    root: *mut sift_abi::HostPlannerInfo,
    cand: &ScanCand,
    sc: &ScanCost,
) -> Result<bool, SiftError> {
    let has_arr = planner::any_array(cand.queries)?;
    if !has_arr {
        return Ok(false);
    }
    let k = scan_limit(root, false)?;
    let rows = if k > 0 {
        sc.docs.min(k as f64)
    } else {
        sc.docs
    };
    let g = planner_globals();
    let lim = host::any_rows() as f64;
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
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let idx = crate::planner_maintenance::plan::ast::idx_info(cand.index);
    let mut priv_l = ptr::null_mut();
    priv_l = list_append(priv_l, make_oid_const(idx.oid as u32)?)?;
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
    priv_l = list_append(priv_l, ko.map_or(ptr::null_mut(), |x| x.keyops.cast()))?;
    priv_l = list_append(priv_l, cand.attr.cast())?;
    priv_l = list_append(priv_l, cand.semi.cast())?;
    priv_l = list_append(priv_l, make_int4_const(0)?)?;
    priv_l = list_append(priv_l, make_int4_const(0)?)?;
    priv_l = list_append(priv_l, cand.queries.cast())?;
    priv_l = list_append(priv_l, ko.map_or(ptr::null_mut(), |x| x.exprs.cast()))?;
    priv_l = list_append(priv_l, cand.attr_params.cast())?;
    Ok(host::custom_path(
        parent.cast(),
        priv_l,
        u64::from(flags),
        is_count,
    )?)
}

pub(crate) fn late_quals(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::HostRelOptInfo,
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
    let pages = host::rel_stats(rel).pages as f64;
    Ok(bounds_tie(pages, sc.docs) > 0.2)
}

fn scan_workers(
    rel: *mut sift_abi::HostRelOptInfo,
    cand: &ScanCand,
    sc: &ScanCost,
    mode: i32,
    k: i64,
) -> Result<i32, SiftError> {
    let g = planner_globals();
    let ri = host::rel_stats(rel);
    if !g.parallel_scan
        || !ri.parallel
        || ri.kind != i64::from(pg_layout().relopt_baserel)
        || g.max_parallel_workers_per_gather <= 0
    {
        return Ok(0);
    }
    let computed = hook_dispatch::parallel_workers(rel, cand.index)? as i32;
    Ok(scan_workers_admit(
        ri.pages as f64,
        ri.tuples,
        ri.visible,
        ri.workers as i32,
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
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::HostRelOptInfo,
    cand: &ScanCand,
    mode: i32,
    filter: *mut sift_abi::PgNode,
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
    rel: *mut sift_abi::HostRelOptInfo,
    cand: &ScanCand,
    est: &ScanEst,
    mode: i32,
    k: i64,
    push: bool,
    nworkers: i32,
) -> Result<ScanPathCostIn, SiftError> {
    let g = planner_globals();
    let ri = host::rel_stats(rel);
    let div = planner::divisor(i64::from(nworkers))?;
    Ok(ScanPathCostIn {
        mode,
        k,
        push,
        nworkers,
        divisor: div,
        rel_pages: ri.pages as f64,
        rel_rows: ri.rows,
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
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::HostRelOptInfo,
    cand: &ScanCand,
    est: &ScanEst,
    mode: i32,
    k: i64,
    pathkeys: *mut sift_abi::PgList,
    filter: *mut sift_abi::PgNode,
    push: bool,
    nworkers: i32,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let mut plain = *cand;
    if push || nworkers > 0 {
        plain.late_k = 0;
    }
    let heapoid = host::relation_oid(root, rel) as u32;
    let cp = make_path(heapoid, rel.cast(), &plain, mode, k, 4, false, None)?;
    let cin = path_cost_in(rel, cand, est, mode, k, push, nworkers)?;
    let (rows, startup, total) = compute_scan_path_costs(&cin);
    let g = planner_globals();
    let ri = host::rel_stats(rel);
    let all_baserels = root_info(root).baserels;
    let filter_psafe = !push || node_inspect(filter).parallel_safe;
    let psafe = g.parallel_scan
        && ri.parallel
        && filter_psafe
        && !(mode == SIFT_MODE_RANKED && (is_partition(rel)? || !bms_is_singleton(all_baserels)?));
    let cpaths = if mode == SIFT_MODE_RANKED && push {
        list_append(ptr::null_mut(), filter)?
    } else {
        ptr::null_mut()
    };
    host::set_path_cost(
        cp,
        pathkeys,
        cpaths,
        i64::from(nworkers),
        rows,
        startup,
        total,
        psafe,
        nworkers > 0,
    );
    Ok(cp)
}

pub(crate) fn cheaper(
    a: *mut sift_abi::PgNode,
    b: *mut sift_abi::PgNode,
) -> Result<bool, SiftError> {
    if b.is_null() {
        return Ok(true);
    }
    let g = planner_globals();
    let cost_of = |p: *mut sift_abi::PgNode| -> Result<f64, SiftError> {
        let pi = node_inspect(p);
        let k_c = node_inspect(list_nth(pi.detail.cast(), SIFT_PRIV_K as usize));
        let hinted = (k_c.value as i64) > 0;
        Ok(if hinted && pi.number == 0 {
            pi.startup + pi.rows * g.cpu_tuple_cost
        } else {
            pi.total
        })
    };
    Ok(cost_of(a)? < cost_of(b)?)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn add_scan_paths(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::HostRelOptInfo,
    cand: &ScanCand,
    est: &ScanEst,
    mode: i32,
    k: i64,
    pathkeys: *mut sift_abi::PgList,
    filter: *mut sift_abi::PgNode,
    push: bool,
    parallel: bool,
    only_best: bool,
    best: &mut *mut sift_abi::PgNode,
    best_partial: &mut *mut sift_abi::PgNode,
) -> Result<(), SiftError> {
    let cp = scan_path(root, rel, cand, est, mode, k, pathkeys, filter, push, 0)?;
    if cheaper(cp, *best)? {
        *best = cp;
    }
    if !only_best {
        planner::add_plan(rel, cp, false)?;
    }
    let qpk = crate::planner_maintenance::plan::ast::root_info(root).pathkeys;
    let shared_hits = if mode != SIFT_MODE_RANKED {
        0.0
    } else if list_len(qpk) > 1 {
        (k as f64).max(est.sc.docs)
    } else {
        k as f64
    };
    let g = planner_globals();
    let rel_tuples = host::rel_stats(rel).tuples;
    let fits =
        shared_hits.min(rel_tuples.max(1.0)) * SIFT_PAR_HIT_SIZE <= f64::from(g.work_mem) * 512.0;
    let filter_psafe = !push || node_inspect(filter).parallel_safe;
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
            planner::add_plan(rel, pcp, true)?;
        }
    }
    Ok(())
}

pub(crate) fn keyed_path(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::HostRelOptInfo,
    cand: &ScanCand,
    est: &ScanEst,
    ko: &KeyedOrder,
    k: i64,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let g = planner_globals();
    let ri = host::rel_stats(rel);
    let tfrac = root_info(root).fraction;
    let Some((startup, total)) = compute_keyed_path_costs(
        tfrac,
        k,
        list_len(ko.exprs) as i32,
        ri.pages as f64,
        est.sc.idx.cost,
        est.sc.docs,
        est.sc.tuple,
        f64::from(g.work_mem),
        g.cpu_operator_cost,
        g.cpu_tuple_cost,
    ) else {
        return Ok(ptr::null_mut());
    };
    let heapoid = host::relation_oid(root, rel) as u32;
    let cp = make_path(
        heapoid,
        rel.cast(),
        cand,
        SIFT_MODE_RANKED,
        k,
        4,
        false,
        Some(ko),
    )?;
    host::set_path_cost(
        cp,
        ko.pathkeys,
        ptr::null_mut(),
        0,
        ri.rows,
        startup,
        total,
        false,
        false,
    );
    Ok(cp)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn unknown_query_path(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::HostRelOptInfo,
    cand: &ScanCand,
    est: &ScanEst,
    k: i64,
    pathkeys: *mut sift_abi::PgList,
    filter: *mut sift_abi::PgNode,
    parallel: bool,
    best: &mut *mut sift_abi::PgNode,
    best_partial: &mut *mut sift_abi::PgNode,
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
    let rel_tuples = host::rel_stats(rel).tuples;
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
    let priv_l = node_inspect(cp).detail;
    host::attach_child(
        cp,
        filter,
        list_nth(priv_l.cast(), SIFT_PRIV_GATE as usize),
        list_nth(priv_l.cast(), SIFT_PRIV_GATE_TO as usize),
        from,
        to,
    )?;
    if cheaper(cp, *best)? {
        *best = cp;
    }
    Ok(())
}

pub(crate) fn count_path(
    root: *mut sift_abi::HostPlannerInfo,
    input_rel: *mut sift_abi::HostRelOptInfo,
    output_rel: *mut sift_abi::HostRelOptInfo,
    cand: &ScanCand,
    heapoid: u32,
    nworkers: i32,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let sc = scan_cost(root, input_rel, cand, false)?;
    let g = planner_globals();
    let mut groups = 1.0f64;
    let mut glist = ptr::null_mut();
    if cand.ngroup_cols > 0 {
        groups = planner::groups(root, cand.group_exprs, sc.docs)?;
        if groups * ((cand.ngroup_cols as f64) * 8.0 + 24.0) > f64::from(g.work_mem) * 512.0 {
            return Ok(ptr::null_mut());
        }
        for i in 0..cand.ngroup_cols {
            glist = list_append(glist, make_int4_const(cand.group_col[i])?)?;
            glist = list_append(glist, make_int4_const(i32::from(cand.group_attno[i]))?)?;
            glist = list_append(glist, make_oid_const(cand.group_type[i])?)?;
        }
    }
    let cp = make_path(
        heapoid,
        output_rel.cast(),
        cand,
        SIFT_MODE_COUNT,
        0,
        0,
        true,
        None,
    )?;
    let actual_res = planner::actual_clauses(cand.residual)?;
    let mut priv_l = node_inspect(cp).detail;
    priv_l = list_append(priv_l.cast(), actual_res)?.cast();
    priv_l = list_append(priv_l.cast(), glist.cast())?.cast();
    let in_ri = host::rel_stats(input_rel);
    let out_ri = host::rel_stats(output_rel);
    let div = planner::divisor(i64::from(nworkers))?;
    let is_sift_tbl = planner::sift_table(u64::from(heapoid))?;
    let (startup, total) = compute_count_path_costs(
        nworkers,
        div,
        sc.idx.known,
        sc.idx.cost,
        sc.idx.dict_cost,
        sc.docs,
        sc.page,
        in_ri.pages as f64,
        in_ri.visible,
        is_sift_tbl,
        SIFT_TABLE_VET_OPS,
        !cand.attr.is_null(),
        cand.attr_sel,
        cand.ngroup_cols as i32,
        groups,
        g.cpu_operator_cost,
        g.cpu_tuple_cost,
    );
    host::set_private_cost(
        cp,
        priv_l.cast(),
        i64::from(nworkers),
        groups,
        startup,
        total,
        g.parallel_scan && out_ri.parallel,
        nworkers > 0,
    );
    Ok(cp)
}

pub(crate) fn add_parallel_count(
    root: *mut sift_abi::HostPlannerInfo,
    input_rel: *mut sift_abi::HostRelOptInfo,
    output_rel: *mut sift_abi::HostRelOptInfo,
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
    planner_costs::gather_agg_path(root, output_rel.cast(), cp, i64::from(nworkers))?;
    Ok(())
}
