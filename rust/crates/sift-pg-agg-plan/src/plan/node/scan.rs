use super::misc::{exec_begin_res, exec_rebind_vqual_res, exec_reset_res};
use super::{
    SIFT_STAR_MAX_DIMS, SSO_SCAN, pg_free, pg_gucs, pg_lappend, pg_list_free, pg_list_len, pg_list_make2,
    pg_mcxt_create,
};
use crate::abi::consts::EXEC_FLAG_EXPLAIN_ONLY;
use crate::c::sift_host_limit_get;
use crate::hooks::sift_agg_rows_end;
use crate::hooks::{sift_agg_spec_path_avgs, sift_agg_topk_run_end, sift_cache_cx_bytes, sift_mem_release_os};
use crate::plan::consts::{SAGG_EMPTY_FIRST, SSO_DONE_INT as SSO_DONE};
use crate::plan::group::node::{sift_agg_group_finish, sift_agg_group_free, sift_agg_group_next};
use crate::plan::join::batch_pipe::sift_batch_unregister;
use crate::plan::node::ca::{self, CustomOp, NodeOp, RescanOp, RetainOp, RewriteSrc};
use crate::plan::node::driver::{CSiftAggParSummary, exec_fusable_spec};
use crate::plan::node::snapshot;
use core::ffi::c_char;
use core::ptr;
use sift_abi::PgExecutorState;
use sift_abi::handles::{SiftAggFuseCohort, SiftAggState};
use sift_agg_vexpr::exec::{FoldStatsInput, compute_stat_deltas, effective_group_topk, rows_skip_for_spec};
use sift_host::SiftError;
use sift_pg_agg_abi::agg::{CSiftAggScanStats, CSiftAggSpec};
use sift_pg_agg_abi::externs::{
    sift_cpg_mcxt_current as sift_r3_mcxt_current, sift_r3_mcxt_delete, sift_r3_mcxt_reset,
};
use sift_pg_agg_abi::group::CSiftAggGroup;
use sift_pg_agg_exec::topn::rows::CSiftAggRows;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::hash::hash_bytes_seeded;
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgSet};
use sift_pg_base::pg::{McxtOps, McxtRef, PgMcxtGuard};
use sift_pg_sys::pg::{ParallelContext, Plan, PlanState};

#[derive(Debug)]
pub struct RunPrep<'a> {
    pub _rcx: Option<PgMcxtGuard>,
    pub fallback: bool,
    pub rows: bool,
    pub lead: Option<&'a SiftAggFuseCohort>,
}

fn req_spec(spec: Option<PgRef<'_, CSiftAggSpec>>) -> Result<PgRef<'_, CSiftAggSpec>, SiftError> {
    spec.ok_or_else(|| SiftError::invariant("missing aggregate spec"))
}

pub fn agg_parallel(st: &SiftAggState, par: bool) -> Result<bool, SiftError> {
    if !par { Ok(false) } else { snapshot::parallel_attached(st) }
}

fn agg_run_end(st: &SiftAggState) -> Result<usize, SiftError> {
    unsafe {
        let a = ca::outputs(st)?;
        if a.parallel {
            ca::end_scan(true, false, st)?;
        }
        if let Some(topk) = a.topk {
            sift_agg_topk_run_end(topk.as_ptr().cast());
        }
        if let Some(rows) = a.rows {
            sift_agg_rows_end(rows.as_ptr().cast());
        }
        if a.ordered {
            ca::end_scan(false, true, st)?;
        }
        if a.batched {
            ca::end_scan(false, false, st)?;
        }
        for k in 0..(a.sources.max(0)) {
            ca::fetch_source(true, st, k)?;
        }
        snapshot::end_gpu(st)?;
        if let Some(group) = a.group {
            sift_agg_group_free(group.as_ptr().cast::<CSiftAggGroup>());
        }
        let (gcx, rcx) = ca::release_contexts(st)?;
        let mut peak = 0usize;
        if !gcx.is_null() {
            peak += sift_cache_cx_bytes(gcx);
            sift_r3_mcxt_delete(gcx);
        }
        if !rcx.is_null() {
            peak += sift_cache_cx_bytes(rcx);
            sift_r3_mcxt_delete(rcx);
        }
        Ok(peak)
    }
}

fn bind_params_local(st: &SiftAggState) -> Result<(), SiftError> {
    unsafe {
        let m = ca::keys(st)?;
        if let Some(cx) = m.context {
            sift_r3_mcxt_reset(cx.as_ptr());
        }
        let spec = &mut *req_spec(m.spec)?.as_ptr();
        if !spec.rows && !spec.topk_count.is_null() {
            let (_, kcount) = ca::bounds(st)?;
            let max_k = sift_host_limit_get(c"agg_topk_k".as_ptr(), 1024) as u32;
            spec.topk = effective_group_topk(spec.par_strategy, kcount, max_k);
        }
        let mut rtkeys_cx = m.context;
        for k in 0..(m.sources.max(0)) {
            if ca::source_info(st, k)?.1 > 0 {
                let cx = match rtkeys_cx {
                    Some(cx) => cx,
                    None => {
                        let cx = McxtRef::from_raw(pg_mcxt_create(0, m.query_context.as_ptr(), c"sift agg rtkeys")?);
                        ca::set_keys_ctx(st, Some(cx))?;
                        rtkeys_cx = Some(cx);
                        cx
                    }
                };
                cx.switch(|| ca::runtime(false, true, false, st, None, k))?;
            }
            ca::runtime(false, false, false, st, None, k)?;
        }
        Ok(())
    }
}

pub fn exec_begin_init<'a>(
    st: &'a SiftAggState,
    estate: &PgExecutorState,
    eflags: i32,
) -> Result<&'a CSiftAggSpec, SiftError> {
    let gucs = pg_gucs()?;
    let spec_ptr = ca::init_scan(st, estate, eflags, gucs.value0, gucs.value3, gucs.value4)?;
    unsafe {
        let ps = PgRef::<PlanState>::from_raw(st.as_ptr().cast())
            .ok_or_else(|| SiftError::invariant("missing aggregate plan state"))?;
        let spec = &mut *spec_ptr.as_ptr();
        exec_begin_res(spec, ps)?;
        Ok(&*spec)
    }
}

pub fn exec_run_prep<'a>(st: &'a SiftAggState, estate: &PgExecutorState) -> Result<RunPrep<'a>, SiftError> {
    unsafe {
        let info = ca::keys(st)?;
        let qcx_guard = PgMcxtGuard::switch(info.query_context.as_ptr());
        bind_params_local(st)?;
        ca::enter_source(false, st, Some(estate))?;
        let snap = ca::execution(st)?;
        if snap.path_avgs != 0 && !ca::retain(RetainOp::PathAvgs(st, estate))? {
            super::direct::fuse_detach(st.as_ptr().cast())?;
            ca::enter_source(true, st, None)?;
            return Ok(RunPrep { _rcx: None, fallback: true, rows: false, lead: None });
        }
        let rcx = McxtRef::from_raw(pg_mcxt_create(0, info.query_context.as_ptr(), c"sift agg run")?);
        let gcx = McxtRef::from_raw(pg_mcxt_create(0, rcx.as_ptr(), c"sift agg groups")?);
        ca::mark_ran(st, rcx, gcx)?;
        drop(qcx_guard);
        let rcx_guard = PgMcxtGuard::switch(rcx.as_ptr());
        let spec = &*req_spec(snap.spec)?.as_ptr();
        let lead = if !spec.rows && snap.owned { ca::fuse_lead(st, estate)? } else { None };
        Ok(RunPrep { _rcx: Some(rcx_guard), fallback: false, rows: spec.rows, lead })
    }
}

pub fn exec_run_rows(st: &SiftAggState, estate: &PgExecutorState) -> Result<(), SiftError> {
    unsafe {
        let snap = ca::execution(st)?;
        let spec = &mut *req_spec(snap.spec)?.as_ptr();
        let (skip, count) = ca::bounds(st)?;
        if !spec.topk_count.is_null() {
            spec.topk = count;
        }
        spec.skip_rows = rows_skip_for_spec(spec.parts.count(), skip);
        ca::rows_op(false, false, st)?;
        initialize_rows(st, spec.calls.count() > 0, snap.parallel)?;
        let rm = ca::outputs(st)?;
        for src_idx in 0..snap.sources {
            let rows = rm.rows.ok_or_else(|| SiftError::invariant("missing aggregate row state"))?;
            (*rows.as_ptr().cast::<CSiftAggRows>()).set_source(src_idx as u32);
            let keep = ca::keep_ctx(st, estate, src_idx)?;
            if !agg_parallel(st, snap.parallel)? {
                match snap.star {
                    None => ca::scan_rows(st, estate, None, src_idx)?,
                    Some(star) => {
                        let mut pass = 0u32;
                        loop {
                            let so = ca::star_open(st, pass)?;
                            pass += 1;
                            if so == SSO_DONE {
                                break;
                            }
                            let pass_cx = pg_mcxt_create(0, sift_r3_mcxt_current(), c"sift agg star pass")?;
                            let _old_mcxt = PgMcxtGuard::switch(pass_cx);
                            let pres: Result<(), SiftError> = (|| {
                                if so == SSO_SCAN {
                                    let one_pass = snapshot::star_budget_one_pass(st, snap.budget)?;
                                    ca::bind_star(pass == 1 && one_pass, st, Some(estate))?;
                                    ca::scan_rows(st, estate, Some(star), src_idx)?;
                                }
                                Ok(())
                            })();
                            drop(_old_mcxt);
                            sift_r3_mcxt_delete(pass_cx);
                            pres?;
                        }
                        ca::finish_scan(true, st, None)?;
                    }
                }
            }
            if keep {
                ca::fetch_source(false, st, src_idx)?;
            }
        }
        let rf = ca::skipped(st)?;
        super::direct::rows_finish_skip(st.as_ptr().cast(), skip - (rf.skipped as i64))?;
        if let Some(group) = rf.group {
            let gcx = rf.context.ok_or_else(|| SiftError::invariant("missing group memory context"))?;
            let naggs = (&*req_spec(rf.spec)?.as_ptr()).calls.len();
            let totals = gcx.alloc_zeroed_slice::<u64>(naggs)?;
            let tnull = gcx.alloc_zeroed_slice::<bool>(naggs)?;
            sift_agg_group_finish(group.as_ptr());
            if !sift_agg_group_next(group.as_ptr(), totals.as_mut_ptr().cast(), tnull.as_mut_ptr()) {
                return Err(SiftError::invariant("the aggregates of the whole set of a row Top-N have no row"));
            }
            ca::set_totals(st, totals, tnull)?;
        }
        if rf.fetch {
            ca::row_batch(st, estate)?;
        }
        Ok(())
    }
}

pub fn exec_begin_setup(
    st: &SiftAggState,
    estate: &PgExecutorState,
    eflags: i32,
    nsources: i32,
) -> Result<(bool, bool), SiftError> {
    unsafe {
        let spec = ca::alloc_sources(st, nsources)?;
        for k in 0..(nsources.max(0) as usize) {
            let oid = spec.source_relid(k);
            let is_tbl = spec.source_is_table(k);
            ca::open_source(is_tbl, st, k as i32, oid)?;
        }
        let n0 = snapshot::scan_node(st.as_ptr().cast())?;
        if (eflags & EXEC_FLAG_EXPLAIN_ONLY) == 0 {
            if n0.outside_probe || spec.par_strategy != 0 {
                ca::enter_source(false, st, Some(estate))?;
            }
        } else {
            ca::mark_entered(st)?;
        }
        let info = ca::keys(st)?;
        let (nsources, query_cxt) = (info.sources, info.query_context);
        let p1 = snapshot::plan_details(n0.plan)?;
        let ndims = if spec.ext.is_null() { 0 } else { (*spec.ext).ndims };
        let paths = if nsources > 0 && (pg_list_len(p1.chain_or_operators.cast())? as i32) > ndims {
            super::misc::numeric_paths(
                spec,
                sift_pg_base::pg::borrow::PgIntList::from_raw(spec.exact_numeric_paths.cast()),
            )?
        } else {
            ptr::null_mut()
        };
        let has_paths = !paths.is_null();
        if has_paths
            && (eflags & EXEC_FLAG_EXPLAIN_ONLY) == 0
            && !ca::exact_paths(st, PgSet::from_raw(paths.cast()), 0)?
        {
            ca::enter_source(true, st, None)?;
            return Ok((true, has_paths));
        }
        ca::route_scan(false, st, Some(estate), eflags)?;
        if !ca::scan_route(pg_gucs()?.flag4, st)? {
            ca::route_scan(true, st, None, eflags)?;
        }
        for k in 0..nsources {
            if ca::runtime(true, false, false, st, Some(estate), k)? {
                exec_rebind_vqual_res(&mut *req_spec(ca::source_info(st, k)?.0)?.as_ptr(), query_cxt)?;
            }
        }
        if has_paths && (eflags & EXEC_FLAG_EXPLAIN_ONLY) != 0 && spec.ext.is_null() {
            ca::enter_source(true, st, None)?;
        }
        Ok((false, has_paths))
    }
}

pub fn exec_run_single(st: &SiftAggState, estate: &PgExecutorState) -> Result<(), SiftError> {
    ca::topk_op(false, st, Some(estate))?;
    if !ca::execution(st)?.has_sweep {
        ca::finish_scan(false, st, Some(estate))?;
    }
    Ok(())
}

pub fn exec_run_topk(st: &SiftAggState) -> Result<(), SiftError> {
    if unsafe { (*req_spec(ca::execution(st)?.spec)?.as_ptr()).topk } > 0 {
        ca::topk_op(true, st, None)?;
    }
    Ok(())
}

pub fn exec_end_scan(st: &SiftAggState, s: &CSiftAggScanStats, ran: bool) -> Result<(), SiftError> {
    unsafe {
        let mut ps: CSiftAggParSummary = sift_pg_base::zero::FromZeros::new_zeroed();
        let n0 = snapshot::scan_node(st.as_ptr().cast())?;
        let snap = ca::execution(st)?;
        sift_batch_unregister(PgRef::from_raw(n0.estate.cast()), PgRef::from_raw(st.as_ptr().cast()));
        if snap.parallel {
            snapshot::parallel_summary(st, ptr::from_mut(&mut ps).cast())?;
        }
        let rm = ca::outputs(st)?;
        let mut spills = 0u64;
        if let Some(group) = rm.group {
            let mut sb = 0u64;
            crate::hooks::sift_agg_group_spill_stats(group.as_ptr().cast_const().cast(), &mut spills, &mut sb);
        }
        let (dim_hits, dim_built) = if snap.star.is_some() { snapshot::star_counts(st)? } else { (0, 0) };
        let inp = FoldStatsInput {
            ran,
            par_ran: ps.ran,
            spills,
            par_workers: ps.workers,
            grans: s.grans,
            par_grans_scanned: ps.grans_scanned,
            grans_preagg: s.grans_preagg,
            par_grans_preagg: ps.grans_preagg,
            grans_pruned_zone: s.grans_pruned_zone,
            par_grans_pruned_zone: ps.grans_pruned_zone,
            grans_pruned_skip: s.grans_pruned_skip,
            grans_pruned_bloom: s.grans_pruned_bloom,
            par_grans_pruned_skip: ps.grans_pruned_skip,
            par_grans_pruned_bloom: ps.grans_pruned_bloom,
            grans_pruned_search: s.grans_pruned_search,
            rows: s.rows,
            par_rows_scanned: ps.rows_scanned,
            heap_vet_rows: s.heap_vet_rows,
            par_heap_vet_rows: ps.heap_vet_rows,
            dirty_rows: s.dirty_rows,
            par_dirty_rows: ps.dirty_rows,
            dim_hits,
            dim_built,
        };
        if let Some(d) = compute_stat_deltas(&inp) {
            let vals: [i64; 13] = [
                d.group_spills,
                d.scans,
                d.workers,
                d.units,
                d.units_preagg,
                d.units_pruned_zone,
                d.units_pruned_set,
                d.units_pruned_search,
                d.rows_decoded,
                d.rows_vetted,
                d.rows_dirty,
                d.lookup_hits,
                d.lookup_misses,
            ];
            ca::apply_stats(&vals)?;
        }
        sift_mem_release_os(agg_run_end(st)?);
        let m = ca::keys(st)?;
        if let Some(cx) = m.context {
            sift_r3_mcxt_delete(cx.as_ptr());
            ca::set_keys_ctx(st, None)?;
        }
        super::direct::fuse_detach(st.as_ptr().cast())?;
        if let Some(fb) = snap.pg_fallback {
            ca::node_op(NodeOp::End(fb))?;
        }
        for item in crate::plan::node::pg_list_ptrs(n0.children.cast()) {
            if let Some(ps) = PgRef::from_raw(item.cast()) {
                ca::node_op(NodeOp::End(ps))?;
            }
        }
        for k in 0..snap.sources {
            ca::close_source(st, k)?;
        }
        Ok(())
    }
}

pub fn exec_rescan(st: &SiftAggState) -> Result<(), SiftError> {
    let _ = agg_run_end(st)?;
    let snap = ca::execution(st)?;
    if snap.star.is_some() {
        super::direct::star_close(st.as_ptr().cast())?;
    }
    if snap.pg_fallback.is_some() {
        ca::node_op(NodeOp::RescanFallback(st))?;
    }
    exec_reset_res(snap.spec.map(|s| unsafe { &*s.as_ptr() }))?;
    ca::clear_state(st)?;
    ca::rescan_op(RescanOp::AggScan(st))?;
    Ok(())
}

pub fn exec_par_estimate(
    st: &SiftAggState,
    estate: Option<&PgExecutorState>,
    pcxt: PgRef<'_, ParallelContext>,
) -> Result<usize, SiftError> {
    bind_params_local(st)?;
    if ca::execution(st)?.path_avgs != 0 {
        let estate = estate.ok_or_else(|| SiftError::invariant("missing executor state"))?;
        super::direct::par_set_alone(st.as_ptr().cast(), !ca::retain(RetainOp::PathAvgs(st, estate))?)?;
    }
    Ok(ca::estimate(st, pcxt)? as usize)
}

pub fn exec_begin_star_and_tail(
    st: &SiftAggState,
    estate: &PgExecutorState,
    eflags: i32,
    has_paths: bool,
    tail_only: bool,
) -> Result<bool, SiftError> {
    unsafe {
        let snap = ca::execution(st)?;
        let spec = &*req_spec(snap.spec)?.as_ptr();
        if tail_only {
            ca::batch_init(spec.par_strategy != 0, st, estate)?;
            return Ok(false);
        }
        if let Some(ext) = spec.ext.as_ref()
            && (ext.ndims > 0 || ext.unnest || ext.series.step != 0)
        {
            let n0 = snapshot::scan_node(st.as_ptr().cast())?;
            let p1 = snapshot::plan_details(n0.plan)?;
            let leader_reads = !(pg_gucs()?.flag3 && snap.parallel_aware && spec.par_strategy != 0);
            let mut children = [ptr::null_mut::<PlanState>(); SIFT_STAR_MAX_DIMS];
            let mut cps = n0.children;
            let ndims = ext.ndims.max(0) as usize;
            if ndims > SIFT_STAR_MAX_DIMS {
                return Err(SiftError::invariant("a star join has more dimensions than the planner allows"));
            }
            if leader_reads {
                for (d, pl) in
                    sift_pg_base::pg::ast::list_iter_ptr::<Plan>(p1.chain_or_operators.cast()).take(ndims).enumerate()
                {
                    let plan = PgRef::from_raw(pl).ok_or_else(|| SiftError::invariant("missing dimension plan"))?;
                    let ia = ca::init_child(
                        (eflags & EXEC_FLAG_EXPLAIN_ONLY) == 0 && ext.dim[d].probed,
                        estate,
                        plan,
                        eflags,
                    )?;
                    children[d] = ia;
                    cps = pg_lappend(cps.cast(), ia.cast())?;
                }
                ca::custom_op(CustomOp::SetCustomPs(&*st.as_ptr().cast(), PgListRef::from_raw(cps.cast())))?;
            }
            ca::star_init(leader_reads && ext.empty_reads == SAGG_EMPTY_FIRST, st, estate, &mut children)?;
            snapshot::star_budget_one_pass(st, snap.budget)?;
        }
        let path_avgs = if !snap.has_fallback && snap.sources > 0 { sift_agg_spec_path_avgs(spec) } else { 0 };
        ca::set_avgs(st, path_avgs)?;
        let n0 = snapshot::scan_node(st.as_ptr().cast())?;
        Ok(!has_paths && (n0.outside_probe || spec.par_strategy != 0))
    }
}

pub fn exec_check_fusable(st: &SiftAggState) -> Result<(bool, u32), SiftError> {
    let (skip, f1, f2, f3, spec, nsources) = ca::explain_info(10, st)?;
    if skip {
        return Ok((false, 0));
    }
    let (arm_ok, raise_mask) = if nsources > 0 { ca::allowed(st)? } else { (false, 0u32) };
    let ok = f3 && exec_fusable_spec(spec, pg_gucs()?.flag3, nsources, arm_ok, f1, f2);
    Ok((ok, raise_mask))
}

pub fn exec_register_arm(
    st: &SiftAggState,
    estate: &PgExecutorState,
    eflags: i32,
    raise_mask: u32,
) -> Result<(), SiftError> {
    unsafe {
        let spec = &*req_spec(ca::execution(st)?.spec)?.as_ptr();
        let quals = pg_list_make2(spec.indexqual.cast(), spec.jsonqual.cast())?;
        let qnode = PgRef::from_raw(quals.cast()).ok_or_else(|| SiftError::invariant("missing qual list"))?;
        let text_ptr =
            ca::rewrite(false, false, false, true, qnode, PgListRef::NIL, RewriteSrc::None, 0, 0)?.cast::<c_char>();
        let sig =
            hash_bytes_seeded(opt_slice(text_ptr.cast::<u8>(), sift_pg_base::cstr::cstr_bytes(text_ptr).len()), 0);
        pg_list_free(quals)?;
        pg_free(text_ptr.cast());
        let parts_sig = if !spec.parts.is_empty() { snapshot::parts_signature(st)? } else { 0 };
        ca::explain_only(!ca::fuse_params(st, estate)?, st, estate, eflags, parts_sig, sig, raise_mask)?;
        ca::describe_scan(st, estate)
    }
}

pub fn exec_bind_params(st: &SiftAggState) -> Result<(), SiftError> {
    bind_params_local(st)
}

pub fn exec_pacer_begin() -> Result<(bool, i64), SiftError> {
    ca::pacer(false, 0)
}

pub fn exec_pacer_end(t0: i64) -> Result<(), SiftError> {
    ca::pacer(true, t0)?;
    Ok(())
}

fn initialize_rows(st: &SiftAggState, has_aggs: bool, parallel: bool) -> Result<(), SiftError> {
    if has_aggs {
        ca::rows_op(true, false, st)?;
    }
    if agg_parallel(st, parallel)? {
        ca::rows_op(false, true, st)?;
    }
    Ok(())
}

pub use crate::plan::fuse::cohort::fused_apply_keep as exec_fused_apply_keep;
pub use crate::plan::fuse::cohort::fused_arm_info as exec_fused_arm_info;
pub use crate::plan::fuse::cohort::fused_cohort_info as exec_fused_cohort_info;
pub use crate::plan::fuse::cohort::fused_run_alone as exec_fused_run_alone;
pub use crate::plan::fuse::cohort::fused_scan_passes as exec_fused_scan_passes;
pub use crate::plan::fuse::cohort::fused_try_arm as exec_fused_try_arm;
pub use crate::plan::fuse::cohort::fused_unnest as exec_fused_unnest;
