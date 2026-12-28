use crate::abi::misc::sift_enable_agg;
use crate::abi::pg_leaves::{list_len, list_nth_i32, list_nth_ptr};
use crate::abi::pg_sys::{cpu_operator_cost, cpu_tuple_cost};
use crate::abi::spec::CSiftAggSpec;
use crate::shared::externs as pg;
use crate::two::abi::{
    CTwoPlan, TWO_ARM_RAW, TWO_ARM_STORED, pg_bms_free, pg_bms_next_member, pg_lappend,
    pg_lappend_int, pg_list_concat, pg_list_copy, pg_list_free, two_pg_ptr_call,
};
pub use crate::two::compile::two_phvs;
use crate::two::compile::{arms_of, compile_aggs, compile_keys, compile_sets, refused};
use crate::two::disjoint::{
    TwoArmCostArgs, two_arm_cost, two_arm_read_inner, two_arms_stream, two_disjoint_arms,
};
use crate::two::plan_bridges::CTwoSummaryMemo;
use crate::two::plan_exports::{
    SiftRsTwoCombineArmDimCostsArgs, SiftRsTwoFinalizePathCostArgs, sift_rs_two_accum_arm_costs,
    sift_rs_two_combine_arm_dim_costs, sift_rs_two_finalize_path_cost,
};
use crate::two::spine::{two_candidates, two_from, two_outer_parallel_safe, two_pack_dims};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::{HostPlannerInfo, HostRelOptInfo, PgList, SiftErrBuf, SiftStatus};
use sift_agg_two::plan_cost::{TwoArmCostEntry, TwoArmCostSummary, TwoDimCostEntry};
use sift_pg_base::abi::consts::{AGG_REFUSE_GROUP_MEMORY, AGG_REFUSE_NONE};
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::sys::pg_layout;
unsafe fn spine_private(t: &CTwoPlan, eb: &mut SiftErrBuf) -> Result<*mut c_void, SiftStatus> {
    if t.ndims == 0 {
        return Ok(ptr::null_mut());
    }
    let mut dims: *mut PgList = ptr::null_mut();
    for dm in unsafe { sift_pg_base::guard::opt_slice(t.dim, t.ndims.max(0) as usize) } {
        let mut il: *mut PgList = ptr::null_mut();
        let mut m = -1;
        loop {
            m = unsafe { pg_bms_next_member(dm.rels, m) };
            if m < 0 {
                break;
            }
            il = unsafe { pg_lappend_int(il, m, eb) }?;
        }
        let mut dim_dimension = il.cast();
        unsafe {
            super::abi::check(pg::sift_two_pg_dim(
                i64::from(dm.kind),
                &mut dim_dimension,
                dm.cell_keys.cast(),
                dm.spine_keys.cast(),
                dm.ops.cast(),
                dm.colls.cast(),
                dm.null_safe.cast(),
                dm.match_quals as usize as u64,
                eb,
            ))
        }?;
        dims = unsafe { pg_lappend(dims, dim_dimension.cast(), eb) }?;
    }
    let mut out = unsafe { pg_lappend(ptr::null_mut(), dims.cast(), eb) }?;
    out = unsafe { pg_lappend(out, t.post_quals.cast(), eb) }?;
    Ok(out.cast())
}
unsafe fn build_two_path(
    t: &mut CTwoPlan,
    output_rel: *mut HostRelOptInfo,
    having: *mut c_void,
    groups: f64,
    eb: &mut SiftErrBuf,
) -> Result<*mut c_void, SiftStatus> {
    unsafe {
        { super::labels::sift_two_plan_sort(t).map_err(|e| crate::guard::write_error(eb, &e)) }?;
        let sorted = t.sorted && !t.sort.is_null();
        let mut parallel_safe = { two_outer_parallel_safe(t, output_rel.cast(), having, eb) }?;
        let mut memo = CTwoSummaryMemo {
            oid: [0; 32],
            share: [0.0; 32],
            read_cost: [0.0; 32],
            n: 0,
        };
        let mut arm_entries = Vec::with_capacity(t.narms.max(1) as usize);
        let mut stream_specs: Vec<*const CSiftAggSpec> = Vec::new();
        let mut arms: *mut PgList = ptr::null_mut();
        let mut stored_arms: *mut PgList = ptr::null_mut();
        for i in 0..t.narms {
            let arm = { &*t.arm.add(i as usize) };
            let mut group = ptr::null();
            let mut ispec = ptr::null_mut();
            let read = {
                two_arm_read_inner(
                    arm.path.cast(),
                    !arm.id.is_null(),
                    &mut group,
                    &mut ispec,
                    eb,
                )
            }?;
            let mut arm_fold = 0.0f64;
            let mut sum_oid = 0u32;
            let mut sum_read = 0.0f64;
            let arm_cost = {
                two_arm_cost(TwoArmCostArgs {
                    arm_path: arm.path.cast(),
                    read,
                    cp: group,
                    ispec,
                    fold_cells: &mut arm_fold,
                    memo: &mut memo,
                    summary_oid_out: Some(&mut sum_oid),
                    summary_read_out: Some(&mut sum_read),
                    eb,
                })
            }?;
            let mut raw_arm_fold = arm_fold;
            let mut raw_arm_cost = arm_cost;
            if read == TWO_ARM_STORED {
                raw_arm_cost = {
                    two_arm_cost(TwoArmCostArgs {
                        arm_path: arm.path.cast(),
                        read: TWO_ARM_RAW,
                        cp: group,
                        ispec,
                        fold_cells: &mut raw_arm_fold,
                        memo: ptr::null_mut(),
                        summary_oid_out: None,
                        summary_read_out: None,
                        eb,
                    })
                }?;
                stored_arms = { pg_lappend_int(stored_arms, i, eb) }?;
            }
            let mut arm_parallel_safe = false;
            let mut has_grouping = false;
            let mut rows_cost0 = 0.0;
            let mut rows_cost1 = 0.0;
            {
                super::abi::check(pg::sift_two_pg_rows(
                    &mut arm_parallel_safe,
                    &mut has_grouping,
                    &mut rows_cost0,
                    &mut rows_cost1,
                    arm.path.cast(),
                    arm.rel.cast(),
                    (group.cast_mut()).cast(),
                ))
            }?;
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
                && !ispec.is_null()
                && !has_grouping
                && stream_specs.len() < 32
            {
                stream_specs.push(ispec.cast_const());
            }
            parallel_safe &= arm_parallel_safe;
            arms = { pg_lappend(arms, arm.path.cast(), eb) }?;
        }
        let mut sum = TwoArmCostSummary::default();
        sift_rs_two_accum_arm_costs(&arm_entries[..t.narms.max(0) as usize], &mut sum);
        if t.narms > 1 && !stored_arms.is_null() {
            let worth_storing = {
                super::stored_cost::sift_two_cohort_worth_stored(t, stored_arms)
                    .map_err(|e| crate::guard::write_error(eb, &e))
            }?;
            if !worth_storing {
                {
                    pg_list_free(stored_arms)
                };
                stored_arms = ptr::null_mut();
            }
        }
        let mut dim_entries = Vec::with_capacity(t.ndims.max(0) as usize);
        for dm in { sift_pg_base::guard::opt_slice(t.dim, t.ndims.max(0) as usize) } {
            let mut dimension_parallel_safe = false;
            let mut costs_cost0 = 0.0;
            let mut costs_cost1 = 0.0;
            {
                super::abi::check(pg::sift_two_pg_costs(
                    &mut dimension_parallel_safe,
                    &mut costs_cost0,
                    &mut costs_cost1,
                    dm.path.cast(),
                ))
            }?;
            dim_entries.push(TwoDimCostEntry {
                total_cost: costs_cost0,
                rows: costs_cost1,
                npairs: list_len(dm.cell_keys.cast()),
                _pad: 0,
            });
            parallel_safe &= dimension_parallel_safe;
        }
        let (savings, dimension_cost, input_rows) = {
            super::ops::dimension_cost(arms, t.input.cast())
                .map_err(|e| crate::guard::write_error(eb, &e))
        }?;
        let mut startup = 0.0f64;
        let mut cells = 0.0f64;
        let mut fold_cells = 0.0f64;
        let can_stream = { two_arms_stream(&stream_specs, t.narms, eb) }?;
        {
            sift_rs_two_combine_arm_dim_costs(SiftRsTwoCombineArmDimCostsArgs {
                rs_sum: &sum,
                use_stored: !stored_arms.is_null(),
                arms_stream: can_stream,
                shared_savings: savings,
                dim_cache_cost: dimension_cost,
                dims: if dim_entries.is_empty() {
                    ptr::null()
                } else {
                    dim_entries.as_ptr()
                },
                ndims: t.ndims,
                input_rows: f64::from_bits(input_rows),
                cpu_tuple_cost: cpu_tuple_cost,
                cpu_operator_cost: cpu_operator_cost,
                startup_out: &mut startup,
                cells_out: &mut cells,
                fold_cells_out: &mut fold_cells,
            });
        }
        for d in 0..t.ndims {
            arms = { pg_lappend(arms, ((*t.dim.add(d as usize)).path).cast(), eb) }?;
        }
        let over_budget = {
            super::ops::exceeds_budget(t, cells, groups)
                .map_err(|e| crate::guard::write_error(eb, &e))
        }?;
        if over_budget {
            let _ = {
                refused(
                    t,
                    AGG_REFUSE_GROUP_MEMORY,
                    "the states of a generic aggregate for the groups pass the hash memory limit",
                    eb,
                )
            }?;
            return Ok(ptr::null_mut());
        }
        let mut jquals = { pg_list_copy(t.post_quals.cast(), eb) }?;
        for d in 0..t.ndims {
            let mq = { pg_list_copy((*t.dim.add(d as usize)).match_quals.cast(), eb) }?;
            jquals = { pg_list_concat(jquals.cast(), mq.cast(), eb) }?;
        }
        let fold_extra = {
            super::ops::fold_cost(t, jquals.cast(), having, fold_cells, groups)
                .map_err(|e| crate::guard::write_error(eb, &e))
        }?;
        let mut total = 0.0f64;
        {
            sift_rs_two_finalize_path_cost(SiftRsTwoFinalizePathCostArgs {
                startup_before_fold: startup,
                cells,
                fold_cells,
                fold_extra_cost: fold_extra,
                nkeys: (*t.spec).nkeys,
                naggs: (*t.spec).naggs,
                sorted,
                groups,
                cpu_operator_cost,
                cpu_tuple_cost,
                startup_out: &mut startup,
                total_out: &mut total,
                groups_est_out: &mut (*t.spec).groups_est,
            });
        }
        let mut arm_id_attnos = ptr::null_mut();
        let disjoint = { two_disjoint_arms(t, &mut arm_id_attnos, eb) }?;
        let single_id = if t.narms == 1 {
            list_nth_i32(arm_id_attnos, 0)
        } else {
            0
        };
        let mut disjoint_arms: *mut PgList = ptr::null_mut();
        let mut a = -1;
        loop {
            a = pg_bms_next_member(disjoint, a);
            if a < 0 {
                break;
            }
            disjoint_arms = { pg_lappend_int(disjoint_arms, a, eb) }?;
        }
        {
            pg_bms_free(disjoint)
        };
        let sp_priv = { spine_private(t, eb) }?;
        let custom_path = {
            super::ops::build_path(super::ops::BuildPathArgs {
                t,
                output_rel: output_rel.cast(),
                having,
                arms,
                spine: sp_priv,
                dims: disjoint_arms,
                arm_ids: arm_id_attnos,
                stored_arms,
                startup,
                total,
                groups,
                single_id,
                sorted,
                parallel_safe,
            })
            .map_err(|e| crate::guard::write_error(eb, &e))
        }?;
        Ok(custom_path)
    }
}
unsafe fn compile_two_path(
    t: &mut CTwoPlan,
    output_rel: *mut HostRelOptInfo,
    having: *mut c_void,
    groups: f64,
    eb: &mut SiftErrBuf,
) -> Result<*mut c_void, SiftStatus> {
    unsafe {
        let mut spec: CSiftAggSpec = { core::mem::zeroed() };
        t.spec = &raw mut spec;
        let (group_exprs, aggregate_exprs) = {
            super::ops::group_expressions(t.root.cast(), output_rel.cast(), having)
                .map_err(|e| crate::guard::write_error(eb, &e))
        }?;
        t.group_exprs = group_exprs;
        if !{ compile_keys(t, eb) }?
            || !{ compile_sets(t, eb) }?
            || !{ compile_aggs(t, aggregate_exprs.cast(), eb) }?
        {
            return Ok(ptr::null_mut());
        }
        build_two_path(t, output_rel, having, groups, eb)
    }
}
pub unsafe extern "C" fn sift_agg_two_upper_paths(
    root: *mut HostPlannerInfo,
    stage: c_int,
    input_rel: *mut HostRelOptInfo,
    output_rel: *mut HostRelOptInfo,
    extra: *mut c_void,
) {
    if stage != pg_layout().upperrel_group_agg
        || !sift_enable_agg.load(core::sync::atomic::Ordering::Relaxed)
    {
        return;
    }
    unsafe {
        pg_global::call(|eb| {
            let mut eligible = false;
            let mut having = core::ptr::null_mut();
            if let Err(st) = super::abi::check(pg::sift_two_pg_eligible(
                &mut eligible,
                root.cast(),
                input_rel.cast(),
                extra.cast(),
                &mut having,
            )) {
                return st;
            }
            if !eligible {
                return SiftStatus::Ok;
            }
            let cands =
                sift_pg_base::try_status!(value, two_candidates(root.cast(), input_rel.cast(), eb));
            if cands.is_null() {
                return SiftStatus::Ok;
            }
            let (normal_cost, group_count) =
                match super::ops::cheapest_cost(root, output_rel.cast())
                    .map_err(|e| crate::guard::write_error(eb, &e))
                {
                    Ok(v) => v,
                    Err(st) => return st,
                };
            let normal = normal_cost;
            let groups = group_count;
            let nc = list_len(cands.cast());
            let mut best: *mut c_void = ptr::null_mut();
            let mut best_cost = f64::INFINITY;
            let mut why: *mut c_char = ptr::null_mut();
            let mut why_code = AGG_REFUSE_NONE;
            for i in 0..nc {
                let cand = list_nth_ptr(cands.cast(), i);
                let mut t = CTwoPlan {
                    root,
                    input: input_rel,
                    ..CTwoPlan::default()
                };
                match two_from(&mut t, cand.cast(), eb) {
                    Ok(true) => {}
                    Ok(false) => continue,
                    Err(st) => return st,
                }
                match arms_of(&mut t, eb) {
                    Ok(true) => {}
                    Ok(false) => {
                        if t.candidate && why.is_null() {
                            why = t.why;
                            why_code = t.why_code;
                        }
                        continue;
                    }
                    Err(st) => return st,
                }
                let cp = sift_pg_base::try_status!(
                    value,
                    compile_two_path(&mut t, output_rel, having, groups, eb)
                );
                if cp.is_null() {
                    if why.is_null() {
                        why = t.why;
                        why_code = t.why_code;
                    }
                    continue;
                }
                let mut cost_cost0 = 0.0;
                if let Err(st) = super::abi::check(pg::sift_two_pg_cost(&mut cost_cost0, cp.cast()))
                {
                    return st;
                }
                if best.is_null() || cost_cost0 < best_cost {
                    best = cp;
                    best_cost = cost_cost0;
                }
            }
            match super::ops::submit_path(
                output_rel.cast(),
                best,
                why.cast(),
                normal,
                u64::from(why_code),
            )
            .map_err(|e| crate::guard::write_error(eb, &e))
            {
                Ok(()) => SiftStatus::Ok,
                Err(st) => st,
            }
        });
    }
}
unsafe fn two_plan_path_inner(
    root: *mut HostPlannerInfo,
    best: *mut c_void,
    tlist: *mut sift_abi::PgList,
    custom_plans: *mut PgList,
    eb: &mut SiftErrBuf,
) -> Result<*mut c_void, SiftStatus> {
    unsafe {
        let mut priv_l = core::ptr::null_mut();
        {
            super::abi::check(pg::sift_two_pg_private(
                root.cast(),
                best.cast(),
                &mut priv_l,
                eb,
            ))
        }?;
        let rest = list_nth_ptr(priv_l.cast(), 4);
        let dims0 = list_nth_ptr(rest.cast(), 2);
        let mut inputs = list_nth_ptr(priv_l.cast(), 3).cast::<PgList>();
        let ncp = list_len(custom_plans);
        let ndims = if dims0.is_null() {
            0
        } else {
            list_len(list_nth_ptr(dims0.cast(), 0).cast())
        };
        let dims = { two_pack_dims(dims0.cast(), ncp - ndims, custom_plans, &mut inputs, eb) }?;
        let mut scan_custom_scan = best.cast();
        {
            super::abi::check(pg::sift_two_pg_scan(
                &mut scan_custom_scan,
                tlist.cast(),
                custom_plans.cast(),
                inputs.cast(),
                dims.cast(),
                rest.cast(),
                eb,
            ))
        }?;
        let custom_scan = scan_custom_scan;
        Ok(custom_scan)
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tgv_two_plan_path(
    root: *mut HostPlannerInfo,
    _rel: *mut sift_abi::HostRelOptInfo,
    best: *mut sift_abi::handles::CustomPath,
    tlist: *mut sift_abi::PgList,
    _clauses: *mut sift_abi::PgList,
    custom_plans: *mut PgList,
) -> *mut sift_abi::handles::Plan {
    unsafe {
        two_pg_ptr_call(|eb| {
            two_plan_path_inner(root, best.cast(), tlist.cast(), custom_plans, &mut *eb)
                .map(|p| p.cast())
        })
        .cast()
    }
}
