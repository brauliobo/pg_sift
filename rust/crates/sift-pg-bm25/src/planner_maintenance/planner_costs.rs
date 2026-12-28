//! Planner selectivity, index costs and aggregate paths.

use super::host;
use crate::bm25::sift_agg_rel_paths;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use sift_pg_base::sys::pg_layout;

use sift_abi::{HostIndexOptInfo, HostPlannerInfo, HostRelOptInfo, PgList, PgNode, SiftErrBuf};
use sift_host::SiftError;

use crate::SiftAnalyzerConfig;
use crate::analyze::{sift_analyzer_config_agrees, sift_analyzer_config_default};
use crate::analyze_api::sift_analyzer_config_set_synthetic;
use crate::bm25::sift_agg_asof_paths;
use crate::bm25::sift_agg_fetch_cost;
use crate::bm25::sift_agg_join_paths;
use crate::bm25::sift_agg_materialize_inner;
use crate::bm25::sift_agg_path_has_sift_op;
use crate::bm25::sift_agg_rels_have_index;
use crate::bm25::sift_agg_subquery_ordered;
use crate::bm25::sift_agg_unnest_apply_rel;
use crate::bm25::sift_quarantine_cost;
use crate::dispatch::live::pg_analyzer_cfg_from_index;
use crate::dispatch::pos_text_slice;
use crate::index_access::ranges_exec::check_st;
use crate::planner_maintenance::pg_syms::{
    add_column_to_pathtarget, bms_overlap, clause_selectivity, construct_array, copyObjectImpl,
    create_empty_pathtarget, exprCollation, get_atttypetypmodcoll, get_func_name,
    get_func_namespace, get_namespace_oid, get_opfamily_member, get_tablespace_page_costs,
    get_typlenbyval, index_close, index_open, lappend, list_append_unique, list_concat,
    list_concat_copy, list_copy, make_const, make_opclause, makeTargetEntry, makeVar,
    mark_partial_aggref, palloc0, pg_detoast_datum_packed, pg_try, pull_var_clause, set_opfuncid,
    set_pathtarget_cost_width, sift_agg_semi_paths, sift_relid_is_sift_table,
};
use crate::planner_maintenance::plan::ast::BOOLOID;
use crate::planner_maintenance::plan::ast::NT_ARRAYEXPR;
use crate::planner_maintenance::plan::ast::NT_CONST;
use crate::planner_maintenance::plan::ast::NT_VAR;
use crate::planner_maintenance::plan::ast::TEXTARRAYOID;
use crate::planner_maintenance::plan::ast::TEXTOID;
use crate::planner_maintenance::plan::ast::list_len;
use crate::planner_maintenance::plan::ast::list_nth;
use crate::planner_maintenance::plan::ast::node_inspect;

use sift_bm25::SIFT_FIELD_SEP;
const F_ARRAY_TO_STRING_ANYARRAY_TEXT_TEXT: u32 = 384;

unsafe extern "C" {
    fn index_pages_fetched(
        tuples_fetched: f64,
        pages: u32,
        index_pages: f64,
        root: *mut HostPlannerInfo,
    ) -> f64;
}

pub(super) fn opclause_sel(
    root: *mut HostPlannerInfo,
    relation: *mut c_void,
    index: *mut HostIndexOptInfo,
    datatype: u64,
    datum: u64,
    strategy: i64,
) -> Result<f64, SiftError> {
    let (rt, rel, ii, val_type, val_datum, strat) = (
        root,
        relation,
        index,
        datatype as u32,
        datum as usize,
        strategy as i16,
    );
    let info = host::index_key(rt, rel.cast(), ii);
    let (rel_relid, tbl_oid, attno, opfam) = (
        info.relid as i32,
        info.oid as u32,
        info.key as i16,
        info.family as u32,
    );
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
        let cl = make_opclause(opno, BOOLOID, false, var.cast(), cst, 0, coll);
        set_opfuncid(cl);
        clause_selectivity(rt, cl, rel_relid, pg_layout().join_inner, ptr::null_mut())
    })?;
    Ok(output_value)
}

pub(super) fn sections_elems(args: *mut PgList, func: u64) -> Result<*mut PgList, SiftError> {
    let fid = func as u32;

    let mut output_value = ptr::null_mut();
    let is_sections = pg_try(|| unsafe {
        let fn_p = get_func_name(fid);
        if fn_p.is_null() {
            return false;
        }
        let nsp = get_func_namespace(fid);
        let sift_nsp = get_namespace_oid(c"sift".as_ptr(), true);
        nsp == sift_nsp && CStr::from_ptr(fn_p).to_bytes() == b"sections"
    })?;
    if is_sections {
        if list_len(args) == 1 {
            let a0 = node_inspect(list_nth(args, 0));
            if a0.tag == NT_ARRAYEXPR {
                output_value = a0.child;
            }
        }
        return Ok(output_value.cast());
    }
    if fid == F_ARRAY_TO_STRING_ANYARRAY_TEXT_TEXT && list_len(args) >= 3 {
        let a0 = node_inspect(list_nth(args, 0));
        let a1 = node_inspect(list_nth(args, 1));
        let a2 = node_inspect(list_nth(args, 2));
        if a0.tag == NT_ARRAYEXPR
            && a1.tag == NT_CONST
            && a2.tag == NT_CONST
            && !a1.is_null
            && !a2.is_null
        {
            let sep_ok = pg_try(|| unsafe {
                let s1 = pg_detoast_datum_packed(a1.value as *mut c_void);
                let s2 = pg_detoast_datum_packed(a2.value as *mut c_void);
                let (mut p1, mut p2) = (ptr::null(), ptr::null());
                let (mut l1, mut l2) = (0i32, 0i32);
                pos_text_slice(s1, &mut p1, &mut l1);
                pos_text_slice(s2, &mut p2, &mut l2);
                l1 == 1 && *p1.cast::<u8>() == SIFT_FIELD_SEP && l2 == 0
            })?;
            if sep_ok {
                output_value = a0.child;
            }
        }
    }
    Ok(output_value.cast())
}

pub(super) fn build_text_array(
    queries: *mut PgList,
    constant: bool,
) -> Result<*mut PgNode, SiftError> {
    if !constant {
        let first = list_nth(queries, 0);
        let coll = pg_try(|| unsafe { exprCollation(first) })?;
        let output_value = host::array_expr(queries, u64::from(coll))?;
        return Ok(output_value);
    }
    let n = list_len(queries);
    let ts: *mut usize = pg_try(|| unsafe { palloc0(n.max(1) * size_of::<usize>()).cast() })?;
    let mut coll = 0u32;
    for i in 0..n {
        let ni = node_inspect(list_nth(queries, i));
        if i == 0 {
            coll = ni.collation as u32;
        }
        unsafe { *ts.add(i) = ni.value as usize };
    }
    pg_try(|| unsafe {
        let arr = construct_array(ts, n as i32, TEXTOID, -1, false, b'i' as c_char);
        make_const(TEXTARRAYOID, -1, coll, -1, arr as usize, false, false)
    })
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
    root: *mut HostPlannerInfo,
    path: *mut PgNode,
    index: *mut HostIndexOptInfo,
    loops: f64,
) -> Result<AmcostEst, SiftError> {
    pg_try(|| unsafe {
        let ii_inf = host::idx_info(index);
        let idx = index_open(ii_inf.oid as u32, 0);
        let (mut st, mut tot, mut sel, mut cor, mut pg) = (0.0f64, 0.0f64, 0.0f64, 0.0f64, 0.0f64);
        let out = sift_quarantine_cost(
            idx,
            ii_inf.pages as f64,
            &mut st,
            &mut tot,
            &mut sel,
            &mut cor,
            &mut pg,
        );
        let mut other = false;
        if !out && ii_inf.nkeys > 1 {
            let mut have = SiftAnalyzerConfig::default();
            let mut dflt = SiftAnalyzerConfig::default();
            let mut eb = SiftErrBuf::default();
            check_st(pg_analyzer_cfg_from_index(idx, &mut have, &mut eb), &eb);
            sift_analyzer_config_set_synthetic(
                &mut have,
                c_int::from(have.prefix_len),
                c"".as_ptr(),
            );
            sift_analyzer_config_default(&mut dflt);
            other = !sift_analyzer_config_agrees(&have, &dflt);
        }
        index_close(idx, 0);
        if !out && !other {
            let gc = host::generic_cost(root, path, loops);
            st = gc.startup;
            tot = gc.total;
            sel = gc.selectivity;
            pg = gc.pages;
        }
        AmcostEst {
            startup: st,
            total: tot,
            selectivity: sel,
            correlation: cor,
            quarantine: out,
            other,
            pages: pg.to_bits(),
        }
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
    root: *mut HostPlannerInfo,
    relation: *mut c_void,
    index: *mut HostIndexOptInfo,
    estimate: f64,
) -> Result<FetchPagesCost, SiftError> {
    pg_try(|| unsafe {
        let inf = host::table_stats(root, relation.cast(), index);
        let (rel_pages, rel_tbl_oid, rel_spc, ii_pages) = (
            inf.pages as u32,
            inf.oid as u32,
            inf.tablespace as u32,
            inf.index_pages as f64,
        );
        let (rel_rows, rel_tuples, total_table_pages) = (inf.rows, inf.tuples, inf.total_pages);
        let cl = estimate.max(rel_rows).min(rel_tuples.max(1.0));
        let fc = sift_agg_fetch_cost(sift_relid_is_sift_table(rel_tbl_oid));
        let (mut rc, mut sc) = (0.0f64, 0.0f64);
        get_tablespace_page_costs(rel_spc, &mut rc, &mut sc);
        let pages_arg = (rel_pages as f64).min((total_table_pages + ii_pages).max(1.0)) as u32;
        let fetched = index_pages_fetched(cl, pages_arg, ii_pages, root);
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
    root: *mut HostPlannerInfo,
    relation: *mut c_void,
    path: *mut PgNode,
    workers: i64,
) -> Result<(), SiftError> {
    const AGGSPLIT_INITIAL_SERIAL: c_int = 2 | 4;

    let exprs = host::rel_target(relation.cast()).exprs;
    let ne = list_len(exprs);
    let pt = pg_try(|| unsafe { create_empty_pathtarget() })?;
    for i in 0..ne {
        let agg = list_nth(exprs, i);
        pg_try(|| unsafe {
            let p = copyObjectImpl(agg);
            mark_partial_aggref(p.cast(), AGGSPLIT_INITIAL_SERIAL);
            add_column_to_pathtarget(pt, p, 0);
        })?;
    }
    pg_try(|| unsafe {
        set_pathtarget_cost_width(root, pt);
        let rows = (workers as f64) + 1.0;
        host::add_agg(root, relation.cast(), path, pt, rows);
    })
}

pub(super) fn build_scan_tlist(
    relation: *mut c_void,
    residual: *mut PgNode,
    keys: *mut c_void,
    cuts: *mut PgNode,
    scores: *mut PgList,
) -> Result<*mut PgList, SiftError> {
    let rel_inf = host::rel_target(relation.cast());
    let reltarget_exprs = rel_inf.exprs;
    let rel_id = rel_inf.relid as i64;
    let vars = pg_try(|| unsafe {
        let l1 = list_concat_copy(reltarget_exprs, residual.cast());
        let l2 = list_concat(l1, list_copy(keys.cast()));
        let l3 = list_concat(l2, list_copy(cuts.cast()));
        pull_var_clause(l3.cast(), pg_layout().pvc_recurse_placeholders)
    })?;
    let nvars = list_len(vars);
    let mut exprs = ptr::null_mut();
    for i in 0..nvars {
        let v = list_nth(vars, i);
        let ni = node_inspect(v);
        if ni.tag == NT_VAR && ni.kind == rel_id {
            exprs = pg_try(|| unsafe { list_append_unique(exprs, v.cast()) })?;
        }
    }
    exprs = pg_try(|| unsafe { list_concat(exprs, scores) })?;
    let ne = list_len(exprs);
    let mut tl = ptr::null_mut();
    for i in 0..ne {
        let e = list_nth(exprs, i);
        tl = pg_try(|| unsafe {
            lappend(
                tl,
                makeTargetEntry(e, (i + 1) as i16, ptr::null_mut(), false).cast(),
            )
        })?;
    }
    Ok(tl)
}

pub(super) struct JoinAggPathsArgs {
    pub(super) root: *mut HostPlannerInfo,
    pub(super) join: *mut c_void,
    pub(super) outer: *mut HostRelOptInfo,
    pub(super) inner: *mut HostRelOptInfo,
    pub(super) extra: *mut c_void,
    pub(super) rels: *mut c_void,
    pub(super) kind: i64,
    pub(super) scored: bool,
    pub(super) aggregate: bool,
}
pub(super) fn join_agg_paths(
    JoinAggPathsArgs {
        root,
        join,
        outer,
        inner,
        extra,
        rels,
        kind,
        scored,
        aggregate,
    }: JoinAggPathsArgs,
) -> Result<(), SiftError> {
    let (rt, jr, ore, ire, jt, ex, op_rels, b0, b1) = (
        root,
        join,
        outer,
        inner,
        kind as i32,
        extra,
        rels,
        scored,
        aggregate,
    );
    pg_try(|| unsafe {
        sift_agg_materialize_inner(rt, jr, ore, ire, jt, ex);
        host::semi_paths(rt, jr, ore, ire, ex, i64::from(jt));
        let jinf = host::join_paths(jr, ore, ire);
        let (jr_relids, ore_lat, ire_lat, ore_cheap, ire_cheap) = (
            jinf.relids,
            jinf.outer_lateral,
            jinf.inner_lateral,
            jinf.outer_path,
            jinf.inner_path,
        );
        let ire_kind = jinf.kind;
        if b1 && sift_agg_rels_have_index(rt, jr_relids) {
            if b0 {
                sift_agg_join_paths(rt, jr, ore, ire, jt, ex);
                if ire_kind == i64::from(pg_layout().relopt_baserel)
                    && !ire_lat.is_null()
                    && ore_lat.is_null()
                {
                    sift_agg_asof_paths(rt, jr.cast(), ore, ire, jt, ex);
                }
            }
            if jt == pg_layout().join_unique_inner || jt == pg_layout().join_unique_outer {
                sift_agg_semi_paths(rt.cast(), jr, ore, ire, jt as u32, ex);
            }
        } else if bms_overlap(jr_relids, op_rels.cast())
            && b0
            && (sift_agg_path_has_sift_op(rt, ore_cheap)
                || sift_agg_path_has_sift_op(rt, ire_cheap))
        {
            sift_agg_join_paths(rt, jr, ore, ire, jt, ex);
        }
    })
}

pub(super) fn rel_agg_paths(
    root: *mut HostPlannerInfo,
    relation: *mut c_void,
    entry: *mut PgNode,
    pos: u64,
) -> Result<host::RelQuery, SiftError> {
    let (rt, rel, rte, rti) = (root, relation, entry, pos as u32);
    pg_try(|| unsafe {
        let inf = host::rel_query(rt, rel.cast(), rte);
        let rtekind = inf.rtekind;
        let rel_relids = inf.relids;
        let lateral = inf.lateral != 0;
        if rtekind == i64::from(pg_layout().rte_relation)
            && sift_agg_rels_have_index(rt, rel_relids)
        {
            sift_agg_rel_paths(rt.cast(), rel.cast(), rti, rte.cast());
        } else if rtekind == i64::from(pg_layout().rte_subquery) {
            sift_agg_subquery_ordered(rt, rel.cast(), rti);
        } else if rtekind == i64::from(pg_layout().rte_function) && lateral {
            sift_agg_unnest_apply_rel(rt, rel.cast(), rte.cast());
        }
        inf
    })
}
