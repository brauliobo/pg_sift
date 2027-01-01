use crate::planner_maintenance::plan::ast::{
    NT_OPEXPR, PlanIndex, PlanList, PlanNode, PlanRel, PlanRoot, PlanSet, SIFT_ATTR_MAXCOLS, SIFT_MODE_COUNT,
    SIFT_MODE_RANKED, SIFT_PRIV_GATE, SIFT_PRIV_GATE_TO, SIFT_PRIV_K, bms_is_singleton, list_append, make_float8_const,
    make_int4_const, make_int8_const, make_oid_const, node_inspect, plan_live, planner_globals, root_info,
};
use crate::planner_maintenance::plan::attr::{FilterEst, filter_estimate};
use crate::planner_maintenance::plan_match::{KeyedOrder, is_partition, rel_secured, scan_limit};
use crate::planner_maintenance::{hook_dispatch, host, planner, planner_costs};
use core::ptr;
use sift_bm25::planner_cost::{
    ScanPathCostIn, bounds_tie, compute_count_path_costs, compute_keyed_path_costs, compute_push_window,
    compute_scan_path_costs, generic_query_sel as rs_generic_query_sel, scan_cost_docs_math, scan_workers_admit,
};
use sift_bm25::planner_math::compute_bm25_index_work;
use sift_host::SiftError;
use sift_pg_base::pg::borrow::PgRefOpt;
use sift_pg_base::sys::pg_layout;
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
pub(crate) struct ScanCand<'a> {
    pub index: PlanIndex<'a>,
    pub queries: PlanList<'a>,
    pub residual: PlanList<'a>,
    pub late_k: i64,
    pub late_rows: i64,
    pub attr: PlanList<'a>,
    pub attr_params: PlanList<'a>,
    pub attr_sel: f64,
    pub attr_all: bool,
    pub semi: PlanList<'a>,
    pub semi_rels: PlanSet<'a>,
    pub ngroup_cols: usize,
    pub group_col: [i32; SIFT_ATTR_MAXCOLS],
    pub group_attno: [i16; SIFT_ATTR_MAXCOLS],
    pub group_type: [u32; SIFT_ATTR_MAXCOLS],
    pub group_exprs: PlanList<'a>,
}
impl<'a> ScanCand<'a> {
    pub(crate) fn new(index: PlanIndex<'a>) -> Self {
        Self {
            index,
            queries: PlanList::NIL,
            residual: PlanList::NIL,
            late_k: 0,
            late_rows: 0,
            attr: PlanList::NIL,
            attr_params: PlanList::NIL,
            attr_sel: 1.0,
            attr_all: false,
            semi: PlanList::NIL,
            semi_rels: PlanSet::EMPTY,
            ngroup_cols: 0,
            group_col: [0; SIFT_ATTR_MAXCOLS],
            group_attno: [0; SIFT_ATTR_MAXCOLS],
            group_type: [0; SIFT_ATTR_MAXCOLS],
            group_exprs: PlanList::NIL,
        }
    }
}
fn index_work(indexoid: u32, tablespace: u32, queries: PlanList<'_>) -> Result<IndexWork, SiftError> {
    if queries.is_empty() {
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
pub fn dict_cost(index: PlanIndex<'_>, queries: PlanList<'_>) -> Result<f64, SiftError> {
    let idx = crate::planner_maintenance::plan::ast::idx_info(index);
    Ok(index_work(idx.oid as u32, idx.tablespace as u32, queries)?.dict_cost)
}
pub(crate) fn query_estimate(
    index: PlanIndex<'_>,
    queries: PlanList<'_>,
) -> Result<Option<(f64, f64, f64)>, SiftError> {
    let idx = crate::planner_maintenance::plan::ast::idx_info(index);
    let w = index_work(idx.oid as u32, idx.tablespace as u32, queries)?;
    Ok(w.known.then_some((w.est_docs, w.est_postings, w.dict_cost)))
}
fn qual_query_exprs<'a>(path: PlanNode<'a>) -> Result<PlanList<'a>, SiftError> {
    let pi = node_inspect(path.as_ptr().cast());
    let mut queries = ptr::null_mut();
    for item in
        unsafe { PlanList::from_raw(pi.detail.cast()) }.iter().map(|node| node.as_ptr().cast::<sift_abi::PgNode>())
    {
        let ic = crate::planner_maintenance::plan::ast::index_clause_info(item);
        for q in
            unsafe { PlanList::from_raw(ic.quals.cast()) }.iter().map(|node| node.as_ptr().cast::<sift_abi::PgNode>())
        {
            let clause = node_inspect(q).child;
            let ci = node_inspect(clause);
            if ci.tag != NT_OPEXPR {
                return Ok(PlanList::NIL);
            }
            queries = list_append(queries, unsafe { PlanList::from_raw(ci.child.cast()) }.get(1).as_ptr().cast())?;
        }
    }
    // SAFETY: `queries` is NIL or a live list built in the planner context.
    Ok(unsafe { PlanList::from_raw(queries.cast()) })
}
pub(crate) fn amcostestimate(root: PlanRoot<'_>, path: PlanNode<'_>, loop_count: f64) -> Result<[f64; 5], SiftError> {
    let pi = node_inspect(path.as_ptr().cast());
    // SAFETY: `IndexPath.indexinfo` is a live `IndexOptInfo`.
    let ii_ref: PlanIndex<'_> = unsafe { plan_live(pi.child)? };
    let idx = crate::planner_maintenance::plan::ast::idx_info(ii_ref);
    let pre = planner_costs::amcost_est(root, path, ii_ref, loop_count)?;
    if pre.quarantine {
        return Ok([pre.startup, pre.total, pre.selectivity, pre.correlation, f64::from_bits(pre.pages)]);
    }
    if pre.other {
        return Ok([1e30, 1e30, 1.0, 0.0, idx.pages.max(1) as f64]);
    }
    let queries = if idx.nkeys > 1 { PlanList::NIL } else { qual_query_exprs(path)? };
    let w = index_work(idx.oid as u32, idx.tablespace as u32, queries)?;
    let (startup, total, pages) =
        if w.known { (w.cost, w.cost, w.pages) } else { (pre.startup, pre.total, f64::from_bits(pre.pages)) };
    Ok([startup, total, pre.selectivity, 0.0, pages])
}
fn generic_query_sel(indexoid: u32, nqueries: i32) -> Result<f64, SiftError> {
    let r = planner::corpus_stats(u64::from(indexoid))?;
    Ok(rs_generic_query_sel(r.valid, r.docs, r.length, r.bytes, nqueries))
}
fn scan_cost_docs(
    root: PlanRoot<'_>,
    rel: PlanRel<'_>,
    cand: &ScanCand<'_>,
    docs: f64,
    sc: &mut ScanCost,
) -> Result<(), SiftError> {
    let r = planner_costs::fetch_pages_cost(root, rel, cand.index, docs)?;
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
fn scan_cost(root: PlanRoot<'_>, rel: PlanRel<'_>, cand: &ScanCand<'_>, ranked: bool) -> Result<ScanCost, SiftError> {
    let mut sc = ScanCost::default();
    let secured = rel_secured(root, rel)?;
    let idx = crate::planner_maintenance::plan::ast::idx_info(cand.index);
    if !secured {
        sc.idx = index_work(idx.oid as u32, idx.tablespace as u32, cand.queries)?;
    }
    let meta = host::clause_cost(root.as_ptr().cast(), rel.as_ptr().cast(), cand.residual.as_ptr().cast())?;
    sc.qual = meta.per_tuple;
    let rel_tuples = meta.tuples;
    let rel_rows = meta.rows;
    let fallback_sel =
        if secured { UNKNOWN_QUERY_SEL } else { generic_query_sel(idx.oid as u32, cand.queries.len() as i32)? };
    let docs_in = if sc.idx.known { sc.idx.est_docs } else { rel_tuples * fallback_sel };
    scan_cost_docs(root, rel, cand, docs_in, &mut sc)?;
    sc.pass = if sc.idx.known { (rel_rows / sc.docs).min(1.0) } else { meta.selectivity };
    if ranked && (!cand.attr.is_empty() || !cand.semi.is_empty()) && cand.attr_sel < 1.0 {
        sc.pass = (sc.pass / cand.attr_sel.max(1e-9)).min(1.0);
    }
    Ok(sc)
}
pub(crate) fn any_list_too_long(root: PlanRoot<'_>, cand: &ScanCand<'_>, sc: &ScanCost) -> Result<bool, SiftError> {
    let has_arr = planner::any_array(cand.queries)?;
    if !has_arr {
        return Ok(false);
    }
    let k = scan_limit(root, false)?;
    let rows = if k > 0 { sc.docs.min(k as f64) } else { sc.docs };
    let g = planner_globals();
    let lim = host::any_rows() as f64;
    Ok(rows > (f64::from(g.work_mem) / 4096.0).max(1.0) * lim)
}
#[allow(clippy::too_many_arguments)]
fn make_path<'a>(
    heapoid: u32,
    parent: PlanRel<'a>,
    cand: &ScanCand<'a>,
    mode: i32,
    k: i64,
    flags: u32,
    is_count: bool,
    ko: Option<&KeyedOrder<'a>>,
) -> Result<PlanNode<'a>, SiftError> {
    let idx = crate::planner_maintenance::plan::ast::idx_info(cand.index);
    let mut priv_l = ptr::null_mut();
    priv_l = list_append(priv_l, make_oid_const(idx.oid as u32)?)?;
    priv_l = list_append(priv_l, make_int4_const(mode)?)?;
    priv_l = list_append(priv_l, make_int8_const(if cand.late_k > 0 { cand.late_k } else { k })?)?;
    priv_l = list_append(priv_l, make_oid_const(heapoid)?)?;
    priv_l = list_append(priv_l, make_float8_const(0.0)?)?;
    priv_l = list_append(priv_l, make_float8_const(f64::INFINITY)?)?;
    let late_i = if ko.is_some() || cand.late_k <= 0 { 0 } else { cand.late_rows.min(i64::from(i32::MAX)) as i32 };
    priv_l = list_append(priv_l, make_int4_const(late_i)?)?;
    priv_l = list_append(priv_l, ko.map_or(ptr::null_mut(), |x| x.keyops.as_ptr().cast()))?;
    priv_l = list_append(priv_l, cand.attr.as_ptr().cast())?;
    priv_l = list_append(priv_l, cand.semi.as_ptr().cast())?;
    priv_l = list_append(priv_l, make_int4_const(0)?)?;
    priv_l = list_append(priv_l, make_int4_const(0)?)?;
    priv_l = list_append(priv_l, cand.queries.as_ptr().cast())?;
    priv_l = list_append(priv_l, ko.map_or(ptr::null_mut(), |x| x.exprs.as_ptr().cast()))?;
    priv_l = list_append(priv_l, cand.attr_params.as_ptr().cast())?;
    let cp = host::custom_path(parent.as_ptr().cast(), priv_l, u64::from(flags), is_count)?;
    // SAFETY: `host::custom_path` returns a live `CustomPath` node in the planner context.
    unsafe { plan_live(cp) }
}
pub(crate) fn late_quals(
    root: PlanRoot<'_>,
    rel: PlanRel<'_>,
    cand: &ScanCand<'_>,
    sc: &ScanCost,
    k: i64,
) -> Result<bool, SiftError> {
    if k <= 0 || cand.residual.is_empty() || cand.attr_all || !sc.idx.known || rel_secured(root, rel)? {
        return Ok(false);
    }
    let pages = host::rel_stats(rel.as_ptr().cast()).pages as f64;
    Ok(bounds_tie(pages, sc.docs) > 0.2)
}
fn scan_workers(rel: PlanRel<'_>, cand: &ScanCand<'_>, sc: &ScanCost, mode: i32, k: i64) -> Result<i32, SiftError> {
    let g = planner_globals();
    let ri = host::rel_stats(rel.as_ptr().cast());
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
    root: PlanRoot<'_>,
    rel: PlanRel<'_>,
    cand: &ScanCand<'_>,
    mode: i32,
    filter: Option<PlanNode<'_>>,
) -> Result<ScanEst, SiftError> {
    let sc = scan_cost(root, rel, cand, mode == SIFT_MODE_RANKED)?;
    let fe = if mode == SIFT_MODE_RANKED
        && let Some(filter) = filter
    {
        filter_estimate(root, rel, filter)?
    } else {
        FilterEst { cost: 0.0, sel: 1.0, start: 0.0, span: 1.0 }
    };
    Ok(ScanEst { sc, fe })
}
fn path_cost_in(
    rel: PlanRel<'_>,
    cand: &ScanCand<'_>,
    est: &ScanEst,
    mode: i32,
    k: i64,
    push: bool,
    nworkers: i32,
) -> Result<ScanPathCostIn, SiftError> {
    let g = planner_globals();
    let ri = host::rel_stats(rel.as_ptr().cast());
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
        has_attr_or_semi: !cand.attr.is_empty() || !cand.semi.is_empty(),
        attr_sel: cand.attr_sel,
        fe_sel: est.fe.sel,
        fe_cost: est.fe.cost,
        fe_start: est.fe.start,
        fe_span: est.fe.span,
        cpu_operator_cost: g.cpu_operator_cost,
        cpu_tuple_cost: g.cpu_tuple_cost,
    })
}
pub(super) struct ScanPaths<'a, 'b> {
    pub root: PlanRoot<'a>,
    pub rel: PlanRel<'a>,
    pub cand: &'b ScanCand<'a>,
    pub mode: i32,
    pub k: i64,
    pub pathkeys: PlanList<'a>,
    pub filter: Option<PlanNode<'a>>,
    pub parallel: bool,
    pub only_best: bool,
}
fn scan_path<'a>(
    paths: &ScanPaths<'a, '_>,
    est: &ScanEst,
    push: bool,
    nworkers: i32,
) -> Result<PlanNode<'a>, SiftError> {
    let ScanPaths { root, rel, cand, mode, k, pathkeys, filter, .. } = *paths;
    let mut plain = *cand;
    if push || nworkers > 0 {
        plain.late_k = 0;
    }
    let heapoid = host::relation_oid(root.as_ptr().cast(), rel.as_ptr().cast()) as u32;
    let cp = make_path(heapoid, rel, &plain, mode, k, 4, false, None)?;
    let cin = path_cost_in(rel, cand, est, mode, k, push, nworkers)?;
    let (rows, startup, total) = compute_scan_path_costs(&cin);
    let g = planner_globals();
    let ri = host::rel_stats(rel.as_ptr().cast());
    let all_baserels = root_info(root.as_ptr().cast()).baserels;
    let filter_psafe = !push || node_inspect(filter.as_ptr().cast::<sift_abi::PgNode>()).parallel_safe;
    let psafe = g.parallel_scan
        && ri.parallel
        && filter_psafe
        && !(mode == SIFT_MODE_RANKED && (is_partition(rel)? || !bms_is_singleton(all_baserels)?));
    let cpaths = if mode == SIFT_MODE_RANKED && push {
        list_append(ptr::null_mut(), filter.as_ptr().cast())?
    } else {
        ptr::null_mut()
    };
    host::set_path_cost(
        cp.as_ptr().cast(),
        pathkeys.as_ptr().cast(),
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
pub(crate) fn cheaper(a: PlanNode<'_>, b: Option<PlanNode<'_>>) -> Result<bool, SiftError> {
    let Some(b) = b else {
        return Ok(true);
    };
    let g = planner_globals();
    let cost_of = |p: PlanNode<'_>| -> Result<f64, SiftError> {
        let pi = node_inspect(p.as_ptr().cast());
        let k_c = node_inspect(
            unsafe { PlanList::from_raw(pi.detail.cast()) }
                .get(SIFT_PRIV_K as usize)
                .as_ptr()
                .cast::<sift_abi::PgNode>(),
        );
        let hinted = (k_c.value as i64) > 0;
        Ok(if hinted && pi.number == 0 { pi.startup + pi.rows * g.cpu_tuple_cost } else { pi.total })
    };
    Ok(cost_of(a)? < cost_of(b)?)
}
pub(super) fn add_scan_paths<'a>(
    paths: &ScanPaths<'a, '_>,
    est: &ScanEst,
    push: bool,
    best: &mut Option<PlanNode<'a>>,
    best_partial: &mut Option<PlanNode<'a>>,
) -> Result<(), SiftError> {
    let ScanPaths { root, rel, cand, mode, k, filter, parallel, only_best, .. } = *paths;
    let cp = scan_path(paths, est, push, 0)?;
    if only_best {
        if cheaper(cp, *best)? {
            *best = Some(cp);
        }
    } else {
        planner::add_plan(rel, cp, false)?;
    }
    let qpk = crate::planner_maintenance::plan::ast::root_info(root.as_ptr().cast()).pathkeys;
    let shared_hits = if mode != SIFT_MODE_RANKED {
        0.0
    } else if unsafe { PlanList::from_raw(qpk.cast()) }.len() > 1 {
        (k as f64).max(est.sc.docs)
    } else {
        k as f64
    };
    let g = planner_globals();
    let rel_tuples = host::rel_stats(rel.as_ptr().cast()).tuples;
    let fits = shared_hits.min(rel_tuples.max(1.0)) * SIFT_PAR_HIT_SIZE <= f64::from(g.work_mem) * 512.0;
    let filter_psafe = !push || node_inspect(filter.as_ptr().cast::<sift_abi::PgNode>()).parallel_safe;
    let nworkers = if parallel && fits && filter_psafe { scan_workers(rel, cand, &est.sc, mode, k)? } else { 0 };
    if nworkers > 0 {
        let pcp = scan_path(paths, est, push, nworkers)?;
        if only_best {
            if cheaper(pcp, *best_partial)? {
                *best_partial = Some(pcp);
            }
        } else {
            planner::add_plan(rel, pcp, true)?;
        }
    }
    Ok(())
}
pub(crate) fn keyed_path<'a>(
    root: PlanRoot<'a>,
    rel: PlanRel<'a>,
    cand: &ScanCand<'a>,
    est: &ScanEst,
    ko: &KeyedOrder<'a>,
    k: i64,
) -> Result<Option<PlanNode<'a>>, SiftError> {
    let g = planner_globals();
    let ri = host::rel_stats(rel.as_ptr().cast());
    let tfrac = root_info(root.as_ptr().cast()).fraction;
    let Some((startup, total)) = compute_keyed_path_costs(
        tfrac,
        k,
        ko.exprs.len() as i32,
        ri.pages as f64,
        est.sc.idx.cost,
        est.sc.docs,
        est.sc.tuple,
        f64::from(g.work_mem),
        g.cpu_operator_cost,
        g.cpu_tuple_cost,
    ) else {
        return Ok(None);
    };
    let heapoid = host::relation_oid(root.as_ptr().cast(), rel.as_ptr().cast()) as u32;
    let cp = make_path(heapoid, rel, cand, SIFT_MODE_RANKED, k, 4, false, Some(ko))?;
    host::set_path_cost(
        cp.as_ptr().cast(),
        ko.pathkeys.as_ptr().cast(),
        ptr::null_mut(),
        0,
        ri.rows,
        startup,
        total,
        false,
        false,
    );
    Ok(Some(cp))
}
pub(super) fn unknown_query_path<'a>(
    paths: &ScanPaths<'a, '_>,
    est: &ScanEst,
    best: &mut Option<PlanNode<'a>>,
    best_partial: &mut Option<PlanNode<'a>>,
) -> Result<(), SiftError> {
    let ScanPaths { root, rel, cand, k, filter, .. } = *paths;
    let def = ScanEst {
        sc: scan_cost(root, rel, cand, false)?,
        fe: FilterEst { cost: 0.0, sel: 1.0, start: 0.0, span: 1.0 },
    };
    let rel_tuples = host::rel_stats(rel.as_ptr().cast()).tuples;
    let base = path_cost_in(rel, cand, est, SIFT_MODE_RANKED, k, false, 0)?;
    let win = if filter.is_none() {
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
        return add_scan_paths(paths, &def, false, best, best_partial);
    };
    let cp = scan_path(paths, &def, false, 0)?;
    let priv_l = node_inspect(cp.as_ptr().cast()).detail;
    host::attach_child(
        cp.as_ptr().cast(),
        filter.as_ptr().cast::<sift_abi::PgNode>(),
        unsafe { PlanList::from_raw(priv_l.cast()) }.get(SIFT_PRIV_GATE as usize).as_ptr().cast::<sift_abi::PgNode>(),
        unsafe { PlanList::from_raw(priv_l.cast()) }
            .get(SIFT_PRIV_GATE_TO as usize)
            .as_ptr()
            .cast::<sift_abi::PgNode>(),
        from,
        to,
    )?;
    if cheaper(cp, *best)? {
        *best = Some(cp);
    }
    Ok(())
}
pub(crate) fn count_path<'a>(
    root: PlanRoot<'a>,
    input_rel: PlanRel<'a>,
    output_rel: PlanRel<'a>,
    cand: &ScanCand<'a>,
    heapoid: u32,
    nworkers: i32,
) -> Result<Option<PlanNode<'a>>, SiftError> {
    let sc = scan_cost(root, input_rel, cand, false)?;
    let g = planner_globals();
    let mut groups = 1.0f64;
    let mut glist = ptr::null_mut();
    if cand.ngroup_cols > 0 {
        groups = planner::groups(root, cand.group_exprs, sc.docs)?;
        if groups * ((cand.ngroup_cols as f64) * 8.0 + 24.0) > f64::from(g.work_mem) * 512.0 {
            return Ok(None);
        }
        for i in 0..cand.ngroup_cols {
            glist = list_append(glist, make_int4_const(cand.group_col[i])?)?;
            glist = list_append(glist, make_int4_const(i32::from(cand.group_attno[i]))?)?;
            glist = list_append(glist, make_oid_const(cand.group_type[i])?)?;
        }
    }
    let cp = make_path(heapoid, output_rel, cand, SIFT_MODE_COUNT, 0, 0, true, None)?;
    let actual_res = planner::actual_clauses(cand.residual)?;
    let mut priv_l = node_inspect(cp.as_ptr().cast()).detail;
    priv_l = list_append(priv_l.cast(), actual_res.as_ptr().cast())?.cast();
    priv_l = list_append(priv_l.cast(), glist.cast())?.cast();
    let in_ri = host::rel_stats(input_rel.as_ptr().cast());
    let out_ri = host::rel_stats(output_rel.as_ptr().cast());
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
        !cand.attr.is_empty(),
        cand.attr_sel,
        cand.ngroup_cols as i32,
        groups,
        g.cpu_operator_cost,
        g.cpu_tuple_cost,
    );
    host::set_private_cost(
        cp.as_ptr().cast(),
        priv_l.cast(),
        i64::from(nworkers),
        groups,
        startup,
        total,
        g.parallel_scan && out_ri.parallel,
        nworkers > 0,
    );
    Ok(Some(cp))
}
pub(crate) fn add_parallel_count(
    root: PlanRoot<'_>,
    input_rel: PlanRel<'_>,
    output_rel: PlanRel<'_>,
    cand: &ScanCand<'_>,
    heapoid: u32,
) -> Result<(), SiftError> {
    let sc = scan_cost(root, input_rel, cand, false)?;
    let nworkers = scan_workers(input_rel, cand, &sc, SIFT_MODE_COUNT, 0)?;
    if nworkers == 0 {
        return Ok(());
    }
    let Some(cp) = count_path(root, input_rel, output_rel, cand, heapoid, nworkers)? else {
        return Ok(());
    };
    planner_costs::gather_agg_path(root, output_rel, cp, i64::from(nworkers))?;
    Ok(())
}
