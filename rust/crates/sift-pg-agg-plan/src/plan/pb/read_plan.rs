//! Split from `pb/read.rs`: equivalent plan cost comparison, CTE scan row
//! estimation, and read-cost call dispatcher.

use super::backend;
use super::backend::query;
use crate::plan::host::pg_leaf;
use crate::plan::pb::leaf_helpers::{pb_op1, pb_op2};
use core::ffi::c_void;
use core::ptr;

use sift_cost::{
    PlanCostSummary, plan_cached_probe_cost_exact as plan_cached_probe_cost, plan_equiv_cost,
    plan_no_costlier, plan_no_costlier_plain,
};
use sift_host::SiftError;
use sift_plan_ir::PathCost;

use super::misc_plan::has_agg_spec_rs;
use super::read::{
    clamp_row_est, dim_price, native_read_cost_rs, pg_cost_params, probe_run_cost_rs,
    rel_read_cost_rs,
};
use super::{
    PB_TAG_AGG as TAG_AGG, PB_TAG_APPEND as TAG_APPEND,
    PB_TAG_BITMAP_HEAP_SCAN as TAG_BITMAP_HEAP_SCAN, PB_TAG_CUSTOM_SCAN as TAG_CUSTOM_SCAN,
    PB_TAG_HASH as TAG_HASH, PB_TAG_INDEX_ONLY_SCAN as TAG_INDEX_ONLY_SCAN,
    PB_TAG_INDEX_SCAN as TAG_INDEX_SCAN, PB_TAG_LIMIT as TAG_LIMIT,
    PB_TAG_MATERIAL as TAG_MATERIAL, PB_TAG_MERGE_APPEND as TAG_MERGE_APPEND,
    PB_TAG_NESTLOOP as TAG_NESTLOOP, PB_TAG_SORT as TAG_SORT,
    PB_TAG_SUBQUERY_SCAN as TAG_SUBQUERY_SCAN, PB_TAG_UNIQUE as TAG_UNIQUE, SiftPbLeafArgs,
    TAG_BITMAP_INDEX_SCAN, TAG_CTE_SCAN, TAG_FUNCTION_SCAN, TAG_HASHJOIN, TAG_MEMOIZE,
    TAG_MERGEJOIN, TAG_RESULT, bms_is_empty, list_len, list_nth, node_tag, pg_mcxt_delete,
    pg_mcxt_switch,
};
use crate::plan::consts::{TAG_OPEXPR, TAG_VAR};

use crate::plan::consts::{
    BTREE_AM_OID, F_JSONB_ARRAY_ELEMENTS, F_JSONB_ARRAY_ELEMENTS_TEXT, F_JSONB_EACH,
    F_JSONB_EACH_TEXT, F_JSONB_TO_RECORDSET, INNER_VAR, JOIN_INNER, JOIN_SEMI, OUTER_VAR,
    RTE_FUNCTION, SIFT_SUBSELECT_RUN_OPS,
};

// ============================================================================
// Equivalent Plan Cost Comparison (`sift_agg_plan_equiv_cost`, `no_costlier*`)
// ============================================================================

fn rel_class_info(relid: u32) -> Result<Option<(u32, f64, f64, u32)>, SiftError> {
    if relid == 0 {
        return Ok(None);
    }
    let mut a = SiftPbLeafArgs::default();
    a.u[0] = 0; // SearchSysCache1(RELOID, relid) -> relam, pages, tuples, tblspc
    a.u[1] = relid as u64;
    backend::core_ops::tail::syscache(&mut a)?;
    if a.u[0] == 0 {
        return Ok(None);
    }
    Ok(Some((
        a.u[1] as u32,
        a.d[0].max(1.0),
        a.d[1],
        a.u[2] as u32,
    )))
}

fn plan_under_wrappers(mut p: *const c_void) -> *const c_void {
    for _ in 0..32 {
        if p.is_null() {
            return p;
        }
        let tag = node_tag(p);
        if tag == TAG_LIMIT || tag == TAG_MATERIAL || tag == TAG_MEMOIZE || tag == TAG_RESULT {
            let pi = query::tail::plan_info(p.cast_mut());
            p = pi.left;
        } else if tag == TAG_SUBQUERY_SCAN {
            let pe = query::tail::plan_extra(p.cast_mut());
            p = pe.children;
        } else {
            return p;
        }
    }
    p
}

fn plan_cached_probe_run_cost(stmt: *const c_void, inner: *const c_void) -> Result<f64, SiftError> {
    let params = pg_cost_params();
    let scan = plan_under_wrappers(inner);
    if scan.is_null() {
        return Ok(-1.0);
    }
    let tag = node_tag(scan);
    let pi = query::tail::plan_info(scan.cast_mut());
    let lefttree = pi.left;
    let scan_qual = pi.qual;
    let scan_rows = pi.rows;
    let scan_total = pi.total;

    let indexid = if tag == TAG_BITMAP_HEAP_SCAN
        && !lefttree.is_null()
        && node_tag(lefttree) == TAG_BITMAP_INDEX_SCAN
    {
        let lpe = query::tail::plan_extra(lefttree);
        lpe.index_or_join as u32
    } else if tag == TAG_INDEX_SCAN || tag == TAG_INDEX_ONLY_SCAN {
        let pe = query::tail::plan_extra(scan.cast_mut());
        pe.index_or_join as u32
    } else {
        0
    };
    if indexid == 0 {
        return Ok(-1.0);
    }
    let spe = query::tail::plan_extra(scan.cast_mut());
    let scanrelid = spe.relid as u32;
    let indexqual = spe.children;

    let Some((idx_am, _, _, _)) = rel_class_info(indexid)? else {
        return Ok(-1.0);
    };
    if idx_am != BTREE_AM_OID {
        return Ok(-1.0);
    }
    let mut f1 = SiftPbLeafArgs::default();
    f1.u[0] = 9; // sift_tbl_is_f1_oid(IndexGetRelation(indexid, false))
    f1.u[1] = indexid as u64;
    backend::sift_range::op_sift_call(&mut f1)?;
    if f1.u[0] != 0 {
        return Ok(scan_total
            + if scan != inner {
                SIFT_SUBSELECT_RUN_OPS * params.cpu_operator_cost
            } else {
                0.0
            });
    }
    let psi = query::tail::pstmt_info(stmt.cast_mut());
    let rtable = psi.rtable;
    if scanrelid == 0 || (scanrelid as i32) > list_len(rtable) {
        return Ok(-1.0);
    }
    let rte = list_nth(rtable, (scanrelid as i32) - 1);
    let rti = query::rte_info(rte);
    let relid = rti.relid as u32;
    let Some((_, pages, reltuples, tblspc)) = rel_class_info(relid)? else {
        return Ok(-1.0);
    };

    let mut fetch_rows = scan_rows;
    let mut per_row_qual = 0.0;
    if !scan_qual.is_null() {
        let qc = pb_op1(backend::core_ops::tail::selectivity, 3, scan_qual)?;
        per_row_qual = qc.d[1];
    }
    if tag == TAG_BITMAP_HEAP_SCAN
        && !lefttree.is_null()
        && node_tag(lefttree) == TAG_BITMAP_INDEX_SCAN
    {
        let lpi = query::tail::plan_info(lefttree);
        fetch_rows = fetch_rows.max(lpi.rows);
    } else if (tag == TAG_INDEX_SCAN || tag == TAG_INDEX_ONLY_SCAN) && !scan_qual.is_null() {
        let mut uq = SiftPbLeafArgs::default();
        uq.u[0] = 1; // index_is_unique_full_eq(indexid, list_length(indexqual))
        uq.u[1] = indexid as u64;
        uq.i[0] = list_len(indexqual) as i64;
        backend::core_ops::tail::syscache(&mut uq)?;
        if uq.u[0] == 0 {
            let mut pq = SiftPbLeafArgs::default();
            pq.p[0] = stmt.cast_mut();
            pq.p[1] = scan_qual;
            pq.u[0] = scanrelid as u64;
            pq.u[1] = relid as u64;
            backend::core_ops::path_properties::plan_qual_sel(&mut pq)?;
            let sel = pq.d[0];
            let rt = pq.d[1];
            let mut est = if sel > 0.0 { scan_rows / sel } else { rt };
            if rt > 0.0 {
                est = est.min(rt);
            }
            fetch_rows = fetch_rows.max(clamp_row_est(est));
        }
    }
    let mut tc = SiftPbLeafArgs::default();
    tc.u[0] = 0;
    tc.u[1] = tblspc as u64;
    backend::core_ops::tail::selectivity(&mut tc)?;
    Ok(plan_cached_probe_cost(
        pages,
        fetch_rows,
        scan_total,
        per_row_qual,
        reltuples,
        tc.d[0],
        scan != inner,
        &params,
    ))
}

fn is_lateral_jsonb_unnest(stmt: *const c_void, fs: *const c_void) -> bool {
    let pe = query::tail::plan_extra(fs.cast_mut());
    let mut funcs = pe.children;
    let scanrelid = pe.relid as i32;
    if funcs.is_null() && scanrelid > 0 {
        let psi = query::tail::pstmt_info(stmt.cast_mut());
        let rtable = psi.rtable;
        if scanrelid <= list_len(rtable) {
            let rti = query::rte_info(list_nth(rtable, scanrelid - 1));
            if rti.kind == RTE_FUNCTION {
                funcs = rti.functions;
            }
        }
    }
    if list_len(funcs) != 1 {
        return false;
    }
    let mi = query::node_fields::range_function(list_nth(funcs, 0));
    let fe = mi;
    if node_tag(fe) != crate::plan::consts::TAG_FUNCEXPR {
        return false;
    }
    let fi = query::tail::op_func_info(fe);
    matches!(
        fi.function,
        F_JSONB_EACH
            | F_JSONB_EACH_TEXT
            | F_JSONB_ARRAY_ELEMENTS
            | F_JSONB_ARRAY_ELEMENTS_TEXT
            | F_JSONB_TO_RECORDSET
    )
}

fn rewritten_unnest_fanout(plan: *const c_void) -> Result<f64, SiftError> {
    if plan.is_null() {
        return Ok(-1.0);
    }
    let tag = node_tag(plan);
    if tag == TAG_CUSTOM_SCAN {
        if has_agg_spec_rs(plan) {
            let fa = pb_op1(backend::sift_range::op_sift_call, 15, plan.cast_mut())?;
            if fa.d[0] >= 0.0 {
                return Ok(fa.d[0]);
            }
        }
        let pe = query::tail::plan_extra(plan.cast_mut());
        for i in 0..list_len(pe.children) {
            let f = rewritten_unnest_fanout(list_nth(pe.children, i))?;
            if f > 0.0 {
                return Ok(f);
            }
        }
    }
    if tag == TAG_SUBQUERY_SCAN {
        let pe = query::tail::plan_extra(plan.cast_mut());
        let f = rewritten_unnest_fanout(pe.children)?;
        if f > 0.0 {
            return Ok(f);
        }
    }
    if tag == TAG_APPEND || tag == TAG_MERGE_APPEND {
        let pe = query::tail::plan_extra(plan.cast_mut());
        for i in 0..list_len(pe.children) {
            let f = rewritten_unnest_fanout(list_nth(pe.children, i))?;
            if f > 0.0 {
                return Ok(f);
            }
        }
    }
    let pi = query::tail::plan_info(plan.cast_mut());
    if !pi.left.is_null() {
        let f = rewritten_unnest_fanout(pi.left)?;
        if f > 0.0 {
            return Ok(f);
        }
    }
    if !pi.right.is_null() {
        rewritten_unnest_fanout(pi.right)
    } else {
        Ok(-1.0)
    }
}

fn cte_scan_source_att(node: *const c_void, attno: i16, depth: i32) -> Option<(i32, i16)> {
    if node.is_null() || depth >= 16 || attno <= 0 {
        return None;
    }
    let pi = query::tail::plan_info(node.cast_mut());
    if !pi.qual.is_null() || (attno as i32) > list_len(pi.targets) {
        return None;
    }
    let tle = list_nth(pi.targets, (attno as i32) - 1);
    let ti = query::tail::tle_info(tle);
    let expr = ti.expr;
    if expr.is_null() || node_tag(expr) != TAG_VAR {
        return None;
    }
    let vi = query::var_info(expr);
    let vatt = vi.attno as i16;
    let tag = node_tag(node);
    if tag == TAG_CTE_SCAN {
        let pe = query::tail::plan_extra(node.cast_mut());
        return Some((pe.cte_plan_id as i32, vatt));
    }
    if matches!(
        tag,
        TAG_HASH | TAG_SORT | TAG_UNIQUE | TAG_MATERIAL | TAG_MEMOIZE | TAG_AGG
    ) {
        return cte_scan_source_att(pi.left, vatt, depth + 1);
    }
    None
}

fn same_cte_self_join(node: *const c_void) -> bool {
    let tag = node_tag(node);
    if tag != TAG_HASHJOIN && tag != TAG_MERGEJOIN {
        return false;
    }
    let pi = query::tail::plan_info(node.cast_mut());
    if !pi.qual.is_null() {
        return false;
    }
    let pe = query::tail::plan_extra(node.cast_mut());
    let jtype = pe.index_or_join;
    let joinqual = pe.join_qual;
    let clauses = pe.children;
    if (jtype != JOIN_INNER && jtype != JOIN_SEMI) || !joinqual.is_null() || clauses.is_null() {
        return false;
    }
    let mut cte_id = -1i32;
    for i in 0..list_len(clauses) {
        let c = list_nth(clauses, i);
        if node_tag(c) != TAG_OPEXPR {
            return false;
        }
        let oi = query::tail::op_func_info(c);
        if list_len(oi.args) != 2 {
            return false;
        }
        let a0 = list_nth(oi.args, 0);
        let a1 = list_nth(oi.args, 1);
        if node_tag(a0) != TAG_VAR || node_tag(a1) != TAG_VAR {
            return false;
        }
        let lvi = query::var_info(a0);
        let rvi = query::var_info(a1);
        let (lvno, lvatt) = (lvi.varno as u32, lvi.attno as i16);
        let (rvno, rvatt) = (rvi.varno as u32, rvi.attno as i16);
        let (out_att, in_att) = if lvno == OUTER_VAR && rvno == INNER_VAR {
            (lvatt, rvatt)
        } else if lvno == INNER_VAR && rvno == OUTER_VAR {
            (rvatt, lvatt)
        } else {
            return false;
        };
        let Some((l_cte, l_att)) = cte_scan_source_att(pi.left, out_att, 0) else {
            return false;
        };
        let Some((r_cte, r_att)) = cte_scan_source_att(pi.right, in_att, 0) else {
            return false;
        };
        if l_cte != r_cte || l_att != r_att || (cte_id >= 0 && l_cte != cte_id) {
            return false;
        }
        cte_id = l_cte;
    }
    cte_id >= 0
}

fn plan_cte_scan_est_rows(stmt: *const c_void, node: *const c_void) -> f64 {
    if stmt.is_null() || node.is_null() || node_tag(node) != TAG_CTE_SCAN {
        return 0.0;
    }
    let pi = query::tail::plan_info(node.cast_mut());
    let node_rows = pi.rows;
    let pe = query::tail::plan_extra(node.cast_mut());
    let cte_id = pe.cte_plan_id as i32;
    let psi = query::tail::pstmt_info(stmt.cast_mut());
    let subplans = psi.subplans;
    if cte_id <= 0 || cte_id > list_len(subplans) {
        return node_rows;
    }
    let sub = list_nth(subplans, cte_id - 1);
    if sub.is_null() {
        return node_rows;
    }
    let mut est = node_rows;
    let spi = query::tail::plan_info(sub);
    let left = spi.left;
    let mut inner = spi.right;
    if !inner.is_null() && !left.is_null() {
        let stag = node_tag(sub);
        let is_semi = (stag == TAG_MERGEJOIN || stag == TAG_HASHJOIN || stag == TAG_NESTLOOP) && {
            let spe = query::tail::plan_extra(sub);
            spe.index_or_join == JOIN_SEMI
        };
        while !inner.is_null() {
            let itag = node_tag(inner);
            if itag != TAG_HASH && itag != TAG_SORT && itag != TAG_MATERIAL {
                break;
            }
            let ipi = query::tail::plan_info(inner);
            if ipi.left.is_null() {
                break;
            }
            inner = ipi.left;
        }
        if !inner.is_null() {
            let ipi = query::tail::plan_info(inner);
            let itag = node_tag(inner);
            let ok_kind = itag == TAG_UNIQUE
                || itag == TAG_AGG
                || (is_semi
                    && matches!(
                        itag,
                        TAG_INDEX_ONLY_SCAN | TAG_INDEX_SCAN | TAG_BITMAP_HEAP_SCAN
                    ));
            if ipi.rows > est && ok_kind {
                let lpi = query::tail::plan_info(left);
                if lpi.rows > 0.0 {
                    est = est.max(ipi.rows.min(lpi.rows));
                }
            }
        }
    }
    est
}

fn plan_equiv_walk(
    stmt: *const c_void,
    node: *const c_void,
    unnest_fanout: f64,
) -> Result<(f64, f64, f64, bool), SiftError> {
    if node.is_null() {
        return Ok((0.0, 1.0, 0.0, false));
    }
    let pi = query::tail::plan_info(node.cast_mut());
    let lefttree = pi.left;
    let righttree = pi.right;
    let node_rows = pi.rows;
    let node_total = pi.total;
    let tag = node_tag(node);

    if tag == TAG_CTE_SCAN {
        let eff = plan_cte_scan_est_rows(stmt, node);
        let rs = if node_rows > 0.0 {
            eff / node_rows
        } else {
            1.0
        };
        return Ok((node_total, rs, eff, false));
    }
    if tag == TAG_NESTLOOP && !lefttree.is_null() && !righttree.is_null() {
        let pe = query::tail::plan_extra(node.cast_mut());
        let nest_params = pe.children;
        let rpi = query::tail::plan_info(righttree);
        let r_ext_param = rpi.ext_param;
        let gc = query::guc_costs();
        let cpu_tup = gc.tuple_cost;

        if !nest_params.is_null() || !bms_is_empty(r_ext_param) {
            let run = plan_cached_probe_run_cost(stmt, righttree)?;
            if run >= 0.0 {
                let (oc, os, orows, _) = plan_equiv_walk(stmt, lefttree, unnest_fanout)?;
                let probe_rows = (node_rows * os).max(orows * rpi.rows);
                return Ok((
                    (oc + orows * run + probe_rows * cpu_tup).min(node_total),
                    os,
                    probe_rows,
                    true,
                ));
            }
        }
        if unnest_fanout > 0.0
            && node_tag(righttree) == TAG_FUNCTION_SCAN
            && rpi.rows > unnest_fanout
            && is_lateral_jsonb_unnest(stmt, righttree)
        {
            let (oc, _, orows, op) = plan_equiv_walk(stmt, lefttree, unnest_fanout)?;
            if op {
                let eff_pairs = orows * unnest_fanout;
                let rs = (eff_pairs / node_rows.max(1.0)).min(1.0);
                return Ok((
                    (oc + orows * rpi.total + eff_pairs * cpu_tup).min(node_total),
                    rs,
                    eff_pairs,
                    true,
                ));
            }
        }
    }
    if tag == TAG_SUBQUERY_SCAN {
        let pe = query::tail::plan_extra(node.cast_mut());
        let sub = pe.children;
        let (sc, ss, srows, sp) = plan_equiv_walk(stmt, sub, unnest_fanout)?;
        let sub_total = if sub.is_null() {
            0.0
        } else {
            let spi = query::tail::plan_info(sub);
            spi.total
        };
        return Ok((
            plan_equiv_cost(node_total, (node_total - sub_total).max(0.0), sc, ss),
            ss,
            srows,
            sp,
        ));
    }
    if tag == TAG_APPEND || tag == TAG_MERGE_APPEND {
        let pe = query::tail::plan_extra(node.cast_mut());
        let plans = pe.children;
        let (mut sum, mut raw, mut w_rows, mut s_rows, mut e_rows) = (0.0, 0.0, 0.0, 0.0, 0.0);
        let mut any_probe = false;
        for i in 0..list_len(plans) {
            let ch = list_nth(plans, i);
            let cpi = query::tail::plan_info(ch);
            let (cc, cs, crows, cp) = plan_equiv_walk(stmt, ch, unnest_fanout)?;
            sum += cc;
            raw += cpi.total;
            w_rows += cpi.rows;
            s_rows += cpi.rows * cs;
            e_rows += crows;
            any_probe |= cp;
        }
        let rs = if w_rows > 0.0 { s_rows / w_rows } else { 1.0 };
        return Ok((
            plan_equiv_cost(node_total, (node_total - raw).max(0.0), sum, rs),
            rs,
            e_rows,
            any_probe,
        ));
    }
    let (lc, ls, lrows, lp) = plan_equiv_walk(stmt, lefttree, unnest_fanout)?;
    let (rc, rs, rrows, rp) = plan_equiv_walk(stmt, righttree, unnest_fanout)?;
    let ltot = if lefttree.is_null() {
        0.0
    } else {
        let lpi = query::tail::plan_info(lefttree);
        lpi.total
    };
    let rtot = if righttree.is_null() {
        0.0
    } else {
        let rpi = query::tail::plan_info(righttree);
        rpi.total
    };
    let scale = ls * rs;
    let mut eff = node_rows * scale;
    if same_cte_self_join(node) {
        eff = eff.max(lrows.min(rrows));
    }
    Ok((
        plan_equiv_cost(
            node_total,
            (node_total - (ltot + rtot)).max(0.0),
            lc + rc,
            scale,
        ),
        scale,
        eff,
        lp || rp,
    ))
}

pub fn plan_equiv_cost_rs(
    plain: *const c_void,
    rewritten: *const c_void,
) -> Result<f64, SiftError> {
    if plain.is_null() {
        return Ok(0.0);
    }
    let ppsi = query::tail::pstmt_info(plain.cast_mut());
    if ppsi.plan.is_null() {
        return Ok(0.0);
    }
    let fanout = if !rewritten.is_null() {
        let rpsi = query::tail::pstmt_info(rewritten.cast_mut());
        rewritten_unnest_fanout(rpsi.plan)?
    } else {
        -1.0
    };
    let (cost, _, _, _) = plan_equiv_walk(plain, ppsi.plan, fanout)?;
    Ok(cost)
}

pub fn plan_no_costlier_rs(
    a: *const c_void,
    b: *const c_void,
    fuzz: f64,
) -> Result<bool, SiftError> {
    let pa = pb_op2(
        backend::sift_range::op_sift_call,
        16,
        a.cast_mut(),
        b.cast_mut(),
    )?;
    Ok(plan_no_costlier(
        PathCost {
            disabled_nodes: pa.i[0] as i32,
            startup: 0.0,
            total: pa.d[0],
        },
        PathCost {
            disabled_nodes: pa.i[1] as i32,
            startup: 0.0,
            total: pa.d[1],
        },
        fuzz,
    ))
}

pub fn plan_no_costlier_plain_rs(
    rewritten: *const c_void,
    plain: *const c_void,
    fuzz: f64,
    plain_cost_out: Option<&mut f64>,
) -> Result<bool, SiftError> {
    let rpsi = query::tail::pstmt_info(rewritten.cast_mut());
    let ppsi = query::tail::pstmt_info(plain.cast_mut());
    let pa = pb_op2(backend::sift_range::op_sift_call, 16, rpsi.plan, ppsi.plan)?;
    let (da, db, ca, cb) = (pa.i[0] as i32, pa.i[1] as i32, pa.d[0], pa.d[1]);
    let (has_equiv, equiv) = if da == db && db == 0 {
        let scratch = pg_leaf::create_context(
            core::ptr::null_mut(),
            c"sift cost compare".as_ptr().cast_mut().cast(),
        )?;
        let old = pg_mcxt_switch(scratch)?;
        let res = plan_equiv_cost_rs(plain, rewritten);
        let _ = pg_mcxt_switch(old);
        let _ = pg_mcxt_delete(scratch);
        (true, res?)
    } else {
        (false, 0.0)
    };
    let (ok, eff_plain) = plan_no_costlier_plain(
        PathCost {
            disabled_nodes: da,
            startup: 0.0,
            total: ca,
        },
        PlanCostSummary {
            cost: PathCost {
                disabled_nodes: db,
                startup: 0.0,
                total: cb,
            },
            equiv_total: if has_equiv { Some(equiv) } else { None },
        },
        fuzz,
    );
    if let Some(slot) = plain_cost_out {
        *slot = eff_plain;
    }
    Ok(ok)
}

pub(super) fn export_rel_read_cost(l: *mut c_void) -> Result<f64, SiftError> {
    Ok(rel_read_cost_rs(l)?)
}

pub(super) fn export_native_read_cost(r: *mut c_void, l: *mut c_void) -> Result<f64, SiftError> {
    Ok(native_read_cost_rs(r, l)?)
}

pub(super) fn export_probe_run_cost(i: *mut c_void) -> Result<f64, SiftError> {
    Ok(probe_run_cost_rs(i)?)
}

pub(super) fn export_dim_cost(
    r: *mut c_void,
    c: *mut c_void,
    f: *mut c_void,
) -> Result<f64, SiftError> {
    Ok(dim_price(r, c, false, 0, f)?)
}

pub(super) fn export_read_cost(
    r: *mut c_void,
    c: *mut c_void,
    f: *mut c_void,
) -> Result<f64, SiftError> {
    Ok(dim_price(r, c, true, 0, f)?)
}

pub(super) fn export_scope_join_cost(c: *mut c_void, f: u32) -> Result<f64, SiftError> {
    Ok(dim_price(ptr::null(), c, true, f, ptr::null())?)
}
