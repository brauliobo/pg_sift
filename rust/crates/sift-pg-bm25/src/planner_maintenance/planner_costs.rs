use super::host;
use crate::SiftAnalyzerConfig;
use crate::bm25::{
    sift_agg_asof_paths, sift_agg_fetch_cost, sift_agg_join_paths, sift_agg_materialize_inner,
    sift_agg_path_has_sift_op, sift_agg_rel_paths, sift_agg_rels_have_index, sift_agg_subquery_ordered,
    sift_agg_unnest_apply_rel, sift_quarantine_cost,
};
use crate::dispatch::live::index_analyzer_config;
use crate::dispatch::pos_text_slice;
use crate::guard::opt_slice;
use crate::planner_maintenance::pg_syms::{
    add_column_to_pathtarget, bm25a_relid_is_sift_table, bms_overlap, clause_selectivity, construct_array,
    copyObjectImpl, create_empty_pathtarget, exprCollation, get_func_namespace, get_opfamily_member, get_typlenbyval,
    lappend, list_append_unique, list_concat, list_concat_copy, list_copy, make_const, make_opclause, makeTargetEntry,
    makeVar, mark_partial_aggref, pg_detoast_datum_packed, pg_try, pull_var_clause, set_opfuncid,
    set_pathtarget_cost_width, sift_agg_semi_paths,
};
use crate::planner_maintenance::plan::ast::{
    BOOLOID, NT_ARRAYEXPR, NT_CONST, NT_VAR, PgRef, PlanIndex, PlanList, PlanNode, PlanRel, PlanRoot, PlanSet,
    TEXTARRAYOID, TEXTOID, list_iter, list_ptr_at, node_inspect, plan_live,
};
use core::ffi::{c_char, c_int};
use core::ptr;
use sift_abi::HostPlannerInfo;
use sift_bm25::SIFT_FIELD_SEP;
use sift_host::SiftError;
use sift_pg_base::pg::{LockMode, OpenRel};
use sift_pg_base::sys::pg_layout;
use sift_pg_sys::pg::{get_atttypetypmodcoll, get_func_name, get_namespace_oid, get_tablespace_page_costs};
const F_ARRAY_TO_STRING_ANYARRAY_TEXT_TEXT: u32 = 384;
sift_pg_base::pg_extern! {
    fn index_pages_fetched(tuples_fetched: f64, pages: u32, index_pages: f64, root: *mut HostPlannerInfo) -> f64;
}
pub(super) fn opclause_sel(
    root: PlanRoot<'_>,
    relation: PlanRel<'_>,
    index: PlanIndex<'_>,
    datatype: u64,
    datum: u64,
    strategy: i64,
) -> Result<f64, SiftError> {
    let (rt, rel, ii, val_type, val_datum, strat) = (
        root.as_ptr().cast(),
        relation.as_ptr().cast(),
        index.as_ptr().cast(),
        datatype as u32,
        datum as usize,
        strategy as i16,
    );
    let info = host::index_key(rt, rel, ii);
    let (rel_relid, tbl_oid, attno, opfam) =
        (info.relid as c_int, info.oid as u32, info.key as i16, info.family as u32);
    let output_value = pg_try(|| unsafe {
        let (mut typid, mut coll) = (0u32, 0u32);
        let mut typmod = 0i32;
        get_atttypetypmodcoll(tbl_oid, attno, &mut typid, &mut typmod, &mut coll);
        let opno = get_opfamily_member(opfam, typid, val_type, strat);
        if opno == 0 {
            return 0.0;
        }
        let (mut tl, mut bv) = (0i16, false);
        get_typlenbyval(val_type, &mut tl, &mut bv);
        let var = makeVar(rel_relid, attno, typid, typmod, coll, 0);
        let cst = make_const(val_type, -1, coll, c_int::from(tl), val_datum, false, bv);
        let cl = make_opclause(opno, BOOLOID, false, var.cast(), cst.cast(), 0, coll);
        set_opfuncid(cl.cast());
        clause_selectivity(rt, cl.cast(), rel_relid, pg_layout().join_inner, ptr::null_mut())
    })?;
    Ok(output_value)
}
pub(super) fn sections_elems<'a>(args: PlanList<'a>, func: u64) -> Result<PlanList<'a>, SiftError> {
    let fid = func as u32;
    let args_p = args.as_ptr().cast();
    let mut output_value = ptr::null_mut();
    let is_sections = pg_try(|| unsafe {
        let fn_p = get_func_name(fid);
        if fn_p.is_null() {
            return false;
        }
        let nsp = get_func_namespace(fid);
        let sift_nsp = get_namespace_oid(c"sift".as_ptr(), true);
        nsp == sift_nsp && sift_pg_base::cstr::cstr_bytes(fn_p) == b"sections"
    })?;
    if is_sections {
        if args.len() == 1 {
            let a0 = node_inspect(list_ptr_at(args_p, 0));
            if a0.tag == NT_ARRAYEXPR {
                output_value = a0.child;
            }
        }
        // SAFETY: `output_value` is null or the `elements` list of `ArrayExpr`.
        return Ok(unsafe { PlanList::from_raw(output_value.cast()) });
    }
    if fid == F_ARRAY_TO_STRING_ANYARRAY_TEXT_TEXT && args.len() >= 3 {
        let mut it = list_iter(args_p);
        let a0 = node_inspect(it.next().unwrap_or(ptr::null_mut()));
        let a1 = node_inspect(it.next().unwrap_or(ptr::null_mut()));
        let a2 = node_inspect(it.next().unwrap_or(ptr::null_mut()));
        if a0.tag == NT_ARRAYEXPR && a1.tag == NT_CONST && a2.tag == NT_CONST && !a1.is_null && !a2.is_null {
            let sep_ok = pg_try(|| unsafe {
                let s1 = pg_detoast_datum_packed((a1.value as *mut u8).cast());
                let s2 = pg_detoast_datum_packed((a2.value as *mut u8).cast());
                let (mut p1, mut p2) = (ptr::null(), ptr::null());
                let (mut l1, mut l2) = (0i32, 0i32);
                pos_text_slice(s1.cast(), &mut p1, &mut l1);
                pos_text_slice(s2.cast(), &mut p2, &mut l2);
                opt_slice(p1.cast::<u8>(), l1.max(0) as usize) == [SIFT_FIELD_SEP] && l2 == 0
            })?;
            if sep_ok {
                output_value = a0.child;
            }
        }
    }
    // SAFETY: `output_value` is null or the `elements` list of `ArrayExpr`.
    Ok(unsafe { PlanList::from_raw(output_value.cast()) })
}
pub(super) fn build_text_array<'a>(queries: PlanList<'a>, constant: bool) -> Result<PlanNode<'a>, SiftError> {
    let queries_p = queries.as_ptr().cast();
    if !constant {
        let first = list_ptr_at(queries_p, 0);
        let coll = pg_try(|| unsafe { exprCollation(first) })?;
        let output_value = host::array_expr(queries_p, u64::from(coll))?;
        // SAFETY: `host::array_expr` returns a live `ArrayExpr` node.
        return unsafe { plan_live(output_value) };
    }
    let mut ts: Vec<usize> = Vec::with_capacity(queries.len());
    let mut coll = 0u32;
    for (i, q) in list_iter(queries_p).enumerate() {
        let ni = node_inspect(q);
        if i == 0 {
            coll = ni.collation as u32;
        }
        ts.push(ni.value as usize);
    }
    // SAFETY: `ts` holds `ts.len()` text datums copied by `construct_array`.
    let node = pg_try(|| unsafe {
        let arr = construct_array(ts.as_mut_ptr(), ts.len() as c_int, TEXTOID, -1, false, b'i' as c_char);
        make_const(TEXTARRAYOID, -1, coll, -1, arr as usize, false, false)
    })?;
    // SAFETY: `make_const` returns a live `Const` node.
    unsafe { plan_live(node) }
}
pub(super) struct AmcostEst {
    pub quarantine: bool,
    pub other: bool,
    pub startup: f64,
    pub total: f64,
    pub selectivity: f64,
    pub correlation: f64,
    pub pages: u64,
}
pub(super) fn amcost_est(
    root: PlanRoot<'_>,
    path: PlanNode<'_>,
    index: PlanIndex<'_>,
    loops: f64,
) -> Result<AmcostEst, SiftError> {
    let ii_inf = host::idx_info(index.as_ptr().cast());
    let idx = OpenRel::<sift_pg_base::pg::IndexRel>::open(ii_inf.oid as u32, LockMode::NO_LOCK)?;
    let (mut st, mut tot, mut sel, mut cor, mut pg) = (0.0f64, 0.0f64, 0.0f64, 0.0f64, 0.0f64);
    // SAFETY: `idx` is open for the duration of the call.
    let out = pg_try(|| unsafe {
        sift_quarantine_cost(idx.as_ptr(), ii_inf.pages as f64, &mut st, &mut tot, &mut sel, &mut cor, &mut pg)
    })?;
    let mut other = false;
    if !out && ii_inf.nkeys > 1 {
        // SAFETY: `idx` is open.
        let mut config = unsafe { index_analyzer_config(idx.as_ptr()) }?;
        config.clear_fields();
        other = !config.agrees(&SiftAnalyzerConfig::default());
    }
    drop(idx);
    if !out && !other {
        let gc = pg_try(|| host::generic_cost(root.as_ptr().cast(), path.as_ptr().cast(), loops))?;
        st = gc.startup;
        tot = gc.total;
        sel = gc.selectivity;
        pg = gc.pages;
    }
    Ok(AmcostEst {
        startup: st,
        total: tot,
        selectivity: sel,
        correlation: cor,
        quarantine: out,
        other,
        pages: pg.to_bits(),
    })
}
pub(super) struct FetchPagesCost {
    pub rows: f64,
    pub tuples: f64,
    pub fetched: f64,
    pub random_cost: f64,
    pub pages: u64,
    pub seq_cost: u64,
    pub fetch_cost: u64,
}
pub(super) fn fetch_pages_cost(
    root: PlanRoot<'_>,
    relation: PlanRel<'_>,
    index: PlanIndex<'_>,
    estimate: f64,
) -> Result<FetchPagesCost, SiftError> {
    let root_p = root.as_ptr().cast();
    pg_try(|| unsafe {
        let inf = host::table_stats(root_p, relation.as_ptr().cast(), index.as_ptr().cast());
        let (rel_pages, rel_tbl_oid, rel_spc, ii_pages) =
            (inf.pages as u32, inf.oid as u32, inf.tablespace as u32, inf.index_pages as f64);
        let (rel_rows, rel_tuples, total_table_pages) = (inf.rows, inf.tuples, inf.total_pages);
        let cl = estimate.max(rel_rows).min(rel_tuples.max(1.0));
        let fc = sift_agg_fetch_cost(bm25a_relid_is_sift_table(rel_tbl_oid));
        let (mut rc, mut sc) = (0.0f64, 0.0f64);
        get_tablespace_page_costs(rel_spc, &mut rc, &mut sc);
        let pages_arg = (rel_pages as f64).min((total_table_pages + ii_pages).max(1.0)) as u32;
        let fetched = index_pages_fetched(cl, pages_arg, ii_pages, root_p);
        FetchPagesCost {
            pages: u64::from(rel_pages),
            seq_cost: sc.to_bits(),
            fetch_cost: fc.to_bits(),
            rows: rel_rows,
            tuples: rel_tuples,
            fetched,
            random_cost: rc,
        }
    })
}
pub(super) fn gather_agg_path(
    root: PlanRoot<'_>,
    relation: PlanRel<'_>,
    path: PlanNode<'_>,
    workers: i64,
) -> Result<(), SiftError> {
    const AGGSPLIT_INITIAL_SERIAL: c_int = 2 | 4;
    let exprs = host::rel_target(relation.as_ptr().cast()).exprs;
    let pt = pg_try(|| unsafe { create_empty_pathtarget() })?;
    for agg in list_iter(exprs) {
        pg_try(|| unsafe {
            let p = copyObjectImpl(agg);
            mark_partial_aggref(p.cast(), AGGSPLIT_INITIAL_SERIAL);
            add_column_to_pathtarget(pt.cast(), p.cast(), 0);
        })?;
    }
    pg_try(|| unsafe {
        set_pathtarget_cost_width(root.as_ptr().cast(), pt.cast());
        let rows = (workers as f64) + 1.0;
        host::add_agg(root.as_ptr().cast(), relation.as_ptr().cast(), path.as_ptr().cast(), pt, rows);
    })
}
pub(super) fn build_scan_tlist<'a>(
    relation: PlanRel<'a>,
    residual: PlanList<'a>,
    keys: PlanList<'a>,
    cuts: PlanList<'a>,
    scores: PlanList<'a>,
) -> Result<PlanList<'a>, SiftError> {
    let rel_inf = host::rel_target(relation.as_ptr().cast());
    let reltarget_exprs = rel_inf.exprs;
    let rel_id = rel_inf.relid as i64;
    let vars = pg_try(|| unsafe {
        let l1 = list_concat_copy(reltarget_exprs, residual.as_ptr().cast());
        let l2 = list_concat(l1, list_copy(keys.as_ptr().cast()));
        let l3 = list_concat(l2, list_copy(cuts.as_ptr().cast()));
        pull_var_clause(l3.cast(), pg_layout().pvc_recurse_placeholders)
    })?;
    // SAFETY: `vars` and `scores` are live PostgreSQL lists in the planner context.
    let tl = pg_try(|| unsafe {
        let mut exprs = ptr::null_mut();
        for v in list_iter(vars) {
            let ni = node_inspect(v);
            if ni.tag == NT_VAR && ni.kind == rel_id {
                exprs = list_append_unique(exprs, v.cast());
            }
        }
        exprs = list_concat(exprs, scores.as_ptr().cast());
        let mut tl = ptr::null_mut();
        for (i, e) in list_iter(exprs).enumerate() {
            tl = lappend(tl, makeTargetEntry(e.cast(), (i + 1) as i16, ptr::null_mut(), false).cast());
        }
        tl
    })?;
    // SAFETY: `tl` is NIL or a live list of `TargetEntry` nodes.
    Ok(unsafe { PlanList::from_raw(tl.cast()) })
}
#[allow(clippy::too_many_arguments)]
pub(super) fn join_agg_paths(
    root: PlanRoot<'_>,
    join: PlanRel<'_>,
    outer: PlanRel<'_>,
    inner: PlanRel<'_>,
    extra: Option<PgRef<'_, sift_pg_sys::pg::JoinPathExtraData>>,
    rels: PlanSet<'_>,
    kind: i64,
    scored: bool,
    aggregate: bool,
) -> Result<(), SiftError> {
    let (rt, jr, ore, ire, jt, ex, op_rels, b0, b1) = (
        root.as_ptr().cast(),
        join.as_ptr().cast::<sift_abi::HostRelOptInfo>(),
        outer.as_ptr().cast(),
        inner.as_ptr().cast(),
        kind as c_int,
        extra.map_or(ptr::null_mut(), |e| e.as_ptr()),
        rels.as_ptr().cast(),
        scored,
        aggregate,
    );
    pg_try(|| unsafe {
        sift_agg_materialize_inner(root, join, outer, inner, jt, extra);
        host::semi_paths(rt, jr.cast(), ore, ire, ex.cast(), i64::from(jt));
        let jinf = host::join_paths(jr.cast(), ore, ire);
        let (jr_relids, ore_lat, ire_lat, ore_cheap, ire_cheap) =
            (jinf.relids, jinf.outer_lateral, jinf.inner_lateral, jinf.outer_path, jinf.inner_path);
        let ire_kind = jinf.kind;
        if b1 && sift_agg_rels_have_index(rt, jr_relids) {
            if b0 {
                sift_agg_join_paths(root, join, outer, inner, jt, extra);
                if ire_kind == i64::from(pg_layout().relopt_baserel) && !ire_lat.is_null() && ore_lat.is_null() {
                    sift_agg_asof_paths(root, join, outer, inner, jt, extra);
                }
            }
            if jt == pg_layout().join_unique_inner || jt == pg_layout().join_unique_outer {
                sift_agg_semi_paths(rt.cast(), jr, ore, ire, jt as u32, ex);
            }
        } else if bms_overlap(jr_relids, op_rels)
            && b0
            && (sift_agg_path_has_sift_op(rt, ore_cheap.cast()) || sift_agg_path_has_sift_op(rt, ire_cheap.cast()))
        {
            sift_agg_join_paths(root, join, outer, inner, jt, extra);
        }
    })
}
pub(super) fn rel_agg_paths(
    root: PlanRoot<'_>,
    relation: PlanRel<'_>,
    entry: PgRef<'_, sift_pg_sys::pg::RangeTblEntry>,
    pos: u64,
) -> Result<host::RelQuery, SiftError> {
    let (rt, rel, rte, rti) = (root.as_ptr().cast(), relation.as_ptr().cast(), entry.as_ptr().cast(), pos as u32);
    pg_try(|| {
        let inf = host::rel_query(rt, rel, rte);
        let rtekind = inf.rtekind;
        let rel_relids = inf.relids;
        let lateral = inf.lateral != 0;
        if rtekind == i64::from(pg_layout().rte_relation) && sift_agg_rels_have_index(rt, rel_relids) {
            sift_agg_rel_paths(root, relation, entry);
        } else if rtekind == i64::from(pg_layout().rte_subquery) {
            sift_agg_subquery_ordered(root, relation, rti);
        } else if rtekind == i64::from(pg_layout().rte_function) && lateral {
            sift_agg_unnest_apply_rel(root, relation, entry);
        }
        inf
    })
}
