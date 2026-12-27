//! Replaces section 5 of `src/host_pg/plan_bridge_cost.c`:
//! scan, open, topk, distinct, key PG NDV, and two-level costing.

use super::backend;
use super::backend::query;
use crate::plan::host::pg_leaf;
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
    PB_TAG_SORT_PATH as TAG_SORT_PATH, TAG_MATERIAL_PATH, TAG_RESULT, TAG_RINFO, TAG_SUBQUERY_PATH,
    TAG_UNIQUE_PATH, bms_membership, list_len, list_nth, node_tag, pg_expr_walk,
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
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let i = &*inp;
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
    let ca = backend::sift_range::index_paths::range_prune(quals.cast_mut(), indexoid as u64)?;
    Ok(ca)
}

pub fn key_pg_ndv_rs(relid: u32, is_table: bool, attno: i32, rows: f64) -> Result<f64, SiftError> {
    let (table, column) = if is_table {
        (u64::from(relid), i64::from(attno))
    } else {
        let index = pg_leaf::lookup_index(u64::from(relid), i64::from(attno))?;
        (index.relation, index.key)
    };
    if table == 0 || column <= 0 {
        return Ok(0.0);
    }
    let stats = pg_leaf::lookup_column_stats(table, column, 0)?;
    Ok(if stats.found != 0 {
        key_pg_ndv(stats.distinct_count, rows)
    } else {
        0.0
    })
}

const SIFT_DISTINCT_ROW_OPS: f64 = 3.0;
const SIFT_GEN_STATE_OPS: f64 = 3.5;
use crate::plan::consts::INDEX_VAR_WORD as INDEX_VAR;
use crate::plan::consts::SIFT_AGG_BQ_RELID_WORD as SIFT_AGG_BQ_RELID;

fn bms_add_att(bms: *mut sift_abi::PgBitmapset, attno: i32) -> Result<*mut c_void, SiftError> {
    if attno <= 0 {
        return Ok(bms.cast());
    }
    let a = pg_leaf::bms_add_member(bms.cast(), (attno - FIRST_LOW_INVALID_HEAP_ATT) as i64)?;
    Ok(a)
}

fn bms_add_member_raw(
    bms: *mut sift_abi::PgBitmapset,
    member: i32,
) -> Result<*mut c_void, SiftError> {
    let a = pg_leaf::bms_add_member(bms.cast(), member as i64)?;
    Ok(a)
}

fn pull_attnos_into(
    node: *mut c_void,
    varno: u64,
    cols: *mut sift_abi::PgBitmapset,
) -> Result<*mut c_void, SiftError> {
    if node.is_null() {
        return Ok(cols.cast());
    }
    let a = pg_leaf::ast_varattnos(node, varno)?;
    if a.is_null() {
        return Ok(cols.cast());
    }
    let u = pg_leaf::bms_union(cols.cast(), a)?;
    Ok(u)
}

pub(super) fn spec_ncols_read_rs(spec: *const c_void) -> Result<i32, SiftError> {
    if spec.is_null() {
        return Ok(0);
    }
    // SAFETY: caller provides a valid `SiftAggSpec *`.
    let sp = unsafe { &*spec.cast::<CSiftAggSpec>() };
    let mut cols: *mut sift_abi::PgBitmapset = ptr::null_mut();
    for &k in unsafe { sift_pg_base::guard::opt_slice(sp.key, sp.nkeys.max(0) as usize) } {
        cols = bms_add_att(cols, k.attno)?.cast();
    }
    for &ag in unsafe { sift_pg_base::guard::opt_slice(sp.agg, sp.naggs.max(0) as usize) } {
        if ag.kind != SAGG_COUNT_STAR && ag.kind != SAGG_GROUPING {
            cols = bms_add_att(cols, ag.arg.attno)?.cast();
            cols = bms_add_att(cols, ag.arg2.attno)?.cast();
            for c in 0..(ag.nxcols.max(0) as usize) {
                cols = bms_add_att(cols, ag.xcol[c].attno)?.cast();
            }
        }
    }
    cols = pull_attnos_into(sp.indexqual, INDEX_VAR, cols)?.cast();
    cols = pull_attnos_into(sp.filter, INDEX_VAR, cols)?.cast();
    let n = crate::plan::host::client::bitmap(cols).count() as i32;
    let _ = pg_leaf::bms_free(cols.cast());
    Ok(n)
}

pub fn spec_cols_keys_derive_rs(
    root: *mut sift_abi::HostPlannerInfo,
    ix: *const sift_abi::HostIndexOptInfo,
    spec: *const c_void,
) -> Result<
    (
        *mut sift_abi::PgBitmapset,
        *mut sift_abi::PgBitmapset,
        *mut sift_abi::PgBitmapset,
        *mut sift_abi::PgBitmapset,
        *mut sift_abi::PgBitmapset,
        f64,
    ),
    SiftError,
> {
    // SAFETY: caller provides valid `SiftAggSpec *`.
    let sp = unsafe { &*spec.cast::<CSiftAggSpec>() };
    let mut filter: *mut sift_abi::PgBitmapset = ptr::null_mut();
    let mut filter_leaves: *mut sift_abi::PgBitmapset = ptr::null_mut();
    filter = pull_attnos_into(sp.indexqual, INDEX_VAR, filter)?.cast();
    filter = pull_attnos_into(sp.filter, INDEX_VAR, filter)?.cast();
    let virt = pull_attnos_into(sp.vqual, SIFT_AGG_BQ_RELID, ptr::null_mut())?;
    let vatt_json_leaf = |att: i32| -> Result<Option<i32>, SiftError> {
        let vj = backend::sift_range::index_paths::json_leaf(spec.cast_mut(), i64::from(att))?;
        Ok((vj.is_json != 0).then_some((vj.leaf - 1) as i32))
    };
    let mut to_del: Vec<i32> = Vec::new();
    let mut a = -1;
    while {
        a = super::bms_next_member(filter, a);
        a >= 0
    } {
        if let Some(leaf) = vatt_json_leaf(a + FIRST_LOW_INVALID_HEAP_ATT)? {
            filter_leaves = bms_add_member_raw(filter_leaves, leaf)?.cast();
            to_del.push(a);
        }
    }
    if !to_del.is_empty() {
        let mut del_bms: *mut sift_abi::PgBitmapset = ptr::null_mut();
        for m in to_del {
            del_bms = bms_add_member_raw(del_bms, m)?.cast();
        }
        let dm = pg_leaf::bms_del_members(filter.cast(), del_bms.cast())?;
        filter = dm.cast();
    }
    a = -1;
    while {
        a = super::bms_next_member(virt.cast(), a);
        a >= 0
    } {
        let att = a + FIRST_LOW_INVALID_HEAP_ATT;
        if let Some(leaf) = vatt_json_leaf(att)? {
            filter_leaves = bms_add_member_raw(filter_leaves, leaf)?.cast();
        } else if att > 0 {
            let ca = backend::sift_range::index_column(ix.cast_mut(), att as i64, 0)?;
            if ca.column >= 0 {
                filter = bms_add_att(filter, (ca.column + 1) as i32)?.cast();
            }
        }
    }
    let mut read: *mut sift_abi::PgBitmapset = ptr::null_mut();
    let mut measure_leaves: *mut sift_abi::PgBitmapset = ptr::null_mut();
    let nk = sp.nkeys.max(0) as usize;
    let na = sp.naggs.max(0) as usize;
    for i in 0..(nk + na) {
        let c: CSiftAggCol = if i < nk {
            unsafe { *sp.key.add(i) }
        } else {
            unsafe { (*sp.agg.add(i - nk)).arg }
        };
        if c.jleaf > 0 {
            measure_leaves = bms_add_member_raw(measure_leaves, c.jleaf - 1)?.cast();
        } else if c.attno > 0 {
            read = bms_add_att(read, c.attno)?.cast();
        }
    }
    let mut keys: *mut sift_abi::PgBitmapset = ptr::null_mut();
    for &k in unsafe { sift_pg_base::guard::opt_slice(sp.key, nk) } {
        if k.jleaf == 0 && k.attno > 0 {
            keys = bms_add_att(keys, k.attno)?.cast();
        }
    }
    let gc = query::guc_costs();
    let cpu_op = gc.operator_cost;
    let mut per_row = 0.0f64;
    let mut pg_exprs = 0i32;
    for i in 0..(sp.nderive.max(0) as usize) {
        if sp.derive[i].kind == SVD_PG_EXPR {
            let pi = backend::sift_range::index_paths::expression_cost(
                root.cast(),
                spec.cast_mut(),
                read,
                i as i64,
            )?;
            per_row += pi.cost;
            read = pi.columns;
            pg_exprs += 1;
        }
    }
    if !sp.ext.is_null() {
        let ext = unsafe { &*sp.ext };
        for i in 0..list_len(ext.jexpr) {
            let va = backend::core_ops::expression_vars(list_nth(ext.jexpr, i))?;
            for j in 0..list_len(va) {
                let vi = query::var_info(list_nth(va, j));
                let idx = vi.attno as i32;
                if idx >= 1 && idx <= ext.nrcol {
                    let rc = ext.rcol[(idx - 1) as usize];
                    if rc.src == SAGG_SRC_ATTR && rc.jleaf == 0 && rc.attno > 0 {
                        read = bms_add_att(read, rc.attno)?.cast();
                    }
                }
            }
        }
    }
    let derive_row =
        per_row + 2.0 * f64::from((pg_exprs - 1).max(0)) * cpu_op / sift_vec::VEC_LEN as f64;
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
    root: *mut sift_abi::HostPlannerInfo,
    quals: *mut sift_abi::PgList,
    var_relid: i32,
) -> Result<f64, SiftError> {
    let mut unest = 0u64;
    for i in 0..list_len(quals.cast()) {
        let q = list_nth(quals.cast(), i);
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
        backend::sift_range::index_paths::note_qual_estimate(unest)?;
    }
    let sa = pg_leaf::clauselist_selectivity(
        root.cast(),
        quals.cast(),
        var_relid as i64,
        0,
        core::ptr::null_mut(),
    )?;
    Ok(sa)
}

pub(super) fn aggs_row_cost_rs(
    root: *mut sift_abi::HostPlannerInfo,
    spec: *const c_void,
) -> Result<f64, SiftError> {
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
        let agg = pg_leaf::lookup_aggregate(ai.function, root.cast())?;
        per_tuple += agg.cost;
        if agg.internal != 0 {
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
            let va = backend::core_ops::expression_vars(je)?;
            let mut has_dim = false;
            let nv = list_len(va);
            for j in 0..nv {
                let vi = query::var_info(list_nth(va, j));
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
            let qc = pg_leaf::qual_cost(je, root.cast(), 0)?;
            per_tuple += qc.per_tuple + (nv as f64) * cpu_op;
        }
    }
    Ok(per_tuple + ops * cpu_op)
}

pub(super) fn distinct_sort_cost_rs(
    root: *mut sift_abi::HostPlannerInfo,
    group_rows: f64,
) -> Result<f64, SiftError> {
    let p = PgCostParams::from(snapshot_cost_params());
    let pi = query::node_fields::aggregate_infos(root.cast());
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
        let sa = pg_leaf::clause_selectivity(root.cast(), gi.filter, 0, 0, core::ptr::null_mut())?;
        cost += distinct_sort_cost(group_rows, sa, &p);
    }
    Ok(cost)
}

fn cheap_native_path(
    rel: *const sift_abi::HostRelOptInfo,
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
    let ri = query::rel_info(rel.cast_mut().cast());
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
    let ow = backend::sift_range::index_paths::may_own(ii.am)?;
    if ow == 0 {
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
                && pg_leaf::operator_strategy(oi.op_or_result_type, opf)? == BT_EQUAL_STRAT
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
    root: *mut sift_abi::HostPlannerInfo,
    rel: *const sift_abi::HostRelOptInfo,
    spec: *const c_void,
    relid: u32,
    is_table: bool,
) -> Result<f64, SiftError> {
    let ri = query::rel_info(rel.cast_mut().cast());
    let rli = query::rel_lists(rel.cast_mut().cast());
    let pi = query::planner_info(root);
    let qi = query::query_info(pi.parse);

    let cheap_native = cheap_native_path(rel, ri.cheapest, is_table)?
        || (!qi.limit_count.is_null()
            && rli.cheapest_startup != ri.cheapest
            && cheap_native_path(rel, rli.cheapest_startup, is_table)?);

    let sp = backend::sift_range::index_paths::open_flags(root.cast(), spec.cast_mut())?;
    let has_route_sum = (sp.flags & 1) != 0;
    let is_unnest = (sp.flags & 2) != 0;
    let base_cached_ok = (sp.flags & 4) != 0;
    let is_map = (sp.flags & 8) != 0;
    let has_ext = (sp.flags & 16) != 0;
    let vqual = sp.quals;

    let cat = query::catalog_oids();
    let targeted_open = has_route_sum || (pi.query_level > 1 && is_unnest);
    let single_ok = pi.query_level == 1
        && (sp.flags & 32) != 0 // boundParams == NULL && init_plans == NIL
        && bms_membership(pi.base_rels) == BMS_SINGLETON
        && (qi.flags & (1 << 4)) == 0
        && !has_ext
        && !cheap_native;
    let cached_ok = base_cached_ok
        && (targeted_open || single_ok)
        && !row_search_walk(vqual, cat.match_op, cat.match_func, cat.match_index)?;

    let cached = if cached_ok {
        let co = backend::sift_range::index_paths::cached_open(relid as u64, u64::from(is_table))?;
        co != 0
    } else {
        false
    };
    let gc = query::guc_costs();
    Ok(open_cost_exact(cached, is_map, gc.operator_cost))
}

pub(super) fn two_shared_savings_rs(arm_paths: *const sift_abi::PgList) -> f64 {
    let cap = list_len(arm_paths.cast());
    if cap <= 1 {
        return 0.0;
    }
    let mut owns = Vec::with_capacity(cap as usize);
    for i in 0..cap {
        let mut p: *const c_void = list_nth(arm_paths.cast(), i);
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

pub(super) fn two_dim_cost_rs(arm_paths: *const sift_abi::PgList) -> Result<f64, SiftError> {
    let params = PgCostParams::from(snapshot_cost_params());
    let mut extra = 0.0f64;
    for i in 0..list_len(arm_paths.cast()) {
        let mut p: *const c_void = list_nth(arm_paths.cast(), i);
        while !p.is_null() && matches!(node_tag(p), TAG_SUBQUERY_PATH | TAG_PROJ_PATH) {
            let pe = query::tail::path_extra(p.cast_mut());
            p = pe.outer;
        }
        if p.is_null() || node_tag(p) != TAG_CUSTOM_PATH {
            continue;
        }
        let td = backend::sift_range::index_paths::dimension_paths(p.cast_mut())?;
        let ncand = td.count as usize;
        if ncand == 0 {
            continue;
        }
        let mut arm_extra = 0.0f64;
        for d in 0..ncand {
            let di = backend::sift_range::index_paths::dimension_at(td.spec, td.paths, d as i64)?;
            if di.found == 0 {
                continue;
            }
            let child = di.path;
            let scan = unwrap_dim_scan(child);
            if scan.is_null() {
                continue;
            }
            let spi = query::tail::path_info(scan.cast_mut());
            if spi.tag == TAG_RESULT || spi.parent.is_null() {
                continue;
            }
            let ri = query::rel_info(spi.parent.cast());
            if ri.tuples <= 1000.0 {
                continue;
            }
            let lb = backend::sift_range::index_paths::relation_flag(spi.parent)?;
            if lb != 0 || dim_has_lazy_btree_rs(spi.parent, di.dimension.cast()) {
                continue;
            }
            let cpi = query::tail::path_info(child);
            arm_extra += two_dim_floor_extra(ri.pages as f64, ri.tuples, cpi.total, &params);
        }
        backend::sift_range::index_paths::free_spec(td.spec)?;
        if arm_extra > extra {
            extra = arm_extra;
        }
    }
    Ok(extra)
}

fn dim_has_lazy_btree_rs(rel: *const sift_abi::HostRelOptInfo, xd: *const CSiftAggXDim) -> bool {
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
    let ri = query::rel_info(rel.cast_mut().cast());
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
        let ik = query::node_fields::index_keys(ix.cast());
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
