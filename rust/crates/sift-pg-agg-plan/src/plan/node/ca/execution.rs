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
use sift_pg_base::guard::call_host;
use sift_pg_base::guard::opt_slice;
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
        &raw mut a.outside_probe,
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
    let (mut spec, mut tmp) = (ptr::null_mut(), ptr::null_mut());
    unsafe {
        host_result!(sift_ca_init(st.as_ptr(), estate.as_ptr(), &raw mut spec, &raw mut tmp, eflags, v0, v1, v2))?;
        PgRef::from_raw(spec.cast()).ok_or_else(|| SiftError::invariant("missing aggregate spec"))
    }
}

pub fn open_source(is_tbl: bool, st: &SiftAggState, idx: i32, oid: u32) -> Result<(), SiftError> {
    unsafe { host_result!(sift_ca_source(is_tbl, st.as_ptr(), idx, oid)) }
}

pub fn init_child(
    flag0: bool,
    estate: &PgExecutorState,
    plan: PgRef<'_, Plan>,
    eflags: i32,
) -> Result<*mut PlanState, SiftError> {
    let mut ps = ptr::null_mut();
    unsafe { host_result!(sift_ca_child(flag0, estate.as_ptr(), plan.as_ptr(), &raw mut ps, eflags))? };
    Ok(ps)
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
    unsafe { host_result!(sift_ca_runtime(f0, f1, &raw mut f2, f3, st.as_ptr(), ep, idx))? };
    Ok(f2)
}

pub fn scan_rows(
    st: &SiftAggState,
    estate: &PgExecutorState,
    star: Option<&SiftAggStarRun>,
    idx: i32,
) -> Result<(), SiftError> {
    let star_p = star.map_or(ptr::null_mut(), SiftAggStarRun::as_ptr);
    unsafe { host_result!(sift_ca_scan_rows(st.as_ptr(), estate.as_ptr(), star_p, idx)) }
}

pub fn scan_arms(
    st: &SiftAggState,
    estate: &PgExecutorState,
    cohort: &SiftAggFuseCohort,
    arms: &mut [CSiftAggScanArm],
    idx: i32,
) -> Result<(), SiftError> {
    unsafe {
        host_result!(sift_ca_scan_arms(st.as_ptr(), estate.as_ptr(), cohort.as_ptr(), arms.as_mut_ptr().cast(), idx))
    }
}

pub fn fetch_source(close: bool, st: &SiftAggState, idx: i32) -> Result<(), SiftError> {
    unsafe { host_result!(sift_ca_fetch(close, st.as_ptr(), idx)) }
}

pub fn close_source(st: &SiftAggState, idx: i32) -> Result<(), SiftError> {
    unsafe { host_result!(sift_ca_close(st.as_ptr(), idx)) }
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
    unsafe {
        host_result!(sift_ca_unnest(
            st.as_ptr(),
            estate.as_ptr(),
            cohort.as_ptr(),
            arms.as_mut_ptr().cast(),
            alone.as_mut_ptr(),
            idx
        ))
    }
}

pub fn exact_paths(st: &SiftAggState, paths: PgSet<'_>, idx: i32) -> Result<bool, SiftError> {
    let mut ok = false;
    unsafe { host_result!(sift_ca_exact(&raw mut ok, st.as_ptr(), paths.as_ptr().cast(), idx))? };
    Ok(ok)
}

pub fn enter_source(fallback: bool, st: &SiftAggState, estate: Option<&PgExecutorState>) -> Result<(), SiftError> {
    let ep = if fallback { ptr::null_mut() } else { need(estate, "executor state")?.as_ptr() };
    unsafe { host_result!(sift_ca_enter(fallback, st.as_ptr(), ep)) }
}

pub fn route_scan(
    reset: bool,
    st: &SiftAggState,
    estate: Option<&PgExecutorState>,
    flags: i32,
) -> Result<(), SiftError> {
    let ep = if reset { ptr::null_mut() } else { need(estate, "executor state")?.as_ptr() };
    unsafe { host_result!(sift_ca_route(reset, st.as_ptr(), ep, flags)) }
}

pub fn star_init(
    empty_first: bool,
    st: &SiftAggState,
    estate: &PgExecutorState,
    children: &mut [*mut PlanState],
) -> Result<(), SiftError> {
    unsafe { host_result!(sift_ca_star(empty_first, st.as_ptr(), estate.as_ptr(), children.as_mut_ptr().cast())) }
}

pub fn batch_init(par: bool, st: &SiftAggState, estate: &PgExecutorState) -> Result<(), SiftError> {
    unsafe { host_result!(sift_ca_batch(par, st.as_ptr(), estate.as_ptr())) }
}

pub fn allowed(state: &SiftAggState) -> Result<(bool, u32), SiftError> {
    let (mut valid, mut mask) = (false, 0u32);
    unsafe { host_result!(sift_ca_allowed(&raw mut valid, state.as_ptr(), &raw mut mask))? };
    Ok((valid, mask))
}

pub fn describe_scan(st: &SiftAggState, estate: &PgExecutorState) -> Result<(), SiftError> {
    unsafe { host_result!(sift_ca_describe(st.as_ptr(), estate.as_ptr())) }
}

pub fn retain(op: RetainOp<'_>) -> Result<bool, SiftError> {
    let (flag1, st, arg1, keep) = match op {
        RetainOp::Cohort(st, cohort, keep) => (true, st.as_ptr(), cohort.as_ptr(), keep.as_ptr().cast()),
        RetainOp::PathAvgs(st, estate) => (false, st.as_ptr(), estate.as_ptr().cast(), ptr::null_mut()),
    };
    let mut valid = false;
    unsafe { host_result!(sift_ca_retain(&raw mut valid, flag1, st, arg1, keep))? };
    Ok(valid)
}

pub fn fuse_lead<'a>(
    state: &'a SiftAggState,
    estate: &PgExecutorState,
) -> Result<Option<&'a SiftAggFuseCohort>, SiftError> {
    let mut lead = ptr::null_mut();
    unsafe {
        host_result!(sift_ca_lead(state.as_ptr(), estate.as_ptr(), &raw mut lead))?;
        Ok(lead.as_ref())
    }
}

pub fn bounds(state: &SiftAggState) -> Result<(i64, u32), SiftError> {
    let (mut offset, mut count) = (0i64, 0u32);
    unsafe { host_result!(sift_ca_bounds(&raw mut offset, state.as_ptr(), &raw mut count))? };
    Ok((offset, count))
}

pub fn rows_op(f0: bool, f1: bool, st: &SiftAggState) -> Result<(), SiftError> {
    unsafe { host_result!(sift_ca_rows(f0, f1, st.as_ptr())) }
}

pub fn row_batch(st: &SiftAggState, estate: &PgExecutorState) -> Result<(), SiftError> {
    unsafe { host_result!(sift_ca_row_batch(st.as_ptr(), estate.as_ptr())) }
}

pub fn star_open(st: &SiftAggState, pass: u32) -> Result<i32, SiftError> {
    let mut idx = 0i32;
    unsafe { host_result!(sift_ca_star_open(st.as_ptr(), &raw mut idx, pass))? };
    Ok(idx)
}

pub fn bind_star(one_pass: bool, st: &SiftAggState, estate: Option<&PgExecutorState>) -> Result<(), SiftError> {
    let ep = if one_pass { need(estate, "executor state")?.as_ptr() } else { ptr::null_mut() };
    unsafe { host_result!(sift_ca_bind_star(one_pass, st.as_ptr(), ep)) }
}

pub fn finish_scan(flag0: bool, st: &SiftAggState, estate: Option<&PgExecutorState>) -> Result<(), SiftError> {
    let ep = if flag0 { ptr::null_mut() } else { need(estate, "executor state")?.as_ptr() };
    unsafe { host_result!(sift_ca_finish(flag0, st.as_ptr(), ep)) }
}

pub fn topk_op(f0: bool, st: &SiftAggState, estate: Option<&PgExecutorState>) -> Result<(), SiftError> {
    let ep = if f0 { ptr::null_mut() } else { need(estate, "executor state")?.as_ptr() };
    unsafe { host_result!(sift_ca_topk(f0, st.as_ptr(), ep)) }
}

pub fn estimate(state: &SiftAggState, context: PgRef<'_, ParallelContext>) -> Result<u64, SiftError> {
    let mut bytes = 0u64;
    unsafe { host_result!(sift_ca_estimate(state.as_ptr(), context.as_ptr(), &raw mut bytes))? };
    Ok(bytes)
}

pub fn next_row_op(f1: bool, f2: bool, state: &SiftAggState, slot: Option<&HostSlot>) -> Result<bool, SiftError> {
    let sp = if f2 { ptr::null_mut() } else { need(slot, "scan slot")?.as_ptr() };
    let mut found = false;
    unsafe { host_result!(sift_ca_next(&raw mut found, f1, f2, state.as_ptr(), sp))? };
    Ok(found)
}

pub fn order_op(f1: bool, f2: bool, state: &SiftAggState, slot: &HostSlot) -> Result<bool, SiftError> {
    let mut found = false;
    unsafe { host_result!(sift_ca_order(&raw mut found, f1, f2, state.as_ptr(), slot.as_ptr()))? };
    Ok(found)
}

pub fn fallback_slot(state: &SiftAggState) -> Result<*mut HostSlot, SiftError> {
    let (mut slot, mut a3) = (ptr::null_mut(), ptr::null_mut());
    unsafe { host_result!(sift_ca_fallback(state.as_ptr(), &raw mut slot, &raw mut a3))? };
    Ok(slot)
}

pub fn node_op(op: NodeOp<'_>) -> Result<*mut HostSlot, SiftError> {
    let (f0, f1, f2, a0, a1, mut a2) = match op {
        NodeOp::RescanFallback(st) => (true, false, false, st.as_ptr(), ptr::null_mut(), ptr::null_mut()),
        NodeOp::End(ps) => (false, true, false, ptr::null_mut(), ps.as_ptr(), ptr::null_mut()),
        NodeOp::Next(ps) => (false, false, true, ptr::null_mut(), ps.as_ptr(), ptr::null_mut()),
        NodeOp::AppendSlot(batch, slot) => {
            (false, false, false, ptr::null_mut(), ptr::from_mut(batch).cast(), slot.as_ptr())
        }
    };
    unsafe { host_result!(sift_ca_rescan_node(f0, f1, f2, a0, a1, &raw mut a2))? };
    Ok(a2)
}

pub fn end_scan(f0: bool, f1: bool, st: &SiftAggState) -> Result<(), SiftError> {
    unsafe { host_result!(sift_ca_end(f0, f1, st.as_ptr())) }
}

pub fn fuse_params(st: &SiftAggState, estate: &PgExecutorState) -> Result<bool, SiftError> {
    let mut ok = false;
    unsafe { host_result!(sift_ca_fuse_params(&raw mut ok, st.as_ptr(), estate.as_ptr()))? };
    Ok(ok)
}

pub fn explain_info<'a>(
    mut idx0: i32,
    st: &'a SiftAggState,
) -> Result<(bool, bool, bool, bool, Option<&'a CSiftAggSpec>, i32), SiftError> {
    let (mut f0, mut f1, mut f2, mut f3, mut st_p, mut spec, mut idx1) =
        (false, false, false, false, st.as_ptr(), ptr::null_mut(), 0i32);
    unsafe {
        call_host(|_| {
            sift_ca_explain_info(
                &raw mut f0,
                &raw mut f1,
                &raw mut f2,
                &raw mut f3,
                &raw mut st_p,
                &raw mut spec,
                &raw mut idx0,
                &raw mut idx1,
            )
        })?;
        Ok((f0, f1, f2, f3, spec.cast::<CSiftAggSpec>().as_ref(), idx1))
    }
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
    call_host(|_| unsafe { sift_ca_explain_only(f0, st.as_ptr(), estate.as_ptr(), eflags, v0, v1, oid1) })
}

pub fn clear_state(st: &SiftAggState) -> Result<(), SiftError> {
    call_host(|_| unsafe { sift_ca_clear(st.as_ptr()) })
}

pub fn execution(st: &SiftAggState) -> Result<Execution<'_>, SiftError> {
    let (mut ran, mut deferred, mut detached, mut parallel_aware, mut owned) = (false, false, false, false, false);
    let (mut state, mut spec, mut fallback, mut parallel, mut budget, mut star, mut sweep, mut pg_fallback) = (
        st.as_ptr(),
        ptr::null_mut(),
        ptr::null_mut(),
        ptr::null_mut(),
        ptr::null_mut(),
        ptr::null_mut(),
        ptr::null_mut(),
        ptr::null_mut(),
    );
    let (mut sources, mut flags, mut path_avgs) = (0, 0, 0);
    unsafe {
        call_host(|_| {
            sift_ca_execution(
                &raw mut ran,
                &raw mut deferred,
                &raw mut detached,
                &raw mut parallel_aware,
                &raw mut owned,
                &raw mut state,
                &raw mut spec,
                &raw mut fallback,
                &raw mut parallel,
                &raw mut budget,
                &raw mut star,
                &raw mut sweep,
                &raw mut pg_fallback,
                &raw mut sources,
                &raw mut flags,
                &raw mut path_avgs,
            )
        })?;
        Ok(Execution {
            ran,
            deferred,
            detached,
            parallel_aware,
            owned,
            spec: PgRef::from_raw(spec.cast()),
            has_fallback: !fallback.is_null(),
            parallel: !parallel.is_null(),
            budget: PgRef::from_raw(budget),
            star: star.as_ref(),
            has_sweep: !sweep.is_null(),
            pg_fallback: PgRef::from_raw(pg_fallback),
            sources,
            flags,
            path_avgs,
        })
    }
}

pub fn outputs(st: &SiftAggState) -> Result<Outputs<'_>, SiftError> {
    let (mut state, mut index, mut sources) = (st.as_ptr(), 1, 0);
    let (mut parallel, mut topk, mut rows) = (ptr::null_mut(), ptr::null_mut(), ptr::null_mut());
    let (mut order, mut batch, mut group) = (ptr::null_mut(), ptr::null_mut(), ptr::null_mut());
    unsafe {
        call_host(|_| {
            sift_ca_outputs(
                &raw mut state,
                &raw mut parallel,
                &raw mut topk,
                &raw mut rows,
                &raw mut order,
                &raw mut batch,
                &raw mut group,
                &raw mut index,
                &raw mut sources,
            )
        })?;
        Ok(Outputs {
            parallel: !parallel.is_null(),
            topk: PgRef::from_raw(topk),
            rows: PgRef::from_raw(rows),
            ordered: !order.is_null(),
            batched: !batch.is_null(),
            group: PgRef::from_raw(group),
            sources,
        })
    }
}

pub fn release_contexts(state: &SiftAggState) -> Result<(*mut HostMemCtx, *mut HostMemCtx), SiftError> {
    let (mut group, mut run) = (ptr::null_mut(), ptr::null_mut());
    call_host(|_| unsafe { sift_ca_release(state.as_ptr(), &raw mut group, &raw mut run) })?;
    Ok((group, run))
}

pub fn keys(st: &SiftAggState) -> Result<AggKeyInfo<'_>, SiftError> {
    let (mut state, mut spec, mut context, mut query_context, mut index0, mut sources) =
        (st.as_ptr(), ptr::null_mut(), ptr::null_mut(), ptr::null_mut(), 3, 0);
    unsafe {
        call_host(|_| {
            sift_ca_keys(
                &raw mut state,
                &raw mut spec,
                &raw mut context,
                &raw mut query_context,
                &raw mut index0,
                &raw mut sources,
            )
        })?;
        Ok(AggKeyInfo {
            spec: PgRef::from_raw(spec.cast()),
            context: context.as_ref(),
            query_context: McxtRef::from_raw(query_context),
            sources,
        })
    }
}

pub fn source_info(state: &SiftAggState, mut idx: i32) -> Result<(Option<PgRef<'_, CSiftAggSpec>>, i32), SiftError> {
    let (mut st_p, mut spec, mut i0, mut count, in_idx) = (state.as_ptr(), ptr::null_mut(), 4i32, 0i32, idx);
    call_host(|_| unsafe {
        sift_ca_source_info(&raw mut st_p, &raw mut spec, &raw mut i0, &raw mut idx, &raw mut count, in_idx)
    })?;
    Ok((unsafe { PgRef::from_raw(spec.cast()) }, count))
}

pub fn set_keys_ctx(st: &SiftAggState, cx: Option<McxtRef<'_>>) -> Result<(), SiftError> {
    call_host(|_| unsafe { sift_ca_set_keys(st.as_ptr(), cx.map_or(ptr::null_mut(), HostMemCtx::as_ptr)) })
}

pub fn alloc_sources(st: &SiftAggState, n: i32) -> Result<&CSiftAggSpec, SiftError> {
    let mut spec = ptr::null_mut();
    unsafe { host_result!(sift_ca_sources(st.as_ptr(), &raw mut spec, n))? };
    need(unsafe { spec.cast::<CSiftAggSpec>().as_ref() }, "aggregate spec")
}

pub fn mark_entered(st: &SiftAggState) -> Result<(), SiftError> {
    call_host(|_| unsafe { sift_ca_entered(st.as_ptr()) })
}

pub fn scan_route(enabled: bool, st: &SiftAggState) -> Result<bool, SiftError> {
    let mut deferred = false;
    call_host(|_| unsafe { sift_ca_scan_route(enabled, &raw mut deferred, st.as_ptr()) })?;
    Ok(deferred)
}

pub fn set_avgs(st: &SiftAggState, avgs: i32) -> Result<(), SiftError> {
    call_host(|_| unsafe { sift_ca_avgs(st.as_ptr(), avgs) })
}

pub fn mark_ran<'a>(st: &'a SiftAggState, rcx: McxtRef<'a>, gcx: McxtRef<'a>) -> Result<(), SiftError> {
    call_host(|_| unsafe { sift_ca_ran(st.as_ptr(), rcx.as_ptr(), gcx.as_ptr()) })
}

pub fn keep_ctx(st: &SiftAggState, estate: &PgExecutorState, idx: i32) -> Result<bool, SiftError> {
    let mut keep = false;
    call_host(|_| unsafe { sift_ca_keep_ctx(&raw mut keep, st.as_ptr(), estate.as_ptr(), idx) })?;
    Ok(keep)
}

pub fn skipped(st: &SiftAggState) -> Result<Skipped<'_>, SiftError> {
    let (mut fetch, mut state, mut group, mut spec, mut context, mut skipped) =
        (false, st.as_ptr(), ptr::null_mut(), ptr::null_mut(), ptr::null_mut(), 0u64);
    unsafe {
        call_host(|_| {
            sift_ca_skipped(
                &raw mut fetch,
                &raw mut state,
                &raw mut group,
                &raw mut spec,
                &raw mut context,
                &raw mut skipped,
            )
        })?;
        Ok(Skipped {
            fetch,
            group: PgRef::from_raw(group.cast()),
            spec: PgRef::from_raw(spec.cast()),
            context: context.as_ref(),
            skipped,
        })
    }
}

pub fn finish_skip(st: &SiftAggState, skip: i64) -> Result<bool, SiftError> {
    let rf = skipped(st)?;
    unsafe {
        crate::plan::node::direct::rows_finish_skip(st.as_ptr().cast(), skip - rf.skipped as i64)?;
        if let Some(group) = rf.group {
            let gcx = need(rf.context, "group memory context")?;
            let naggs = (&*rf.spec.ok_or_else(|| SiftError::invariant("missing aggregate spec"))?.as_ptr()).calls.len();
            let totals = gcx.alloc_zeroed_slice::<u64>(naggs)?;
            let tnull = gcx.alloc_zeroed_slice::<bool>(naggs)?;
            group_finish_run(group.as_ptr())?;
            if !group_next_run(group.as_ptr(), totals.as_mut_ptr().cast(), tnull.as_mut_ptr())? {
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
            &raw mut state,
            &raw mut slot_p,
            &raw mut values,
            &raw mut nulls,
            &raw mut group,
            &raw mut totals,
            &raw mut totals_null,
            slot.as_ptr(),
        )
    })?;
    Ok(Values { values, nulls, group, totals, totals_null })
}

pub fn next_group_row(st: &SiftAggState, slot: &HostSlot) -> Result<bool, SiftError> {
    loop {
        let row = values(st, slot)?;
        if unsafe { group_next_run(row.group.cast(), row.values.cast(), row.nulls)? } {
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
    call_host(|_| unsafe { sift_ca_deferred(st.as_ptr()) })
}

pub fn run_done(state: &SiftAggState) -> Result<(bool, &CSiftAggScanStats), SiftError> {
    let (mut ran, mut st_p, mut stats) = (false, state.as_ptr(), ptr::null_mut());
    unsafe {
        call_host(|_| sift_ca_done(&raw mut ran, &raw mut st_p, &raw mut stats))?;
        Ok((ran, need(stats.cast::<CSiftAggScanStats>().as_ref(), "scan stats")?))
    }
}

pub fn weighted(isnull: bool, count: i64, ga: &AggGenAgg, val: u64, sid: u32) -> Result<(), SiftError> {
    unsafe {
        host_result!(sift_ca_weighted(
            [val, 0, 0, 0, 0, 0].as_ptr(),
            [isnull, false, false, false, false, false].as_ptr(),
            count,
            ga.as_ptr(),
            sid
        ))
    }
}
