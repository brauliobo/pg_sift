use crate::abi::externs::{sift_agg_arm_priced, sift_agg_arm_refused_by, sift_agg_refuse};
use crate::abi::pg_leaves::{c_try, node_tag};
use crate::abi::pg_sys::{
    ExecDropSingleTupleTableSlot, lappend_int, list_member, make_pathkeys_for_sortclauses, ordering_op_properties,
    pull_var_clause,
};
use crate::abi::spec::CSiftAggSpec;
use crate::host::{
    sift_agg_force_price, sift_agg_group_exprs_of, sift_agg_group_finish, sift_agg_group_free,
    sift_agg_group_spill_cost, sift_agg_kind_takes, sift_agg_plan_base_relids, sift_agg_two_dim_cost,
    sift_agg_two_shared_savings, sift_genkey_supported, sift_store_ops_for_oid,
};
use crate::pg::externs::list_free;
use crate::shared::externs::{
    add_column_to_pathtarget, create_empty_pathtarget, get_opfamily_proc, lappend_oid, makeTargetEntry,
    set_pathtarget_cost_width,
};
use crate::two::abi::CTwoPlan;
use crate::two::compile::AGG_REFUSE_TWO_ARMS;
use crate::vexpr::host::sift_agg_col_order_ok;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::PgList;
use sift_host::SiftError;
use sift_pg_base::pg::borrow::{PgListRef, PgRef};
use sift_pg_base::pg::guarded;
use sift_pg_base::pg::planner::live;
use sift_pg_base::sys::pg_layout;
use sift_pg_sys::pg::PROPARALLEL_SAFE;
use sift_pg_sys::pg::makeInteger;
use sift_pg_sys::pg::{func_parallel, get_op_hash_functions};
unsafe extern "C" {
    pub fn ExecStoreAllNullTuple(slot: *mut sift_abi::HostSlot) -> *mut sift_abi::HostSlot;
    fn create_subqueryscan_path(
        root: *mut sift_abi::HostPlannerInfo,
        rel: *mut sift_abi::HostRelOptInfo,
        subpath: *mut sift_pg_base::sys::pg::Path,
        trivial_pathtarget: bool,
        pathkeys: *mut PgList,
        req_outer: *mut c_void,
    ) -> *mut c_void;
    fn list_make5_impl(
        t: c_int,
        d1: *mut c_void,
        d2: *mut c_void,
        d3: *mut c_void,
        d4: *mut c_void,
        d5: *mut PgList,
    ) -> *mut PgList;
    static sift_agg_two_path_methods: c_void;
}
pub(crate) use sift_pg_base::pg::externs::sift_add_path;
fn path_rows_get(path: &sift_abi::PgNode) -> f64 {
    unsafe { ptr::from_ref(path).cast::<u8>().add(pg_layout().path_rows).cast::<f64>().read() }
}
fn path_rows_set(path: &mut sift_abi::PgNode, rows: f64) {
    unsafe { ptr::from_mut(path).cast::<u8>().add(pg_layout().path_rows).cast::<f64>().write(rows) };
}
fn path_total_get(path: &sift_abi::PgNode) -> f64 {
    unsafe { ptr::from_ref(path).cast::<u8>().add(pg_layout().path_total).cast::<f64>().read() }
}
fn path_target_set(path: &mut sift_abi::PgNode, pt: &mut sift_pg_base::sys::pg::PathTarget) {
    unsafe {
        ptr::from_mut(path)
            .cast::<u8>()
            .add(pg_layout().path_target)
            .cast::<*mut c_void>()
            .write(ptr::from_mut(pt).cast())
    };
}
fn path_safe_set(path: &mut sift_abi::PgNode, safe: bool) {
    unsafe { ptr::from_mut(path).cast::<u8>().add(pg_layout().path_safe).cast::<bool>().write(safe) };
}
const ARM_NAME_TWO_LEVEL: &str = "two_level";
fn preagg_ops(spec: &CSiftAggSpec) -> Result<Option<&crate::abi::win_topn::CSiftPreaggOps>, SiftError> {
    unsafe {
        let ops =
            c_try(|| sift_store_ops_for_oid(spec.relid, spec.is_table))?.cast::<crate::abi::win_topn::CSiftStoreOps>();
        Ok(ops.as_ref().and_then(|o| o.preagg.as_ref()))
    }
}
fn preagg_share(spec: &CSiftAggSpec, ops: Option<&crate::abi::win_topn::CSiftPreaggOps>) -> Result<f64, SiftError> {
    let Some(ops) = ops.filter(|o| !o.stored_share.is_null()) else {
        return Ok(0.0);
    };
    unsafe {
        let f: unsafe extern "C" fn(*const CSiftAggSpec) -> f64 =
            crate::abi::pg_leaves::fn_ptr(ops.stored_share.cast());
        c_try(|| f(spec))
    }
}
fn read_cost(
    spec: &CSiftAggSpec,
    ops: Option<&crate::abi::win_topn::CSiftPreaggOps>,
    rows: f64,
    share: f64,
) -> Result<(f64, u32), SiftError> {
    let Some(ops) = ops.filter(|o| !o.stored_read_cost.is_null()) else {
        return Ok((0.0, 0));
    };
    unsafe {
        let f: unsafe extern "C" fn(*const CSiftAggSpec, f64, f64, *mut u32) -> f64 =
            crate::abi::pg_leaves::fn_ptr(ops.stored_read_cost.cast());
        let mut oid = 0;
        let cost = c_try(|| f(spec, rows, share, &mut oid))?;
        Ok((cost, oid))
    }
}
pub(super) fn append_int(list: Option<&mut PgList>, item: c_int) -> Result<*mut PgList, SiftError> {
    unsafe { c_try(|| lappend_int(list.map_or(ptr::null_mut(), ptr::from_mut), item)) }
}
pub(super) fn append_oid(list: Option<&mut PgList>, oid: u32) -> Result<*mut PgList, SiftError> {
    unsafe { c_try(|| lappend_oid(list.map_or(ptr::null_mut(), ptr::from_mut), oid)) }
}
pub(super) fn list_contains(list: Option<&PgList>, item: Option<&sift_abi::PgNode>) -> Result<bool, SiftError> {
    let list = list.map_or(ptr::null_mut(), |p| ptr::from_ref(p).cast_mut());
    let item = item.map_or(ptr::null_mut(), |p| ptr::from_ref(p).cast_mut());
    unsafe { c_try(|| list_member(list, item.cast())) }
}
pub(super) fn contains_vars(expr: Option<&sift_abi::PgNode>) -> Result<bool, SiftError> {
    let Some(expr) = expr else { return Ok(false) };
    unsafe {
        Ok(!c_try(|| pull_var_clause(ptr::from_ref(expr).cast_mut().cast(), pg_layout().pvc_recurse_placeholders))?
            .is_null())
    }
}
pub(super) fn spine_expr_ok(
    sp: &CSiftAggSpec,
    key_index: i64,
    expr: Option<&sift_abi::PgNode>,
) -> Result<bool, SiftError> {
    let Some(expr) = expr else { return Ok(false) };
    let e = ptr::from_ref(expr).cast_mut();
    unsafe {
        use crate::abi::pg_leaves::node_fields;
        unsafe extern "C" {
            fn contain_agg_clause(clause: *mut sift_abi::PgNode) -> bool;
            fn contain_window_function(clause: *mut sift_abi::PgNode) -> bool;
        }
        let k = key_index as c_int;
        let has_bin = (0..(sp.nbins as usize)).any(|b| sp.bin[b].key == k);
        let mut ok = !has_bin;
        if ok {
            let vars = c_try(|| {
                pull_var_clause(
                    e.cast(),
                    pg_layout().pvc_recurse_aggregates
                        | pg_layout().pvc_recurse_windowfuncs
                        | pg_layout().pvc_recurse_placeholders,
                )
            })?;
            ok = !vars.is_null();
            for v in crate::abi::pg_leaves::list_iter_ptr::<u8>(vars.cast()) {
                let f = node_fields::var(live(v)?);
                if f[0] as c_int != pg_layout().outer_var || f[2] != 0 || (f[1] as i64) < 1 {
                    ok = false;
                }
            }
            c_try(|| list_free(vars))?;
            ok = ok
                && !c_try(|| contain_agg_clause(e))?
                && !c_try(|| contain_window_function(e))?
                && c_try(|| crate::host::agg_node_quiet(e.cast()))?;
        }
        Ok(ok)
    }
}
pub(super) fn dimension_info(
    root: &mut sift_abi::HostPlannerInfo,
    dimension: &mut sift_abi::HostRelOptInfo,
) -> Result<(bool, f64, i64, i64, *mut sift_abi::PgBitmapset, *mut c_void), SiftError> {
    let dr = ptr::from_mut(dimension);
    unsafe {
        let mut dimension_rows: f64 = Default::default();
        let mut dimension_width: i64 = Default::default();
        let mut columns: i64 = Default::default();
        let relids: *mut sift_abi::PgBitmapset;
        let cheapest: *mut c_void;
        use crate::abi::pg_leaves::{list_len, node_fields, u64_p};
        let dp = live::<sift_pg_base::sys::pg::RelOptInfo, _>(dr)?.cheapest_total_path();
        let lat = node_fields::rel_target(live(dr)?)[3];
        relids = c_try(|| sift_agg_plan_base_relids(root, dr))?.cast();
        cheapest = dp.map_or(ptr::null_mut(), |path| path.as_ptr().cast());
        let usable = dp.filter(|&path| lat == 0 && node_fields::path(path)[3] == 0);
        let ok = usable.is_some();
        if let Some(path) = usable {
            let f15 = node_fields::path(path);
            let f16 = node_fields::path_data(path);
            dimension_rows = f64::from_bits(f15[5]);
            dimension_width = f16[1] as i64;
            columns = i64::from(list_len(u64_p::<PgList>(f16[2]).as_ref()));
        }
        Ok((ok, dimension_rows, dimension_width, columns, relids, cheapest))
    }
}
pub(super) fn path_costs(path: &sift_abi::PgNode) -> (f64, f64) {
    (path_rows_get(path), path_total_get(path))
}
pub(super) fn arm_children_cost(cp: core::ptr::NonNull<c_void>, ispec: &CSiftAggSpec) -> Result<f64, SiftError> {
    unsafe {
        let ext = ispec.ext;
        if ext.is_null() || (*ext).ndims <= 0 {
            return Ok(0.0);
        }
        let cpaths: *const PgList =
            crate::abi::pg_leaves::u64_p(crate::abi::pg_leaves::node_fields::path_data(live(cp.as_ptr())?)[4]);
        if cpaths.is_null() {
            return Ok(0.0);
        }
        let lim =
            ((*ext).ndims as usize).min(crate::abi::pg_leaves::list_len(cpaths.cast::<PgList>().as_ref()) as usize);
        let dead_dim = i32::from(ispec.derived_dead_left_dim1) - 1;
        let mut total = 0.0f64;
        for (d, child) in crate::abi::pg_leaves::list_iter_ptr::<u8>(cpaths.cast()).take(lim).enumerate() {
            if d as i32 == dead_dim || child.is_null() {
                continue;
            }
            total += path_total_get(&*child.cast());
        }
        Ok(total)
    }
}
pub(super) fn subquery_path(
    root: &mut sift_abi::HostPlannerInfo,
    relation: &mut sift_abi::HostRelOptInfo,
    path: &mut sift_abi::PgNode,
    subroot: &sift_abi::HostPlannerInfo,
    vars: Option<&PgList>,
    column_count: i64,
) -> Result<*mut c_void, SiftError> {
    let vars = vars.map_or(ptr::null_mut(), |p| ptr::from_ref(p).cast_mut());
    unsafe {
        use crate::abi::pg_leaves::{list_len, node_fields, u64_p};
        let ptl = u64_p::<c_void>(node_fields::grouping(live(ptr::from_ref(subroot))?)[1]);
        let trivial = list_len(ptl.cast::<PgList>().as_ref()) == column_count as c_int;
        let sp = c_try(|| {
            create_subqueryscan_path(
                root,
                relation,
                ptr::from_mut(path).cast(),
                trivial,
                ptr::null_mut(),
                ptr::null_mut(),
            )
        })?;
        let pt = c_try(|| create_empty_pathtarget())?;
        for v in crate::abi::pg_leaves::list_iter_ptr::<u8>(vars.cast()) {
            c_try(|| add_column_to_pathtarget(pt.cast(), v.cast(), 0))?;
        }
        c_try(|| set_pathtarget_cost_width(root, pt.cast()))?;
        path_target_set(&mut *sp.cast(), &mut *pt.cast());
        path_rows_set(&mut *sp.cast(), path_rows_get(path));
        Ok(sp)
    }
}
pub(super) fn group_index(root: *mut sift_abi::HostPlannerInfo, sort_ref: u64) -> Result<i64, SiftError> {
    use crate::abi::pg_leaves::{node_fields, u64_p};
    let pgc = unsafe { sift_pg_base::pg::borrow::PgListRef::from_raw(u64_p(node_fields::grouping(live(root)?)[0])) };
    Ok(i64::from(group_position(pgc, sort_ref as u32)))
}
pub(super) fn group_position(
    pgc: sift_pg_base::pg::borrow::PgListRef<'_, sift_pg_base::sys::pg::SortGroupClause>,
    sort_ref: u32,
) -> c_int {
    pgc.iter()
        .position(|clause| clause.is_some_and(|sgc| sgc.tle_sort_group_ref() == sort_ref))
        .map_or(-1, |i| i as c_int)
}
pub(super) fn cheapest_cost(
    root: &mut sift_abi::HostPlannerInfo,
    output_rel: &mut sift_abi::HostRelOptInfo,
) -> Result<(f64, f64), SiftError> {
    let output_rel = ptr::from_mut(output_rel);
    unsafe {
        use crate::abi::pg_leaves::{node_fields, u64_p};
        c_try(|| {
            crate::host::sift_agg_price_distinct_sorts(
                sift_pg_base::pg::borrow::PgRef::from_raw(ptr::from_mut(root).cast()),
                sift_pg_base::pg::borrow::PgRef::from_raw(output_rel.cast()),
            );
        })?;
        let pl = u64_p::<c_void>(node_fields::rel_target(live(output_rel)?)[2]);
        let mut c = -1.0f64;
        let mut g = 1.0f64;
        for p in crate::abi::pg_leaves::list_iter_ptr::<u8>(pl.cast()) {
            let tc = path_total_get(&*p.cast());
            if c < 0.0 || tc < c {
                c = tc;
                g = path_rows_get(&*p.cast());
            }
        }
        Ok((c, g))
    }
}
pub(super) fn drop_slot(slot: &mut sift_abi::HostSlot) -> Result<(), SiftError> {
    unsafe {
        c_try(|| ExecDropSingleTupleTableSlot(slot.as_ptr()))?;
        Ok(())
    }
}
pub(super) fn clear_slot(slot: &mut sift_abi::HostSlot) -> Result<(), SiftError> {
    unsafe {
        let _ = c_try(|| ExecStoreAllNullTuple(slot.as_ptr()))?;
        Ok(())
    }
}
pub(super) fn free_group(group: &mut crate::group::abi::CSiftAggGroup) -> Result<(), SiftError> {
    unsafe {
        c_try(|| sift_agg_group_free(group))?;
        Ok(())
    }
}
pub(super) fn finish_group(group: &mut crate::group::abi::CSiftAggGroup) -> Result<(), SiftError> {
    unsafe {
        c_try(|| sift_agg_group_finish(group))?;
        Ok(())
    }
}
pub(super) fn inspect_path<'a>(
    arm_path: Option<&sift_abi::PgNode>,
    has_row_id: bool,
) -> Result<(*const c_void, Option<&'a CSiftAggSpec>, u32), SiftError> {
    let mut p: *mut c_void = arm_path.map_or(ptr::null_mut(), |p| ptr::from_ref(p).cast_mut().cast());
    unsafe {
        let mut group_path: *mut c_void = Default::default();
        let mut inner_spec = None;
        let arm_kind: u32;
        use crate::abi::pg_leaves::{list_nth_ptr, node_fields, u64_p};
        use crate::host::{sift_agg_group_methods, sift_agg_spec_unpack};
        if !p.is_null() && node_tag(PgRef::from_raw(p.cast())) == 16 {
            p = u64_p(node_fields::path_data(live(p)?)[3]);
        }
        if !p.is_null() && node_tag(PgRef::from_raw(p.cast())) == 17 {
            p = u64_p(node_fields::path_data(live(p)?)[3]);
        }
        let is_cp = !p.is_null() && node_tag(PgRef::from_raw(p.cast())) == 15;
        let (methods, cpriv) = if is_cp {
            let f = node_fields::path_data(live(p)?);
            (u64_p::<c_void>(f[3]), u64_p::<c_void>(f[5]))
        } else {
            (ptr::null_mut(), ptr::null_mut())
        };
        if !is_cp || methods.cast_const() != sift_agg_group_methods() || cpriv.is_null() {
            arm_kind = 0; // TWO_ARM_PG
        } else {
            group_path = p;
            if !has_row_id {
                arm_kind = 3; // TWO_ARM_RAW
            } else {
                let is = c_try(|| {
                    sift_agg_spec_unpack(list_nth_ptr(cpriv.cast::<PgList>().as_ref(), 0).cast(), ptr::null_mut())
                })?;
                let is_r = &*is;
                let ops = c_try(|| sift_store_ops_for_oid(is_r.relid, is_r.is_table))?
                    .cast::<crate::abi::win_topn::CSiftStoreOps>();
                inner_spec = Some(is_r);
                let scope_ok = !is_r.route.is_null()
                    && !is_r.ext.is_null()
                    && (*is_r.ext).unnest
                    && !ops.is_null()
                    && !(*ops).jsonb.is_null()
                    && !(*(*ops).jsonb).two_scope_level.is_null()
                    && {
                        let rt = &*is_r.route.cast::<crate::shared::plan::scope_route_cache::CSiftAggScopeRoute>();
                        if !rt.keys.is_null()
                            && rt.summary_oid != 0
                            && let Some(f) = (*(*ops).jsonb).two_scope_eligible
                        {
                            c_try(|| f(is))?
                        } else {
                            false
                        }
                    };
                let stored_ok = if scope_ok {
                    false
                } else if is_r.derived_list_preagg != 0 || is_r.derived_preagg != 0 {
                    true
                } else if !is_r.ext.is_null()
                    && (*is_r.ext).unnest
                    && !ops.is_null()
                    && !(*ops).preagg.is_null()
                    && !(*(*ops).preagg).keeps_cubes.is_null()
                {
                    let f: unsafe extern "C" fn(u32, bool) -> bool =
                        crate::abi::pg_leaves::fn_ptr((*(*ops).preagg).keeps_cubes.cast());
                    c_try(|| f(is_r.relid, is_r.is_table))?
                } else {
                    false
                };
                arm_kind = if scope_ok {
                    1 // TWO_ARM_SCOPE
                } else if stored_ok {
                    2 // TWO_ARM_STORED
                } else {
                    3 // TWO_ARM_RAW
                };
            }
        }
        Ok((group_path, inner_spec, arm_kind))
    }
}
pub(super) fn scope_cost(spec: &CSiftAggSpec, rows: f64) -> Result<(f64, f64, u32), SiftError> {
    let ops = preagg_ops(spec)?;
    let share = preagg_share(spec, ops)?;
    let (cost, oid) = if share > 0.0 { read_cost(spec, ops, rows, share)? } else { (0.0, 0) };
    Ok((share, cost, oid))
}
pub(super) fn stored_share(spec: &CSiftAggSpec) -> Result<(f64, f64), SiftError> {
    unsafe {
        let eligible = spec.derived_list_preagg != 0
            || spec.derived_preagg != 0
            || spec.ext.as_ref().is_some_and(|ext| ext.unnest);
        let share = if eligible { preagg_share(spec, preagg_ops(spec)?)? } else { 0.0 };
        Ok((share, super::direct::granule_rows()?))
    }
}
pub(super) fn stored_cost(spec: &CSiftAggSpec, cells: f64, share: f64) -> Result<(f64, u32), SiftError> {
    read_cost(spec, preagg_ops(spec)?, cells, share)
}
pub(super) fn stream_specs(specs: &[&CSiftAggSpec]) -> Result<bool, SiftError> {
    unsafe {
        let first = &*specs[0];
        let ops = c_try(|| sift_store_ops_for_oid(first.relid, first.is_table))?
            .cast::<crate::abi::win_topn::CSiftStoreOps>();
        let Some(json) = ops.as_ref().and_then(|o| o.jsonb.as_ref()).filter(|j| !j.two_stream_specs.is_null()) else {
            return Ok(false);
        };
        let f: unsafe extern "C" fn(*const *const CSiftAggSpec, c_int) -> bool =
            crate::abi::pg_leaves::fn_ptr(json.two_stream_specs.cast());
        c_try(|| f(specs.as_ptr().cast(), specs.len() as c_int))
    }
}
pub(super) fn add_target(tl_ptr: &mut *mut PgList, expr: &sift_abi::PgNode) -> Result<(), SiftError> {
    unsafe {
        let resno = (crate::abi::pg_leaves::list_len((*tl_ptr).cast::<PgList>().as_ref()) + 1) as i16;
        let te = c_try(|| makeTargetEntry(ptr::from_ref(expr).cast_mut().cast(), resno, ptr::null_mut(), false))?;
        *tl_ptr = c_try(|| crate::abi::pg_sys::lappend(*tl_ptr, te.cast()))?;
        Ok(())
    }
}
pub(super) fn aggregate_support(
    kind: u32,
    typid: u32,
    collid: u32,
    simple: bool,
    needs_order: bool,
) -> Result<(bool, bool, bool), SiftError> {
    unsafe {
        let takes = simple && c_try(|| sift_agg_kind_takes(kind, typid))?;
        let ordered = c_try(|| sift_agg_col_order_ok(typid, collid, needs_order))?;
        Ok((takes, ordered, crate::host::sift_agg_type_native(typid)))
    }
}
pub(super) fn key_supported(typid: u32, collid: u32, scale: i16) -> Result<bool, SiftError> {
    if crate::common::agg_col_class(typid, i32::from(scale)) == sift_abi::agg::SAGG_C_DATUM {
        Ok(sift_genkey_supported(typid))
    } else {
        unsafe { c_try(|| sift_agg_col_order_ok(typid, collid, false)) }
    }
}
pub(super) fn dimension_cost(
    arms: Option<&PgList>,
    input: &sift_abi::HostRelOptInfo,
) -> Result<(f64, f64, u64), SiftError> {
    unsafe {
        let savings: f64;
        let dimension_cost: f64;
        let input_rows: u64;
        let r = crate::abi::pg_leaves::node_fields::relation(live(ptr::from_ref(input))?);
        let arms = PgListRef::from_raw(arms.map_or(ptr::null_mut(), |p| ptr::from_ref(p).cast_mut().cast()));
        savings = sift_agg_two_shared_savings(arms);
        dimension_cost = sift_agg_two_dim_cost(arms)?;
        input_rows = r[5];
        Ok((savings, dimension_cost, input_rows))
    }
}
pub(super) fn exceeds_budget(t: &CTwoPlan, cells: f64, groups: f64) -> Result<bool, SiftError> {
    Ok(crate::generic::exports::sift_agg_spec_has_gen(t.spec.cast())
        && !super::stored_cost::sift_two_gen_fits(t, cells, groups)?)
}
pub(super) fn fold_cost(
    t: &CTwoPlan,
    join_quals: Option<&PgList>,
    having: Option<&PgList>,
    cells: f64,
    groups: f64,
) -> Result<f64, SiftError> {
    let join_quals_p = join_quals.map_or(ptr::null_mut(), |p| ptr::from_ref(p).cast_mut());
    let having_p = having.map_or(ptr::null_mut(), |p| ptr::from_ref(p).cast_mut());
    unsafe {
        let hsel = if having.is_none() {
            1.0
        } else {
            crate::host::sift_agg_quals_sel(PgRef::from_raw(t.root), PgListRef::from_raw(having_p.cast()), 0)?
        };
        let denom = if having.is_none() { 1.0 } else { hsel.max(1.0 / cells.max(1.0)) };
        let adj = (groups / denom).min(cells.max(1.0));
        let mut j = sift_pg_sys::pg::QualCost { startup: 0.0, per_tuple: 0.0 };
        let mut te = sift_pg_sys::pg::QualCost { startup: 0.0, per_tuple: 0.0 };
        c_try(|| {
            sift_pg_sys::pg::cost_qual_eval(&raw mut j, join_quals_p.cast(), t.root.cast());
            sift_pg_sys::pg::cost_qual_eval(&raw mut te, having_p.cast(), t.root.cast());
        })?;
        let mut need = 0.0f64;
        let sc = c_try(|| sift_agg_group_spill_cost(t.spec.cast(), adj, cells, &raw mut need))?;
        Ok(super::plan_exports::sift_rs_two_fold_cost(
            j.startup,
            j.per_tuple,
            te.startup,
            te.per_tuple,
            having.is_some(),
            hsel,
            cells,
            groups,
            sc,
        ))
    }
}
pub(super) fn build_path(
    t: &CTwoPlan,
    output_rel: &mut sift_abi::HostRelOptInfo,
    having: Option<&PgList>,
    arms: Option<&mut PgList>,
    spine: Option<&mut sift_abi::PgNode>,
    dims: Option<&mut PgList>,
    arm_ids: Option<&mut PgList>,
    stored_arms: Option<&mut PgList>,
    startup: f64,
    total: f64,
    groups: f64,
    single_id: c_int,
    sorted: bool,
    parallel_safe: bool,
) -> Result<*mut c_void, SiftError> {
    let having = having.map_or(ptr::null_mut(), |p| ptr::from_ref(p).cast_mut().cast());
    let arms = arms.map_or(ptr::null_mut(), ptr::from_mut);
    let spine = spine.map_or(ptr::null_mut(), |p| ptr::from_mut(p).cast());
    let dims = dims.map_or(ptr::null_mut(), ptr::from_mut);
    let arm_ids = arm_ids.map_or(ptr::null_mut(), ptr::from_mut);
    let stored_arms = stored_arms.map_or(ptr::null_mut(), ptr::from_mut);
    unsafe {
        use crate::abi::pg_leaves::{node_fields, u64_p};
        use crate::abi::pg_sys::lappend;
        use crate::host::sift_agg_spec_pack;
        let labels = super::labels::sift_two_labels(t)?;
        let sort_l = if sorted { t.sort } else { ptr::null_mut() };
        let mi = c_try(|| makeInteger(single_id))?;
        let mut rest =
            c_try(|| list_make5_impl(pg_layout().t_list, labels.cast(), sort_l.cast(), spine, mi.cast(), dims))?;
        rest = c_try(|| lappend(rest, arm_ids.cast()))?;
        rest = c_try(|| lappend(rest, stored_arms.cast()))?;
        let pk = if sorted {
            let ptl = u64_p::<c_void>(node_fields::grouping(live(t.root)?)[1]);
            c_try(|| make_pathkeys_for_sortclauses(t.root, t.sort_clauses, ptl.cast()))?
        } else {
            ptr::null_mut()
        };
        let packed = c_try(|| sift_agg_spec_pack(t.spec))?;
        let priv_l = c_try(|| {
            list_make5_impl(pg_layout().t_list, packed.cast(), t.scan_tlist.cast(), having, t.inputs.cast(), rest)
        })?;
        let cp = c_try(|| {
            crate::host::sift_agg_make_path(
                output_rel,
                (&raw const sift_agg_two_path_methods).cast(),
                startup,
                total,
                groups,
                pk.cast(),
                priv_l,
                arms,
            )
        })?;
        path_safe_set(&mut *cp.cast(), parallel_safe);
        Ok(cp.cast())
    }
}
pub(super) fn group_expressions(
    root: &mut sift_abi::HostPlannerInfo,
    output_rel: &sift_abi::HostRelOptInfo,
    having: Option<&PgList>,
) -> Result<(*mut PgList, *mut c_void), SiftError> {
    let having_p = having.map_or(ptr::null_mut(), |p| ptr::from_ref(p).cast_mut());
    unsafe {
        let group_exprs: *mut PgList;
        let aggregate_exprs: *mut c_void;
        use crate::abi::pg_leaves::{node_fields, u64_p};
        let exprs = u64_p::<c_void>(node_fields::rel_target(live(ptr::from_ref(output_rel))?)[1]);
        group_exprs = sift_agg_group_exprs_of(PgRef::from_raw(root))?.as_ptr().cast();
        aggregate_exprs = c_try(|| crate::abi::pg_sys::list_concat_copy(exprs.cast(), having_p.cast()))?.cast();
        Ok((group_exprs, aggregate_exprs))
    }
}
pub(super) fn submit_path(
    output_rel: &mut sift_abi::HostRelOptInfo,
    best: Option<&mut sift_abi::PgNode>,
    reason: Option<&str>,
    normal: f64,
    reason_code: u64,
) -> Result<(), SiftError> {
    unsafe {
        if let Some(best) = best {
            let cost = path_total_get(best);
            sift_agg_arm_priced(ARM_NAME_TWO_LEVEL, cost, normal)?;
            c_try(|| {
                sift_agg_force_price(ptr::from_mut(best).cast());
                sift_add_path(ptr::from_mut(output_rel).cast(), ptr::from_mut(best).cast());
            })?;
        } else if let Some(reason) = reason {
            let code = reason_code as u32;
            let reason = Some(reason);
            if code == AGG_REFUSE_TWO_ARMS {
                sift_agg_refuse(ARM_NAME_TWO_LEVEL, code, reason, 0.0, -1.0)?;
            } else {
                sift_agg_arm_refused_by(ARM_NAME_TWO_LEVEL, code, reason)?;
            }
        }
        Ok(())
    }
}
pub(super) fn hash_parallel_safe(opno: u32) -> Result<bool, SiftError> {
    unsafe {
        let fn_oid = guarded::get_opcode(opno)?;
        let (mut l, mut r) = (0u32, 0u32);
        Ok(fn_oid != 0
            && c_try(|| func_parallel(fn_oid))? == PROPARALLEL_SAFE
            && c_try(|| get_op_hash_functions(opno, &raw mut l, &raw mut r))?
            && c_try(|| func_parallel(l))? == PROPARALLEL_SAFE
            && c_try(|| func_parallel(r))? == PROPARALLEL_SAFE)
    }
}
pub(super) fn sort_parallel_safe(opno: u32) -> Result<bool, SiftError> {
    unsafe {
        let fn_oid = guarded::get_opcode(opno)?;
        Ok(
            if fn_oid != 0
                && c_try(|| func_parallel(fn_oid))? == PROPARALLEL_SAFE
                && let Some((opf, opc, _)) = ordering_op_properties(opno)?
            {
                let cmp = c_try(|| get_opfamily_proc(opf, opc, opc, 1))?;
                let sup = c_try(|| get_opfamily_proc(opf, opc, opc, 2))?;
                cmp != 0
                    && c_try(|| func_parallel(cmp))? == PROPARALLEL_SAFE
                    && (sup == 0 || c_try(|| func_parallel(sup))? == PROPARALLEL_SAFE)
            } else {
                false
            },
        )
    }
}
