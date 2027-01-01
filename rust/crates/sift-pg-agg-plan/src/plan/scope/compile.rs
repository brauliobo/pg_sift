use crate::guard::opt_slice_mut;
use crate::pg::NodeOpt;
use crate::plan::abi::scope::{
    CScopeKeyGroup, CScopeSpec, SCOPE_GSET_BAND_ROLLUP, SCOPE_GSET_GRAND_TOTAL, ScopeArray, ScopePlan, plain_agg_col,
};
use crate::plan::bridge::pg::expr_type_mod_coll;
use crate::plan::scope::bins::{
    BinFilter, Binned, bin_filter, compile_bin_band, compile_bin_qual, compile_member_rollup, finalize_bins,
};
use crate::plan::scope::dim_map::{
    sift_agg_scope_compile_dim_filter, sift_agg_scope_compile_dim_group, sift_agg_scope_compile_dim_joins,
    sift_agg_scope_compile_dim_out_group, sift_agg_scope_compile_dim_qual, sift_agg_scope_finalize_dims,
    sift_agg_scope_is_dim_col,
};
use crate::plan::scope::dimension_filters::sift_agg_scope_add_dim_out_exprs;
use crate::plan::scope::keys_cube::counts::{case_count, distinct_count, is_key_count, key_count_ok};
use crate::plan::scope::keys_cube::given_keys::{ScanKey, is_key, is_runtime_stable, key_bound, key_filter, scan_key};
use crate::plan::scope::keys_cube::list_cube::{list_cube_agg, list_cube_finalize, list_cube_group, list_cube_prepare};
use crate::plan::scope::lookup_graph::{
    sift_agg_scope_add_lookup_out_exprs, sift_agg_scope_compile_lookups, sift_agg_scope_finalize_lookups,
};
use crate::plan::scope::map_summary::{
    sift_agg_scope_map_each_finalize, sift_agg_scope_map_each_group, sift_agg_scope_map_each_prepare,
};
use crate::plan::scope::multi_driver::{
    sift_agg_scope_compile_arr_filter, sift_agg_scope_compile_lookup_group, sift_agg_scope_map_each_agg,
};
use crate::plan::scope::periods::Periods;
use crate::plan::scope::periods::cover::compile_member_cover;
use crate::plan::scope::pg as scope_pg;
use crate::plan::scope::pg::cat::tail;
use crate::plan::scope::pg::nodes;
use crate::plan::scope::pg_leaf::{expr_eq, guc_snapshot, list_len, p2u, pg_alloc_typed, u2p};
use crate::plan::scope::plan_driver::{sift_rs_scope_plan_add_col, sift_rs_scope_plan_order_target_plan, valid_target};
use crate::plan::scope::plan_path::path::compile_scan_fact;
use crate::plan::scope::plan_path::{
    measure_col, measure_of, member_var, plan_agg_prep, plan_fact_rinfo_clause, plan_inspect_qual,
    plan_out_walk_and_exprs,
};
use core::ffi::c_int;
use core::ptr;
use sift_abi::PgNode;
use sift_host::SiftError;
use sift_pg_agg_abi::acc::CSiftAggCall;
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgRefOpt};
use sift_pg_sys::Node;
use sift_pg_sys::pg::Aggref;
use sift_scope_plan::plan_core::{compile_agg_arg_ok, is_int_oid};
use sift_scope_plan::scan::{SAGG_AVG_DISTINCT, SAGG_COUNT, SAGG_COUNT_DISTINCT, SAGG_COUNT_STAR, SAGG_SUM_DISTINCT};
use sift_scope_plan::spec::{SCOPE_COL_KEY, SCOPE_COL_KEYS, SCOPE_COL_MONTH};
const SCOPE_COL_MEMBER: c_int = -5;
const SCOPE_COL_KIND_COUNT: c_int = 8;
pub(crate) const KIND_DIM: c_int = 0;
const KIND_KEY_REL_GROUP: c_int = 1;
const KIND_MAP_KEY: c_int = 3;
pub(crate) const KIND_LOOKUP: c_int = 5;
const KIND_BIN_BAND: c_int = 6;
pub(crate) const KIND_LC_STR: c_int = 7;
use crate::plan::consts::OID_INT8;
const SCAN_FACT_FALLBACK_WHY: &str = "the scan of the facts of the members does not compute a condition or an output of the facts (the arm single of the statement over the facts alone names it)";
#[inline]
pub(crate) fn unwrap_phv(mut n: *mut PgNode) -> *mut PgNode {
    while !n.is_null() && crate::plan::pb::node_tag(crate::pg::planner_node(&n)) == crate::plan::pb::PB_TAG_PHV {
        n = crate::plan::pb::backend::query::node_fields::placeholder_expr(crate::pg::planner_node(&n))
            .map_or(core::ptr::null_mut(), |expr| expr.as_ptr().cast());
    }
    n
}
#[inline]
pub(crate) fn strip_nulling_ptr(n: *mut PgNode) -> Result<*mut PgNode, SiftError> {
    Ok(u2p(crate::plan::scope::dim_compose::dimension_groups::strip_nullingrels(p2u(n))?))
}
unsafe fn distinct_member_phv(
    plan: &mut ScopePlan<'_>,
    a: NodeOpt<'_>,
    single_arg: NodeOpt<'_>,
    aggfilter: NodeOpt<'_>,
    has_distinct: bool,
    restype: u32,
    g: &mut CSiftAggCall,
) -> Result<bool, SiftError> {
    if !has_distinct || single_arg.is_none() || aggfilter.is_some() || !plan.layout.has_dsets {
        return Ok(false);
    }
    let kr = tail::unfiltered_aggregate_kind(a)?;
    if kr.0 == 0 || kr.1 as u32 != SAGG_COUNT_DISTINCT {
        return Ok(false);
    }
    let base = unwrap_phv(single_arg.as_ptr());
    if base.is_null()
        || crate::plan::pb::node_tag(crate::pg::planner_node(&base)) != crate::plan::consts::TAG_VAR
        || crate::plan::scope::plan_path::index_col(plan, base)? != plan.layout.member_col
    {
        return Ok(false);
    }
    let vt = crate::pg::required_node::<sift_pg_sys::pg::Var>(&base)?.vartype();
    *g = sift_pg_base::zero::FromZeros::new_zeroed();
    g.kind = SAGG_COUNT_DISTINCT;
    g.arg = plain_agg_col(0, vt, 0);
    g.restype = restype;
    g.fclause = 0;
    Ok(true)
}
#[inline]
pub(crate) const fn scope_col_slot(kind: c_int, idx: c_int) -> c_int {
    -6 - kind - idx * SCOPE_COL_KIND_COUNT
}
#[inline]
const fn is_distinct_kind(kind: u32) -> bool {
    kind == SAGG_COUNT_DISTINCT || kind == SAGG_SUM_DISTINCT || kind == SAGG_AVG_DISTINCT
}
fn compile_agg_arg(plan: &mut ScopePlan<'_>, arg: *const PgNode, g: &mut CSiftAggCall) -> Result<bool, SiftError> {
    let arg = unwrap_phv(arg.cast_mut());
    if arg.is_null() {
        return Ok(false);
    }
    let mut stored_float = false;
    let measure = measure_col(plan, arg, &mut stored_float)?;
    if measure < 0 {
        return Ok(false);
    }
    let typid = expr_type_mod_coll(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(arg) })?.0;
    let float_class = nodes::type_class(u64::from(typid))?[0] == 3;
    g.arg = plain_agg_col(measure, typid, i32::from(plan.layout.meas_scale[measure as usize]));
    if g.kind != SAGG_COUNT && stored_float {
        plan.f8_aggs.push(plan.spec.naggs);
    }
    let exact_float = guc_snapshot()?.0 & 16 != 0;
    Ok(compile_agg_arg_ok(g.kind, stored_float, float_class, exact_float, typid))
}
/// The bins that the filter of an aggregate keeps.
fn filter_bins(plan: &mut ScopePlan<'_>, filter: *const PgNode) -> Result<Option<BinFilter>, SiftError> {
    // SAFETY: the filter of a live aggregate is a live expression.
    let filter = unsafe { PgRef::from_raw(filter.cast()) };
    filter.map_or(Ok(None), |filter| bin_filter(plan, Binned::Measure, filter))
}
pub fn compile_agg(plan: &mut ScopePlan<'_>, written: *mut PgNode) -> Result<bool, SiftError> {
    unsafe {
        let mut star_buf = [0u64; 32];
        let (a, restype, has_distinct, aggfilter, single_arg) =
            plan_agg_prep(plan, PgRef::from_raw(written), star_buf.as_mut_ptr())?;
        plan.has_distinct_agg |= has_distinct;
        let is_star_folded = a.is_null();
        let call: Option<PgRef<'_, Aggref>> = PgRef::from_raw(a.cast());
        if call.map_or(Ok(false), |call| is_key_count(plan, call))? {
            sift_rs_scope_plan_add_col(plan, PgRef::from_raw(written), SCOPE_COL_KEYS)?;
            return Ok(true);
        }
        let mut g: CSiftAggCall = sift_pg_base::zero::FromZeros::new_zeroed();
        g.restype = restype;
        let handled_map = plan.spec.map_each
            && sift_agg_scope_map_each_agg(plan, PgRef::from_raw(written.cast()), PgRef::from_raw(a.cast()), &mut g);
        if !handled_map {
            if plan.spec.list_cube {
                let calls = PgRef::from_raw(written.cast()).zip(call);
                let Some((written, call)) = calls else { return Ok(false) };
                let Some(call) = list_cube_agg(plan, written, call)? else { return Ok(false) };
                g = call;
            } else if is_star_folded {
                g.kind = SAGG_COUNT_STAR;
                if !aggfilter.is_null() {
                    let is_arr_or_dim =
                        sift_agg_scope_compile_arr_filter(plan, PgRef::from_raw(aggfilter.cast()), &mut g.fclause)
                            || sift_agg_scope_compile_dim_filter(
                                plan,
                                PgRef::from_raw(aggfilter.cast()),
                                &mut g.fclause,
                            );
                    if !is_arr_or_dim {
                        let Some(BinFilter { measure: m, bins: bmask }) = filter_bins(plan, aggfilter)? else {
                            return Ok(false);
                        };
                        g.kind = SAGG_COUNT;
                        g.arg = plain_agg_col(m, OID_INT8, 0);
                        g.fclause = bmask + 1;
                    }
                }
            } else {
                let kr0 = tail::aggregate_kind(PgRef::from_raw(a))?;
                let plain_ok = kr0.0 != 0;
                if plain_ok {
                    g.kind = kr0.1 as u32;
                }
                if let Some(test) = call.filter(|_| plain_ok).and_then(|call| case_count(call, g.kind)) {
                    let Some(BinFilter { measure: m, bins: bmask }) = bin_filter(plan, Binned::Measure, test)? else {
                        return Ok(false);
                    };
                    g.arg = plain_agg_col(m, OID_INT8, 0);
                    g.fclause = bmask + 1;
                } else if let Some(count) = call.map_or(Ok(None), |call| distinct_count(plan, call))? {
                    g = count;
                } else if distinct_member_phv(
                    plan,
                    PgRef::from_raw(a),
                    PgRef::from_raw(single_arg),
                    PgRef::from_raw(aggfilter),
                    has_distinct,
                    restype,
                    &mut g,
                )? {
                } else if !aggfilter.is_null() {
                    let kr1 = tail::unfiltered_aggregate_kind(PgRef::from_raw(a))?;
                    if kr1.0 == 0 {
                        return Ok(false);
                    }
                    g.kind = kr1.1 as u32;
                    if is_distinct_kind(g.kind) {
                        return Ok(false);
                    }
                    let is_arr_or_dim =
                        sift_agg_scope_compile_arr_filter(plan, PgRef::from_raw(aggfilter.cast()), &mut g.fclause)
                            || sift_agg_scope_compile_dim_filter(
                                plan,
                                PgRef::from_raw(aggfilter.cast()),
                                &mut g.fclause,
                            );
                    if is_arr_or_dim {
                        if g.kind != SAGG_COUNT_STAR && !compile_agg_arg(plan, single_arg, &mut g)? {
                            return Ok(false);
                        }
                    } else {
                        if g.kind != SAGG_COUNT_STAR && g.kind != SAGG_COUNT {
                            return Ok(false);
                        }
                        let Some(BinFilter { measure: m, bins: mut bmask }) = filter_bins(plan, aggfilter)? else {
                            return Ok(false);
                        };
                        if g.kind == SAGG_COUNT {
                            if single_arg.is_null() || measure_of(plan, single_arg)? != m {
                                return Ok(false);
                            }
                            bmask &= 31;
                        }
                        g.kind = SAGG_COUNT;
                        g.arg = plain_agg_col(m, OID_INT8, 0);
                        g.fclause = bmask + 1;
                    }
                } else if !plain_ok
                    || is_distinct_kind(g.kind)
                    || (g.kind != SAGG_COUNT_STAR && !compile_agg_arg(plan, single_arg, &mut g)?)
                {
                    return Ok(false);
                }
            }
        }
        plan.spec.agg.reserve_one(plan.spec.naggs, &mut plan.cap_aggs, 16)?;
        let idx = plan.spec.naggs;
        opt_slice_mut(plan.spec.agg, (idx + 1).max(0) as usize)[idx as usize] = g;
        plan.spec.naggs += 1;
        sift_rs_scope_plan_add_col(plan, PgRef::from_raw(written), idx)?;
        Ok(true)
    }
}
pub fn compile_fact_quals(plan: &mut ScopePlan<'_>, mut periods: Periods<'_>) -> Result<bool, SiftError> {
    unsafe {
        if nodes::rel_security_ok(plan.root.as_ptr().cast(), plan.fact.as_ptr().cast())? == 0 {
            return Ok(false);
        }
        let fbr = scope_pg::relation_base(plan.fact.as_ptr().cast())?.1;
        let n = list_len(fbr)?;
        for i in 0..n {
            let (clause, skip) = plan_fact_rinfo_clause(plan, i)?;
            if skip {
                continue;
            }
            if clause.is_null() {
                return Ok(false);
            }
            if periods.is_arms(clause) {
                continue;
            }
            let (is_nt, is_null_op, col, is_op) = plan_inspect_qual(plan, clause as usize as u64)?;
            let q_ok = if is_nt {
                let mut sd_ok = false;
                if col > 0
                    && !sift_agg_scope_is_dim_col(plan, col)
                    && plan.summary_index.is_none()
                    && is_null_op
                    && plan.spec.excl_col == 0
                {
                    sd_ok = plan.excludes(col)?;
                    if sd_ok {
                        plan.spec.excl_col = col;
                    }
                }
                sd_ok
                    || { sift_agg_scope_compile_dim_qual(plan, clause) }
                    || PgRef::from_raw(clause.cast()).map_or(Ok(false), |clause| compile_bin_qual(plan, clause))?
            } else {
                (is_op && periods.bound(plan, PgRef::from_raw(clause.cast()))?)
                    || { sift_agg_scope_compile_dim_qual(plan, clause) }
                    || compile_member_cover(plan, p2u(clause))?
                    || PgRef::from_raw(clause.cast()).map_or(Ok(false), |clause| compile_bin_qual(plan, clause))?
            };
            if !q_ok {
                return Ok(false);
            }
        }
        periods.finish(plan)
    }
}
fn compile_groups<'a>(plan: &mut ScopePlan<'a>, periods: &mut Periods<'a>) -> Result<bool, SiftError> {
    unsafe {
        let mut grouped = false;
        let r6 = scope_pg::planner_query(plan.root.as_ptr().cast())?;
        let tlist_ptr: *mut PgNode = u2p(scope_pg::query_shape(r6.0)?[3]);
        let kr_iter = plan.key_rel_group_exprs.iter();
        let nkr = kr_iter.len() as c_int;
        for sgc in sift_pg_base::pg::ast::list_iter_ptr::<PgNode>(r6.2.cast()) {
            let g = crate::plan::host::pg::sort_expression(sgc, tlist_ptr)?;
            let mut kr_idx = -1;
            for (ki, ke) in plan.key_rel_group_exprs.iter().enumerate() {
                if expr_eq(g, ke.as_ptr().cast())? {
                    kr_idx = ki as c_int;
                    break;
                }
            }
            let mut slot_idx = 0;
            if !plan.spec.by_key && PgRef::from_raw(g.cast()).is_some_and(|group| is_key(plan, group)) {
                plan.spec.by_key = true;
                sift_rs_scope_plan_add_col(plan, PgRef::from_raw(g), SCOPE_COL_KEY)?;
            } else if periods.time_group(plan, PgRef::from_raw(g.cast()))? {
                sift_rs_scope_plan_add_col(plan, PgRef::from_raw(g), SCOPE_COL_MONTH)?;
            } else if !plan.spec.by_member
                && member_var(plan, PgRef::from_raw(g))?
                && is_int_oid(expr_type_mod_coll(sift_pg_base::pg::borrow::PgRef::from_raw(g))?.0)
            {
                plan.spec.by_member = true;
                sift_rs_scope_plan_add_col(plan, PgRef::from_raw(g), SCOPE_COL_MEMBER)?;
            } else if sift_agg_scope_compile_dim_group(plan, PgRef::from_raw(g))
                || sift_agg_scope_compile_dim_out_group(plan, PgRef::from_raw(g))
            {
                let mut slot = plan.spec.ngroup_dims - 1;
                for (i, dg) in plan.spec.dim_groups().iter().enumerate() {
                    if expr_eq(g, dg.expr.cast())? {
                        slot = i as c_int;
                    }
                }
                sift_rs_scope_plan_add_col(plan, PgRef::from_raw(g), scope_col_slot(KIND_DIM, slot))?;
            } else if kr_idx >= 0 {
                sift_rs_scope_plan_add_col(plan, PgRef::from_raw(g), scope_col_slot(KIND_KEY_REL_GROUP, kr_idx))?;
            } else {
                let g_base = unwrap_phv(g);
                let g_clean = strip_nulling_ptr(g_base)?;
                if let Some(pcol) = periods.label(plan, PgRef::from_raw(g_clean.cast()))? {
                    sift_rs_scope_plan_add_col(plan, PgRef::from_raw(g), pcol)?;
                } else if plan.spec.map_each && sift_agg_scope_map_each_group(plan, PgRef::from_raw(g)) {
                    let s = plan.spec.nmap_groups - 1;
                    sift_rs_scope_plan_add_col(plan, PgRef::from_raw(g), scope_col_slot(KIND_MAP_KEY, s))?;
                } else if let Some(slot) = list_cube_group(plan, PgRef::from_raw(g.cast())) {
                    sift_rs_scope_plan_add_col(plan, PgRef::from_raw(g), scope_col_slot(KIND_LC_STR, slot))?;
                } else if !plan.lookup_rels.is_empty()
                    && sift_agg_scope_compile_lookup_group(plan, PgRef::from_raw(g), &mut slot_idx)
                {
                    sift_rs_scope_plan_add_col(plan, PgRef::from_raw(g), scope_col_slot(KIND_LOOKUP, slot_idx))?;
                } else if PgRef::from_raw(g_base.cast()).map_or(Ok(false), |group| compile_bin_band(plan, group))? {
                    sift_rs_scope_plan_add_col(plan, PgRef::from_raw(g), scope_col_slot(KIND_BIN_BAND, 0))?;
                } else if PgRef::from_raw(g.cast()).map_or(Ok(true), is_runtime_stable)? {
                    continue;
                } else {
                    return Ok(false);
                }
            }
            grouped = true;
        }
        plan.spec.nkey_rel_groups = nkr;
        plan.spec.nkey_rel_key_groups = nkr;
        if nkr > 0 {
            let kgs = pg_alloc_typed::<CScopeKeyGroup>(nkr as usize, false)?;
            let dst = opt_slice_mut(kgs, nkr.max(0) as usize);
            for (slot, ke) in dst.iter_mut().zip(kr_iter) {
                let (ty, _, coll) = expr_type_mod_coll(sift_pg_base::pg::borrow::PgRef::from_raw(ke.as_ptr().cast()))?;
                *slot = CScopeKeyGroup { r#type: ty, coll };
            }
            plan.spec.key_rel_groups = kgs;
        }
        let q2 = scope_pg::query_features(r6.0)?;
        plan.spec.grouped_const = !grouped && q2.1 != 0;
        if q2.2 != 0
            && !compile_member_rollup(plan, PgListRef::from_raw(tlist_ptr.cast()))?
            && !compile_band_period_gsets(plan, periods, q2.2, PgRef::from_raw(r6.2), PgRef::from_raw(tlist_ptr))?
        {
            return Ok(false);
        }
        Ok(true)
    }
}
fn compile_band_period_gsets(
    plan: &mut ScopePlan<'_>,
    periods: &mut Periods<'_>,
    gsets: u64,
    proc_gc: NodeOpt<'_>,
    tlist_ptr: NodeOpt<'_>,
) -> Result<bool, SiftError> {
    let gsets_iter = crate::plan::scope::pg_leaf::list_ptrs(gsets);
    let ngsets = gsets_iter.len();
    if !matches!(ngsets, 2 | 3) {
        return Ok(false);
    }
    let mut band_ref = 0i32;
    let mut period_refs = sift_host::StackVec::<i32, 32>::new();
    for sgc in crate::plan::host::client::list_ptrs(proc_gc.as_ptr().cast()) {
        let g = crate::plan::host::pg::sort_expression(sgc, tlist_ptr.as_ptr())?;
        let sref = crate::plan::pb::backend::query::tail::sgc_info(crate::pg::required_node(&sgc)?).sort_ref as i32;
        let g_base = unwrap_phv(g);
        let g_clean = strip_nulling_ptr(g_base)?;
        if let Some(band) = plan.bin_band_expr
            && expr_eq(g_base, band.as_ptr().cast())?
        {
            if band_ref != 0 && band_ref != sref {
                return Ok(false);
            }
            band_ref = sref;
        } else if periods.label(plan, unsafe { PgRef::from_raw(g_clean.cast()) })?.is_some() {
            if !period_refs.contains(&sref) {
                period_refs.push(sref);
            }
        } else {
            return Ok(false);
        }
    }
    period_refs.sort_unstable();
    let (mut has_band_period, mut has_period, mut has_empty) = (false, false, false);
    let mut refs = Vec::new();
    for set in gsets_iter {
        refs.clear();
        refs.extend(crate::plan::scope::pg_leaf::list_ints(set));
        refs.sort_unstable();
        refs.dedup();
        if refs.is_empty() {
            has_empty = true;
        } else if !period_refs.is_empty() && refs.as_slice() == period_refs.as_slice() {
            has_period = true;
        } else if band_ref != 0 {
            let Some(pos) = refs.iter().position(|&r| r == band_ref) else {
                return Ok(false);
            };
            refs.remove(pos);
            if refs.as_slice() == period_refs.as_slice() {
                has_band_period = true;
            } else {
                return Ok(false);
            }
        } else {
            return Ok(false);
        }
    }
    let flags = if band_ref != 0 && period_refs.is_empty() && ngsets == 2 && has_band_period && has_empty {
        SCOPE_GSET_BAND_ROLLUP | SCOPE_GSET_GRAND_TOTAL
    } else if band_ref != 0 && !period_refs.is_empty() && ngsets == 2 && has_band_period && has_period {
        SCOPE_GSET_BAND_ROLLUP
    } else if band_ref != 0 && !period_refs.is_empty() && ngsets == 3 && has_band_period && has_period && has_empty {
        SCOPE_GSET_BAND_ROLLUP | SCOPE_GSET_GRAND_TOTAL
    } else if band_ref == 0 && !period_refs.is_empty() && ngsets == 2 && has_period && has_empty {
        SCOPE_GSET_GRAND_TOTAL
    } else {
        return Ok(false);
    };
    plan.spec.gset_flags = flags;
    Ok(true)
}
fn simple_gset_shape_ok(plan: &ScopePlan<'_>, cols: &[i32]) -> bool {
    plan.spec.key_given
        && !plan.spec.key_array
        && !plan.spec.by_key
        && !plan.spec.by_member
        && !plan.spec.by_month
        && !plan.spec.map_each
        && !plan.spec.list_cube
        && !plan.spec.has_dim_usage
        && plan.spec.nlookups == 0
        && plan.spec.nkey_rel_groups == 0
        && plan.leaf.is_none()
        && !plan.spec.has_member_subset
        && !cols.contains(&SCOPE_COL_KEYS)
}
fn finalize_bin_bands(plan: &mut ScopePlan<'_>) -> Result<bool, SiftError> {
    if plan.spec.nbin_bands == 0 || !plan.has_distinct_agg {
        return Ok(finalize_bins(plan));
    }
    if !plan.layout.has_entity_month || !plan.layout.has_dsets || !simple_gset_shape_ok(plan, plan.spec.cols()) {
        return Ok(false);
    }
    let nbb = (plan.spec.nbin_bands.max(0) as usize).min(plan.spec.bin_band_masks.len());
    if plan.bin_qual_meas >= 0 {
        if plan.bin_qual_meas != plan.spec.bin_band_meas {
            return Ok(false);
        }
        let qm = plan.bin_qual_mask as u8;
        for m in &mut plan.spec.bin_band_masks[..nbb] {
            *m &= qm;
        }
    }
    let aggs = plan.spec.aggs();
    for a in aggs {
        match a.kind {
            SAGG_COUNT_STAR if a.fclause <= 64 => {}
            SAGG_COUNT if a.arg.attno == plan.spec.bin_band_meas && a.fclause <= 64 => {}
            SAGG_COUNT_DISTINCT if a.fclause == 0 => {}
            _ => return Ok(false),
        }
    }
    Ok(true)
}
fn gset_flags_ok(plan: &ScopePlan<'_>, cols: &[i32], aggs: &[CSiftAggCall]) -> bool {
    if plan.spec.gset_flags == 0 {
        return true;
    }
    if !simple_gset_shape_ok(plan, cols) {
        return false;
    }
    if (plan.spec.gset_flags & SCOPE_GSET_GRAND_TOTAL) != 0 && plan.spec.nperiods > 0 && plan.has_distinct_agg {
        if !plan.layout.has_dsets {
            return false;
        }
        if aggs.iter().any(|a| a.kind == SAGG_COUNT_DISTINCT && a.fclause != 0) {
            return false;
        }
    }
    true
}
pub fn compile_target(
    plan: &mut ScopePlan<'_>,
    extra: *mut sift_abi::PgGroupPathExtra,
    out: NodeOpt<'_>,
) -> Result<bool, SiftError> {
    unsafe {
        let mut periods = Periods::with_arms(plan)?;
        let mut out_exprs: *const PgNode = ptr::null();
        let step_ok = (plan.map_rel.is_none() || sift_agg_scope_map_each_prepare(plan))
            && (plan.lc_rel.is_none() || list_cube_prepare(plan)?)
            && compile_groups(plan, &mut periods)?
            && sift_agg_scope_add_dim_out_exprs(plan, out, extra)
            && sift_agg_scope_add_lookup_out_exprs(plan, out, extra)
            && key_filter(plan)?
            && compile_fact_quals(plan, periods)?
            && sift_agg_scope_compile_dim_joins(plan)
            && sift_agg_scope_compile_lookups(plan)
            && {
                let (w_ok, oe) = plan_out_walk_and_exprs(plan, out, extra)?;
                out_exprs = oe;
                w_ok
            }
            && sift_agg_scope_finalize_dims(plan)
            && (!plan.spec.map_each || sift_agg_scope_map_each_finalize(plan))
            && list_cube_finalize(plan)
            && sift_agg_scope_finalize_lookups(plan)
            && finalize_bin_bands(plan)?
            && { gset_flags_ok(plan, plan.spec.cols(), plan.spec.aggs()) }
            && key_count_ok(plan, 1)?
            && valid_target(plan);
        if !step_ok {
            return Ok(false);
        }
        sift_rs_scope_plan_order_target_plan(plan, PgListRef::from_raw(out_exprs.cast()))?;
        Ok(true)
    }
}
pub fn compile_scan(
    plan: &mut ScopePlan<'_>,
    extra: *mut sift_abi::PgGroupPathExtra,
    out: NodeOpt<'_>,
) -> Result<bool, SiftError> {
    let q2 = scope_pg::query_features(scope_pg::planner_query(plan.root.as_ptr().cast())?.0)?;
    let pre_ok = q2.2 == 0 && key_filter(plan)? && key_bound(plan);
    let having =
        crate::plan::host::client::fd_ptr(extra.cast(), crate::plan::host::fields::FD_GROUPPATHEXTRADATA_HAVINGQUAL);
    let upper = scope_pg::upper_targets(plan.root.as_ptr().cast())?.0;
    // SAFETY: the relation, the condition and the target of the hook are live.
    let (out_rel, having, upper) = unsafe {
        (PgRef::from_raw(out.as_ptr().cast()), PgRef::from_raw(having.cast::<Node>()), PgRef::from_raw(upper.cast()))
    };
    let Some(out_rel) = out_rel.filter(|_| pre_ok) else { return Ok(false) };
    let Some(key) = scan_key(plan, out_rel, having, upper)? else { return Ok(false) };
    let key = if let ScanKey::Column(column) = key { Some(column) } else { None };
    let (relid, is_table, ord, key_type, key_array, member_col) = (
        plan.spec.relid,
        plan.spec.is_table,
        plan.spec.ord,
        plan.spec.key_type,
        plan.spec.key_array,
        plan.layout.member_col,
    );
    let mut sp: CScopeSpec = sift_pg_base::zero::FromZeros::new_zeroed();
    sp.relid = relid;
    sp.is_table = is_table;
    sp.ord = ord;
    sp.key_type = key_type;
    sp.by_key = key.is_some();
    sp.key_given = true;
    sp.key_array = key_array;
    sp.scan = true;
    sp.member_col = member_col;
    plan.spec = sp;
    plan.scan_key_var = key;
    if compile_scan_fact(plan, extra, out)? {
        return Ok(true);
    }
    if plan.why.is_none() {
        plan.why = Some(SCAN_FACT_FALLBACK_WHY.into());
    }
    Ok(false)
}
