use super::*;
use crate::plan::consts::SAGG_OUT_KEY;
use crate::plan::group::driver::lifecycle::{group_finish_run, group_next_run};
use crate::plan::join::batch_pipe::CSiftPipeBatch;
use core::cell::Cell;
use core::ptr;
use sift_abi::handles::{
    AggGenAgg, SiftAggBudget, SiftAggFuseCohort, SiftAggGroup, SiftAggRows, SiftAggStarRun, SiftAggState,
    SiftAggTopKRun,
};
use sift_abi::{HostMemCtx, HostSlot, PgExecutorState};
use sift_pg_agg_abi::CSiftAggScanArm;
use sift_pg_agg_abi::agg::{CSiftAggScanStats, CSiftAggSpec};
use sift_pg_agg_abi::group::CSiftAggGroup;
use sift_pg_base::guard::{call_host, opt_slice};
use sift_pg_base::host_result;
use sift_pg_base::pg::borrow::{PgRef, PgSet};
use sift_pg_base::pg::{McxtOps, McxtRef};
use sift_pg_sys::pg::{ParallelContext, Plan, PlanState};

fn need<'a, T>(v: Option<&'a T>, what: &str) -> Result<&'a T, SiftError> {
    v.ok_or_else(|| SiftError::invariant(format!("missing {what}")))
}

request!(
    State {
        outside_probe: bool,
        state: Ptr,
        plan: Ptr,
        estate: Ptr,
        slot: Ptr,
        context: Ptr,
        children: Ptr,
        arg6: Ptr
    } | a,
    _err | sift_ca_state(
        &mut a.outside_probe,
        (&raw mut a.state).cast(),
        (&raw mut a.plan).cast(),
        (&raw mut a.estate).cast(),
        (&raw mut a.slot).cast(),
        (&raw mut a.context).cast(),
        (&raw mut a.children).cast(),
        (&raw mut a.arg6).cast()
    )
);

#[derive(Debug)]
pub enum RetainOp<'a> {
    Cohort(&'a SiftAggState, &'a SiftAggFuseCohort, PgSet<'a>),
    PathAvgs(&'a SiftAggState, &'a PgExecutorState),
}

#[derive(Debug)]
pub enum NodeOp<'a> {
    RescanFallback(&'a SiftAggState),
    End(PgRef<'a, PlanState>),
    Next(PgRef<'a, PlanState>),
    AppendSlot(&'a mut CSiftPipeBatch, &'a HostSlot),
}

#[derive(Clone, Copy, Debug)]
pub struct Execution<'a> {
    pub ran: bool,
    pub deferred: bool,
    pub detached: bool,
    pub parallel_aware: bool,
    pub owned: bool,
    pub spec: Option<PgRef<'a, CSiftAggSpec>>,
    pub has_fallback: bool,
    pub parallel: bool,
    pub budget: Option<PgRef<'a, SiftAggBudget>>,
    pub star: Option<&'a SiftAggStarRun>,
    pub has_sweep: bool,
    pub pg_fallback: Option<PgRef<'a, PlanState>>,
    pub sources: i32,
    pub flags: i32,
    pub path_avgs: i32,
}

#[derive(Clone, Copy, Debug)]
pub struct Outputs<'a> {
    pub parallel: bool,
    pub topk: Option<PgRef<'a, SiftAggTopKRun>>,
    pub rows: Option<PgRef<'a, SiftAggRows>>,
    pub ordered: bool,
    pub batched: bool,
    pub group: Option<PgRef<'a, SiftAggGroup>>,
    pub sources: i32,
}

#[derive(Clone, Copy, Debug)]
pub struct AggKeyInfo<'a> {
    pub spec: Option<PgRef<'a, CSiftAggSpec>>,
    pub context: Option<McxtRef<'a>>,
    pub query_context: McxtRef<'a>,
    pub sources: i32,
}

#[derive(Clone, Copy, Debug)]
pub struct Skipped<'a> {
    pub fetch: bool,
    pub group: Option<PgRef<'a, CSiftAggGroup>>,
    pub spec: Option<PgRef<'a, CSiftAggSpec>>,
    pub context: Option<McxtRef<'a>>,
    pub skipped: u64,
}

struct Values {
    values: *mut u64,
    nulls: *mut bool,
    group: *mut SiftAggGroup,
    totals: *const u64,
    totals_null: *const bool,
}

pub fn init_scan<'a>(
    st: &'a SiftAggState,
    estate: &PgExecutorState,
    eflags: i32,
    v0: u64,
    v1: u64,
    v2: u64,
) -> Result<PgRef<'a, CSiftAggSpec>, SiftError> {
    let (mut spec, mut tmp) = (None, None);
    call_host(|err| sift_ca_init(st, estate, &mut spec, &mut tmp, eflags, v0, v1, v2, err))?;
    super::super::scan::req_spec(spec)
}

pub fn open_source(is_tbl: bool, st: &SiftAggState, idx: i32, oid: u32) -> Result<(), SiftError> {
    call_host(|err| sift_ca_source(is_tbl, st, idx, oid, err))
}

pub fn init_child<'a>(
    flag0: bool,
    estate: &PgExecutorState,
    plan: PgRef<'a, Plan>,
    eflags: i32,
) -> Result<PgRef<'a, PlanState>, SiftError> {
    let mut ps = None;
    call_host(|err| sift_ca_child(flag0, estate, plan, &mut ps, eflags, err))?;
    ps.ok_or_else(|| SiftError::invariant("missing child plan state"))
}

pub fn runtime(
    f0: bool,
    f1: bool,
    f3: bool,
    st: &SiftAggState,
    estate: Option<&PgExecutorState>,
    idx: i32,
) -> Result<bool, SiftError> {
    let ep = if f0 { need(estate, "executor state")?.as_ptr() } else { ptr::null_mut() };
    let mut f2 = false;
    unsafe { host_result!(sift_ca_runtime(f0, f1, &mut f2, f3, st.as_ptr(), ep, idx))? };
    Ok(f2)
}

pub fn scan_rows(
    st: &SiftAggState,
    estate: &PgExecutorState,
    star: Option<&SiftAggStarRun>,
    idx: i32,
) -> Result<(), SiftError> {
    call_host(|err| sift_ca_scan_rows(st, estate, star, idx, err))
}

pub fn scan_arms(
    st: &SiftAggState,
    estate: &PgExecutorState,
    cohort: &SiftAggFuseCohort,
    arms: &mut [CSiftAggScanArm],
    idx: i32,
) -> Result<(), SiftError> {
    call_host(|err| sift_ca_scan_arms(st, estate, cohort, arms.as_mut_ptr(), idx, err))
}

pub fn fetch_source(close: bool, st: &SiftAggState, idx: i32) -> Result<(), SiftError> {
    call_host(|err| sift_ca_fetch(close, st, idx, err))
}

pub fn close_source(st: &SiftAggState, idx: i32) -> Result<(), SiftError> {
    call_host(|err| sift_ca_close(st, idx, err))
}

pub fn unnest_arms(
    st: &SiftAggState,
    estate: &PgExecutorState,
    cohort: &SiftAggFuseCohort,
    arms: &mut [CSiftAggScanArm],
    alone: &mut [bool],
    idx: i32,
) -> Result<(), SiftError> {
    if arms.len() != alone.len() {
        return Err(SiftError::invariant("mismatched unnest arm buffers"));
    }
    call_host(|err| sift_ca_unnest(st, estate, cohort, arms.as_mut_ptr(), alone.as_mut_ptr(), idx, err))
}

pub fn exact_paths(st: &SiftAggState, paths: PgSet<'_>, idx: i32) -> Result<bool, SiftError> {
    let mut ok = false;
    unsafe { host_result!(sift_ca_exact(&mut ok, st.as_ptr(), paths.as_ptr().cast(), idx))? };
    Ok(ok)
}

pub fn enter_source(fallback: bool, st: &SiftAggState, estate: Option<&PgExecutorState>) -> Result<(), SiftError> {
    let ep = if fallback { None } else { Some(need(estate, "executor state")?) };
    call_host(|err| sift_ca_enter(fallback, st, ep, err))
}

pub fn route_scan(
    reset: bool,
    st: &SiftAggState,
    estate: Option<&PgExecutorState>,
    flags: i32,
) -> Result<(), SiftError> {
    let ep = if reset { None } else { Some(need(estate, "executor state")?) };
    call_host(|err| sift_ca_route(reset, st, ep, flags, err))
}

pub fn star_init(
    empty_first: bool,
    st: &SiftAggState,
    estate: &PgExecutorState,
    children: &mut [Option<PgRef<'_, PlanState>>],
) -> Result<(), SiftError> {
    call_host(|err| sift_ca_star(empty_first, st, estate, children.as_mut_ptr(), err))
}

pub fn batch_init(par: bool, st: &SiftAggState, estate: &PgExecutorState) -> Result<(), SiftError> {
    call_host(|err| sift_ca_batch(par, st, estate, err))
}

pub fn allowed(state: &SiftAggState) -> Result<(bool, u32), SiftError> {
    let (mut valid, mut mask) = (false, 0u32);
    call_host(|err| sift_ca_allowed(&mut valid, state, &mut mask, err))?;
    Ok((valid, mask))
}

pub fn describe_scan(st: &SiftAggState, estate: &PgExecutorState) -> Result<(), SiftError> {
    call_host(|err| sift_ca_describe(st, estate, err))
}

pub fn retain(op: RetainOp<'_>) -> Result<bool, SiftError> {
    let (flag1, st, arg1, keep) = match op {
        RetainOp::Cohort(st, cohort, keep) => (true, st, cohort.as_ptr(), keep.as_ptr().cast()),
        RetainOp::PathAvgs(st, estate) => (false, st, estate.as_ptr().cast(), ptr::null_mut()),
    };
    let mut valid = false;
    call_host(|err| sift_ca_retain(&mut valid, flag1, st, arg1, keep, err))?;
    Ok(valid)
}

pub fn fuse_lead<'a>(
    state: &'a SiftAggState,
    estate: &PgExecutorState,
) -> Result<Option<&'a SiftAggFuseCohort>, SiftError> {
    let mut lead = None;
    call_host(|err| sift_ca_lead(state, estate, &mut lead, err))?;
    Ok(lead)
}

pub fn bounds(state: &SiftAggState) -> Result<(i64, u32), SiftError> {
    let (mut offset, mut count) = (0i64, 0u32);
    call_host(|err| sift_ca_bounds(&mut offset, state, &mut count, err))?;
    Ok((offset, count))
}

pub fn rows_op(f0: bool, f1: bool, st: &SiftAggState) -> Result<(), SiftError> {
    call_host(|err| sift_ca_rows(f0, f1, st, err))
}

pub fn row_batch(st: &SiftAggState, estate: &PgExecutorState) -> Result<(), SiftError> {
    call_host(|err| sift_ca_row_batch(st, estate, err))
}

pub fn star_open(st: &SiftAggState, pass: u32) -> Result<i32, SiftError> {
    let mut idx = 0i32;
    call_host(|err| sift_ca_star_open(st, &mut idx, pass, err))?;
    Ok(idx)
}

pub fn bind_star(one_pass: bool, st: &SiftAggState, estate: Option<&PgExecutorState>) -> Result<(), SiftError> {
    let ep = if one_pass { Some(need(estate, "executor state")?) } else { None };
    call_host(|err| sift_ca_bind_star(one_pass, st, ep, err))
}

pub fn finish_scan(flag0: bool, st: &SiftAggState, estate: Option<&PgExecutorState>) -> Result<(), SiftError> {
    let ep = if flag0 { None } else { Some(need(estate, "executor state")?) };
    call_host(|err| sift_ca_finish(flag0, st, ep, err))
}

pub fn topk_op(f0: bool, st: &SiftAggState, estate: Option<&PgExecutorState>) -> Result<(), SiftError> {
    let ep = if f0 { None } else { Some(need(estate, "executor state")?) };
    call_host(|err| sift_ca_topk(f0, st, ep, err))
}

pub fn estimate(state: &SiftAggState, context: PgRef<'_, ParallelContext>) -> Result<u64, SiftError> {
    let mut bytes = 0u64;
    call_host(|err| sift_ca_estimate(state, context, &mut bytes, err))?;
    Ok(bytes)
}

pub fn next_row_op(f1: bool, f2: bool, state: &SiftAggState, slot: Option<&HostSlot>) -> Result<bool, SiftError> {
    let sp = if f2 { None } else { Some(need(slot, "scan slot")?) };
    let mut found = false;
    call_host(|err| sift_ca_next(&mut found, f1, f2, state, sp, err))?;
    Ok(found)
}

pub fn order_op(f1: bool, f2: bool, state: &SiftAggState, slot: &HostSlot) -> Result<bool, SiftError> {
    let mut found = false;
    call_host(|err| sift_ca_order(&mut found, f1, f2, state, slot, err))?;
    Ok(found)
}

pub fn fallback_slot(state: &SiftAggState) -> Result<Option<PgRef<'_, HostSlot>>, SiftError> {
    let (mut slot, mut a3) = (None, None);
    call_host(|err| sift_ca_fallback(state, &mut slot, &mut a3, err))?;
    Ok(slot)
}

pub fn node_op<'a>(op: NodeOp<'a>) -> Result<Option<PgRef<'a, HostSlot>>, SiftError> {
    let (f0, f1, f2, a0, a1, mut a2) = match op {
        NodeOp::RescanFallback(st) => (true, false, false, Some(st), ptr::null_mut(), None),
        NodeOp::End(ps) => (false, true, false, None, ps.as_ptr(), None),
        NodeOp::Next(ps) => (false, false, true, None, ps.as_ptr(), None),
        NodeOp::AppendSlot(batch, slot) => (false, false, false, None, ptr::from_mut(batch).cast(), Some(slot)),
    };
    call_host(|err| sift_ca_rescan_node(f0, f1, f2, a0, a1, &mut a2, err))?;
    Ok(a2.and_then(|s| unsafe { PgRef::from_raw(s.as_ptr()) }))
}

pub fn end_scan(f0: bool, f1: bool, st: &SiftAggState) -> Result<(), SiftError> {
    call_host(|err| sift_ca_end(f0, f1, st, err))
}

pub fn fuse_params(st: &SiftAggState, estate: &PgExecutorState) -> Result<bool, SiftError> {
    let mut ok = false;
    call_host(|err| sift_ca_fuse_params(&mut ok, st, estate, err))?;
    Ok(ok)
}

pub fn explain_info<'a>(
    mut idx0: i32,
    st: &'a SiftAggState,
) -> Result<(bool, bool, bool, bool, Option<&'a CSiftAggSpec>, i32), SiftError> {
    let (mut f0, mut f1, mut f2, mut f3, mut st_p, mut spec, mut idx1) = (false, false, false, false, st, None, 0i32);
    call_host(|_| {
        sift_ca_explain_info(&mut f0, &mut f1, &mut f2, &mut f3, &mut st_p, &mut spec, &mut idx0, &mut idx1)
    })?;
    Ok((f0, f1, f2, f3, spec, idx1))
}

pub fn explain_only(
    f0: bool,
    st: &SiftAggState,
    estate: &PgExecutorState,
    eflags: i32,
    v0: u64,
    v1: u64,
    oid1: u32,
) -> Result<(), SiftError> {
    call_host(|_| sift_ca_explain_only(f0, st, estate, eflags, v0, v1, oid1))
}

pub fn clear_state(st: &SiftAggState) -> Result<(), SiftError> {
    call_host(|_| sift_ca_clear(st))
}

pub fn execution(st: &SiftAggState) -> Result<Execution<'_>, SiftError> {
    let (mut ran, mut deferred, mut detached, mut parallel_aware, mut owned) = (false, false, false, false, false);
    let (mut state, mut spec, mut fallback, mut parallel, mut budget, mut star, mut sweep, mut pg_fallback) =
        (st, None, None, None, None, None, None, None);
    let (mut sources, mut flags, mut path_avgs) = (0, 0, 0);
    call_host(|_| {
        sift_ca_execution(
            &mut ran,
            &mut deferred,
            &mut detached,
            &mut parallel_aware,
            &mut owned,
            &mut state,
            &mut spec,
            &mut fallback,
            &mut parallel,
            &mut budget,
            &mut star,
            &mut sweep,
            &mut pg_fallback,
            &mut sources,
            &mut flags,
            &mut path_avgs,
        )
    })?;
    Ok(Execution {
        ran,
        deferred,
        detached,
        parallel_aware,
        owned,
        spec,
        has_fallback: fallback.is_some(),
        parallel: parallel.is_some(),
        budget,
        star,
        has_sweep: sweep.is_some(),
        pg_fallback,
        sources,
        flags,
        path_avgs,
    })
}

pub fn outputs(st: &SiftAggState) -> Result<Outputs<'_>, SiftError> {
    let (mut state, mut index, mut sources) = (st, 1, 0);
    let (mut parallel, mut topk, mut rows, mut order, mut batch, mut group) = (None, None, None, None, None, None);
    call_host(|_| {
        sift_ca_outputs(
            &mut state,
            &mut parallel,
            &mut topk,
            &mut rows,
            &mut order,
            &mut batch,
            &mut group,
            &mut index,
            &mut sources,
        )
    })?;
    Ok(Outputs {
        parallel: parallel.is_some(),
        topk,
        rows,
        ordered: order.is_some(),
        batched: batch.is_some(),
        group,
        sources,
    })
}

pub fn release_contexts(state: &SiftAggState) -> Result<[Option<PgRef<'_, HostMemCtx>>; 2], SiftError> {
    let (mut group, mut run) = (None, None);
    call_host(|_| sift_ca_release(state, &mut group, &mut run))?;
    Ok([group, run])
}

pub fn keys(st: &SiftAggState) -> Result<AggKeyInfo<'_>, SiftError> {
    let (mut state, mut spec, mut context, mut query_context, mut index0, mut sources) = (st, None, None, None, 3, 0);
    call_host(|_| sift_ca_keys(&mut state, &mut spec, &mut context, &mut query_context, &mut index0, &mut sources))?;
    Ok(AggKeyInfo { spec, context, query_context: need(query_context, "query memory context")?, sources })
}

pub fn source_info(state: &SiftAggState, mut idx: i32) -> Result<(Option<PgRef<'_, CSiftAggSpec>>, i32), SiftError> {
    let (mut st_p, mut spec, mut i0, mut count, in_idx) = (state, None, 4i32, 0i32, idx);
    call_host(|_| sift_ca_source_info(&mut st_p, &mut spec, &mut i0, &mut idx, &mut count, in_idx))?;
    Ok((spec, count))
}

pub fn set_keys_ctx(st: &SiftAggState, cx: Option<McxtRef<'_>>) -> Result<(), SiftError> {
    call_host(|_| sift_ca_set_keys(st, cx))
}

pub fn alloc_sources(st: &SiftAggState, n: i32) -> Result<&CSiftAggSpec, SiftError> {
    let mut spec = None;
    call_host(|err| sift_ca_sources(st, &mut spec, n, err))?;
    need(spec, "aggregate spec")
}

pub fn mark_entered(st: &SiftAggState) -> Result<(), SiftError> {
    call_host(|_| sift_ca_entered(st))
}

pub fn scan_route(enabled: bool, st: &SiftAggState) -> Result<bool, SiftError> {
    let mut deferred = false;
    call_host(|_| sift_ca_scan_route(enabled, &mut deferred, st))?;
    Ok(deferred)
}

pub fn set_avgs(st: &SiftAggState, avgs: i32) -> Result<(), SiftError> {
    call_host(|_| sift_ca_avgs(st, avgs))
}

pub fn mark_ran<'a>(st: &'a SiftAggState, rcx: McxtRef<'a>, gcx: McxtRef<'a>) -> Result<(), SiftError> {
    call_host(|_| sift_ca_ran(st, rcx, gcx))
}

pub fn keep_ctx(st: &SiftAggState, estate: &PgExecutorState, idx: i32) -> Result<bool, SiftError> {
    let mut keep = false;
    call_host(|_| sift_ca_keep_ctx(&mut keep, st, estate, idx))?;
    Ok(keep)
}

pub fn skipped(st: &SiftAggState) -> Result<Skipped<'_>, SiftError> {
    let (mut fetch, mut state, mut group, mut spec, mut context, mut skipped) = (false, st, None, None, None, 0u64);
    call_host(|_| sift_ca_skipped(&mut fetch, &mut state, &mut group, &mut spec, &mut context, &mut skipped))?;
    Ok(Skipped { fetch, group, spec, context, skipped })
}

pub fn finish_skip(st: &SiftAggState, skip: i64) -> Result<bool, SiftError> {
    let rf = skipped(st)?;
    unsafe {
        crate::plan::node::direct::rows_finish_skip(PgRef::from_raw(st.as_ptr().cast()), skip - rf.skipped as i64)?;
        if let Some(group) = rf.group {
            let gcx = need(rf.context, "group memory context")?;
            let naggs = (&*super::super::scan::req_spec(rf.spec)?.as_ptr()).calls.len();
            let totals = gcx.alloc_zeroed_slice::<u64>(naggs)?;
            let tnull = gcx.alloc_zeroed_slice::<bool>(naggs)?;
            group_finish_run(&mut *group.as_ptr())?;
            if !group_next_run(&mut *group.as_ptr(), totals, tnull)? {
                return Err(SiftError::invariant("the aggregates of the whole set of a row Top-N have no row"));
            }
            call_host(|_| sift_ca_totals(st.as_ptr(), totals.as_mut_ptr(), tnull.as_mut_ptr()))?;
        }
        Ok(rf.fetch)
    }
}

fn values(st: &SiftAggState, slot: &HostSlot) -> Result<Values, SiftError> {
    let (mut state, mut slot_p) = (st.as_ptr(), slot.as_ptr().cast());
    let (mut values, mut nulls, mut group, mut totals, mut totals_null) =
        (ptr::null_mut(), ptr::null_mut(), ptr::null_mut(), ptr::null_mut(), ptr::null_mut());
    call_host(|_| unsafe {
        sift_ca_values(
            &mut state,
            &mut slot_p,
            &mut values,
            &mut nulls,
            &mut group,
            &mut totals,
            &mut totals_null,
            slot.as_ptr(),
        )
    })?;
    Ok(Values { values, nulls, group, totals, totals_null })
}

pub fn next_group_row(st: &SiftAggState, slot: &HostSlot) -> Result<bool, SiftError> {
    loop {
        let row = values(st, slot)?;
        if unsafe {
            let group = &mut *row.group.cast::<sift_pg_agg_abi::group::CSiftAggGroup>();
            let spec = &*group.spec;
            let n = spec.keys.len() + spec.calls.len();
            group_next_run(
                group,
                crate::guard::opt_slice_mut(row.values.cast(), n),
                crate::guard::opt_slice_mut(row.nulls, n),
            )?
        } {
            return Ok(true);
        }
        if !next_row_op(false, true, st, None)? {
            return Ok(false);
        }
    }
}

pub fn project_row(
    st: &SiftAggState,
    slot: &HostSlot,
    spec: PgRef<'_, CSiftAggSpec>,
    rows: PgRef<'_, SiftAggRows>,
) -> Result<(), SiftError> {
    use sift_pg_agg_exec::topn::rows::CSiftAggRows;
    use sift_pg_base::pg::executor::Slot;
    let row = values(st, slot)?;
    unsafe {
        let sp = &*spec.as_ptr();
        let outs = opt_slice(sp.out, sp.nout.max(0) as usize);
        let count = slot.column_count();
        let vals = opt_slice(row.values.cast::<Cell<u64>>(), count);
        let nulls = opt_slice(row.nulls.cast::<Cell<bool>>(), count);
        for (i, o) in outs.iter().enumerate() {
            if o.from == SAGG_OUT_KEY {
                let (value, is_null) = (*rows.as_ptr().cast::<CSiftAggRows>()).key(o.at);
                vals[i].set(value);
                nulls[i].set(is_null);
            } else {
                let at = o.at.max(0) as usize;
                vals[i].set(opt_slice(row.totals, sp.calls.len())[at]);
                nulls[i].set(opt_slice(row.totals_null, sp.calls.len())[at]);
            }
        }
    }
    Ok(())
}

pub fn mark_deferred(st: &SiftAggState) -> Result<(), SiftError> {
    call_host(|_| sift_ca_deferred(st))
}

pub fn run_done(state: &SiftAggState) -> Result<(bool, &CSiftAggScanStats), SiftError> {
    let (mut ran, mut st_p, mut stats) = (false, state, None);
    call_host(|_| sift_ca_done(&mut ran, &mut st_p, &mut stats))?;
    Ok((ran, need(stats, "scan stats")?))
}

pub fn weighted(isnull: bool, count: i64, ga: &AggGenAgg, val: u64, sid: u32) -> Result<(), SiftError> {
    call_host(|err| {
        sift_ca_weighted(&[val, 0, 0, 0, 0, 0], &[isnull, false, false, false, false, false], count, ga, sid, err)
    })
}
