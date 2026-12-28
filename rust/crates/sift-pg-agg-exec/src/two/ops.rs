use crate::abi::externs::{sift_agg_arm_priced, sift_agg_arm_refused_by, sift_agg_refuse};
use crate::abi::pg_leaves::c_try;
use crate::abi::pg_leaves::{fast_tag, opaque};
pub(super) use crate::abi::pg_sys::get_commutator;
use crate::abi::pg_sys::{
    ExecDropSingleTupleTableSlot, get_opcode, lappend_int, list_member,
    make_pathkeys_for_sortclauses, ordering_op_properties, pull_var_clause,
};
use crate::abi::spec::CSiftAggSpec;
use crate::host::{
    sift_agg_force_price, sift_agg_group_exprs_of, sift_agg_group_finish, sift_agg_group_free,
    sift_agg_group_spill_cost, sift_agg_kind_takes, sift_agg_plan_base_relids,
    sift_agg_two_dim_cost, sift_agg_two_shared_savings, sift_genkey_supported,
    sift_store_ops_for_oid,
};
use crate::pg::externs::list_free;
use crate::shared::externs::{
    add_column_to_pathtarget, create_empty_pathtarget, get_opfamily_proc, lappend_oid,
    makeTargetEntry, set_pathtarget_cost_width,
};
use crate::two::abi::CTwoPlan;
use crate::two::compile::AGG_REFUSE_TWO_ARMS;
use crate::vexpr::host::sift_agg_col_order_ok;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_host::SiftError;
use sift_pg_base::sys::pg_layout;
unsafe extern "C" {
    pub fn ExecStoreAllNullTuple(slot: *mut sift_abi::HostSlot) -> *mut sift_abi::HostSlot;
    pub fn get_collation_isdeterministic(collid: u32) -> bool;
    pub fn func_parallel(funcid: u32) -> core::ffi::c_char;
    fn get_op_hash_functions(opno: u32, lhs: *mut u32, rhs: *mut u32) -> bool;
    fn create_subqueryscan_path(
        root: *mut sift_abi::HostPlannerInfo,
        rel: *mut sift_abi::HostRelOptInfo,
        subpath: *mut sift_abi::handles::Path,
        trivial_pathtarget: bool,
        pathkeys: *mut sift_abi::PgList,
        req_outer: *mut c_void,
    ) -> *mut c_void;
    fn makeInteger(i: c_int) -> *mut sift_abi::handles::Integer;
    fn list_make5_impl(
        t: c_int,
        d1: *mut c_void,
        d2: *mut c_void,
        d3: *mut c_void,
        d4: *mut c_void,
        d5: *mut sift_abi::PgList,
    ) -> *mut sift_abi::PgList;
    fn sift_add_path(rel: *mut c_void, path: *mut c_void);
    static sift_agg_two_path_methods: c_void;
}
unsafe fn path_rows_get(path: *const sift_abi::PgNode) -> f64 {
    unsafe {
        path.cast::<u8>()
            .add(pg_layout().path_rows)
            .cast::<f64>()
            .read()
    }
}
unsafe fn path_rows_set(path: *mut sift_abi::PgNode, rows: f64) {
    unsafe {
        path.cast::<u8>()
            .add(pg_layout().path_rows)
            .cast::<f64>()
            .write(rows)
    };
}
unsafe fn path_total_get(path: *const sift_abi::PgNode) -> f64 {
    unsafe {
        path.cast::<u8>()
            .add(pg_layout().path_total)
            .cast::<f64>()
            .read()
    }
}
unsafe fn path_target_set(path: *mut sift_abi::PgNode, pt: *mut c_void) {
    unsafe {
        path.cast::<u8>()
            .add(pg_layout().path_target)
            .cast::<*mut c_void>()
            .write(pt)
    };
}
unsafe fn path_safe_set(path: *mut sift_abi::PgNode, safe: bool) {
    unsafe {
        path.cast::<u8>()
            .add(pg_layout().path_safe)
            .cast::<bool>()
            .write(safe)
    };
}
const ARM_NAME_TWO_LEVEL: *const c_char = c"two_level".as_ptr();
pub(super) const SIFT_AGG_FUNC_SIZE: usize = 132;
const PROPARALLEL_SAFE: c_char = b's' as c_char;
fn preagg_ops(
    spec: &CSiftAggSpec,
) -> Result<Option<&crate::abi::win_topn::CSiftPreaggOps>, SiftError> {
    unsafe {
        let ops = c_try(|| sift_store_ops_for_oid(spec.relid, spec.is_table))?
            .cast::<crate::abi::win_topn::CSiftStoreOps>();
        Ok(ops.as_ref().and_then(|o| o.preagg.as_ref()))
    }
}
fn preagg_share(
    spec: &CSiftAggSpec,
    ops: Option<&crate::abi::win_topn::CSiftPreaggOps>,
) -> Result<f64, SiftError> {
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
pub(super) unsafe fn append_int(
    list: *mut sift_abi::PgList,
    item: c_int,
) -> Result<*mut sift_abi::PgList, SiftError> {
    unsafe { c_try(|| lappend_int(list, item)) }
}
pub(super) unsafe fn append_oid(
    list: *mut sift_abi::PgList,
    oid: u32,
) -> Result<*mut sift_abi::PgList, SiftError> {
    unsafe { c_try(|| lappend_oid(list, oid)) }
}
pub(super) unsafe fn list_contains(
    list: *mut sift_abi::PgList,
    item: *mut c_void,
) -> Result<bool, SiftError> {
    unsafe { c_try(|| list_member(list, item)) }
}
pub(super) unsafe fn contains_vars(expr: *mut sift_abi::PgNode) -> Result<bool, SiftError> {
    unsafe {
        Ok(
            !c_try(|| pull_var_clause(expr.cast(), pg_layout().pvc_recurse_placeholders))?
                .is_null(),
        )
    }
}
pub(super) unsafe fn spine_expr_ok(
    spec: *mut CSiftAggSpec,
    key_index: i64,
    expr: *mut sift_abi::PgNode,
) -> Result<bool, SiftError> {
    unsafe {
        use crate::abi::pg_leaves::{list_len, list_nth_ptr, node_fields};
        unsafe extern "C" {
            fn contain_agg_clause(clause: *mut sift_abi::PgNode) -> bool;
            fn contain_window_function(clause: *mut sift_abi::PgNode) -> bool;
        }
        let e = expr;
        let sp = &*spec.cast::<CSiftAggSpec>();
        let k = key_index as c_int;
        let has_bin = (0..(sp.nbins as usize)).any(|b| sp.bin[b].key == k);
        let mut ok = !e.is_null() && !has_bin;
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
            for i in 0..list_len(vars) {
                let f = node_fields(0, list_nth_ptr(vars, i))?;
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
pub(super) unsafe fn dimension_info(
    root: *mut sift_abi::HostPlannerInfo,
    dimension: *mut sift_abi::HostRelOptInfo,
) -> Result<(bool, f64, i64, i64, *mut sift_abi::PgBitmapset, *mut c_void), SiftError> {
    unsafe {
        let mut dimension_rows: f64 = Default::default();
        let mut dimension_width: i64 = Default::default();
        let mut columns: i64 = Default::default();
        let relids: *mut sift_abi::PgBitmapset;
        let cheapest: *mut c_void;
        use crate::abi::pg_leaves::{list_len, node_fields, u64_p};
        let dr = dimension;
        let dp = crate::host::dimension_path(root.cast(), dr.cast())?;
        let lat = node_fields(18, dr.cast())?[3];
        relids = c_try(|| sift_agg_plan_base_relids(root, dr))?.cast();
        cheapest = dp.cast();
        let ok = !dp.is_null() && lat == 0 && node_fields(15, dp.cast())?[3] == 0;
        if ok {
            let f15 = node_fields(15, dp.cast())?;
            let f16 = node_fields(16, dp.cast())?;
            dimension_rows = f64::from_bits(f15[5]);
            dimension_width = f16[1] as i64;
            columns = i64::from(list_len(u64_p(f16[2])));
        }
        Ok((
            ok,
            dimension_rows,
            dimension_width,
            columns,
            relids,
            cheapest,
        ))
    }
}
pub(super) unsafe fn path_costs(path: *const sift_abi::PgNode) -> (f64, f64) {
    unsafe { (path_rows_get(path), path_total_get(path)) }
}
pub(super) unsafe fn subquery_path(
    root: *mut sift_abi::HostPlannerInfo,
    relation: *mut sift_abi::HostRelOptInfo,
    path: *mut sift_abi::PgNode,
    subroot: *mut c_void,
    vars: *mut sift_abi::PgList,
    column_count: i64,
) -> Result<*mut c_void, SiftError> {
    unsafe {
        use crate::abi::pg_leaves::{list_len, list_nth_ptr, node_fields, u64_p};
        let ptl = u64_p::<c_void>(node_fields(21, subroot.cast_const().cast())?[1]);
        let trivial = list_len(ptl.cast()) == column_count as c_int;
        let sp = c_try(|| {
            create_subqueryscan_path(
                root,
                relation,
                path.cast(),
                trivial,
                ptr::null_mut(),
                ptr::null_mut(),
            )
        })?;
        let pt = c_try(|| create_empty_pathtarget())?;
        for i in 0..list_len(vars) {
            let v = list_nth_ptr(vars, i);
            c_try(|| add_column_to_pathtarget(pt.cast(), v.cast(), 0))?;
        }
        c_try(|| set_pathtarget_cost_width(root, pt.cast()))?;
        path_target_set(sp.cast(), pt);
        path_rows_set(sp.cast(), path_rows_get(path));
        Ok(sp)
    }
}
pub(super) fn group_index(
    root: *mut sift_abi::HostPlannerInfo,
    sort_ref: u64,
) -> Result<i64, SiftError> {
    use crate::abi::pg_leaves::{node_fields, u64_p};
    let pgc = u64_p::<c_void>(node_fields(21, root.cast())?[0]);
    Ok(i64::from(group_position(pgc, sort_ref as u32)?))
}
pub(super) fn group_position(pgc: *mut c_void, sort_ref: u32) -> Result<c_int, SiftError> {
    use crate::abi::pg_leaves::{list_len, list_nth_ptr};
    for idx in 0..list_len(pgc.cast()) {
        let sgc = list_nth_ptr(pgc.cast(), idx);
        if crate::host::group_sort_ref(sgc.cast())? == sort_ref {
            return Ok(idx);
        }
    }
    Ok(-1)
}
pub(super) unsafe fn cheapest_cost(
    root: *mut sift_abi::HostPlannerInfo,
    output_rel: *mut c_void,
) -> Result<(f64, f64), SiftError> {
    unsafe {
        use crate::abi::pg_leaves::{list_len, list_nth_ptr, node_fields, u64_p};
        c_try(|| {
            crate::host::sift_agg_price_distinct_sorts(root, output_rel.cast());
        })?;
        let pl = u64_p::<c_void>(node_fields(18, output_rel.cast_const().cast())?[2]);
        let mut c = -1.0f64;
        let mut g = 1.0f64;
        for idx in 0..list_len(pl.cast()) {
            let p = list_nth_ptr(pl.cast(), idx);
            let tc = path_total_get(p.cast());
            if c < 0.0 || tc < c {
                c = tc;
                g = path_rows_get(p.cast());
            }
        }
        Ok((c, g))
    }
}
pub(super) unsafe fn drop_slot(slot: *mut sift_abi::HostSlot) -> Result<(), SiftError> {
    unsafe {
        c_try(|| ExecDropSingleTupleTableSlot(slot))?;
        Ok(())
    }
}
pub(super) unsafe fn clear_slot(slot: *mut sift_abi::HostSlot) -> Result<(), SiftError> {
    unsafe {
        let _ = c_try(|| ExecStoreAllNullTuple(slot))?;
        Ok(())
    }
}
pub(super) unsafe fn free_group(group: *mut c_void) -> Result<(), SiftError> {
    unsafe {
        c_try(|| sift_agg_group_free(group.cast()))?;
        Ok(())
    }
}
pub(super) unsafe fn finish_group(group: *mut c_void) -> Result<(), SiftError> {
    unsafe {
        c_try(|| sift_agg_group_finish(group.cast()))?;
        Ok(())
    }
}
pub(super) unsafe fn inspect_path(
    arm_path: *mut c_void,
    has_row_id: bool,
) -> Result<(*mut c_void, *mut c_void, u64), SiftError> {
    unsafe {
        let mut group_path: *mut c_void = Default::default();
        let mut inner_spec: *mut c_void = Default::default();
        let arm_kind: u64;
        use crate::abi::pg_leaves::{list_nth_ptr, node_fields, u64_p};
        use crate::host::{sift_agg_group_methods, sift_agg_spec_unpack};
        let mut p = arm_path;
        if !p.is_null() && fast_tag(opaque(p)) == 16 {
            p = u64_p(node_fields(16, p.cast_const().cast())?[3]);
        }
        if !p.is_null() && fast_tag(opaque(p)) == 17 {
            p = u64_p(node_fields(16, p.cast_const().cast())?[3]);
        }
        let is_cp = !p.is_null() && fast_tag(opaque(p)) == 15;
        let (methods, cpriv) = if is_cp {
            let f = node_fields(16, p.cast_const().cast())?;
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
                    sift_agg_spec_unpack(list_nth_ptr(cpriv.cast(), 0).cast(), ptr::null_mut())
                })?;
                let is_r = &*is;
                let ops = c_try(|| sift_store_ops_for_oid(is_r.relid, is_r.is_table))?
                    .cast::<crate::abi::win_topn::CSiftStoreOps>();
                inner_spec = is.cast();
                let scope_ok = !is_r.route.is_null()
                    && !is_r.ext.is_null()
                    && (*is_r.ext).unnest
                    && !ops.is_null()
                    && !(*ops).jsonb.is_null()
                    && !(*(*ops).jsonb).two_scope_level.is_null()
                    && !(*(*ops).jsonb).two_scope_eligible.is_null()
                    && {
                        let rt = &*is_r
                            .route
                            .cast::<crate::shared::plan::scope_route_cache::CSiftAggScopeRoute>(
                        );
                        if !rt.keys.is_null() && rt.summary_oid != 0 {
                            let f: unsafe extern "C" fn(*const CSiftAggSpec) -> bool =
                                crate::abi::pg_leaves::fn_ptr(
                                    (*(*ops).jsonb).two_scope_eligible.cast(),
                                );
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
    let (cost, oid) = if share > 0.0 {
        read_cost(spec, ops, rows, share)?
    } else {
        (0.0, 0)
    };
    Ok((share, cost, oid))
}
pub(super) unsafe fn stored_share(spec: &CSiftAggSpec) -> Result<(f64, f64), SiftError> {
    unsafe {
        let eligible = spec.derived_list_preagg != 0
            || spec.derived_preagg != 0
            || spec.ext.as_ref().is_some_and(|ext| ext.unnest);
        let share = if eligible {
            preagg_share(spec, preagg_ops(spec)?)?
        } else {
            0.0
        };
        Ok((share, super::direct::granule_rows()?))
    }
}
pub(super) fn stored_cost(
    spec: &CSiftAggSpec,
    cells: f64,
    share: f64,
) -> Result<(f64, u32), SiftError> {
    read_cost(spec, preagg_ops(spec)?, cells, share)
}
pub(super) unsafe fn stream_specs(specs: &[*const CSiftAggSpec]) -> Result<bool, SiftError> {
    unsafe {
        let first = &*specs[0];
        let ops = c_try(|| sift_store_ops_for_oid(first.relid, first.is_table))?
            .cast::<crate::abi::win_topn::CSiftStoreOps>();
        let Some(json) = ops
            .as_ref()
            .and_then(|o| o.jsonb.as_ref())
            .filter(|j| !j.two_stream_specs.is_null())
        else {
            return Ok(false);
        };
        let f: unsafe extern "C" fn(*const *const CSiftAggSpec, c_int) -> bool =
            crate::abi::pg_leaves::fn_ptr(json.two_stream_specs.cast());
        c_try(|| f(specs.as_ptr(), specs.len() as c_int))
    }
}
pub(super) unsafe fn add_target(
    tl_ptr: &mut *mut sift_abi::PgList,
    expr: *mut sift_abi::PgNode,
) -> Result<(), SiftError> {
    unsafe {
        let resno = (crate::abi::pg_leaves::list_len(*tl_ptr) + 1) as i16;
        let te = c_try(|| makeTargetEntry(expr.cast(), resno, ptr::null_mut(), false))?;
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
pub(super) unsafe fn dimension_cost(
    arms: *mut sift_abi::PgList,
    input: *mut c_void,
) -> Result<(f64, f64, u64), SiftError> {
    unsafe {
        let savings: f64;
        let dimension_cost: f64;
        let input_rows: u64;
        let r = crate::abi::pg_leaves::node_fields(17, input.cast_const().cast())?;
        savings = c_try(|| sift_agg_two_shared_savings(arms.cast()))?;
        dimension_cost = c_try(|| sift_agg_two_dim_cost(arms.cast()))?;
        input_rows = r[5];
        Ok((savings, dimension_cost, input_rows))
    }
}
pub(super) fn exceeds_budget(t: &CTwoPlan, cells: f64, groups: f64) -> Result<bool, SiftError> {
    unsafe {
        Ok(
            crate::generic::exports::sift_agg_spec_has_gen(t.spec.cast())
                && !super::stored_cost::sift_two_gen_fits(t, cells, groups)?,
        )
    }
}
pub(super) unsafe fn fold_cost(
    t: &CTwoPlan,
    join_quals: *mut c_void,
    having: *mut c_void,
    cells: f64,
    groups: f64,
) -> Result<f64, SiftError> {
    unsafe {
        #[repr(C)]
        struct CQualCost {
            startup: f64,
            per_tuple: f64,
        }
        unsafe extern "C" {
            fn cost_qual_eval(
                cost: *mut CQualCost,
                quals: *mut sift_abi::PgList,
                root: *mut sift_abi::HostPlannerInfo,
            );
        }
        let hsel = if having.is_null() {
            1.0
        } else {
            c_try(|| crate::host::sift_agg_quals_sel(t.root, having.cast(), 0))?
        };
        let denom = if having.is_null() {
            1.0
        } else {
            hsel.max(1.0 / cells.max(1.0))
        };
        let adj = (groups / denom).min(cells.max(1.0));
        let mut j = CQualCost {
            startup: 0.0,
            per_tuple: 0.0,
        };
        let mut te = CQualCost {
            startup: 0.0,
            per_tuple: 0.0,
        };
        c_try(|| {
            cost_qual_eval(&raw mut j, join_quals.cast(), t.root);
            cost_qual_eval(&raw mut te, having.cast(), t.root);
        })?;
        let mut need = 0.0f64;
        let sc = c_try(|| sift_agg_group_spill_cost(t.spec.cast(), adj, cells, &raw mut need))?;
        Ok(super::plan_exports::sift_rs_two_fold_cost(
            super::plan_exports::SiftRsTwoFoldCostArgs {
                join_startup: j.startup,
                join_per_tuple: j.per_tuple,
                test_startup: te.startup,
                test_per_tuple: te.per_tuple,
                has_having: !having.is_null(),
                having_sel: hsel,
                cells,
                groups,
                spill_cost: sc,
            },
        ))
    }
}
pub(super) struct BuildPathArgs<'a0> {
    pub(super) t: &'a0 CTwoPlan,
    pub(super) output_rel: *mut c_void,
    pub(super) having: *mut c_void,
    pub(super) arms: *mut sift_abi::PgList,
    pub(super) spine: *mut c_void,
    pub(super) dims: *mut sift_abi::PgList,
    pub(super) arm_ids: *mut sift_abi::PgList,
    pub(super) stored_arms: *mut sift_abi::PgList,
    pub(super) startup: f64,
    pub(super) total: f64,
    pub(super) groups: f64,
    pub(super) single_id: c_int,
    pub(super) sorted: bool,
    pub(super) parallel_safe: bool,
}
pub(super) unsafe fn build_path(
    BuildPathArgs {
        t,
        output_rel,
        having,
        arms,
        spine,
        dims,
        arm_ids,
        stored_arms,
        startup,
        total,
        groups,
        single_id,
        sorted,
        parallel_safe,
    }: BuildPathArgs<'_>,
) -> Result<*mut c_void, SiftError> {
    unsafe {
        use crate::abi::pg_leaves::{node_fields, u64_p};
        use crate::abi::pg_sys::lappend;
        use crate::host::sift_agg_spec_pack;
        let labels = super::labels::sift_two_labels(t)?;
        let sort_l = if sorted { t.sort } else { ptr::null_mut() };
        let mi = c_try(|| makeInteger(single_id))?;
        let mut rest = c_try(|| {
            list_make5_impl(
                pg_layout().t_list,
                labels.cast(),
                sort_l.cast(),
                spine,
                mi.cast(),
                dims,
            )
        })?;
        rest = c_try(|| lappend(rest, arm_ids.cast()))?;
        rest = c_try(|| lappend(rest, stored_arms.cast()))?;
        let pk = if sorted {
            let ptl = u64_p::<c_void>(node_fields(21, t.root.cast())?[1]);
            c_try(|| make_pathkeys_for_sortclauses(t.root, t.sort_clauses, ptl.cast()))?
        } else {
            ptr::null_mut()
        };
        let packed = c_try(|| sift_agg_spec_pack(t.spec))?;
        let priv_l = c_try(|| {
            list_make5_impl(
                pg_layout().t_list,
                packed.cast(),
                t.scan_tlist.cast(),
                having,
                t.inputs.cast(),
                rest,
            )
        })?;
        let cp = c_try(|| {
            crate::host::sift_agg_make_path(
                output_rel.cast(),
                (&raw const sift_agg_two_path_methods).cast(),
                startup,
                total,
                groups,
                pk.cast(),
                priv_l,
                arms,
            )
        })?;
        path_safe_set(cp.cast(), parallel_safe);
        Ok(cp.cast())
    }
}
pub(super) unsafe fn group_expressions(
    root: *mut sift_abi::HostPlannerInfo,
    output_rel: *mut c_void,
    having: *mut c_void,
) -> Result<(*mut sift_abi::PgList, *mut c_void), SiftError> {
    unsafe {
        let group_exprs: *mut sift_abi::PgList;
        let aggregate_exprs: *mut c_void;
        use crate::abi::pg_leaves::{node_fields, u64_p};
        let exprs = u64_p::<c_void>(node_fields(18, output_rel.cast_const().cast())?[1]);
        group_exprs = c_try(|| sift_agg_group_exprs_of(root))?.cast();
        aggregate_exprs =
            c_try(|| crate::abi::pg_sys::list_concat_copy(exprs.cast(), having.cast()))?.cast();
        Ok((group_exprs, aggregate_exprs))
    }
}
pub(super) unsafe fn submit_path(
    output_rel: *mut c_void,
    best: *mut c_void,
    reason: *mut c_void,
    normal: f64,
    reason_code: u64,
) -> Result<(), SiftError> {
    unsafe {
        if !best.is_null() {
            let cost = path_total_get(best.cast());
            c_try(|| {
                sift_agg_arm_priced(ARM_NAME_TWO_LEVEL, cost, normal);
                sift_agg_force_price(best.cast());
                sift_add_path(output_rel, best);
            })?;
        } else if !reason.is_null() {
            c_try(|| {
                let code = reason_code as u32;
                if code == AGG_REFUSE_TWO_ARMS {
                    sift_agg_refuse(ARM_NAME_TWO_LEVEL, code as i32, reason.cast(), 0.0, -1.0);
                } else {
                    sift_agg_arm_refused_by(ARM_NAME_TWO_LEVEL, code, reason.cast());
                }
            })?;
        }
        Ok(())
    }
}
pub(super) fn hash_parallel_safe(opno: u32) -> Result<bool, SiftError> {
    unsafe {
        let fn_oid = c_try(|| get_opcode(opno))?;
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
        let fn_oid = c_try(|| get_opcode(opno))?;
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
