//! Additional Rust interception for BM25 planner ops (`op 21..=25`), eliminating
//! ~350 C LOC from `src/host_pg/bm25_pg_d.c`.

use core::ffi::{CStr, c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::SiftErrBuf;
use sift_host::SiftError;

use crate::agg_plan_pl_rest_ffi::pg_hooks_tail::sift_agg_subquery_ordered;
use crate::agg2_planner_ffi::join_asof_exec_ffi::sift_agg_asof_paths;
use crate::agg2_planner_ffi::join_batch_agg_ffi::sift_agg_path_has_sift_op;
use crate::bm25_engine::SiftAnalyzerConfig;
use crate::bm25_engine::analyze::{sift_analyzer_config_agrees, sift_analyzer_config_default};
use crate::bm25_engine::analyze_api::sift_analyzer_config_set_synthetic;
use crate::flip6_planner::pb::read::sift_agg_fetch_cost;
use crate::r3_ajsp_ffi::maint_quar_entry_ffi::sift_quarantine_cost;
use crate::r3_bm25_ffi::host_ops::live_ops::r3_host_analyzer_cfg_from_index;
use crate::r3_bm25_ffi::host_ops::r3_pos_text_slice;
use crate::r3_bm25_ffi::pg_a::ranges_exec::check_st;
use crate::r3_bm25_ffi::pg_b::pg_syms::{
    add_column_to_pathtarget, bms_add_member, bms_overlap, clause_selectivity, construct_array,
    copyObjectImpl, create_empty_pathtarget, create_gather_path, exprCollation,
    get_atttypetypmodcoll, get_func_name, get_func_namespace, get_namespace_oid,
    get_opfamily_member, get_tablespace_page_costs, get_typlenbyval, index_close, index_open,
    lappend, list_append_unique, list_concat, list_concat_copy, list_copy, make_opclause,
    makeConst, makeTargetEntry, makeVar, mark_partial_aggref, palloc0, pg_detoast_datum_packed,
    pg_try, pull_var_clause, set_opfuncid, set_pathtarget_cost_width, sift_agg_semi_paths,
    sift_relid_is_sift_table,
};
use crate::r3_bm25_ffi::pg_b::plan_ast::{
    BOOLOID, NT_ARRAYEXPR, NT_CONST, NT_VAR, TEXTARRAYOID, TEXTOID, list_len, list_nth,
    node_inspect,
};
use crate::r3_bm25_ffi::pg_b::{Bm25PgCall, sift_bm25_pg_op};
use crate::r3_core_ffi::crt::pg_syms::sift_db_has_extension;
use crate::r3_csys_ffi::store_ops::sift_store_ops_any;
use crate::tbc_rest_ffi::agg_join_ffi::exports::{
    sift_agg_join_paths, sift_agg_materialize_inner, sift_agg_rels_have_index,
};
use crate::unnest_pg::plan_cost::sift_agg_unnest_apply_rel;

const F_ARRAY_TO_STRING_ANYARRAY_TEXT_TEXT: u32 = 395;
const SIFT_FIELD_SEP: u8 = 0x1e;
const JOIN_INNER: c_int = 0;
const JOIN_UNIQUE_OUTER: c_int = 5;
const JOIN_UNIQUE_INNER: c_int = 6;
const RELOPT_BASEREL: i64 = 0;
const RTE_RELATION: i64 = 0;
const RTE_SUBQUERY: i64 = 1;
const RTE_FUNCTION: i64 = 3;
const PVC_RECURSE_PLACEHOLDERS: c_int = 0x0010;

unsafe extern "C" {
    fn sift_agg_rel_paths(rt: *mut c_void, rel: *mut c_void, rti: u32, rte: *mut c_void);
    fn index_pages_fetched(
        tuples_fetched: f64,
        pages: u32,
        index_pages: f64,
        root: *mut c_void,
    ) -> f64;
}

#[inline]
unsafe fn c_plan(op: i32, sub: i64, fill: impl FnOnce(&mut Bm25PgCall)) -> Bm25PgCall {
    let mut x = Bm25PgCall::zeroed();
    x.i[0] = sub;
    fill(&mut x);
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `sift_bm25_pg_op` wraps PG calls in `SIFT_HOST_TRY`.
    let st = unsafe { sift_bm25_pg_op(op, &raw mut x, &mut eb) };
    // SAFETY: zero live `Drop` locals.
    unsafe { check_st(st, &eb) };
    x
}

pub(crate) fn try_plan_ext_op(op: i32, c: &mut Bm25PgCall) -> Option<Result<(), SiftError>> {
    let sub = c.i[0];
    let k = c.i[1];
    match (op, sub) {
        (21, 2) if k == 4 => Some(exec_opclause_sel(c)),
        (22, 0) => Some(exec_sections_elems(c)),
        (22, 6) => Some(exec_build_text_array(c)),
        (23, 1) => Some(exec_amcost_est(c)),
        (23, 3) => Some(exec_fetch_pages_cost(c)),
        (23, 18) => Some(exec_gather_agg_path(c)),
        (24, 1) => Some(exec_build_scan_tlist(c)),
        (25, 2) => Some(exec_join_agg_paths(c)),
        (25, 3) => Some(exec_rel_agg_paths(c)),
        _ => None,
    }
}

fn exec_opclause_sel(c: &mut Bm25PgCall) -> Result<(), SiftError> {
    let (rt, rel, ii, val_type, val_datum, strat) =
        (c.p[0], c.p[1], c.p[2], c.u[0] as u32, c.u[1] as usize, c.i[2] as i16);
    let info = pg_try(|| unsafe {
        c_plan(21, 3, |x| {
            x.p[0] = rt;
            x.p[1] = rel;
            x.p[2] = ii;
        })
    })?;
    let (rel_relid, tbl_oid, attno, opfam) =
        (info.u[0] as c_int, info.u[1] as u32, info.i[1] as i16, info.u[2] as u32);
    c.f[0] = pg_try(|| unsafe {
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
        let cst = makeConst(val_type, -1, coll, c_int::from(tl), val_datum, false, bv);
        let cl = make_opclause(opno, BOOLOID, false, var, cst, 0, coll);
        set_opfuncid(cl);
        clause_selectivity(rt, cl, rel_relid, JOIN_INNER, ptr::null_mut())
    })?;
    Ok(())
}

fn exec_sections_elems(c: &mut Bm25PgCall) -> Result<(), SiftError> {
    let fid = c.u[0] as u32;
    let args = c.p[0];
    c.p[1] = ptr::null_mut();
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
        if list_len(args)? == 1 {
            let a0 = node_inspect(list_nth(args, 0)?)?;
            if a0.i[1] == NT_ARRAYEXPR {
                c.p[1] = a0.p[1];
            }
        }
        return Ok(());
    }
    if fid == F_ARRAY_TO_STRING_ANYARRAY_TEXT_TEXT && list_len(args)? >= 3 {
        let a0 = node_inspect(list_nth(args, 0)?)?;
        let a1 = node_inspect(list_nth(args, 1)?)?;
        let a2 = node_inspect(list_nth(args, 2)?)?;
        if a0.i[1] == NT_ARRAYEXPR
            && a1.i[1] == NT_CONST
            && a2.i[1] == NT_CONST
            && !a1.b[0]
            && !a2.b[0]
        {
            let sep_ok = pg_try(|| unsafe {
                let s1 = pg_detoast_datum_packed(a1.u[1] as *mut c_void);
                let s2 = pg_detoast_datum_packed(a2.u[1] as *mut c_void);
                let (mut p1, mut p2) = (ptr::null(), ptr::null());
                let (mut l1, mut l2) = (0 as c_int, 0 as c_int);
                r3_pos_text_slice(s1, &mut p1, &mut l1);
                r3_pos_text_slice(s2, &mut p2, &mut l2);
                l1 == 1 && *p1.cast::<u8>() == SIFT_FIELD_SEP && l2 == 0
            })?;
            if sep_ok {
                c.p[1] = a0.p[1];
            }
        }
    }
    Ok(())
}

fn exec_amcost_est(c: &mut Bm25PgCall) -> Result<(), SiftError> {
    let (rt, ip, ii, loop_cnt) = (c.p[0], c.p[1], c.p[2], c.f[0]);
    pg_try(|| unsafe {
        let ii_inf = c_plan(21, 1, |x| {
            x.i[1] = 2;
            x.p[0] = ii;
        });
        let idx = index_open(ii_inf.u[0] as u32, 0);
        let (mut st, mut tot, mut sel, mut cor, mut pg) = (0.0f64, 0.0f64, 0.0f64, 0.0f64, 0.0f64);
        let out = sift_quarantine_cost(
            idx,
            ii_inf.u[3] as f64,
            &mut st,
            &mut tot,
            &mut sel,
            &mut cor,
            &mut pg,
        );
        let mut other = false;
        if !out && ii_inf.i[2] > 1 {
            let mut have = SiftAnalyzerConfig::zeroed();
            let mut dflt = SiftAnalyzerConfig::zeroed();
            let mut eb = SiftErrBuf::zeroed();
            check_st(r3_host_analyzer_cfg_from_index(idx, &mut have, &mut eb), &eb);
            sift_analyzer_config_set_synthetic(&mut have, c_int::from(have.prefix_len), c"".as_ptr());
            sift_analyzer_config_default(&mut dflt);
            other = !sift_analyzer_config_agrees(&have, &dflt);
        }
        index_close(idx, 0);
        if !out && !other {
            let gc = c_plan(23, 19, |x| {
                x.p[0] = rt;
                x.p[1] = ip;
                x.f[0] = loop_cnt;
            });
            st = gc.f[0];
            tot = gc.f[1];
            sel = gc.f[2];
            pg = gc.f[3];
        }
        *c = Bm25PgCall::zeroed();
        c.f = [st, tot, sel, cor];
        c.b[0] = out;
        c.b[1] = other;
        c.u[0] = pg.to_bits();
    })
}

fn exec_fetch_pages_cost(c: &mut Bm25PgCall) -> Result<(), SiftError> {
    let (rt, rel, ii, est_rows) = (c.p[0], c.p[1], c.p[2], c.f[0]);
    pg_try(|| unsafe {
        let inf = c_plan(23, 20, |x| {
            x.p[0] = rt;
            x.p[1] = rel;
            x.p[2] = ii;
        });
        let (rel_pages, rel_tbl_oid, rel_spc, ii_pages) =
            (inf.u[0] as u32, inf.u[1] as u32, inf.u[2] as u32, inf.u[3] as f64);
        let (rel_rows, rel_tuples, total_table_pages) = (inf.f[0], inf.f[1], inf.f[2]);
        let cl = est_rows.max(rel_rows).min(rel_tuples.max(1.0));
        let fc = sift_agg_fetch_cost(sift_relid_is_sift_table(rel_tbl_oid));
        let (mut rc, mut sc) = (0.0f64, 0.0f64);
        get_tablespace_page_costs(rel_spc, &mut rc, &mut sc);
        let pages_arg = (rel_pages as f64).min((total_table_pages + ii_pages).max(1.0)) as u32;
        let fetched = index_pages_fetched(cl, pages_arg, ii_pages, rt);
        *c = Bm25PgCall::zeroed();
        c.u[0] = u64::from(rel_pages);
        c.u[1] = sc.to_bits();
        c.u[2] = fc.to_bits();
        c.f = [rel_rows, rel_tuples, fetched, rc];
    })
}

fn exec_build_scan_tlist(c: &mut Bm25PgCall) -> Result<(), SiftError> {
    let (rel, p1, p2, p3, p4) = (c.p[0], c.p[1], c.p[2], c.p[3], c.p[4]);
    let rel_inf = pg_try(|| unsafe {
        c_plan(24, 3, |x| x.p[0] = rel)
    })?;
    let reltarget_exprs = rel_inf.p[1];
    let rel_id = rel_inf.u[0] as i64;
    let vars = pg_try(|| unsafe {
        let l1 = list_concat_copy(reltarget_exprs, p1);
        let l2 = list_concat(l1, list_copy(p2));
        let l3 = list_concat(l2, list_copy(p3));
        pull_var_clause(l3, PVC_RECURSE_PLACEHOLDERS)
    })?;
    let nvars = list_len(vars)?;
    let mut exprs = ptr::null_mut();
    for i in 0..nvars {
        let v = list_nth(vars, i)?;
        let ni = node_inspect(v)?;
        if ni.i[1] == NT_VAR && ni.i[2] == rel_id {
            exprs = pg_try(|| unsafe { list_append_unique(exprs, v) })?;
        }
    }
    exprs = pg_try(|| unsafe { list_concat(exprs, p4) })?;
    let ne = list_len(exprs)?;
    let mut tl = ptr::null_mut();
    for i in 0..ne {
        let e = list_nth(exprs, i)?;
        tl = pg_try(|| unsafe { lappend(tl, makeTargetEntry(e, (i + 1) as i16, ptr::null_mut(), false)) })?;
    }
    c.p[5] = tl;
    Ok(())
}

fn exec_join_agg_paths(c: &mut Bm25PgCall) -> Result<(), SiftError> {
    let (rt, jr, ore, ire, jt, ex, op_rels, b0, b1) =
        (c.p[0], c.p[1], c.p[2], c.p[3], c.i[1] as c_int, c.p[4], c.p[5], c.b[0], c.b[1]);
    pg_try(|| unsafe {
        let jinf = c_plan(25, 17, |x| {
            x.p[0] = jr;
            x.p[1] = ore;
            x.p[2] = ire;
        });
        let (jr_relids, ore_lat, ire_lat, ore_cheap, ire_cheap) =
            (jinf.p[3], jinf.p[4], jinf.p[5], jinf.p[6], jinf.p[7]);
        let ire_kind = jinf.i[1];
        if b1 && sift_agg_rels_have_index(rt, jr_relids) {
            if b0 {
                sift_agg_join_paths(rt, jr, ore, ire, jt, ex);
                if ire_kind == RELOPT_BASEREL && !ire_lat.is_null() && ore_lat.is_null() {
                    sift_agg_asof_paths(rt, jr, ore, ire, jt, ex);
                }
            }
            if jt == JOIN_UNIQUE_INNER || jt == JOIN_UNIQUE_OUTER {
                sift_agg_semi_paths(rt, jr, ore, ire, jt, ex);
            }
        } else if bms_overlap(jr_relids, op_rels)
            && b0
            && (sift_agg_path_has_sift_op(rt, ore_cheap) || sift_agg_path_has_sift_op(rt, ire_cheap))
        {
            sift_agg_join_paths(rt, jr, ore, ire, jt, ex);
        }
    })
}

fn exec_rel_agg_paths(c: &mut Bm25PgCall) -> Result<(), SiftError> {
    let (rt, rel, rte, rti) = (c.p[0], c.p[1], c.p[2], c.u[0] as u32);
    pg_try(|| unsafe {
        let inf = c_plan(25, 18, |x| {
            x.p[0] = rt;
            x.p[1] = rel;
            x.p[2] = rte;
        });
        let rtekind = inf.i[1];
        let rel_relids = inf.p[4];
        let lateral = inf.u[2] != 0;
        if rtekind == RTE_RELATION && sift_agg_rels_have_index(rt, rel_relids) {
            sift_agg_rel_paths(rt, rel, rti, rte);
        } else if rtekind == RTE_SUBQUERY {
            sift_agg_subquery_ordered(rt, rel, rti);
        } else if rtekind == RTE_FUNCTION && lateral {
            sift_agg_unnest_apply_rel(rt, rel, rte);
        }
        *c = inf;
    })
}

fn exec_build_text_array(c: &mut Bm25PgCall) -> Result<(), SiftError> {
    let (qs, is_const) = (c.p[0], c.b[0]);
    if !is_const {
        let first = list_nth(qs, 0)?;
        let coll = pg_try(|| unsafe { exprCollation(first) })?;
        c.p[1] = pg_try(|| unsafe {
            c_plan(22, 19, |x| {
                x.p[0] = qs;
                x.u[0] = u64::from(coll);
            })
            .p[1]
        })?;
        return Ok(());
    }
    let n = list_len(qs)?;
    let ts: *mut usize = pg_try(|| unsafe { palloc0(n.max(1) * size_of::<usize>()).cast() })?;
    let mut coll = 0u32;
    for i in 0..n {
        let ni = node_inspect(list_nth(qs, i)?)?;
        if i == 0 {
            coll = ni.u[2] as u32;
        }
        unsafe { *ts.add(i) = ni.u[1] as usize };
    }
    c.p[1] = pg_try(|| unsafe {
        let arr = construct_array(ts, n as c_int, TEXTOID, -1, false, b'i' as i8);
        makeConst(TEXTARRAYOID, -1, coll, -1, arr as usize, false, false)
    })?;
    Ok(())
}

fn exec_gather_agg_path(c: &mut Bm25PgCall) -> Result<(), SiftError> {
    const AGGSPLIT_INITIAL_SERIAL: c_int = 1 | 2;
    let (rt, out, cp, nworkers) = (c.p[0], c.p[1], c.p[2], c.i[1]);
    let exprs = pg_try(|| unsafe { c_plan(24, 3, |x| x.p[0] = out).p[1] })?;
    let ne = list_len(exprs)?;
    let pt = pg_try(|| unsafe { create_empty_pathtarget() })?;
    for i in 0..ne {
        let agg = list_nth(exprs, i)?;
        pg_try(|| unsafe {
            let p = copyObjectImpl(agg);
            mark_partial_aggref(p, AGGSPLIT_INITIAL_SERIAL);
            add_column_to_pathtarget(pt, p, 0);
        })?;
    }
    pg_try(|| unsafe {
        set_pathtarget_cost_width(rt, pt);
        let mut rows = (nworkers as f64) + 1.0;
        let gp = create_gather_path(rt, out, cp, pt, ptr::null_mut(), &mut rows);
        let _ = c_plan(23, 21, |x| {
            x.p[0] = rt;
            x.p[1] = out;
            x.p[2] = cp;
            x.p[3] = pt;
            x.p[4] = gp;
        });
    })
}

pub(crate) fn _keep_ext_imports() {
    let _ = (
        sift_agg_materialize_inner as usize,
        sift_db_has_extension as usize,
        sift_store_ops_any as usize,
        bms_add_member as usize,
        size_of::<usize>(),
    );
}
