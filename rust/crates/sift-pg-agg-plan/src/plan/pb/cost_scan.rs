//! Replaces section 5 of `src/host_pg/plan_bridge_cost.c`:
//! scan, open, topk, distinct, key PG NDV, and two-level costing.

use super::backend;
use super::backend::query;
use crate::plan::pb::leaf_helpers::{pb_op1, pb_op2};
use core::ffi::c_void;
use core::ptr;
use sift_abi::agg::{SAGG_COUNT_DISTINCT, SAGG_COUNT_STAR, SAGG_GROUPING, SAGG_SUM_DISTINCT};

use sift_cost::{
    agg_scan_cost_exact, distinct_sort_cost, key_pg_ndv, open_cost_exact, topk_offset_cost,
    two_dim_floor_extra, two_shared_savings,
};
use sift_host::SiftError;
use sift_plan_ir::PgCostParams;

use sift_pg_agg_abi::agg::{CSiftAggSpec, CSiftAggXDim};
use sift_pg_agg_abi::core_expr_str::CSiftAggCol;

use super::core_bridge::snapshot_cost_params;
use super::{
    PB_TAG_BITMAP_HEAP_PATH as TAG_BITMAP_HEAP_PATH, PB_TAG_CUSTOM_PATH as TAG_CUSTOM_PATH,
    PB_TAG_INDEX_ONLY_SCAN as TAG_INDEX_ONLY_SCAN, PB_TAG_INDEX_PATH as TAG_INDEX_PATH,
    PB_TAG_LIMIT_PATH as TAG_LIMIT_PATH, PB_TAG_PROJ_PATH as TAG_PROJ_PATH,
    PB_TAG_SORT_PATH as TAG_SORT_PATH, SiftPbLeafArgs, TAG_MATERIAL_PATH, TAG_RESULT, TAG_RINFO,
    TAG_SUBQUERY_PATH, TAG_UNIQUE_PATH, bms_membership, list_len, list_nth, node_tag, pg_cat_oid,
    pg_expr_walk,
};
use crate::plan::consts::{TAG_FUNCEXPR, TAG_OPEXPR};

use crate::plan::consts::{BMS_SINGLETON, BT_EQUAL_STRAT, SIFT_OPEN_OPS};
use crate::plan::consts::{FIRST_LOW_INVALID_HEAP_ATT, SAGG_SRC_ATTR, SAGG_SRC_DIM, SVD_PG_EXPR};

pub use crate::plan::abi::rewrite::CSiftAggCostIn;

/// Direct C-ABI replacement for `sift_agg_topk_offset_cost` (non-throwing).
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

pub fn range_prune_rs(indexoid: u32, quals: *const c_void) -> Result<f64, SiftError> {
    if quals.is_null() {
        return Ok(1.0);
    }
    let mut ca = SiftPbLeafArgs::default();
    ca.u[0] = 43; // ops->range_prune(indexoid, quals)
    ca.u[1] = indexoid as u64;
    ca.p[0] = quals.cast_mut();
    backend::sift_range::op_sift_call(&mut ca)?;
    Ok(ca.d[0])
}

pub fn key_pg_ndv_rs(relid: u32, is_table: bool, attno: i32, rows: f64) -> Result<f64, SiftError> {
    let mut sc = SiftPbLeafArgs::default();
    sc.u[0] = 4; // lookup STATRELATTINH stadistinct for table/index attno
    sc.u[1] = relid as u64;
    sc.u[2] = u64::from(is_table);
    sc.i[0] = attno as i64;
    backend::core_ops::tail::syscache(&mut sc)?;
    if sc.u[0] == 0 {
        return Ok(0.0);
    }
    Ok(key_pg_ndv(sc.d[0], rows))
}

const SIFT_DISTINCT_ROW_OPS: f64 = 3.0;
const SIFT_GEN_STATE_OPS: f64 = 3.5;
use crate::plan::consts::INDEX_VAR_WORD as INDEX_VAR;
use crate::plan::consts::SIFT_AGG_BQ_RELID_WORD as SIFT_AGG_BQ_RELID;

fn bms_add_att(bms: *mut c_void, attno: i32) -> Result<*mut c_void, SiftError> {
    if attno <= 0 {
        return Ok(bms);
    }
    let mut a = SiftPbLeafArgs::default();
    a.u[0] = 0; // bms_add_member
    a.p[0] = bms;
    a.i[0] = (attno - FIRST_LOW_INVALID_HEAP_ATT) as i64;
    backend::core_ops::bms(&mut a)?;
    Ok(a.p[0])
}

fn bms_add_member_raw(bms: *mut c_void, member: i32) -> Result<*mut c_void, SiftError> {
    let mut a = SiftPbLeafArgs::default();
    a.u[0] = 0;
    a.p[0] = bms;
    a.i[0] = member as i64;
    backend::core_ops::bms(&mut a)?;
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
    backend::core_ops::expr_extract(&mut a)?;
    if a.p[0].is_null() {
        return Ok(cols);
    }
    let u = pb_op2(backend::core_ops::bms, 3, cols, a.p[0])?;
    Ok(u.p[0])
}

pub(super) fn spec_ncols_read_rs(spec: *const c_void) -> Result<i32, SiftError> {
    if spec.is_null() {
        return Ok(0);
    }
    // SAFETY: caller provides a valid `SiftAggSpec *`.
    let sp = unsafe { &*spec.cast::<CSiftAggSpec>() };
    let mut cols: *mut c_void = ptr::null_mut();
    for &k in unsafe { sift_pg_base::guard::opt_slice(sp.key, sp.nkeys.max(0) as usize) } {
        cols = bms_add_att(cols, k.attno)?;
    }
    for &ag in unsafe { sift_pg_base::guard::opt_slice(sp.agg, sp.naggs.max(0) as usize) } {
        if ag.kind != SAGG_COUNT_STAR && ag.kind != SAGG_GROUPING {
            cols = bms_add_att(cols, ag.arg.attno)?;
            cols = bms_add_att(cols, ag.arg2.attno)?;
            for c in 0..(ag.nxcols.max(0) as usize) {
                cols = bms_add_att(cols, ag.xcol[c].attno)?;
            }
        }
    }
    cols = pull_attnos_into(sp.indexqual, INDEX_VAR, cols)?;
    cols = pull_attnos_into(sp.filter, INDEX_VAR, cols)?;
    let n = crate::plan::host::client::bitmap(cols).count() as i32;
    let mut fr = SiftPbLeafArgs::default();
    fr.u[0] = 7; // bms_free
    fr.p[0] = cols;
    let _ = backend::core_ops::bms(&mut fr);
    Ok(n)
}

pub fn spec_cols_keys_derive_rs(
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
        backend::sift_range::op_sift_call(&mut vj)?;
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
        let dm = pb_op2(backend::core_ops::bms, 2, filter, del_bms)?;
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
            backend::sift_range::op_sift_call(&mut ca)?;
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
            read = bms_add_att(read, c.attno)?;
        }
    }
    let mut keys: *mut c_void = ptr::null_mut();
    for &k in unsafe { sift_pg_base::guard::opt_slice(sp.key, nk) } {
        if k.jleaf == 0 && k.attno > 0 {
            keys = bms_add_att(keys, k.attno)?;
        }
    }
    let gc = query::guc_costs();
    let cpu_op = gc.operator_cost;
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
            backend::sift_range::op_sift_call(&mut pi)?;
            per_row += pi.d[0];
            read = pi.p[0];
            pg_exprs += 1;
        }
    }
    if !sp.ext.is_null() {
        let ext = unsafe { &*sp.ext };
        for i in 0..list_len(ext.jexpr) {
            let va = pb_op1(backend::core_ops::expr_extract, 0, list_nth(ext.jexpr, i))?;
            for j in 0..list_len(va.p[0]) {
                let vi = query::var_info(list_nth(va.p[0], j));
                let idx = vi.attno as i32;
                if idx >= 1 && idx <= ext.nrcol {
                    let rc = ext.rcol[(idx - 1) as usize];
                    if rc.src == SAGG_SRC_ATTR && rc.jleaf == 0 && rc.attno > 0 {
                        read = bms_add_att(read, rc.attno)?;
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

pub(super) fn quals_sel_rs(
    root: *mut c_void,
    quals: *mut c_void,
    var_relid: i32,
) -> Result<f64, SiftError> {
    let mut unest = 0u64;
    for i in 0..list_len(quals) {
        let q = list_nth(quals, i);
        if node_tag(q) != TAG_RINFO {
            unest += 1;
        } else {
            let rii = query::restrict_info(q);
            if rii.selectivity < 0.0 {
                unest += 1;
            }
        }
    }
    if unest > 0 {
        let mut st = SiftPbLeafArgs::default();
        st.u[0] = 45; // sift_stat_add(SIFT_STAT_QUAL_ESTIMATED, unest)
        st.u[1] = unest;
        backend::sift_range::op_sift_call(&mut st)?;
    }
    let mut sa = SiftPbLeafArgs::default();
    sa.u[0] = 1; // clauselist_selectivity(root, quals, var_relid, JOIN_INNER, NULL)
    sa.p[0] = root;
    sa.p[1] = quals;
    sa.i[0] = var_relid as i64;
    backend::core_ops::tail::selectivity(&mut sa)?;
    Ok(sa.d[0])
}

pub(super) fn aggs_row_cost_rs(root: *mut c_void, spec: *const c_void) -> Result<f64, SiftError> {
    if spec.is_null() {
        return Ok(0.0);
    }
    // SAFETY: caller provides a valid `SiftAggSpec *`.
    let sp = unsafe { &*spec.cast::<CSiftAggSpec>() };
    let gc = query::guc_costs();
    let cpu_op = gc.operator_cost;
    let mut per_tuple = 0.0f64;
    let mut ops = 0.0f64;
    for i in 0..list_len(sp.genref) {
        let ai = query::tail::aggref_info(list_nth(sp.genref, i));
        let mut ag = SiftPbLeafArgs::default();
        ag.u[0] = 7; // AGGFNOID lookup + add_function_cost
        ag.p[0] = root;
        ag.u[1] = ai.function;
        backend::core_ops::tail::syscache(&mut ag)?;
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
            let va = pb_op1(backend::core_ops::expr_extract, 0, je)?;
            let mut has_dim = false;
            let nv = list_len(va.p[0]);
            for j in 0..nv {
                let vi = query::var_info(list_nth(va.p[0], j));
                let idx = vi.attno as i32;
                if idx >= 1 && idx <= ext.nrcol && ext.rcol[(idx - 1) as usize].src == SAGG_SRC_DIM
                {
                    has_dim = true;
                    break;
                }
            }
            if has_dim {
                continue;
            }
            let qc = pb_op2(backend::core_ops::tail::selectivity, 3, je, root)?;
            per_tuple += qc.d[1] + (nv as f64) * cpu_op;
        }
    }
    Ok(per_tuple + ops * cpu_op)
}

pub(super) fn distinct_sort_cost_rs(root: *mut c_void, group_rows: f64) -> Result<f64, SiftError> {
    let p = PgCostParams::from(snapshot_cost_params());
    let pi = query::node_fields::aggregate_infos(root);
    let agginfos = pi;
    let mut seen: Vec<i32> = Vec::new();
    let mut cost = 0.0f64;
    for i in 0..list_len(agginfos) {
        let info = list_nth(agginfos, i);
        let ai = query::node_fields::aggregate_info(info);
        let aref = ai.aggref;
        let transno = ai.transno as i32;
        let gi = query::tail::aggref_info(aref);
        let presorted = (gi.flags & 4) != 0;
        if gi.distinct.is_null() || presorted || seen.contains(&transno) {
            continue;
        }
        seen.push(transno);
        let sa = pb_op2(backend::core_ops::tail::selectivity, 4, root, gi.filter)?;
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
        let pe = query::tail::path_extra(path.cast_mut());
        path = pe.outer;
    }
    if path.is_null() {
        return Ok(false);
    }
    let ri = query::rel_info(rel.cast_mut());
    let allvis = ri.all_visible;
    let tag = node_tag(path);
    if tag == TAG_BITMAP_HEAP_PATH {
        return Ok(is_table || allvis >= 1.0);
    }
    let pi = query::tail::path_info(path.cast_mut());
    if tag != TAG_INDEX_PATH || (!is_table && pi.tag == TAG_INDEX_ONLY_SCAN && allvis < 1.0) {
        return Ok(false);
    }
    let pe = query::tail::path_extra(path.cast_mut());
    let ix = pe.outer;
    let clauses = pe.inner;
    let ii = query::index_info(ix);
    let mut ow = SiftPbLeafArgs::default();
    ow.u[0] = 47; // sift_store_ops_may_own(ix->relam, false)
    ow.u[1] = ii.am;
    backend::sift_range::op_sift_call(&mut ow)?;
    if ow.u[0] == 0 {
        return Ok(true);
    }
    let gc = query::guc_costs();
    let open = SIFT_OPEN_OPS * gc.operator_cost;
    if pi.startup.max(pi.total - pi.startup) >= open {
        return Ok(false);
    }
    for i in 0..list_len(clauses) {
        let ic = list_nth(clauses, i);
        let mi = query::node_fields::index_clause(ic);
        let cl = mi;
        if node_tag(cl) == TAG_OPEXPR {
            let oi = query::tail::op_func_info(cl);
            let icol = query::node_fields::index_column(ic);
            let opf = query::node_fields::opfamily(ix, icol as i64);
            if oi.op_or_result_type != 0
                && pg_cat_oid(2, oi.op_or_result_type, opf, 0, 0)? == BT_EQUAL_STRAT
            {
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
        let oi = query::tail::op_func_info(node);
        if oi.op_or_result_type == match_op {
            return Ok(true);
        }
    }
    if tag == TAG_FUNCEXPR {
        let fi = query::tail::op_func_info(node);
        if fi.function == match_fn || fi.function == match_idx_fn {
            return Ok(true);
        }
    }
    pg_expr_walk(node, &mut |child| {
        row_search_walk(child, match_op, match_fn, match_idx_fn)
    })
}

pub fn open_cost_rs(
    root: *mut c_void,
    rel: *const c_void,
    spec: *const c_void,
    relid: u32,
    is_table: bool,
) -> Result<f64, SiftError> {
    let ri = query::rel_info(rel.cast_mut());
    let rli = query::rel_lists(rel.cast_mut());
    let pi = query::planner_info(root);
    let qi = query::query_info(pi.parse);

    let cheap_native = cheap_native_path(rel, ri.cheapest, is_table)?
        || (!qi.limit_count.is_null()
            && rli.cheapest_startup != ri.cheapest
            && cheap_native_path(rel, rli.cheapest_startup, is_table)?);

    let mut sp = SiftPbLeafArgs::default();
    sp.u[0] = 48; // inspect spec open flags + vqual/indexqual + cached_open
    sp.p[0] = root;
    sp.p[1] = spec.cast_mut();
    sp.u[1] = relid as u64;
    sp.u[2] = u64::from(is_table);
    backend::sift_range::op_sift_call(&mut sp)?;
    let has_route_sum = (sp.u[0] & 1) != 0;
    let is_unnest = (sp.u[0] & 2) != 0;
    let base_cached_ok = (sp.u[0] & 4) != 0;
    let is_map = (sp.u[0] & 8) != 0;
    let has_ext = (sp.u[0] & 16) != 0;
    let vqual = sp.p[0];

    let cat = query::catalog_oids();
    let targeted_open = has_route_sum || (pi.query_level > 1 && is_unnest);
    let single_ok = pi.query_level == 1
        && (sp.u[0] & 32) != 0 // boundParams == NULL && init_plans == NIL
        && bms_membership(pi.base_rels) == BMS_SINGLETON
        && (qi.flags & (1 << 4)) == 0
        && !has_ext
        && !cheap_native;
    let cached_ok = base_cached_ok
        && (targeted_open || single_ok)
        && !row_search_walk(vqual, cat.match_op, cat.match_func, cat.match_index)?;

    let cached = if cached_ok {
        let mut co = SiftPbLeafArgs::default();
        co.u[0] = 49; // ops->cached_open(relid)
        co.u[1] = relid as u64;
        co.u[2] = u64::from(is_table);
        backend::sift_range::op_sift_call(&mut co)?;
        co.u[0] != 0
    } else {
        false
    };
    let gc = query::guc_costs();
    Ok(open_cost_exact(cached, is_map, gc.operator_cost))
}

pub(super) fn two_shared_savings_rs(arm_paths: *const c_void) -> f64 {
    let cap = list_len(arm_paths);
    if cap <= 1 {
        return 0.0;
    }
    let mut owns = Vec::with_capacity(cap as usize);
    for i in 0..cap {
        let mut p: *const c_void = list_nth(arm_paths, i);
        while !p.is_null() && matches!(node_tag(p), TAG_SUBQUERY_PATH | TAG_PROJ_PATH) {
            let pe = query::tail::path_extra(p.cast_mut());
            p = pe.outer;
        }
        if p.is_null() || node_tag(p) != TAG_CUSTOM_PATH {
            continue;
        }
        if query::node_fields::sift_id_check(p.cast_mut(), 8) == 0 {
            continue;
        }
        let pi = query::tail::path_info(p.cast_mut());
        if pi.parallel != 0 {
            continue;
        }
        let pe = query::tail::path_extra(p.cast_mut());
        let mut children = 0.0;
        for j in 0..list_len(pe.outer) {
            let cpi = query::tail::path_info(list_nth(pe.outer, j));
            children += cpi.total;
        }
        owns.push((pi.total - children).max(0.0));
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
        let pe = query::tail::path_extra(p.cast_mut());
        p = pe.outer;
    }
    p
}

pub(super) fn two_dim_cost_rs(arm_paths: *const c_void) -> Result<f64, SiftError> {
    let params = PgCostParams::from(snapshot_cost_params());
    let mut extra = 0.0f64;
    for i in 0..list_len(arm_paths) {
        let mut p: *const c_void = list_nth(arm_paths, i);
        while !p.is_null() && matches!(node_tag(p), TAG_SUBQUERY_PATH | TAG_PROJ_PATH) {
            let pe = query::tail::path_extra(p.cast_mut());
            p = pe.outer;
        }
        if p.is_null() || node_tag(p) != TAG_CUSTOM_PATH {
            continue;
        }
        let td = pb_op1(backend::sift_range::op_sift_call, 50, p.cast_mut())?;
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
            backend::sift_range::op_sift_call(&mut di)?;
            if di.u[0] == 0 {
                continue;
            }
            let child = di.p[0];
            let scan = unwrap_dim_scan(child);
            if scan.is_null() {
                continue;
            }
            let spi = query::tail::path_info(scan.cast_mut());
            if spi.tag == TAG_RESULT || spi.parent.is_null() {
                continue;
            }
            let ri = query::rel_info(spi.parent);
            if ri.tuples <= 1000.0 {
                continue;
            }
            let lb = pb_op1(backend::sift_range::op_sift_call, 52, spi.parent)?;
            if lb.u[0] != 0 || dim_has_lazy_btree_rs(spi.parent, di.p[1].cast()) {
                continue;
            }
            let cpi = query::tail::path_info(child);
            arm_extra += two_dim_floor_extra(ri.pages as f64, ri.tuples, cpi.total, &params);
        }
        let _fr = pb_op1(backend::sift_range::op_sift_call, 53, td.p[0])?;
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
    let ri = query::rel_info(rel.cast_mut());
    let ixlist = ri.indexes;
    for i in 0..list_len(ixlist) {
        let ix = list_nth(ixlist, i);
        let ii = query::index_info(ix);
        if ii.am != 403
            || (!ii.predicate.is_null() && (ii.flags & 2) == 0)
            || (ii.keys as usize) < nk
        {
            continue;
        }
        let ik = query::node_fields::index_keys(ix);
        let keys = ik.cast::<i16>();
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
