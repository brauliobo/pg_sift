//! Split from `pb/read.rs`: equivalent plan cost comparison, CTE scan row
//! estimation, and read-cost call dispatcher.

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
    PB_CALL_DIM_COST, PB_CALL_NATIVE_READ_COST, PB_CALL_PROBE_RUN_COST, PB_CALL_READ_COST,
    PB_CALL_REL_READ_COST, PB_CALL_SCOPE_JOIN_COST, PBO_MEM, PBO_PLAN_QUAL_SEL, PBO_SELECTIVITY,
    PBO_SIFT_PLAN_CALL, PBO_SYSCACHE, PBQ_GUC_COSTS, PBQ_MISC_NODE_INFO, PBQ_OP_FUNC_INFO,
    PBQ_PLAN_EXTRA, PBQ_PLAN_INFO, PBQ_PSTMT_INFO, PBQ_RTE_INFO, PBQ_TLE_INFO, PBQ_VAR_INFO,
    SiftPbLeafArgs, TAG_AGG, TAG_APPEND, TAG_BITMAP_HEAP_SCAN, TAG_BITMAP_INDEX_SCAN, TAG_CTE_SCAN,
    TAG_CUSTOM_SCAN, TAG_FUNCEXPR, TAG_FUNCTION_SCAN, TAG_HASH, TAG_HASHJOIN, TAG_INDEX_ONLY_SCAN,
    TAG_INDEX_SCAN, TAG_LIMIT, TAG_MATERIAL, TAG_MEMOIZE, TAG_MERGE_APPEND, TAG_MERGEJOIN,
    TAG_NESTLOOP, TAG_OPEXPR, TAG_RESULT, TAG_SORT, TAG_SUBQUERY_SCAN, TAG_UNIQUE, TAG_VAR,
    bms_is_empty, list_len, list_nth, node_tag, pb_op, pb_q, pg_mcxt_delete, pg_mcxt_switch,
};

const BTREE_AM_OID: u32 = 403;
const SIFT_SUBSELECT_RUN_OPS: f64 = 60.0;
const OUTER_VAR: u32 = (-2i32) as u32;
const INNER_VAR: u32 = (-1i32) as u32;
const JOIN_INNER: u64 = 0;
const JOIN_SEMI: u64 = 4;
const RTE_FUNCTION: u64 = 3;
const F_JSONB_EACH: u64 = 3208;
const F_JSONB_EACH_TEXT: u64 = 3932;
const F_JSONB_ARRAY_ELEMENTS: u64 = 3219;
const F_JSONB_ARRAY_ELEMENTS_TEXT: u64 = 3465;
const F_JSONB_TO_RECORDSET: u64 = 3491;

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
    pb_op(PBO_SYSCACHE, &mut a)?;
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
            let pi = super::pb_q1(PBQ_PLAN_INFO, p.cast_mut());
            p = pi.p[0];
        } else if tag == TAG_SUBQUERY_SCAN {
            let pe = super::pb_q1(PBQ_PLAN_EXTRA, p.cast_mut());
            p = pe.p[0];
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
    let pi = super::pb_q1(PBQ_PLAN_INFO, scan.cast_mut());
    let lefttree = pi.p[0];
    let scan_qual = pi.p[3];
    let scan_rows = pi.d[0];
    let scan_total = pi.d[1];

    let indexid = if tag == TAG_BITMAP_HEAP_SCAN
        && !lefttree.is_null()
        && node_tag(lefttree) == TAG_BITMAP_INDEX_SCAN
    {
        let lpe = super::pb_q1(PBQ_PLAN_EXTRA, lefttree);
        lpe.u[0] as u32
    } else if tag == TAG_INDEX_SCAN || tag == TAG_INDEX_ONLY_SCAN {
        let pe = super::pb_q1(PBQ_PLAN_EXTRA, scan.cast_mut());
        pe.u[0] as u32
    } else {
        0
    };
    if indexid == 0 {
        return Ok(-1.0);
    }
    let spe = super::pb_q1(PBQ_PLAN_EXTRA, scan.cast_mut());
    let scanrelid = spe.u[1] as u32;
    let indexqual = spe.p[0];

    let Some((idx_am, _, _, _)) = rel_class_info(indexid)? else {
        return Ok(-1.0);
    };
    if idx_am != BTREE_AM_OID {
        return Ok(-1.0);
    }
    let mut f1 = SiftPbLeafArgs::default();
    f1.u[0] = 9; // sift_tbl_is_f1_oid(IndexGetRelation(indexid, false))
    f1.u[1] = indexid as u64;
    pb_op(PBO_SIFT_PLAN_CALL, &mut f1)?;
    if f1.u[0] != 0 {
        return Ok(scan_total
            + if scan != inner {
                SIFT_SUBSELECT_RUN_OPS * params.cpu_operator_cost
            } else {
                0.0
            });
    }
    let psi = super::pb_q1(PBQ_PSTMT_INFO, stmt.cast_mut());
    let rtable = psi.p[2];
    if scanrelid == 0 || (scanrelid as i32) > list_len(rtable) {
        return Ok(-1.0);
    }
    let rte = list_nth(rtable, (scanrelid as i32) - 1);
    let rti = super::pb_q1(PBQ_RTE_INFO, rte);
    let relid = rti.u[3] as u32;
    let Some((_, pages, reltuples, tblspc)) = rel_class_info(relid)? else {
        return Ok(-1.0);
    };

    let mut fetch_rows = scan_rows;
    let mut per_row_qual = 0.0;
    if !scan_qual.is_null() {
        let qc = super::pb_op1(PBO_SELECTIVITY, 3, scan_qual)?;
        per_row_qual = qc.d[1];
    }
    if tag == TAG_BITMAP_HEAP_SCAN
        && !lefttree.is_null()
        && node_tag(lefttree) == TAG_BITMAP_INDEX_SCAN
    {
        let lpi = super::pb_q1(PBQ_PLAN_INFO, lefttree);
        fetch_rows = fetch_rows.max(lpi.d[0]);
    } else if (tag == TAG_INDEX_SCAN || tag == TAG_INDEX_ONLY_SCAN) && !scan_qual.is_null() {
        let mut uq = SiftPbLeafArgs::default();
        uq.u[0] = 1; // index_is_unique_full_eq(indexid, list_length(indexqual))
        uq.u[1] = indexid as u64;
        uq.i[0] = list_len(indexqual) as i64;
        pb_op(PBO_SYSCACHE, &mut uq)?;
        if uq.u[0] == 0 {
            let mut pq = SiftPbLeafArgs::default();
            pq.p[0] = stmt.cast_mut();
            pq.p[1] = scan_qual;
            pq.u[0] = scanrelid as u64;
            pq.u[1] = relid as u64;
            pb_op(PBO_PLAN_QUAL_SEL, &mut pq)?;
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
    pb_op(PBO_SELECTIVITY, &mut tc)?;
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
    let pe = super::pb_q1(PBQ_PLAN_EXTRA, fs.cast_mut());
    let mut funcs = pe.p[0];
    let scanrelid = pe.u[1] as i32;
    if funcs.is_null() && scanrelid > 0 {
        let psi = super::pb_q1(PBQ_PSTMT_INFO, stmt.cast_mut());
        let rtable = psi.p[2];
        if scanrelid <= list_len(rtable) {
            let rti = super::pb_q1(PBQ_RTE_INFO, list_nth(rtable, scanrelid - 1));
            if rti.u[0] == RTE_FUNCTION {
                funcs = rti.p[3];
            }
        }
    }
    if list_len(funcs) != 1 {
        return false;
    }
    let mi = super::pb_q_sub(PBQ_MISC_NODE_INFO, list_nth(funcs, 0), 5);
    let fe = mi.p[0];
    if node_tag(fe) != super::TAG_FUNCEXPR {
        return false;
    }
    let fi = super::pb_q1(PBQ_OP_FUNC_INFO, fe);
    matches!(
        fi.u[1],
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
            let fa = super::pb_op1(PBO_SIFT_PLAN_CALL, 15, plan.cast_mut())?;
            if fa.d[0] >= 0.0 {
                return Ok(fa.d[0]);
            }
        }
        let pe = super::pb_q1(PBQ_PLAN_EXTRA, plan.cast_mut());
        for i in 0..list_len(pe.p[0]) {
            let f = rewritten_unnest_fanout(list_nth(pe.p[0], i))?;
            if f > 0.0 {
                return Ok(f);
            }
        }
    }
    if tag == TAG_SUBQUERY_SCAN {
        let pe = super::pb_q1(PBQ_PLAN_EXTRA, plan.cast_mut());
        let f = rewritten_unnest_fanout(pe.p[0])?;
        if f > 0.0 {
            return Ok(f);
        }
    }
    if tag == TAG_APPEND || tag == TAG_MERGE_APPEND {
        let pe = super::pb_q1(PBQ_PLAN_EXTRA, plan.cast_mut());
        for i in 0..list_len(pe.p[0]) {
            let f = rewritten_unnest_fanout(list_nth(pe.p[0], i))?;
            if f > 0.0 {
                return Ok(f);
            }
        }
    }
    let pi = super::pb_q1(PBQ_PLAN_INFO, plan.cast_mut());
    if !pi.p[0].is_null() {
        let f = rewritten_unnest_fanout(pi.p[0])?;
        if f > 0.0 {
            return Ok(f);
        }
    }
    if !pi.p[1].is_null() {
        rewritten_unnest_fanout(pi.p[1])
    } else {
        Ok(-1.0)
    }
}

fn cte_scan_source_att(node: *const c_void, attno: i16, depth: i32) -> Option<(i32, i16)> {
    if node.is_null() || depth >= 16 || attno <= 0 {
        return None;
    }
    let pi = super::pb_q1(PBQ_PLAN_INFO, node.cast_mut());
    if !pi.p[3].is_null() || (attno as i32) > list_len(pi.p[2]) {
        return None;
    }
    let tle = list_nth(pi.p[2], (attno as i32) - 1);
    let ti = super::pb_q1(super::PBQ_TLE_INFO, tle);
    let expr = ti.p[0];
    if expr.is_null() || node_tag(expr) != TAG_VAR {
        return None;
    }
    let vi = super::pb_q1(PBQ_VAR_INFO, expr);
    let vatt = vi.i[0] as i16;
    let tag = node_tag(node);
    if tag == TAG_CTE_SCAN {
        let pe = super::pb_q1(PBQ_PLAN_EXTRA, node.cast_mut());
        return Some((pe.i[0] as i32, vatt));
    }
    if matches!(
        tag,
        TAG_HASH | TAG_SORT | TAG_UNIQUE | TAG_MATERIAL | TAG_MEMOIZE | TAG_AGG
    ) {
        return cte_scan_source_att(pi.p[0], vatt, depth + 1);
    }
    None
}

fn same_cte_self_join(node: *const c_void) -> bool {
    let tag = node_tag(node);
    if tag != TAG_HASHJOIN && tag != TAG_MERGEJOIN {
        return false;
    }
    let pi = super::pb_q1(PBQ_PLAN_INFO, node.cast_mut());
    if !pi.p[3].is_null() {
        return false;
    }
    let pe = super::pb_q1(PBQ_PLAN_EXTRA, node.cast_mut());
    let jtype = pe.u[0];
    let joinqual = pe.p[1];
    let clauses = pe.p[0];
    if (jtype != JOIN_INNER && jtype != JOIN_SEMI) || !joinqual.is_null() || clauses.is_null() {
        return false;
    }
    let mut cte_id = -1i32;
    for i in 0..list_len(clauses) {
        let c = list_nth(clauses, i);
        if node_tag(c) != TAG_OPEXPR {
            return false;
        }
        let oi = super::pb_q1(PBQ_OP_FUNC_INFO, c);
        if list_len(oi.p[0]) != 2 {
            return false;
        }
        let a0 = list_nth(oi.p[0], 0);
        let a1 = list_nth(oi.p[0], 1);
        if node_tag(a0) != TAG_VAR || node_tag(a1) != TAG_VAR {
            return false;
        }
        let (mut lvi, mut rvi) = (SiftPbLeafArgs::default(), SiftPbLeafArgs::default());
        lvi.p[0] = a0;
        rvi.p[0] = a1;
        pb_q(PBQ_VAR_INFO, &mut lvi);
        pb_q(PBQ_VAR_INFO, &mut rvi);
        let (lvno, lvatt) = (lvi.u[0] as u32, lvi.i[0] as i16);
        let (rvno, rvatt) = (rvi.u[0] as u32, rvi.i[0] as i16);
        let (out_att, in_att) = if lvno == OUTER_VAR && rvno == INNER_VAR {
            (lvatt, rvatt)
        } else if lvno == INNER_VAR && rvno == OUTER_VAR {
            (rvatt, lvatt)
        } else {
            return false;
        };
        let Some((l_cte, l_att)) = cte_scan_source_att(pi.p[0], out_att, 0) else {
            return false;
        };
        let Some((r_cte, r_att)) = cte_scan_source_att(pi.p[1], in_att, 0) else {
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
    let pi = super::pb_q1(PBQ_PLAN_INFO, node.cast_mut());
    let node_rows = pi.d[0];
    let pe = super::pb_q1(PBQ_PLAN_EXTRA, node.cast_mut());
    let cte_id = pe.i[0] as i32;
    let psi = super::pb_q1(PBQ_PSTMT_INFO, stmt.cast_mut());
    let subplans = psi.p[1];
    if cte_id <= 0 || cte_id > list_len(subplans) {
        return node_rows;
    }
    let sub = list_nth(subplans, cte_id - 1);
    if sub.is_null() {
        return node_rows;
    }
    let mut est = node_rows;
    let spi = super::pb_q1(PBQ_PLAN_INFO, sub);
    let left = spi.p[0];
    let mut inner = spi.p[1];
    if !inner.is_null() && !left.is_null() {
        let stag = node_tag(sub);
        let is_semi = (stag == TAG_MERGEJOIN || stag == TAG_HASHJOIN || stag == TAG_NESTLOOP) && {
            let spe = super::pb_q1(PBQ_PLAN_EXTRA, sub);
            spe.u[0] == JOIN_SEMI
        };
        while !inner.is_null() {
            let itag = node_tag(inner);
            if itag != TAG_HASH && itag != TAG_SORT && itag != TAG_MATERIAL {
                break;
            }
            let ipi = super::pb_q1(PBQ_PLAN_INFO, inner);
            if ipi.p[0].is_null() {
                break;
            }
            inner = ipi.p[0];
        }
        if !inner.is_null() {
            let ipi = super::pb_q1(PBQ_PLAN_INFO, inner);
            let itag = node_tag(inner);
            let ok_kind = itag == TAG_UNIQUE
                || itag == TAG_AGG
                || (is_semi
                    && matches!(
                        itag,
                        TAG_INDEX_ONLY_SCAN | TAG_INDEX_SCAN | TAG_BITMAP_HEAP_SCAN
                    ));
            if ipi.d[0] > est && ok_kind {
                let lpi = super::pb_q1(PBQ_PLAN_INFO, left);
                if lpi.d[0] > 0.0 {
                    est = est.max(ipi.d[0].min(lpi.d[0]));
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
    let pi = super::pb_q1(PBQ_PLAN_INFO, node.cast_mut());
    let lefttree = pi.p[0];
    let righttree = pi.p[1];
    let node_rows = pi.d[0];
    let node_total = pi.d[1];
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
        let pe = super::pb_q1(PBQ_PLAN_EXTRA, node.cast_mut());
        let nest_params = pe.p[0];
        let rpi = super::pb_q1(PBQ_PLAN_INFO, righttree);
        let r_ext_param = rpi.p[5];
        let gc = super::pb_q0(PBQ_GUC_COSTS);
        let cpu_tup = gc.d[1];

        if !nest_params.is_null() || !bms_is_empty(r_ext_param) {
            let run = plan_cached_probe_run_cost(stmt, righttree)?;
            if run >= 0.0 {
                let (oc, os, orows, _) = plan_equiv_walk(stmt, lefttree, unnest_fanout)?;
                let probe_rows = (node_rows * os).max(orows * rpi.d[0]);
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
            && rpi.d[0] > unnest_fanout
            && is_lateral_jsonb_unnest(stmt, righttree)
        {
            let (oc, _, orows, op) = plan_equiv_walk(stmt, lefttree, unnest_fanout)?;
            if op {
                let eff_pairs = orows * unnest_fanout;
                let rs = (eff_pairs / node_rows.max(1.0)).min(1.0);
                return Ok((
                    (oc + orows * rpi.d[1] + eff_pairs * cpu_tup).min(node_total),
                    rs,
                    eff_pairs,
                    true,
                ));
            }
        }
    }
    if tag == TAG_SUBQUERY_SCAN {
        let pe = super::pb_q1(PBQ_PLAN_EXTRA, node.cast_mut());
        let sub = pe.p[0];
        let (sc, ss, srows, sp) = plan_equiv_walk(stmt, sub, unnest_fanout)?;
        let sub_total = if sub.is_null() {
            0.0
        } else {
            let spi = super::pb_q1(PBQ_PLAN_INFO, sub);
            spi.d[1]
        };
        return Ok((
            plan_equiv_cost(node_total, (node_total - sub_total).max(0.0), sc, ss),
            ss,
            srows,
            sp,
        ));
    }
    if tag == TAG_APPEND || tag == TAG_MERGE_APPEND {
        let pe = super::pb_q1(PBQ_PLAN_EXTRA, node.cast_mut());
        let plans = pe.p[0];
        let (mut sum, mut raw, mut w_rows, mut s_rows, mut e_rows) = (0.0, 0.0, 0.0, 0.0, 0.0);
        let mut any_probe = false;
        for i in 0..list_len(plans) {
            let ch = list_nth(plans, i);
            let cpi = super::pb_q1(PBQ_PLAN_INFO, ch);
            let (cc, cs, crows, cp) = plan_equiv_walk(stmt, ch, unnest_fanout)?;
            sum += cc;
            raw += cpi.d[1];
            w_rows += cpi.d[0];
            s_rows += cpi.d[0] * cs;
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
        let lpi = super::pb_q1(PBQ_PLAN_INFO, lefttree);
        lpi.d[1]
    };
    let rtot = if righttree.is_null() {
        0.0
    } else {
        let rpi = super::pb_q1(PBQ_PLAN_INFO, righttree);
        rpi.d[1]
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

pub(crate) fn plan_equiv_cost_rs(
    plain: *const c_void,
    rewritten: *const c_void,
) -> Result<f64, SiftError> {
    if plain.is_null() {
        return Ok(0.0);
    }
    let ppsi = super::pb_q1(PBQ_PSTMT_INFO, plain.cast_mut());
    if ppsi.p[0].is_null() {
        return Ok(0.0);
    }
    let fanout = if !rewritten.is_null() {
        let rpsi = super::pb_q1(PBQ_PSTMT_INFO, rewritten.cast_mut());
        rewritten_unnest_fanout(rpsi.p[0])?
    } else {
        -1.0
    };
    let (cost, _, _, _) = plan_equiv_walk(plain, ppsi.p[0], fanout)?;
    Ok(cost)
}

pub(crate) fn plan_no_costlier_rs(
    a: *const c_void,
    b: *const c_void,
    fuzz: f64,
) -> Result<bool, SiftError> {
    let pa = super::pb_op2(PBO_SIFT_PLAN_CALL, 16, a.cast_mut(), b.cast_mut())?;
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

pub(crate) fn plan_no_costlier_plain_rs(
    rewritten: *const c_void,
    plain: *const c_void,
    fuzz: f64,
    plain_cost_out: Option<&mut f64>,
) -> Result<bool, SiftError> {
    let (mut rpsi, mut ppsi) = (SiftPbLeafArgs::default(), SiftPbLeafArgs::default());
    rpsi.p[0] = rewritten.cast_mut();
    ppsi.p[0] = plain.cast_mut();
    pb_q(PBQ_PSTMT_INFO, &mut rpsi);
    pb_q(PBQ_PSTMT_INFO, &mut ppsi);
    let pa = super::pb_op2(PBO_SIFT_PLAN_CALL, 16, rpsi.p[0], ppsi.p[0])?;
    let (da, db, ca, cb) = (pa.i[0] as i32, pa.i[1] as i32, pa.d[0], pa.d[1]);
    let (has_equiv, equiv) = if da == db && db == 0 {
        let mut ma = SiftPbLeafArgs::default();
        ma.u[0] = 7; // sift_mem_allocset_create(CurrentMemoryContext, "sift cost compare")
        pb_op(PBO_MEM, &mut ma)?;
        let scratch = ma.p[0];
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

pub(crate) fn dispatch(op: u32, a: &mut SiftPbLeafArgs) -> Result<(), SiftError> {
    match op {
        PB_CALL_REL_READ_COST => {
            a.d[0] = rel_read_cost_rs(a.p[0])?;
            Ok(())
        }
        PB_CALL_NATIVE_READ_COST => {
            a.d[0] = native_read_cost_rs(a.p[0], a.p[1])?;
            Ok(())
        }
        PB_CALL_PROBE_RUN_COST => {
            a.d[0] = probe_run_cost_rs(a.p[0])?;
            Ok(())
        }
        PB_CALL_DIM_COST => {
            a.d[0] = dim_price(a.p[0], a.p[1], false, 0, a.p[2])?;
            Ok(())
        }
        PB_CALL_READ_COST => {
            a.d[0] = dim_price(a.p[0], a.p[1], true, 0, a.p[2])?;
            Ok(())
        }
        PB_CALL_SCOPE_JOIN_COST => {
            a.d[0] = dim_price(ptr::null(), a.p[0], true, a.u[0] as u32, ptr::null())?;
            Ok(())
        }
        _ => Err(SiftError::InvalidParam {
            msg: format!("unknown read op {op}"),
        }),
    }
}
