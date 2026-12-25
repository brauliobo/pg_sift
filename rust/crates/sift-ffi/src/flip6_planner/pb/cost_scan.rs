//! Replaces section 5 of `src/host_pg/plan_bridge_cost.c`:
//! scan, open, topk, distinct, key PG NDV, and two-level costing.

use core::ffi::c_void;
use core::ptr;
use sift_abi::agg::{SAGG_COUNT_DISTINCT, SAGG_COUNT_STAR, SAGG_GROUPING, SAGG_SUM_DISTINCT};

use sift_cost::{
    agg_scan_cost_exact, distinct_sort_cost, key_pg_ndv, open_cost_exact, topk_offset_cost,
    two_dim_floor_extra, two_shared_savings,
};
use sift_host::SiftError;
use sift_plan_ir::PgCostParams;

use crate::agg_exec_f2_ffi::expr_str::CSiftAggCol;
use crate::r3_aex_ffi::agg_abi::{CSiftAggSpec, CSiftAggXDim};

use super::core_bridge::snapshot_cost_params;
use super::{
    PB_CALL_AGGS_ROW_COST, PB_CALL_DISTINCT_SORT_COST, PB_CALL_OPEN_COST, PB_CALL_QUALS_SEL,
    PB_CALL_SPEC_NCOLS_READ, PB_CALL_TWO_DIM_COST, PB_CALL_TWO_SHARED_SAVINGS, PBO_BMS,
    PBO_CAT_OID, PBO_EXPR_EXTRACT, PBO_SELECTIVITY, PBO_SIFT_PLAN_CALL, PBO_SYSCACHE,
    PBQ_CATALOG_OIDS, PBQ_GUC_COSTS, PBQ_INDEX_INFO, PBQ_MISC_NODE_INFO, PBQ_OP_FUNC_INFO,
    PBQ_PATH_EXTRA, PBQ_PATH_INFO, PBQ_PLANNER_INFO, PBQ_REL_INFO, PBQ_RESTRICT_INFO,
    PBQ_SIFT_ID_CHECK, SiftPbLeafArgs, TAG_BITMAP_HEAP_PATH, TAG_CUSTOM_PATH, TAG_FUNCEXPR,
    TAG_INDEX_ONLY_SCAN, TAG_INDEX_PATH, TAG_LIMIT_PATH, TAG_MATERIAL_PATH, TAG_OPEXPR,
    TAG_PROJ_PATH, TAG_RESULT, TAG_RINFO, TAG_SORT_PATH, TAG_SUBQUERY_PATH, TAG_UNIQUE_PATH,
    bms_membership, list_len, list_nth, node_tag, pb_op, pb_q, pg_cat_oid, pg_expr_walk,
};

const BTREE_AM_OID: u32 = 403;
const BT_EQUAL_STRAT: u64 = 3;
const SIFT_OPEN_OPS: f64 = 40000.0;
const BMS_SINGLETON: u64 = 1;

/// C-ABI mirror of `SiftAggCostIn` (`src/agg/cost/cost.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggCostIn {
    pub open: f64,
    pub qual_row: f64,
    pub tuples: f64,
    pub rows: f64,
    pub pages: f64,
    pub f_prune: f64,
    pub row_frac: f64,
    pub groups: f64,
    pub f_join: f64,
    pub ncols_read: i32,
    pub natts: i32,
}

/// Direct C-ABI replacement for `sift_agg_topk_offset_cost` (non-throwing).
#[unsafe(no_mangle)]
pub extern "C" fn sift_agg_topk_offset_cost(n: f64, k: f64, page: f64) -> f64 {
    let p = PgCostParams::from(snapshot_cost_params());
    topk_offset_cost(n, k, page, &p)
}

/// Direct C-ABI replacement for `sift_agg_scan_cost` (non-throwing).
///
/// # Safety
/// `inp`, `startup`, and `total` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_scan_cost(
    inp: *const CSiftAggCostIn,
    startup: *mut f64,
    total: *mut f64,
) {
    // SAFETY: caller provides valid pointers.
    let i = unsafe { &*inp };
    let p = PgCostParams::from(snapshot_cost_params());
    let cp = agg_scan_cost_exact(
        i.open,
        i.qual_row,
        i.tuples,
        i.rows,
        i.pages,
        i.f_prune,
        i.row_frac,
        i.groups,
        i.f_join,
        i.ncols_read,
        i.natts,
        &p,
    );
    // SAFETY: caller provides writable out pointers.
    unsafe {
        if !startup.is_null() {
            *startup = cp.startup;
        }
        if !total.is_null() {
            *total = cp.total;
        }
    }
}

pub(crate) fn range_prune_rs(indexoid: u32, quals: *const c_void) -> Result<f64, SiftError> {
    if quals.is_null() {
        return Ok(1.0);
    }
    let mut ca = SiftPbLeafArgs::default();
    ca.u[0] = 43; // ops->range_prune(indexoid, quals)
    ca.u[1] = indexoid as u64;
    ca.p[0] = quals.cast_mut();
    pb_op(PBO_SIFT_PLAN_CALL, &mut ca)?;
    Ok(ca.d[0])
}

pub(crate) fn key_pg_ndv_rs(
    relid: u32,
    is_table: bool,
    attno: i32,
    rows: f64,
) -> Result<f64, SiftError> {
    let mut sc = SiftPbLeafArgs::default();
    sc.u[0] = 4; // lookup STATRELATTINH stadistinct for table/index attno
    sc.u[1] = relid as u64;
    sc.u[2] = u64::from(is_table);
    sc.i[0] = attno as i64;
    pb_op(PBO_SYSCACHE, &mut sc)?;
    if sc.u[0] == 0 {
        return Ok(0.0);
    }
    Ok(key_pg_ndv(sc.d[0], rows))
}

const SIFT_DISTINCT_ROW_OPS: f64 = 3.0;
const SIFT_GEN_STATE_OPS: f64 = 3.5;
const SIFT_AGG_BQ_RELID: u64 = 1;
const INDEX_VAR: u64 = ((-3i32) as u32) as u64;
const FIRST_LOW_INVALID_HEAP_ATT: i32 = -7;
const SAGG_SRC_ATTR: u32 = 0;
const SAGG_SRC_DIM: u32 = 1;
const SVD_PG_EXPR: u32 = 7;

fn bms_add_att(bms: *mut c_void, attno: i32) -> Result<*mut c_void, SiftError> {
    if attno <= 0 {
        return Ok(bms);
    }
    let mut a = SiftPbLeafArgs::default();
    a.u[0] = 0; // bms_add_member
    a.p[0] = bms;
    a.i[0] = (attno - FIRST_LOW_INVALID_HEAP_ATT) as i64;
    pb_op(super::PBO_BMS, &mut a)?;
    Ok(a.p[0])
}

fn bms_add_member_raw(bms: *mut c_void, member: i32) -> Result<*mut c_void, SiftError> {
    let mut a = SiftPbLeafArgs::default();
    a.u[0] = 0;
    a.p[0] = bms;
    a.i[0] = member as i64;
    pb_op(super::PBO_BMS, &mut a)?;
    Ok(a.p[0])
}

fn pull_attnos_into(
    node: *mut c_void,
    varno: u64,
    cols: *mut c_void,
) -> Result<*mut c_void, SiftError> {
    if node.is_null() {
        return Ok(cols);
    }
    let mut a = SiftPbLeafArgs::default();
    a.u[0] = 1; // pull_varattnos
    a.p[0] = node;
    a.u[1] = varno;
    pb_op(PBO_EXPR_EXTRACT, &mut a)?;
    if a.p[0].is_null() {
        return Ok(cols);
    }
    let u = super::pb_op2(super::PBO_BMS, 3, cols, a.p[0])?;
    Ok(u.p[0])
}

fn spec_ncols_read_rs(spec: *const c_void) -> Result<i32, SiftError> {
    if spec.is_null() {
        return Ok(0);
    }
    // SAFETY: caller provides a valid `SiftAggSpec *`.
    let sp = unsafe { &*spec.cast::<CSiftAggSpec>() };
    let mut cols: *mut c_void = ptr::null_mut();
    for i in 0..(sp.nkeys.max(0) as usize) {
        let k = unsafe { *sp.key.add(i) };
        cols = bms_add_att(cols, k.attno as i32)?;
    }
    for j in 0..(sp.naggs.max(0) as usize) {
        let ag = unsafe { *sp.agg.add(j) };
        if ag.kind != SAGG_COUNT_STAR && ag.kind != SAGG_GROUPING {
            cols = bms_add_att(cols, ag.arg.attno as i32)?;
            cols = bms_add_att(cols, ag.arg2.attno as i32)?;
            for c in 0..(ag.nxcols.max(0) as usize) {
                cols = bms_add_att(cols, ag.xcol[c].attno as i32)?;
            }
        }
    }
    cols = pull_attnos_into(sp.indexqual, INDEX_VAR, cols)?;
    cols = pull_attnos_into(sp.filter, INDEX_VAR, cols)?;
    let mut bm = SiftPbLeafArgs::default();
    bm.p[0] = cols;
    bm.u[0] = 1;
    let n = pb_q(super::PBQ_BMS_INFO, &mut bm) as i32;
    let mut fr = SiftPbLeafArgs::default();
    fr.u[0] = 7; // bms_free
    fr.p[0] = cols;
    let _ = pb_op(super::PBO_BMS, &mut fr);
    Ok(n)
}

pub(crate) fn spec_cols_keys_derive_rs(
    root: *mut c_void,
    ix: *const c_void,
    spec: *const c_void,
) -> Result<
    (
        *mut c_void,
        *mut c_void,
        *mut c_void,
        *mut c_void,
        *mut c_void,
        f64,
    ),
    SiftError,
> {
    // SAFETY: caller provides valid `SiftAggSpec *`.
    let sp = unsafe { &*spec.cast::<CSiftAggSpec>() };
    let mut filter: *mut c_void = ptr::null_mut();
    let mut filter_leaves: *mut c_void = ptr::null_mut();
    filter = pull_attnos_into(sp.indexqual, INDEX_VAR, filter)?;
    filter = pull_attnos_into(sp.filter, INDEX_VAR, filter)?;
    let virt = pull_attnos_into(sp.vqual, SIFT_AGG_BQ_RELID, ptr::null_mut())?;
    let vatt_json_leaf = |att: i32| -> Result<Option<i32>, SiftError> {
        let mut vj = SiftPbLeafArgs::default();
        vj.u[0] = 60;
        vj.p[0] = spec.cast_mut();
        vj.i[0] = i64::from(att);
        pb_op(PBO_SIFT_PLAN_CALL, &mut vj)?;
        Ok((vj.u[0] != 0).then_some((vj.i[0] - 1) as i32))
    };
    let mut to_del: Vec<i32> = Vec::new();
    let mut a = -1;
    while {
        a = super::bms_next_member(filter, a);
        a >= 0
    } {
        if let Some(leaf) = vatt_json_leaf(a + FIRST_LOW_INVALID_HEAP_ATT)? {
            filter_leaves = bms_add_member_raw(filter_leaves, leaf)?;
            to_del.push(a);
        }
    }
    if !to_del.is_empty() {
        let mut del_bms: *mut c_void = ptr::null_mut();
        for m in to_del {
            del_bms = bms_add_member_raw(del_bms, m)?;
        }
        let dm = super::pb_op2(super::PBO_BMS, 2, filter, del_bms)?;
        filter = dm.p[0];
    }
    a = -1;
    while {
        a = super::bms_next_member(virt, a);
        a >= 0
    } {
        let att = a + FIRST_LOW_INVALID_HEAP_ATT;
        if let Some(leaf) = vatt_json_leaf(att)? {
            filter_leaves = bms_add_member_raw(filter_leaves, leaf)?;
        } else if att > 0 {
            let mut ca = SiftPbLeafArgs::default();
            ca.u[0] = 26;
            ca.p[0] = ix.cast_mut();
            ca.i[0] = att as i64;
            pb_op(PBO_SIFT_PLAN_CALL, &mut ca)?;
            if ca.i[0] >= 0 {
                filter = bms_add_att(filter, (ca.i[0] + 1) as i32)?;
            }
        }
    }
    let mut read: *mut c_void = ptr::null_mut();
    let mut measure_leaves: *mut c_void = ptr::null_mut();
    let nk = sp.nkeys.max(0) as usize;
    let na = sp.naggs.max(0) as usize;
    for i in 0..(nk + na) {
        let c: CSiftAggCol = if i < nk {
            unsafe { *sp.key.add(i) }
        } else {
            unsafe { (*sp.agg.add(i - nk)).arg }
        };
        if c.jleaf > 0 {
            measure_leaves = bms_add_member_raw(measure_leaves, c.jleaf - 1)?;
        } else if c.attno > 0 {
            read = bms_add_att(read, c.attno as i32)?;
        }
    }
    let mut keys: *mut c_void = ptr::null_mut();
    for i in 0..nk {
        let k = unsafe { *sp.key.add(i) };
        if k.jleaf == 0 && k.attno > 0 {
            keys = bms_add_att(keys, k.attno as i32)?;
        }
    }
    let gc = super::pb_q0(PBQ_GUC_COSTS);
    let cpu_op = gc.d[0];
    let mut per_row = 0.0f64;
    let mut pg_exprs = 0i32;
    for i in 0..(sp.nderive.max(0) as usize) {
        if sp.derive[i].kind == SVD_PG_EXPR {
            let mut pi = SiftPbLeafArgs::default();
            pi.u[0] = 62; // pgexpr_item cost + attno list
            pi.p[0] = root;
            pi.p[1] = spec.cast_mut();
            pi.p[2] = read;
            pi.i[0] = i as i64;
            pb_op(PBO_SIFT_PLAN_CALL, &mut pi)?;
            per_row += pi.d[0];
            read = pi.p[0];
            pg_exprs += 1;
        }
    }
    if !sp.ext.is_null() {
        let ext = unsafe { &*sp.ext };
        for i in 0..list_len(ext.jexpr) {
            let va = super::pb_op1(PBO_EXPR_EXTRACT, 0, list_nth(ext.jexpr, i))?;
            for j in 0..list_len(va.p[0]) {
                let vi = super::pb_q1(super::PBQ_VAR_INFO, list_nth(va.p[0], j));
                let idx = vi.i[0] as i32;
                if idx >= 1 && idx <= ext.nrcol {
                    let rc = ext.rcol[(idx - 1) as usize];
                    if rc.src == SAGG_SRC_ATTR && rc.jleaf == 0 && rc.attno > 0 {
                        read = bms_add_att(read, rc.attno as i32)?;
                    }
                }
            }
        }
    }
    let derive_row = per_row + 2.0 * (pg_exprs - 1).max(0) as f64 * cpu_op;
    Ok((
        filter,
        filter_leaves,
        read,
        measure_leaves,
        keys,
        derive_row,
    ))
}

fn quals_sel_rs(root: *mut c_void, quals: *mut c_void, var_relid: i32) -> Result<f64, SiftError> {
    let mut unest = 0u64;
    for i in 0..list_len(quals) {
        let q = list_nth(quals, i);
        if node_tag(q) != TAG_RINFO {
            unest += 1;
        } else {
            let rii = super::pb_q1(PBQ_RESTRICT_INFO, q);
            if rii.d[0] < 0.0 {
                unest += 1;
            }
        }
    }
    if unest > 0 {
        let mut st = SiftPbLeafArgs::default();
        st.u[0] = 45; // sift_stat_add(SIFT_STAT_QUAL_ESTIMATED, unest)
        st.u[1] = unest;
        pb_op(PBO_SIFT_PLAN_CALL, &mut st)?;
    }
    let mut sa = SiftPbLeafArgs::default();
    sa.u[0] = 1; // clauselist_selectivity(root, quals, var_relid, JOIN_INNER, NULL)
    sa.p[0] = root;
    sa.p[1] = quals;
    sa.i[0] = var_relid as i64;
    pb_op(PBO_SELECTIVITY, &mut sa)?;
    Ok(sa.d[0])
}

fn aggs_row_cost_rs(root: *mut c_void, spec: *const c_void) -> Result<f64, SiftError> {
    if spec.is_null() {
        return Ok(0.0);
    }
    // SAFETY: caller provides a valid `SiftAggSpec *`.
    let sp = unsafe { &*spec.cast::<CSiftAggSpec>() };
    let gc = super::pb_q0(PBQ_GUC_COSTS);
    let cpu_op = gc.d[0];
    let mut per_tuple = 0.0f64;
    let mut ops = 0.0f64;
    for i in 0..list_len(sp.genref) {
        let ai = super::pb_q1(super::PBQ_AGGREF_INFO, list_nth(sp.genref, i));
        let mut ag = SiftPbLeafArgs::default();
        ag.u[0] = 7; // AGGFNOID lookup + add_function_cost
        ag.p[0] = root;
        ag.u[1] = ai.u[0];
        pb_op(PBO_SYSCACHE, &mut ag)?;
        per_tuple += ag.d[0];
        if ag.u[0] != 0 {
            ops += SIFT_GEN_STATE_OPS;
        }
    }
    for j in 0..(sp.naggs.max(0) as usize) {
        let kind = unsafe { (*sp.agg.add(j)).kind };
        if kind == SAGG_COUNT_DISTINCT || kind == SAGG_SUM_DISTINCT {
            ops += SIFT_DISTINCT_ROW_OPS;
        }
    }
    if !sp.ext.is_null() {
        let ext = unsafe { &*sp.ext };
        for i in 0..list_len(ext.jexpr) {
            let je = list_nth(ext.jexpr, i);
            let va = super::pb_op1(PBO_EXPR_EXTRACT, 0, je)?;
            let mut has_dim = false;
            let nv = list_len(va.p[0]);
            for j in 0..nv {
                let vi = super::pb_q1(super::PBQ_VAR_INFO, list_nth(va.p[0], j));
                let idx = vi.i[0] as i32;
                if idx >= 1 && idx <= ext.nrcol && ext.rcol[(idx - 1) as usize].src == SAGG_SRC_DIM
                {
                    has_dim = true;
                    break;
                }
            }
            if has_dim {
                continue;
            }
            let qc = super::pb_op2(PBO_SELECTIVITY, 3, je, root)?;
            per_tuple += qc.d[1] + (nv as f64) * cpu_op;
        }
    }
    Ok(per_tuple + ops * cpu_op)
}

fn distinct_sort_cost_rs(root: *mut c_void, group_rows: f64) -> Result<f64, SiftError> {
    let p = PgCostParams::from(snapshot_cost_params());
    let pi = super::pb_q_sub(PBQ_MISC_NODE_INFO, root, 17);
    let agginfos = pi.p[0];
    let mut seen: Vec<i32> = Vec::new();
    let mut cost = 0.0f64;
    for i in 0..list_len(agginfos) {
        let info = list_nth(agginfos, i);
        let ai = super::pb_q_sub(PBQ_MISC_NODE_INFO, info, 18);
        let aref = ai.p[0];
        let transno = ai.i[0] as i32;
        let gi = super::pb_q1(super::PBQ_AGGREF_INFO, aref);
        let presorted = (gi.u[4] & 4) != 0;
        if gi.p[2].is_null() || presorted || seen.contains(&transno) {
            continue;
        }
        seen.push(transno);
        let sa = super::pb_op2(PBO_SELECTIVITY, 4, root, gi.p[3])?;
        cost += distinct_sort_cost(group_rows, sa.d[0], &p);
    }
    Ok(cost)
}

fn cheap_native_path(
    rel: *const c_void,
    mut path: *const c_void,
    is_table: bool,
) -> Result<bool, SiftError> {
    while !path.is_null() && node_tag(path) == TAG_PROJ_PATH {
        let pe = super::pb_q1(PBQ_PATH_EXTRA, path.cast_mut());
        path = pe.p[0];
    }
    if path.is_null() {
        return Ok(false);
    }
    let ri = super::pb_q1(PBQ_REL_INFO, rel.cast_mut());
    let allvis = ri.d[2];
    let tag = node_tag(path);
    if tag == TAG_BITMAP_HEAP_PATH {
        return Ok(is_table || allvis >= 1.0);
    }
    let pi = super::pb_q1(PBQ_PATH_INFO, path.cast_mut());
    if tag != TAG_INDEX_PATH || (!is_table && pi.u[0] == TAG_INDEX_ONLY_SCAN && allvis < 1.0) {
        return Ok(false);
    }
    let pe = super::pb_q1(PBQ_PATH_EXTRA, path.cast_mut());
    let ix = pe.p[0];
    let clauses = pe.p[1];
    let ii = super::pb_q1(PBQ_INDEX_INFO, ix);
    let mut ow = SiftPbLeafArgs::default();
    ow.u[0] = 47; // sift_store_ops_may_own(ix->relam, false)
    ow.u[1] = ii.u[1];
    pb_op(PBO_SIFT_PLAN_CALL, &mut ow)?;
    if ow.u[0] == 0 {
        return Ok(true);
    }
    let gc = super::pb_q0(PBQ_GUC_COSTS);
    let open = SIFT_OPEN_OPS * gc.d[0];
    if pi.d[1].max(pi.d[2] - pi.d[1]) >= open {
        return Ok(false);
    }
    for i in 0..list_len(clauses) {
        let ic = list_nth(clauses, i);
        let mi = super::pb_q_sub(PBQ_MISC_NODE_INFO, ic, 1);
        let cl = mi.p[0];
        if node_tag(cl) == TAG_OPEXPR {
            let oi = super::pb_q1(PBQ_OP_FUNC_INFO, cl);
            let mut ci = SiftPbLeafArgs::default();
            ci.p[0] = ic;
            ci.u[0] = 2; // indexcol
            let icol = pb_q(PBQ_MISC_NODE_INFO, &mut ci);
            let mut opf_a = SiftPbLeafArgs::default();
            opf_a.p[0] = ix;
            opf_a.i[0] = icol as i64;
            opf_a.u[0] = 19; // ix->opfamily[icol]
            let opf = pb_q(PBQ_MISC_NODE_INFO, &mut opf_a);
            if oi.u[0] != 0 && pg_cat_oid(2, oi.u[0], opf, 0, 0)? == BT_EQUAL_STRAT {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

fn row_search_walk(
    node: *mut c_void,
    match_op: u64,
    match_fn: u64,
    match_idx_fn: u64,
) -> Result<bool, SiftError> {
    if node.is_null() {
        return Ok(false);
    }
    let tag = node_tag(node);
    if tag == TAG_OPEXPR {
        let oi = super::pb_q1(PBQ_OP_FUNC_INFO, node);
        if oi.u[0] == match_op {
            return Ok(true);
        }
    }
    if tag == TAG_FUNCEXPR {
        let fi = super::pb_q1(PBQ_OP_FUNC_INFO, node);
        if fi.u[1] == match_fn || fi.u[1] == match_idx_fn {
            return Ok(true);
        }
    }
    pg_expr_walk(node, &mut |child| {
        row_search_walk(child, match_op, match_fn, match_idx_fn)
    })
}

pub(crate) fn open_cost_rs(
    root: *mut c_void,
    rel: *const c_void,
    spec: *const c_void,
    relid: u32,
    is_table: bool,
) -> Result<f64, SiftError> {
    let ri = super::pb_q1(PBQ_REL_INFO, rel.cast_mut());
    let rli = super::pb_q1(super::PBQ_REL_LISTS, rel.cast_mut());
    let pi = super::pb_q1(PBQ_PLANNER_INFO, root);
    let qi = super::pb_q1(super::PBQ_QUERY_INFO, pi.p[0]);

    let cheap_native = cheap_native_path(rel, ri.p[5], is_table)?
        || (!qi.p[1].is_null()
            && rli.p[4] != ri.p[5]
            && cheap_native_path(rel, rli.p[4], is_table)?);

    let mut sp = SiftPbLeafArgs::default();
    sp.u[0] = 48; // inspect spec open flags + vqual/indexqual + cached_open
    sp.p[0] = root;
    sp.p[1] = spec.cast_mut();
    sp.u[1] = relid as u64;
    sp.u[2] = u64::from(is_table);
    pb_op(PBO_SIFT_PLAN_CALL, &mut sp)?;
    let has_route_sum = (sp.u[0] & 1) != 0;
    let is_unnest = (sp.u[0] & 2) != 0;
    let base_cached_ok = (sp.u[0] & 4) != 0;
    let is_map = (sp.u[0] & 8) != 0;
    let has_ext = (sp.u[0] & 16) != 0;
    let vqual = sp.p[0];

    let cat = super::pb_q0(PBQ_CATALOG_OIDS);
    let targeted_open = has_route_sum || (pi.i[1] > 1 && is_unnest);
    let single_ok = pi.i[1] == 1
        && (sp.u[0] & 32) != 0 // boundParams == NULL && init_plans == NIL
        && bms_membership(pi.p[1]) == BMS_SINGLETON
        && (qi.u[1] & (1 << 4)) == 0
        && !has_ext
        && !cheap_native;
    let cached_ok = base_cached_ok
        && (targeted_open || single_ok)
        && !row_search_walk(vqual, cat.u[5], cat.u[6], cat.u[7])?;

    let cached = if cached_ok {
        let mut co = SiftPbLeafArgs::default();
        co.u[0] = 49; // ops->cached_open(relid)
        co.u[1] = relid as u64;
        co.u[2] = u64::from(is_table);
        pb_op(PBO_SIFT_PLAN_CALL, &mut co)?;
        co.u[0] != 0
    } else {
        false
    };
    let gc = super::pb_q0(PBQ_GUC_COSTS);
    Ok(open_cost_exact(cached, is_map, gc.d[0]))
}

fn two_shared_savings_rs(arm_paths: *const c_void) -> f64 {
    let cap = list_len(arm_paths);
    if cap <= 1 {
        return 0.0;
    }
    let mut owns = Vec::with_capacity(cap as usize);
    for i in 0..cap {
        let mut p: *const c_void = list_nth(arm_paths, i);
        while !p.is_null() && matches!(node_tag(p), TAG_SUBQUERY_PATH | TAG_PROJ_PATH) {
            let pe = super::pb_q1(PBQ_PATH_EXTRA, p.cast_mut());
            p = pe.p[0];
        }
        if p.is_null() || node_tag(p) != TAG_CUSTOM_PATH {
            continue;
        }
        let mut id = SiftPbLeafArgs::default();
        id.u[0] = 8; // cp->methods == sift_agg_group_methods()
        id.p[0] = p.cast_mut();
        if pb_q(PBQ_SIFT_ID_CHECK, &mut id) == 0 {
            continue;
        }
        let pi = super::pb_q1(PBQ_PATH_INFO, p.cast_mut());
        if pi.u[1] != 0 {
            continue;
        }
        let pe = super::pb_q1(PBQ_PATH_EXTRA, p.cast_mut());
        let mut children = 0.0;
        for j in 0..list_len(pe.p[0]) {
            let cpi = super::pb_q1(PBQ_PATH_INFO, list_nth(pe.p[0], j));
            children += cpi.d[2];
        }
        owns.push((pi.d[2] - children).max(0.0));
    }
    two_shared_savings(&owns)
}

fn unwrap_dim_scan(mut p: *const c_void) -> *const c_void {
    while !p.is_null()
        && matches!(
            node_tag(p),
            TAG_SUBQUERY_PATH
                | TAG_PROJ_PATH
                | TAG_UNIQUE_PATH
                | TAG_SORT_PATH
                | TAG_LIMIT_PATH
                | TAG_MATERIAL_PATH
        )
    {
        let pe = super::pb_q1(PBQ_PATH_EXTRA, p.cast_mut());
        p = pe.p[0];
    }
    p
}

fn two_dim_cost_rs(arm_paths: *const c_void) -> Result<f64, SiftError> {
    let params = PgCostParams::from(snapshot_cost_params());
    let mut extra = 0.0f64;
    for i in 0..list_len(arm_paths) {
        let mut p: *const c_void = list_nth(arm_paths, i);
        while !p.is_null() && matches!(node_tag(p), TAG_SUBQUERY_PATH | TAG_PROJ_PATH) {
            let pe = super::pb_q1(PBQ_PATH_EXTRA, p.cast_mut());
            p = pe.p[0];
        }
        if p.is_null() || node_tag(p) != TAG_CUSTOM_PATH {
            continue;
        }
        let td = super::pb_op1(PBO_SIFT_PLAN_CALL, 50, p.cast_mut())?;
        let ncand = td.i[0] as usize;
        if ncand == 0 {
            continue;
        }
        let mut arm_extra = 0.0f64;
        for d in 0..ncand {
            let mut di = SiftPbLeafArgs::default();
            di.u[0] = 51; // check dim[d] of spec against unwrapped child path
            di.p[0] = td.p[0]; // unpacked spec
            di.p[1] = td.p[1]; // cp->custom_paths
            di.i[0] = d as i64;
            pb_op(PBO_SIFT_PLAN_CALL, &mut di)?;
            if di.u[0] == 0 {
                continue;
            }
            let child = di.p[0];
            let scan = unwrap_dim_scan(child);
            if scan.is_null() {
                continue;
            }
            let spi = super::pb_q1(PBQ_PATH_INFO, scan.cast_mut());
            if spi.u[0] == TAG_RESULT || spi.p[0].is_null() {
                continue;
            }
            let ri = super::pb_q1(PBQ_REL_INFO, spi.p[0]);
            if ri.d[0] <= 1000.0 {
                continue;
            }
            let lb = super::pb_op1(PBO_SIFT_PLAN_CALL, 52, spi.p[0])?;
            if lb.u[0] != 0 || dim_has_lazy_btree_rs(spi.p[0], di.p[1].cast()) {
                continue;
            }
            let cpi = super::pb_q1(PBQ_PATH_INFO, child);
            arm_extra += two_dim_floor_extra(ri.u[3] as f64, ri.d[0], cpi.d[2], &params);
        }
        let fr = super::pb_op1(PBO_SIFT_PLAN_CALL, 53, td.p[0])?;
        if arm_extra > extra {
            extra = arm_extra;
        }
    }
    Ok(extra)
}

fn dim_has_lazy_btree_rs(rel: *const c_void, xd: *const CSiftAggXDim) -> bool {
    if rel.is_null() || xd.is_null() {
        return false;
    }
    let xd = unsafe { &*xd };
    if xd.nkeys <= 0 {
        return false;
    }
    let nk = xd.nkeys as usize;
    for k in 0..nk {
        if xd.kvarno[k] != 0 || xd.kres[k] != 0 || xd.kcol[k] <= 0 {
            return false;
        }
    }
    let ri = super::pb_q1(PBQ_REL_INFO, rel.cast_mut());
    let ixlist = ri.p[4];
    for i in 0..list_len(ixlist) {
        let ix = list_nth(ixlist, i);
        let ii = super::pb_q1(PBQ_INDEX_INFO, ix);
        if ii.u[1] != 403 || (!ii.p[0].is_null() && (ii.u[3] & 2) == 0) || (ii.i[1] as usize) < nk {
            continue;
        }
        let ik = super::pb_q_sub(PBQ_MISC_NODE_INFO, ix, 26);
        let keys = ik.p[0].cast::<i16>();
        if keys.is_null() {
            continue;
        }
        let mut used = 0u32;
        let mut matched = true;
        for k in 0..nk {
            let mut found = false;
            for c in 0..nk {
                if (used & (1u32 << c)) == 0 && unsafe { *keys.add(c) } == xd.kcol[k] {
                    used |= 1u32 << c;
                    found = true;
                    break;
                }
            }
            if !found {
                matched = false;
                break;
            }
        }
        if matched {
            return true;
        }
    }
    false
}

pub(crate) fn dispatch_scan(op: u32, a: &mut SiftPbLeafArgs) -> Result<(), SiftError> {
    match op {
        PB_CALL_SPEC_NCOLS_READ => super::set_i(a, spec_ncols_read_rs(a.p[0]).map(i64::from)),
        PB_CALL_QUALS_SEL => super::set_f(a, quals_sel_rs(a.p[0], a.p[1], a.i[0] as i32)),
        PB_CALL_AGGS_ROW_COST => super::set_f(a, aggs_row_cost_rs(a.p[0], a.p[1])),
        PB_CALL_DISTINCT_SORT_COST => super::set_f(a, distinct_sort_cost_rs(a.p[0], a.d[0])),
        PB_CALL_OPEN_COST => super::set_f(
            a,
            open_cost_rs(a.p[0], a.p[1], a.p[2], a.u[0] as u32, a.u[1] != 0),
        ),
        PB_CALL_TWO_SHARED_SAVINGS => super::set_f(a, Ok(two_shared_savings_rs(a.p[0]))),
        PB_CALL_TWO_DIM_COST => super::set_f(a, two_dim_cost_rs(a.p[0])),
        _ => Err(SiftError::InvalidParam {
            msg: format!("unknown cost op {op}"),
        }),
    }
}
