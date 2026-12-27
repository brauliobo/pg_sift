//! Rust planner path construction for Sift Two-Level Aggregate
//! (replaces `src/host_pg/agg_exec_two_plan.c`, 869 LOC).

use crate::abi::misc::sift_enable_agg;
use crate::abi::pg_leaves::list_len;
use crate::abi::pg_leaves::list_nth_i32;
use crate::abi::pg_leaves::list_nth_ptr;
use crate::abi::pg_sys::cpu_operator_cost;
use crate::abi::pg_sys::cpu_tuple_cost;
use crate::shared::pg_host::TwoHostOp;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_pg_base::pg::frame::pg_rs_call;
use sift_pg_base::sys::pg_layout;

use sift_abi::{HostPlannerInfo, HostRelOptInfo, PgList, SiftErrBuf, SiftStatus};

use crate::abi::spec::CSiftAggSpec;
use crate::shared::pg_host::CTgvIo;
use crate::two::abi::{
    CTwoPlan, TWO_ARM_RAW, TWO_ARM_STORED, pg_bms_free, pg_bms_next_member, pg_lappend,
    pg_lappend_int, pg_list_concat, pg_list_copy, pg_list_free, two_call, two_pg_ptr_call,
};
use crate::two::compile::{arms_of, compile_aggs, compile_keys, compile_sets, refused};
use crate::two::disjoint::{two_arm_cost, two_arm_read_inner, two_arms_stream, two_disjoint_arms};
use crate::two::plan_bridges::CTwoSummaryMemo;
use crate::two::plan_exports::{
    sift_rs_two_accum_arm_costs, sift_rs_two_combine_arm_dim_costs, sift_rs_two_finalize_path_cost,
};
use crate::two::spine::{two_candidates, two_from, two_outer_parallel_safe, two_pack_dims};
use sift_agg_two::plan_cost::{TwoArmCostEntry, TwoArmCostSummary, TwoDimCostEntry};

pub use crate::two::compile::two_phvs;

use sift_pg_base::abi::consts::AGG_REFUSE_GROUP_MEMORY;
use sift_pg_base::abi::consts::AGG_REFUSE_NONE;

unsafe fn spine_private(t: &CTwoPlan, eb: *mut SiftErrBuf) -> Result<*mut c_void, SiftStatus> {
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
        let mut io = CTgvIo::default()
            .integers(&[29, i64::from(dm.kind)])
            .ptrs((
                il,
                dm.cell_keys,
                dm.spine_keys,
                dm.ops,
                dm.colls,
                dm.null_safe,
            ))
            .unsigned(&[dm.match_quals as usize as u64]);
        unsafe { two_call(TwoHostOp::Plan as u32, &mut io, eb) }?;
        dims = unsafe {
            let [dimension, ..] = io.p;
            pg_lappend(dims, dimension, eb)
        }?;
    }
    let mut out = unsafe { pg_lappend(ptr::null_mut(), dims.cast(), eb) }?;
    out = unsafe { pg_lappend(out, t.post_quals, eb) }?;
    Ok(out.cast())
}

unsafe fn build_two_path(
    t: &mut CTwoPlan,
    output_rel: *mut HostRelOptInfo,
    having: *mut c_void,
    groups: f64,
    eb: *mut SiftErrBuf,
) -> Result<*mut c_void, SiftStatus> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        super::labels::sift_two_plan_sort(t).map_err(|e| crate::guard::write_error(eb, &e))?;
        let sorted = t.sorted && !t.sort.is_null();
        let mut parallel_safe = two_outer_parallel_safe(t, output_rel.cast(), having, eb)?;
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
            let arm = &*t.arm.add(i as usize);
            let mut group = ptr::null();
            let mut ispec = ptr::null_mut();
            let read = two_arm_read_inner(arm.path, !arm.id.is_null(), &mut group, &mut ispec, eb)?;
            let mut arm_fold = 0.0f64;
            let mut sum_oid = 0u32;
            let mut sum_read = 0.0f64;
            let arm_cost = two_arm_cost(
                arm.path,
                read,
                group,
                ispec,
                &mut arm_fold,
                &mut memo,
                Some(&mut sum_oid),
                Some(&mut sum_read),
                eb,
            )?;
            let mut raw_arm_fold = arm_fold;
            let mut raw_arm_cost = arm_cost;
            if read == TWO_ARM_STORED {
                raw_arm_cost = two_arm_cost(
                    arm.path,
                    TWO_ARM_RAW,
                    group,
                    ispec,
                    &mut raw_arm_fold,
                    ptr::null_mut(),
                    None,
                    None,
                    eb,
                )?;
                stored_arms = pg_lappend_int(stored_arms, i, eb)?;
            }
            let mut pio =
                CTgvIo::default()
                    .integers(&[30])
                    .ptrs((arm.path, arm.rel, group.cast_mut()));
            two_call(TwoHostOp::Plan as u32, &mut pio, eb)?;
            arm_entries.push(TwoArmCostEntry {
                path_rows: pio.f[0],
                rel_rows: pio.f[1],
                arm_cost,
                arm_fold,
                raw_arm_cost,
                raw_arm_fold,
                sum_read,
                read,
                sum_oid,
            });
            let [arm_parallel_safe, has_grouping, ..] = pio.b;
            if (read == TWO_ARM_RAW || read == TWO_ARM_STORED)
                && !ispec.is_null()
                && !has_grouping
                && stream_specs.len() < 32
            {
                stream_specs.push(ispec.cast_const());
            }
            parallel_safe &= arm_parallel_safe;
            arms = pg_lappend(arms, arm.path, eb)?;
        }
        let mut sum = TwoArmCostSummary::default();
        sift_rs_two_accum_arm_costs(arm_entries.as_ptr(), t.narms, &mut sum);
        if t.narms > 1 && !stored_arms.is_null() {
            let worth_storing = super::stored_cost::sift_two_cohort_worth_stored(t, stored_arms)
                .map_err(|e| crate::guard::write_error(eb, &e))?;
            if !worth_storing {
                pg_list_free(stored_arms);
                stored_arms = ptr::null_mut();
            }
        }
        let mut dim_entries = Vec::with_capacity(t.ndims.max(0) as usize);
        for dm in sift_pg_base::guard::opt_slice(t.dim, t.ndims.max(0) as usize) {
            let mut dio = CTgvIo::default().integers(&[31]).ptrs((dm.path,));
            two_call(TwoHostOp::Plan as u32, &mut dio, eb)?;
            dim_entries.push(TwoDimCostEntry {
                total_cost: dio.f[0],
                rows: dio.f[1],
                npairs: list_len(dm.cell_keys.cast()),
                _pad: 0,
            });
            let [dimension_parallel_safe, ..] = dio.b;
            parallel_safe &= dimension_parallel_safe;
        }
        let (savings, dimension_cost, input_rows) =
            super::ops::dimension_cost(arms, t.input.cast())
                .map_err(|e| crate::guard::write_error(eb, &e))?;
        let mut startup = 0.0f64;
        let mut cells = 0.0f64;
        let mut fold_cells = 0.0f64;
        let can_stream = two_arms_stream(&stream_specs, t.narms, eb)?;

        sift_rs_two_combine_arm_dim_costs(
            &sum,
            !stored_arms.is_null(),
            can_stream,
            savings,
            dimension_cost,
            if dim_entries.is_empty() {
                ptr::null()
            } else {
                dim_entries.as_ptr()
            },
            t.ndims,
            f64::from_bits(input_rows),
            cpu_tuple_cost,
            cpu_operator_cost,
            &mut startup,
            &mut cells,
            &mut fold_cells,
        );

        for d in 0..t.ndims {
            arms = pg_lappend(arms, (*t.dim.add(d as usize)).path, eb)?;
        }
        let over_budget = super::ops::exceeds_budget(t, cells, groups)
            .map_err(|e| crate::guard::write_error(eb, &e))?;
        if over_budget {
            let _ = refused(
                t,
                AGG_REFUSE_GROUP_MEMORY,
                "the states of a generic aggregate for the groups pass the hash memory limit",
                eb,
            )?;
            return Ok(ptr::null_mut());
        }
        let mut jquals = pg_list_copy(t.post_quals.cast(), eb)?;
        for d in 0..t.ndims {
            let mq = pg_list_copy((*t.dim.add(d as usize)).match_quals.cast(), eb)?;
            jquals = pg_list_concat(jquals.cast(), mq.cast(), eb)?;
        }
        let fold_extra = super::ops::fold_cost(t, jquals.cast(), having, fold_cells, groups)
            .map_err(|e| crate::guard::write_error(eb, &e))?;
        let mut total = 0.0f64;

        sift_rs_two_finalize_path_cost(
            startup,
            cells,
            fold_cells,
            fold_extra,
            (*t.spec).nkeys,
            (*t.spec).naggs,
            sorted,
            groups,
            cpu_operator_cost,
            cpu_tuple_cost,
            &mut startup,
            &mut total,
            &mut (*t.spec).groups_est,
        );

        let mut arm_id_attnos = ptr::null_mut();
        let disjoint = two_disjoint_arms(t, &mut arm_id_attnos, eb)?;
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
            disjoint_arms = pg_lappend_int(disjoint_arms, a, eb)?;
        }
        pg_bms_free(disjoint);
        let sp_priv = spine_private(t, eb)?;
        let custom_path = super::ops::build_path(
            t,
            output_rel.cast(),
            having,
            arms,
            sp_priv,
            disjoint_arms,
            arm_id_attnos,
            stored_arms,
            startup,
            total,
            groups,
            single_id,
            sorted,
            parallel_safe,
        )
        .map_err(|e| crate::guard::write_error(eb, &e))?;
        Ok(custom_path)
    }
}

unsafe fn compile_two_path(
    t: &mut CTwoPlan,
    output_rel: *mut HostRelOptInfo,
    having: *mut c_void,
    groups: f64,
    eb: *mut SiftErrBuf,
) -> Result<*mut c_void, SiftStatus> {
    let mut spec: CSiftAggSpec = unsafe { core::mem::zeroed() };
    t.spec = &raw mut spec;
    let (group_exprs, aggregate_exprs) = unsafe {
        super::ops::group_expressions(t.root.cast(), output_rel.cast(), having)
            .map_err(|e| crate::guard::write_error(eb, &e))
    }?;
    t.group_exprs = group_exprs;
    if !unsafe { compile_keys(t, eb) }?
        || !unsafe { compile_sets(t, eb) }?
        || !unsafe { compile_aggs(t, aggregate_exprs.cast(), eb) }?
    {
        return Ok(ptr::null_mut());
    }
    unsafe { build_two_path(t, output_rel, having, groups, eb) }
}

/// Direct C-ABI export of `sift_agg_two_upper_paths` (`src/agg/two/ffi.h`).
///
/// # Safety
/// All PostgreSQL planner pointers must be valid.
#[unsafe(no_mangle)]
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
    // SAFETY: runs inside `pg_rs_call` with zero live `Drop` locals.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            let mut io = CTgvIo::default()
                .integers(&[32])
                .ptrs((root, input_rel, output_rel, extra));
            if let Err(st) = two_call(TwoHostOp::Plan as u32, &mut io, eb) {
                return st;
            }
            let [eligible, ..] = io.b;
            if !eligible {
                return SiftStatus::Ok;
            }
            let cands = match two_candidates(root.cast(), input_rel.cast(), eb) {
                Ok(c) => c,
                Err(st) => return st,
            };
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
            let [_, _, _, _, having_clause, ..] = io.p;
            let having = having_clause;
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
                match two_from(&mut t, cand, eb) {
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
                let cp = match compile_two_path(&mut t, output_rel, having, groups, eb) {
                    Ok(p) => p,
                    Err(st) => return st,
                };
                if cp.is_null() {
                    if why.is_null() {
                        why = t.why;
                        why_code = t.why_code;
                    }
                    continue;
                }
                let mut cio = CTgvIo::default().integers(&[9]).ptrs((cp,));
                if let Err(st) = two_call(TwoHostOp::Plan as u32, &mut cio, eb) {
                    return st;
                }
                if best.is_null() || cio.f[0] < best_cost {
                    best = cp;
                    best_cost = cio.f[0];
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
    tlist: *mut c_void,
    custom_plans: *mut PgList,
    eb: *mut SiftErrBuf,
) -> Result<*mut c_void, SiftStatus> {
    let mut io = CTgvIo::default().integers(&[34]).ptrs((root, best));
    unsafe { two_call(TwoHostOp::Plan as u32, &mut io, eb) }?;
    let [_, _, private_data, ..] = io.p;
    let priv_l = private_data;
    let rest = list_nth_ptr(priv_l.cast(), 4);
    let dims0 = list_nth_ptr(rest.cast(), 2);
    let mut inputs = list_nth_ptr(priv_l.cast(), 3).cast::<PgList>();
    let ncp = list_len(custom_plans);
    let ndims = if dims0.is_null() {
        0
    } else {
        list_len(list_nth_ptr(dims0.cast(), 0).cast())
    };
    let dims = unsafe { two_pack_dims(dims0, ncp - ndims, custom_plans, &mut inputs, eb) }?;
    let mut mk = CTgvIo::default().integers(&[35]); // build CustomScan node
    mk.p = [best, tlist, custom_plans.cast(), inputs.cast(), dims, rest];
    unsafe { two_call(TwoHostOp::Plan as u32, &mut mk, eb) }?;
    let [custom_scan, ..] = mk.p;
    Ok(custom_scan)
}

/// `PlanCustomPath` callback for `sift_agg_two_path_methods`.
///
/// # Safety
/// All PostgreSQL planner pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tgv_two_plan_path(
    root: *mut HostPlannerInfo,
    _rel: *mut c_void,
    best: *mut c_void,
    tlist: *mut c_void,
    _clauses: *mut c_void,
    custom_plans: *mut PgList,
) -> *mut c_void {
    unsafe { two_pg_ptr_call(|eb| two_plan_path_inner(root, best, tlist, custom_plans, eb)) }
}
