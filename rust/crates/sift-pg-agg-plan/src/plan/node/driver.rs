use crate::guard::{opt_slice, opt_slice_mut};
use crate::plan::consts::SAGG_OUT_KEY;
use crate::plan::fuse::cohort::cohort_owner;
use crate::plan::node::scan::{
    exec_begin_init, exec_begin_setup, exec_begin_star_and_tail, exec_bind_params, exec_check_fusable, exec_end_scan,
    exec_fused_apply_keep, exec_fused_arm_info, exec_fused_cohort_info, exec_fused_run_alone, exec_fused_scan_passes,
    exec_fused_try_arm, exec_fused_unnest, exec_pacer_begin, exec_pacer_end, exec_par_estimate, exec_register_arm,
    exec_rescan, exec_run_prep, exec_run_rows, exec_run_single, exec_run_topk,
};
use core::ffi::c_int;
use sift_abi::PgExecutorState;
use sift_abi::handles::{SiftAggFuseCohort, SiftAggRows, SiftAggState};
use sift_agg_vexpr::exec::{
    AggFusableOkArgs, agg_fusable_ok, arm_budget_share, exec_source_count, fusable_source_ok, partition_fused_arms,
    rank_star_arms,
};
use sift_host::SiftError;
use sift_pg_agg_abi::agg::{CSiftAggScanStats, CSiftAggSpec};
pub use sift_pg_agg_exec::scan::stats::CSiftAggParSummary;
use sift_pg_agg_exec::topn::rows::CSiftAggRows;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_sys::pg::ParallelContext;

#[inline]
fn spec_star_rank(spec: Option<&CSiftAggSpec>, has_star: bool) -> i32 {
    let Some(spec) = spec.filter(|_| has_star) else {
        return -1;
    };
    let Some(xr) = (unsafe { spec.ext.as_ref() }) else {
        return -1;
    };
    let ndims = (xr.ndims.max(0) as usize).min(xr.dim.len());
    xr.dim[..ndims].iter().map(|d| d.npay).sum()
}

pub fn exec_fusable_spec(
    spec: Option<&CSiftAggSpec>,
    is_par_worker: bool,
    nsources: c_int,
    fuse_arm_ok: bool,
    has_unnest_arms: bool,
    has_star: bool,
) -> bool {
    let Some(sp) = spec else {
        return false;
    };
    let has_ext = !sp.ext.is_null();
    let unnest = unsafe { sp.ext.as_ref() }.is_some_and(|ext| ext.unnest);
    let src_ok = fusable_source_ok(has_ext, unnest, sp.parts.count(), sp.is_table, has_unnest_arms, has_star);
    agg_fusable_ok(AggFusableOkArgs {
        is_par_worker,
        nsources,
        part_finish: sp.part_finish,
        tid_range: sp.tid_range,
        has_scope_weights: !sp.scope_weights.is_null(),
        fuse_arm_ok,
        fusable_src: src_ok,
        has_text_index: sp.text_indexoid != 0,
        rows: sp.rows,
        topk: sp.topk,
    })
}

pub unsafe fn exec_project_row_out(
    sp: &CSiftAggSpec,
    rows: sift_pg_base::pg::borrow::PgRef<'_, SiftAggRows>,
    totals: *const u64,
    totals_null: *const bool,
    values: *mut u64,
    isnull: *mut bool,
) {
    unsafe {
        let nout = sp.nout.max(0) as usize;
        let (outs, vals, nulls) = (opt_slice(sp.out, nout), opt_slice_mut(values, nout), opt_slice_mut(isnull, nout));
        for i in 0..nout {
            let o = outs[i];
            if o.from == SAGG_OUT_KEY {
                (vals[i], nulls[i]) = (*rows.as_ptr().cast::<CSiftAggRows>()).key(o.at);
            } else {
                let at = o.at.max(0) as usize;
                vals[i] = opt_slice(totals, sp.calls.len())[at];
                nulls[i] = opt_slice(totals_null, sp.calls.len())[at];
            }
        }
    }
}

pub fn exec_begin_run(st: &SiftAggState, estate: &PgExecutorState, eflags: c_int) -> Result<(), SiftError> {
    let sp = exec_begin_init(st, estate, eflags)?;
    let nsources = exec_source_count(sp.parts_none, sp.parts.count());
    let (used_fallback, has_paths) = exec_begin_setup(st, estate, eflags, nsources)?;
    if used_fallback {
        return Ok(());
    }
    if exec_begin_star_and_tail(st, estate, eflags, has_paths, false)? {
        let (ok, raise_mask) = exec_check_fusable(st)?;
        if ok {
            exec_register_arm(st, estate, eflags, raise_mask)?;
        }
    }
    exec_begin_star_and_tail(st, estate, eflags, false, true)?;
    Ok(())
}

pub fn exec_bind_params_run(st: &SiftAggState) -> Result<(), SiftError> {
    exec_bind_params(st)
}

fn run_fused_inner(st: &SiftAggState, cohort: &SiftAggFuseCohort, estate: &PgExecutorState) -> Result<(), SiftError> {
    let (narms_raw, total_budget, is_unnest) = exec_fused_cohort_info(st, cohort)?;
    let narms = narms_raw.max(0) as usize;
    let mut ranks = vec![-1i32; narms];
    let mut detached = vec![false; narms];
    for i in 0..narms {
        let (spec, is_detached, has_star) = exec_fused_arm_info(cohort, i as c_int)?;
        ranks[i] = spec_star_rank(spec, has_star);
        detached[i] = is_detached;
    }
    let order = rank_star_arms(&ranks);
    let mut kept_raw = vec![false; narms];
    let mut lead_kept = None;
    for &i in &order {
        if detached[i] {
            continue;
        }
        let (kept, next_lead) = exec_fused_try_arm(st, cohort, estate, lead_kept, i as c_int)?;
        lead_kept = next_lead;
        if kept {
            kept_raw[i] = true;
        }
    }
    let (final_kept, alone, _multi) = partition_fused_arms(&kept_raw, &detached);
    let alone = alone.into_iter().map(|i| cohort_owner(cohort, i as c_int)).collect::<Result<Vec<_>, _>>()?;
    let fused = exec_fused_apply_keep(st, cohort, &final_kept)?;
    for owner in alone {
        exec_fused_run_alone(owner, estate)?;
    }
    if !fused {
        return Ok(());
    }
    let (post_arms, _, _) = exec_fused_cohort_info(st, cohort)?;
    let share = arm_budget_share(total_budget, post_arms);
    if is_unnest {
        exec_fused_unnest(st, cohort, estate, total_budget, share)
    } else {
        exec_fused_scan_passes(st, cohort, estate, total_budget, share)
    }
}

pub fn exec_run_run(st: &SiftAggState, estate: &PgExecutorState) -> Result<(), SiftError> {
    let (sampled, t0) = exec_pacer_begin()?;
    let prep = exec_run_prep(st, estate)?;
    let scan_res = if prep.fallback {
        Ok(())
    } else if prep.rows {
        exec_run_rows(st, estate)
    } else {
        let r = match prep.lead {
            Some(cohort) => run_fused_inner(st, cohort, estate),
            None => exec_run_single(st, estate),
        };
        r.and_then(|()| exec_run_topk(st))
    };
    drop(prep._rcx);
    scan_res?;
    if sampled {
        exec_pacer_end(t0)?;
    }
    Ok(())
}

pub fn exec_end_run(st: &SiftAggState, stats: &CSiftAggScanStats, ran: bool) -> Result<(), SiftError> {
    exec_end_scan(st, stats, ran)
}

pub fn exec_rescan_run(st: &SiftAggState) -> Result<(), SiftError> {
    exec_rescan(st)
}

pub fn exec_par_estimate_run(
    st: &SiftAggState,
    estate: Option<&PgExecutorState>,
    pcxt: PgRef<'_, ParallelContext>,
) -> Result<usize, SiftError> {
    exec_par_estimate(st, estate, pcxt)
}
