use crate::abi::misc::sift_enable_agg;
use crate::abi::pg_leaves::{list_len, list_nth_i32, list_nth_ptr};
use crate::abi::pg_sys::{cpu_operator_cost, cpu_tuple_cost};
use crate::abi::spec::CSiftAggSpec;
use crate::shared::externs as pg;
use crate::two::abi::{
    CTwoPlan, TWO_ARM_RAW, TWO_ARM_STORED, pg_bms_free, pg_bms_next_member, pg_lappend, pg_lappend_int, pg_list_concat,
    pg_list_copy, pg_list_free, two_pg_ptr_call,
};
pub use crate::two::compile::two_phvs;
use crate::two::compile::{arms_of, compile_aggs, compile_keys, compile_sets, refused};
use crate::two::disjoint::{two_arm_cost, two_arms_stream, two_disjoint_arms};
use crate::two::plan_bridges::CTwoSummaryMemo;
use crate::two::plan_exports::{
    sift_rs_two_accum_arm_costs, sift_rs_two_combine_arm_dim_costs, sift_rs_two_finalize_path_cost,
};
use crate::two::spine::{two_candidates, two_from, two_outer_parallel_safe, two_pack_dims};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::{HostPlannerInfo, HostRelOptInfo, PgList};
use sift_agg_two::plan_cost::{TwoArmCostEntry, TwoArmCostSummary, TwoDimCostEntry};
use sift_host::SiftError;
use sift_pg_base::abi::consts::{AGG_REFUSE_GROUP_MEMORY, AGG_REFUSE_NONE};
use sift_pg_base::sys::pg_layout;
fn spine_private(t: &CTwoPlan) -> Result<*mut c_void, SiftError> {
    unsafe {
        if t.ndims == 0 {
            return Ok(ptr::null_mut());
        }
        let mut dims: *mut PgList = ptr::null_mut();
        for dm in sift_pg_base::guard::opt_slice(t.dim, t.ndims.max(0) as usize) {
            let mut il: *mut PgList = ptr::null_mut();
            let mut m = -1;
            loop {
                m = pg_bms_next_member(dm.rels.as_ref(), m);
                if m < 0 {
                    break;
                }
                il = pg_lappend_int(il.as_mut(), m)?;
            }
            let mut dim_dimension = il.cast();

            crate::guard::call_host(|eb| {
                pg::sift_two_pg_dim(
                    i64::from(dm.kind),
                    &mut dim_dimension,
                    dm.cell_keys.cast(),
                    dm.spine_keys.cast(),
                    dm.ops.cast(),
                    dm.colls.cast(),
                    dm.null_safe.cast(),
                    dm.match_quals as usize as u64,
                    eb,
                )
            })?;
            dims = pg_lappend(dims.as_mut(), dim_dimension.cast())?;
        }
        let mut out = pg_lappend(None, dims.cast())?;
        out = pg_lappend(out.as_mut(), t.post_quals.cast())?;
        Ok(out.cast())
    }
}
fn build_two_path(
    t: &mut CTwoPlan,
    output_rel: &mut HostRelOptInfo,
    having: Option<&PgList>,
    groups: f64,
) -> Result<*mut c_void, SiftError> {
    unsafe {
        super::labels::sift_two_plan_sort(t)?;
        let sorted = t.sorted && !t.sort.is_null();
        let mut parallel_safe = two_outer_parallel_safe(t, output_rel, having)?;
        let mut memo = CTwoSummaryMemo { oid: [0; 32], share: [0.0; 32], read_cost: [0.0; 32], n: 0 };
        let mut arm_entries = Vec::with_capacity(t.narms.max(1) as usize);
        let mut stream_specs: Vec<&CSiftAggSpec> = Vec::new();
        let mut arms: *mut PgList = ptr::null_mut();
        let mut stored_arms: *mut PgList = ptr::null_mut();
        for i in 0..t.narms {
            let arm = &*t.arm.add(i as usize);
            let (group, ispec, read) =
                super::ops::inspect_path(arm.path.cast::<sift_abi::PgNode>().as_ref(), !arm.id.is_null())?;
            let mut arm_fold = 0.0f64;
            let mut sum_oid = 0u32;
            let mut sum_read = 0.0f64;
            let arm_cost = two_arm_cost(
                &*arm.path.cast(),
                read,
                group.cast::<sift_abi::PgNode>().as_ref(),
                ispec,
                &mut arm_fold,
                Some(&mut memo),
                Some(&mut sum_oid),
                Some(&mut sum_read),
            )?;
            let mut raw_arm_fold = arm_fold;
            let mut raw_arm_cost = arm_cost;
            if read == TWO_ARM_STORED {
                raw_arm_cost = two_arm_cost(
                    &*arm.path.cast(),
                    TWO_ARM_RAW,
                    group.cast::<sift_abi::PgNode>().as_ref(),
                    ispec,
                    &mut raw_arm_fold,
                    None,
                    None,
                    None,
                )?;
                stored_arms = pg_lappend_int(stored_arms.as_mut(), i)?;
            }
            let arm_parallel_safe = sift_pg_base::sys::pg_path_safe(arm.path.cast());
            let has_grouping = !group.is_null() && sift_pg_base::sys::pg_path_aware(group.cast());
            let rows_cost0 = sift_pg_base::sys::pg_path_rows(arm.path.cast());
            let rows_cost1 = sift_pg_base::sys::pg_relopt_rows(arm.rel.cast());
            arm_entries.push(TwoArmCostEntry {
                path_rows: rows_cost0,
                rel_rows: rows_cost1,
                arm_cost,
                arm_fold,
                raw_arm_cost,
                raw_arm_fold,
                sum_read,
                read,
                sum_oid,
            });
            if (read == TWO_ARM_RAW || read == TWO_ARM_STORED)
                && let Some(spec) = ispec
                && !has_grouping
                && stream_specs.len() < 32
            {
                stream_specs.push(spec);
            }
            parallel_safe &= arm_parallel_safe;
            arms = pg_lappend(arms.as_mut(), arm.path.cast())?;
        }
        let mut sum = TwoArmCostSummary::default();
        sift_rs_two_accum_arm_costs(&arm_entries[..t.narms.max(0) as usize], &mut sum);
        if t.narms > 1 && !stored_arms.is_null() {
            let worth_storing = super::stored_cost::sift_two_cohort_worth_stored(t, stored_arms.as_ref())?;
            if !worth_storing {
                pg_list_free(stored_arms.as_mut());
                stored_arms = ptr::null_mut();
            }
        }
        let mut dim_entries = Vec::with_capacity(t.ndims.max(0) as usize);
        for dm in sift_pg_base::guard::opt_slice(t.dim, t.ndims.max(0) as usize) {
            let mut dimension_parallel_safe = false;
            let mut costs_cost0 = 0.0;
            let mut costs_cost1 = 0.0;

            crate::guard::call_host(|_| {
                pg::sift_two_pg_costs(&mut dimension_parallel_safe, &mut costs_cost0, &mut costs_cost1, dm.path.cast())
            })?;
            dim_entries.push(TwoDimCostEntry {
                total_cost: costs_cost0,
                rows: costs_cost1,
                npairs: list_len(dm.cell_keys.cast::<PgList>().as_ref()),
                _pad: 0,
            });
            parallel_safe &= dimension_parallel_safe;
        }
        let (savings, dimension_cost, input_rows) = super::ops::dimension_cost(arms.as_ref(), &*t.input)?;
        let mut startup = 0.0f64;
        let mut cells = 0.0f64;
        let mut fold_cells = 0.0f64;
        let can_stream = two_arms_stream(&stream_specs, t.narms)?;

        sift_rs_two_combine_arm_dim_costs(
            &sum,
            !stored_arms.is_null(),
            can_stream,
            savings,
            dimension_cost,
            &dim_entries[..t.ndims.max(0) as usize],
            f64::from_bits(input_rows),
            cpu_tuple_cost,
            cpu_operator_cost,
            &mut startup,
            &mut cells,
            &mut fold_cells,
        );

        for d in 0..t.ndims {
            arms = pg_lappend(arms.as_mut(), ((*t.dim.add(d as usize)).path).cast())?;
        }
        let over_budget = super::ops::exceeds_budget(t, cells, groups)?;
        if over_budget {
            let _ = refused(
                t,
                AGG_REFUSE_GROUP_MEMORY,
                "the states of a generic aggregate for the groups pass the hash memory limit",
            )?;
            return Ok(ptr::null_mut());
        }
        let mut jquals = pg_list_copy(t.post_quals.as_ref())?;
        for d in 0..t.ndims {
            let mq = pg_list_copy((*t.dim.add(d as usize)).match_quals.as_ref())?;
            jquals = pg_list_concat(jquals.as_ref(), mq.as_ref())?;
        }
        let fold_extra = super::ops::fold_cost(t, jquals.as_ref(), having, fold_cells, groups)?;
        let mut total = 0.0f64;

        sift_rs_two_finalize_path_cost(
            startup,
            cells,
            fold_cells,
            fold_extra,
            (*t.spec).keys.count(),
            (*t.spec).calls.count(),
            sorted,
            groups,
            cpu_operator_cost,
            cpu_tuple_cost,
            &mut startup,
            &mut total,
            &mut (*t.spec).groups_est,
        );

        let mut arm_id_attnos = ptr::null_mut();
        let disjoint = two_disjoint_arms(t, &mut arm_id_attnos)?;
        let single_id = if t.narms == 1 { list_nth_i32(arm_id_attnos.cast::<PgList>().as_ref(), 0) } else { 0 };
        let mut disjoint_arms: *mut PgList = ptr::null_mut();
        let mut a = -1;
        loop {
            a = pg_bms_next_member(disjoint.as_ref(), a);
            if a < 0 {
                break;
            }
            disjoint_arms = pg_lappend_int(disjoint_arms.as_mut(), a)?;
        }

        pg_bms_free(disjoint.as_mut());
        let sp_priv = spine_private(t)?;
        let custom_path = super::ops::build_path(
            t,
            output_rel,
            having,
            arms.as_mut(),
            sp_priv.cast::<sift_abi::PgNode>().as_mut(),
            disjoint_arms.as_mut(),
            arm_id_attnos.as_mut(),
            stored_arms.as_mut(),
            startup,
            total,
            groups,
            single_id,
            sorted,
            parallel_safe,
        )?;
        Ok(custom_path)
    }
}
fn compile_two_path(
    t: &mut CTwoPlan,
    output_rel: &mut HostRelOptInfo,
    having: Option<&PgList>,
    groups: f64,
) -> Result<*mut c_void, SiftError> {
    unsafe {
        let mut spec: CSiftAggSpec = sift_pg_base::zero::FromZeros::new_zeroed();
        t.spec = &raw mut spec;
        let (group_exprs, aggregate_exprs) = super::ops::group_expressions(&mut *t.root, output_rel, having)?;
        t.group_exprs = group_exprs;
        if !compile_keys(t)? || !compile_sets(t)? || !compile_aggs(t, aggregate_exprs.cast::<PgList>().as_ref())? {
            return Ok(ptr::null_mut());
        }
        build_two_path(t, output_rel, having, groups)
    }
}
pub extern "C" fn sift_agg_two_upper_paths(
    root: Option<&mut HostPlannerInfo>,
    stage: c_int,
    input_rel: Option<&mut HostRelOptInfo>,
    output_rel: Option<&mut HostRelOptInfo>,
    extra: Option<&mut sift_abi::PgNode>,
) {
    if stage != pg_layout().upperrel_group_agg || !sift_enable_agg.load(core::sync::atomic::Ordering::Relaxed) {
        return;
    }
    let (Some(root), Some(input_rel), Some(output_rel)) = (root, input_rel, output_rel) else {
        return;
    };
    let (root, input_rel, output_rel) = (ptr::from_mut(root), ptr::from_mut(input_rel), ptr::from_mut(output_rel));
    let extra = extra.map_or(ptr::null_mut(), ptr::from_mut);
    crate::common::pg_run_void(|| unsafe {
        let mut eligible = false;
        let mut having = core::ptr::null_mut();
        crate::guard::call_host(|_| {
            pg::sift_two_pg_eligible(&mut eligible, root.cast(), input_rel.cast(), extra.cast(), &mut having)
        })?;
        if !eligible {
            return Ok(());
        }
        let cands = two_candidates(&mut *root, &mut *input_rel)?;
        if cands.is_null() {
            return Ok(());
        }
        let (normal, groups) = super::ops::cheapest_cost(&mut *root, &mut *output_rel)?;
        let mut best: *mut c_void = ptr::null_mut();
        let mut best_cost = f64::INFINITY;
        let mut why: *mut c_char = ptr::null_mut();
        let mut why_code = AGG_REFUSE_NONE;
        for cand in crate::abi::pg_leaves::list_iter_ptr::<u8>(cands.cast()) {
            let mut t = CTwoPlan { root, input: input_rel, ..CTwoPlan::default() };
            if !two_from(&mut t, &mut *cand.cast())? {
                continue;
            }
            if !arms_of(&mut t)? {
                if t.candidate && why.is_null() {
                    why = t.why;
                    why_code = t.why_code;
                }
                continue;
            }
            let cp = compile_two_path(&mut t, &mut *output_rel, having.cast::<PgList>().as_ref(), groups)?;
            if cp.is_null() {
                if why.is_null() {
                    why = t.why;
                    why_code = t.why_code;
                }
                continue;
            }
            let cost_cost0 = sift_pg_base::sys::pg_path_total(cp.cast());
            if best.is_null() || cost_cost0 < best_cost {
                best = cp;
                best_cost = cost_cost0;
            }
        }
        super::ops::submit_path(
            &mut *output_rel,
            best.cast::<sift_abi::PgNode>().as_mut(),
            sift_pg_base::guard::opt_cstr(why),
            normal,
            u64::from(why_code),
        )
    });
}
fn two_plan_path_inner(
    root: &mut HostPlannerInfo,
    best: &mut sift_pg_base::sys::pg::CustomPath,
    tlist: Option<&PgList>,
    custom_plans: Option<&PgList>,
) -> Result<*mut c_void, SiftError> {
    let tlist_p = tlist.map_or(ptr::null_mut(), |p| ptr::from_ref(p).cast_mut());
    let custom_plans_p = custom_plans.map_or(ptr::null_mut(), |p| ptr::from_ref(p).cast_mut());
    unsafe {
        let mut priv_l = core::ptr::null_mut();

        crate::guard::call_host(|eb| {
            pg::sift_two_pg_private(ptr::from_mut(root).cast(), ptr::from_mut(best).cast(), &mut priv_l, eb)
        })?;
        let rest = list_nth_ptr(priv_l.cast::<PgList>().as_ref(), 4);
        let dims0 = list_nth_ptr(rest.cast::<PgList>().as_ref(), 2);
        let mut inputs = list_nth_ptr(priv_l.cast::<PgList>().as_ref(), 3).cast::<PgList>();
        let ncp = list_len(custom_plans);
        let ndims = if dims0.is_null() {
            0
        } else {
            list_len((list_nth_ptr(dims0.cast::<PgList>().as_ref(), 0)).cast::<PgList>().as_ref())
        };
        let dims = two_pack_dims(dims0.cast::<PgList>().as_ref(), ncp - ndims, custom_plans, &mut inputs)?;
        let mut scan_custom_scan = ptr::from_mut(best).cast();

        crate::guard::call_host(|eb| {
            pg::sift_two_pg_scan(
                &mut scan_custom_scan,
                tlist_p.cast(),
                custom_plans_p.cast(),
                inputs.cast(),
                dims.cast(),
                rest.cast(),
                eb,
            )
        })?;
        let custom_scan = scan_custom_scan;
        Ok(custom_scan)
    }
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_tgv_two_plan_path(
    root: Option<&mut HostPlannerInfo>,
    _rel: Option<&mut sift_abi::HostRelOptInfo>,
    best: Option<&mut sift_pg_base::sys::pg::CustomPath>,
    tlist: Option<&mut PgList>,
    _clauses: Option<&mut PgList>,
    custom_plans: Option<&mut PgList>,
) -> *mut sift_pg_base::sys::pg::Plan {
    let (Some(root), Some(best)) = (root, best) else {
        return ptr::null_mut();
    };
    two_pg_ptr_call(|| two_plan_path_inner(root, best, tlist.as_deref(), custom_plans.as_deref()).map(|p| p.cast()))
        .cast()
}
