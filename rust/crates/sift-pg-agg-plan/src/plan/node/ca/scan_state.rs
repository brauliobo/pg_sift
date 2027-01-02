//! State accessors and output leaves for `SiftAggState` (split from `scan_exec.rs`).
#![allow(clippy::too_many_arguments)]

use super::scan_exec::{pg_call, run_err, spec_has_out_from, state_parts};
use crate::ile::keys_src::sift_agg_rescan_child;
use crate::ile::safety::agg_node_has_extern_param;
use crate::plan::fuse::api::sift_agg_fuse_const_params;
use crate::plan::group::order::{sift_agg_order_end, sift_agg_order_next, sift_agg_order_run, sift_agg_order_sweep};
use crate::plan::join::batch_pipe::{CSiftPipeBatch, sift_pipe_batch_append_slot};
use crate::plan::node::callbacks::sift_ca_agg_group_next;
use crate::plan::scope::route_plan::{sift_agg_scope_route_bind_star, sift_agg_scope_route_clear_star};
use crate::plan::star::run_exports::sift_agg_star_open;
use core::mem::size_of;
use core::ptr;
use sift_abi::handles::{
    SiftAggBudget, SiftAggGroup, SiftAggOrder, SiftAggParNode, SiftAggRowBatch, SiftAggRows, SiftAggStarRun,
    SiftAggState, SiftAggSweep, SiftAggTopKRun,
};
use sift_abi::{HostMemCtx, HostSlot, PgExecutorState, PgExprContext, PgNode, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_agg_abi::agg::{CSiftAggScanStats, CSiftAggSpec};
use sift_pg_agg_abi::group::CSiftAggGroup;
use sift_pg_agg_exec::abi::entry::{
    sift_agg_rows_new, sift_agg_topk_run_groups, sift_agg_topk_run_new, sift_agg_topk_run_next,
};
use sift_pg_agg_exec::abi::par::{SAGG_OUT_DIM_HEAP, SAGG_OUT_HEAP};
use sift_pg_agg_exec::abi::win_topn::CSiftAggScanSrc;
use sift_pg_agg_exec::par::node::sift_agg_par_node_estimate;
use sift_pg_agg_exec::par::node_exec::{sift_agg_par_node_end, sift_agg_par_node_next, sift_agg_par_node_rows};
use sift_pg_agg_exec::scan::exec::{exec_agg_scan, exec_next_part, exec_star_finish};
use sift_pg_agg_exec::topn::row_batch::{sift_agg_row_batch_end, sift_agg_row_batch_new, sift_agg_row_batch_next};
use sift_pg_agg_exec::two::direct::sift_agg_rows_totals_new;
use sift_pg_base::pg::McxtRef;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::zero::FromZeros;
use sift_pg_sys::pg::{
    CustomScan, EState, EXEC_FLAG_EXPLAIN_ONLY, ExecCopySlot, ExecEndNode, ParallelContext, PlanState, TTS_FLAG_EMPTY,
    TupleTableSlot, palloc0,
};

pub(super) fn sift_ca_rows(flag0: bool, flag1: bool, arg0: &SiftAggState, err: &mut SiftErrBuf) -> SiftStatus {
    run_err(err, || {
        // SAFETY: `arg0` is a live `SiftAggState`.
        unsafe {
            let (_, tail) = state_parts(arg0.as_ptr());
            if flag0 {
                tail.group = pg_call(|| sift_agg_rows_totals_new(tail.gcx.as_mut(), tail.spec.as_ref()))?.cast();
            } else if flag1 {
                pg_call(|| sift_agg_par_node_rows(tail.par.cast(), tail.rows.cast(), &raw mut tail.stats))?;
            } else {
                tail.rows = pg_call(|| sift_agg_rows_new(tail.gcx.as_mut(), tail.spec.as_ref()))?.cast();
            }
        }
        Ok(())
    })
}

pub(super) fn sift_ca_row_batch(arg0: &SiftAggState, arg1: &PgExecutorState, err: &mut SiftErrBuf) -> SiftStatus {
    run_err(err, || {
        // SAFETY: `arg0` and `arg1` are live.
        unsafe {
            let (css, tail) = state_parts(arg0.as_ptr());
            let tlist = (*css.ss.ps.plan.cast::<CustomScan>()).custom_scan_tlist;
            tail.row_batch = pg_call(|| {
                sift_agg_row_batch_new(
                    PgRef::from_raw(tail.gcx),
                    tail.spec.as_ref(),
                    PgRef::from_raw(tlist.cast()),
                    PgRef::from_raw(arg1.as_ptr()),
                )
            })?
            .cast();
        }
        Ok(())
    })
}

pub(super) fn sift_ca_star_open(arg0: &SiftAggState, index1: &mut i32, oid1: u32, err: &mut SiftErrBuf) -> SiftStatus {
    run_err(err, || {
        // SAFETY: `tail.star` is a live `CSiftAggStarRun`.
        unsafe {
            let (_, tail) = state_parts(arg0.as_ptr());
            *index1 = pg_call(|| sift_agg_star_open(tail.star.cast(), oid1, 1))? as i32;
        }
        Ok(())
    })
}

pub(super) fn sift_ca_bind_star(
    flag0: bool,
    arg0: &SiftAggState,
    arg1: Option<&PgExecutorState>,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    run_err(err, || {
        // SAFETY: `arg0` and `arg1` are live.
        unsafe {
            let (_, tail) = state_parts(arg0.as_ptr());
            if flag0 {
                let estate =
                    &*arg1.ok_or_else(|| SiftError::invariant("missing executor state"))?.as_ptr().cast::<EState>();
                pg_call(|| {
                    sift_agg_scope_route_bind_star(
                        tail.spec.cast(),
                        tail.sources.cast(),
                        tail.nsources,
                        tail.star,
                        estate.es_snapshot.cast(),
                        estate.es_query_cxt.cast(),
                    );
                })?;
            } else {
                pg_call(|| sift_agg_scope_route_clear_star(tail.spec.cast(), tail.sources.cast(), tail.nsources))?;
            }
        }
        Ok(())
    })
}

pub(super) fn sift_ca_finish(
    flag0: bool,
    arg0: &SiftAggState,
    arg1: Option<&PgExecutorState>,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    run_err(err, || {
        // SAFETY: `arg0` and `arg1` are live.
        unsafe {
            if flag0 {
                pg_call(|| exec_star_finish(PgRef::from_raw(arg0.as_ptr().cast())))?;
            } else {
                let snap =
                    (*arg1.ok_or_else(|| SiftError::invariant("missing executor state"))?.as_ptr().cast::<EState>())
                        .es_snapshot;
                pg_call(|| {
                    exec_agg_scan(PgRef::from_raw(arg0.as_ptr().cast()), snap.cast::<sift_abi::HostSnap>().as_ref())
                })?;
            }
        }
        Ok(())
    })
}

pub(super) fn sift_ca_topk(
    flag0: bool,
    arg0: &SiftAggState,
    arg1: Option<&PgExecutorState>,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    run_err(err, || {
        // SAFETY: `arg0` and `arg1` are live.
        unsafe {
            let (css, tail) = state_parts(arg0.as_ptr());
            let slot = css.ss.ss_ScanTupleSlot;
            let td = (*slot).tts_tupleDescriptor;
            if flag0 {
                let ecx = css.ss.ps.ps_ExprContext;
                tail.topk = pg_call(|| sift_agg_topk_run_new(tail.gcx, tail.spec, td.cast()))?.cast();
                pg_call(|| {
                    sift_agg_topk_run_groups(
                        tail.topk.cast::<sift_pg_agg_exec::topn::topk_run::CSiftAggTopKRun>().as_mut(),
                        tail.group.as_mut(),
                        css.ss.ps.qual.as_mut(),
                        ecx.cast::<PgExprContext>().as_mut(),
                        slot.cast::<HostSlot>().as_mut(),
                    );
                })?;
            } else {
                let snap =
                    (*arg1.ok_or_else(|| SiftError::invariant("missing executor state"))?.as_ptr().cast::<EState>())
                        .es_snapshot;
                tail.sweep = pg_call(|| {
                    sift_agg_order_sweep(
                        PgRef::from_raw(tail.spec),
                        PgRef::from_raw(tail.sources.cast()),
                        tail.nsources,
                        PgRef::from_raw(snap.cast()),
                        PgRef::from_raw((&raw mut tail.stats).cast()),
                        PgRef::from_raw(td.cast()),
                    )
                })?
                .map_or(ptr::null_mut(), |p| p.as_ptr().cast());
            }
        }
        Ok(())
    })
}

pub(super) fn sift_ca_estimate(
    arg0: &SiftAggState,
    arg1: PgRef<'_, ParallelContext>,
    value0: &mut u64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    run_err(err, || {
        // SAFETY: `tail.par` and `arg1` are live.
        unsafe {
            let (_, tail) = state_parts(arg0.as_ptr());
            *value0 = pg_call(|| sift_agg_par_node_estimate(tail.par.cast(), arg1.as_ptr()))? as u64;
        }
        Ok(())
    })
}

pub(super) fn sift_ca_next(
    flag0: &mut bool,
    flag1: bool,
    flag2: bool,
    arg0: &SiftAggState,
    arg1: Option<&HostSlot>,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    run_err(err, || {
        // SAFETY: `arg0` and `arg1` are live during scan emission.
        unsafe {
            let (css, tail) = state_parts(arg0.as_ptr());
            *flag0 = if flag1 {
                let sl =
                    &*arg1.ok_or_else(|| SiftError::invariant("missing scan slot"))?.as_ptr().cast::<TupleTableSlot>();
                pg_call(|| sift_agg_par_node_next(tail.par.cast(), sl.tts_values.cast(), sl.tts_isnull))?
            } else if flag2 {
                pg_call(|| exec_next_part(PgRef::from_raw(arg0.as_ptr().cast())))?
            } else {
                let slot = arg1.ok_or_else(|| SiftError::invariant("missing scan slot"))?;
                let tlist = (*css.ss.ps.plan.cast::<CustomScan>()).custom_scan_tlist;
                let snap = (*css.ss.ps.state).es_snapshot;
                pg_call(|| {
                    sift_agg_row_batch_next(
                        tail.row_batch.cast::<sift_pg_agg_exec::topn::row_batch::CSiftAggRowBatch>().as_mut(),
                        PgRef::from_raw(tail.rows.cast()),
                        PgRef::from_raw(tail.spec),
                        PgRef::from_raw(tail.sources),
                        PgRef::from_raw(tail.totals),
                        PgRef::from_raw(tail.totals_null),
                        PgRef::from_raw(tlist.cast()),
                        PgRef::from_raw(snap.cast()),
                        PgRef::from_raw(&raw mut tail.stats),
                        PgRef::from_raw(slot.as_ptr()),
                    )
                })?
            };
        }
        Ok(())
    })
}

pub(super) fn sift_ca_order(
    flag0: &mut bool,
    flag1: bool,
    flag2: bool,
    arg0: &SiftAggState,
    arg1: &HostSlot,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    run_err(err, || {
        // SAFETY: `arg0` and `arg1` are live during ordered/topk output.
        unsafe {
            let (_, tail) = state_parts(arg0.as_ptr());
            *flag0 = if flag1 {
                tail.order = pg_call(|| {
                    sift_agg_order_run(
                        tail.gcx,
                        tail.spec.cast(),
                        arg1.as_ptr(),
                        tail.sweep.cast(),
                        Some(sift_pg_agg_exec::abi::pg_leaves::fn_ptr(
                            sift_ca_agg_group_next as *const () as *const u8,
                        )),
                        arg0.as_ptr().cast(),
                    )
                })?
                .cast();
                true
            } else if flag2 {
                let sl = &*arg1.as_ptr().cast::<TupleTableSlot>();
                pg_call(|| sift_agg_topk_run_next(tail.topk.cast(), sl.tts_values.cast(), sl.tts_isnull))?
            } else {
                pg_call(|| sift_agg_order_next(tail.order.cast(), arg1.as_ptr()))?
            };
        }
        Ok(())
    })
}

pub(super) fn sift_ca_fallback<'a>(
    arg0: &'a SiftAggState,
    arg2: &mut Option<PgRef<'a, HostSlot>>,
    arg3: &mut Option<PgRef<'a, HostSlot>>,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    run_err(err, || {
        // SAFETY: `tail.fallback` is a live `PlanState`.
        unsafe {
            let (css, tail) = state_parts(arg0.as_ptr());
            let fb = tail.fallback.cast::<PlanState>();
            let raw = pg_call(|| (*fb).ExecProcNode.map_or(ptr::null_mut(), |f| f(fb)))?;
            *arg3 = PgRef::from_raw(raw.cast());
            let non_empty = !raw.is_null() && (u32::from((*raw).tts_flags) & TTS_FLAG_EMPTY as u32) == 0;
            *arg2 = if non_empty {
                let dst = if !css.ss.ps.ps_ProjInfo.is_null() {
                    (*css.ss.ps.ps_ProjInfo).pi_state.resultslot
                } else {
                    css.ss.ss_ScanTupleSlot
                };
                PgRef::from_raw(pg_call(|| ExecCopySlot(dst, raw))?.cast())
            } else {
                None
            };
        }
        Ok(())
    })
}

pub(super) unsafe fn sift_ca_rescan_node<'a>(
    flag0: bool,
    flag1: bool,
    flag2: bool,
    arg0: Option<&'a SiftAggState>,
    arg1: *mut PlanState,
    arg2: &mut Option<&'a HostSlot>,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    run_err(err, || {
        // SAFETY: caller selects the matching live pointer variant for the operation.
        unsafe {
            if flag0 {
                let st = arg0.ok_or_else(|| SiftError::invariant("missing agg state"))?;
                let (css, tail) = state_parts(st.as_ptr());
                pg_call(|| sift_agg_rescan_child((&raw mut css.ss.ps).cast(), tail.pg_fallback.cast()))?;
            } else if flag1 {
                pg_call(|| ExecEndNode(arg1))?;
            } else if flag2 {
                let slot = pg_call(|| (*arg1).ExecProcNode.map_or(ptr::null_mut(), |f| f(arg1)))?;
                *arg2 = slot.cast::<HostSlot>().as_ref();
            } else {
                let slot = arg2.map_or(ptr::null_mut(), |s| s.as_ptr());
                pg_call(|| {
                    sift_pipe_batch_append_slot(arg1.cast::<CSiftPipeBatch>().as_mut(), PgRef::from_raw(slot.cast()))
                })?;
            }
        }
        Ok(())
    })
}

pub(super) fn sift_ca_end(flag0: bool, flag1: bool, arg0: &SiftAggState, err: &mut SiftErrBuf) -> SiftStatus {
    run_err(err, || {
        // SAFETY: `arg0` is a live `SiftAggState`.
        unsafe {
            let (_, tail) = state_parts(arg0.as_ptr());
            if flag0 {
                pg_call(|| sift_agg_par_node_end(tail.par.cast()))?;
            } else if flag1 {
                pg_call(|| sift_agg_order_end(tail.order.cast()))?;
            } else {
                pg_call(|| {
                    sift_agg_row_batch_end(
                        tail.row_batch.cast::<sift_pg_agg_exec::topn::row_batch::CSiftAggRowBatch>().as_mut(),
                    );
                })?;
            }
        }
        Ok(())
    })
}

pub(super) fn sift_ca_fuse_params(
    flag0: &mut bool,
    arg0: &SiftAggState,
    arg1: &PgExecutorState,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    run_err(err, || {
        // SAFETY: `arg0` and `arg1` are live.
        unsafe {
            let (css, _) = state_parts(arg0.as_ptr());
            *flag0 = pg_call(|| {
                sift_agg_fuse_const_params(PgRef::from_raw(arg1.as_ptr()), PgRef::from_raw(css.ss.ps.plan))
            })?;
        }
        Ok(())
    })
}

pub(super) fn sift_ca_explain_info<'a>(
    flag0: &mut bool,
    flag1: &mut bool,
    flag2: &mut bool,
    flag3: &mut bool,
    arg0: &mut &'a SiftAggState,
    arg1: &mut Option<&'a CSiftAggSpec>,
    index0: &mut i32,
    index1: &mut i32,
) -> SiftStatus {
    // SAFETY: `*arg0` is a live `SiftAggState`.
    unsafe {
        let (css, tail) = state_parts((*arg0).as_ptr());
        let pl = css.ss.ps.plan;
        let ps = if !css.ss.ps.state.is_null() { (*css.ss.ps.state).es_plannedstmt } else { ptr::null_mut() };
        let mut ok = true;
        for k in 0..tail.nsources.max(0) as usize {
            if !ok {
                break;
            }
            let src = &*tail.sources.add(k);
            let zone = (*src.ops).zone;
            ok = !zone.is_null()
                && !(*zone).scan_arms.is_null()
                && (!src.index.is_null()
                    || (*zone).table_json
                    || !agg_node_has_extern_param(PgRef::from_raw((*src.spec).indexqual.cast())));
        }
        *arg1 = tail.spec.as_ref();
        *index0 = 0;
        *index1 = tail.nsources;
        *flag0 = !ps.is_null()
            && (*ps).planTree == pl
            && (*ps).subplans.is_null()
            && (*pl).initPlan.is_null()
            && (*pl).lefttree.is_null()
            && (*pl).righttree.is_null()
            && (*pl.cast::<CustomScan>()).custom_plans.is_null();
        *flag1 = tail.nsources > 0
            && !(*(*tail.sources).ops).jsonb.is_null()
            && !(*(*(*tail.sources).ops).jsonb).unnest_arms.is_null();
        *flag2 = !tail.star.is_null();
        *flag3 = ok;
    }
    SiftStatus::Ok
}

pub(super) fn sift_ca_explain_only(
    flag0: bool,
    arg0: &SiftAggState,
    arg1: &PgExecutorState,
    index1: i32,
    value0: u64,
    value1: u64,
    oid1: u32,
) -> SiftStatus {
    // SAFETY: `arg0` and `arg1` are live.
    unsafe {
        let (css, tail) = state_parts(arg0.as_ptr());
        let sp = &*tail.spec;
        let estate = &*arg1.as_ptr().cast::<EState>();
        let pl = &*css.ss.ps.plan;
        tail.explain_only = (index1 & EXEC_FLAG_EXPLAIN_ONLY as i32) != 0;
        tail.arm = core::mem::zeroed();
        tail.arm.owner = arg0.as_ptr().cast();
        tail.arm.indexoid = sp.relid;
        tail.arm.is_table = sp.source_is_table(0);
        tail.arm.nparts = sp.parts.count();
        tail.arm.parts_sig = value0;
        tail.arm.snap = estate.es_snapshot.cast();
        tail.arm.scan_sig = value1;
        tail.arm.parallel = pl.parallel_aware;
        tail.arm.param_exec = !pl.extParam.is_null() && flag0;
        tail.arm.unnest = sp.ext.as_ref().is_some_and(|x| x.unnest);
        tail.arm.raise_mask = oid1 as u8;
    }
    SiftStatus::Ok
}

pub(super) fn sift_ca_clear(arg0: &SiftAggState) -> SiftStatus {
    // SAFETY: `arg0` is a live `SiftAggState`.
    unsafe {
        let (_, tail) = state_parts(arg0.as_ptr());
        if tail.path_avgs != 0 {
            tail.fallback = ptr::null_mut();
            tail.path_avgs_checked = false;
        }
        tail.rows = ptr::null_mut();
        tail.gpu = core::mem::zeroed();
        tail.part_at = 0;
        tail.ran = false;
        tail.star_passes = 0;
        tail.star_shared = 0;
        tail.star_multipass = false;
        tail.topk = ptr::null_mut();
        tail.order = ptr::null_mut();
        tail.sweep = ptr::null_mut();
        tail.stats = FromZeros::new_zeroed();
        tail.arm.cohort = ptr::null_mut();
        tail.arm.detached = true;
    }
    SiftStatus::Ok
}

pub(super) fn sift_ca_execution<'a>(
    flag0: &mut bool,
    flag1: &mut bool,
    flag2: &mut bool,
    flag3: &mut bool,
    flag4: &mut bool,
    arg0: &mut &'a SiftAggState,
    arg1: &mut Option<PgRef<'a, CSiftAggSpec>>,
    arg2: &mut Option<PgRef<'a, PlanState>>,
    arg3: &mut Option<PgRef<'a, SiftAggParNode>>,
    arg4: &mut Option<PgRef<'a, SiftAggBudget>>,
    arg5: &mut Option<&'a SiftAggStarRun>,
    arg6: &mut Option<PgRef<'a, SiftAggSweep>>,
    arg7: &mut Option<PgRef<'a, PlanState>>,
    index0: &mut i32,
    index1: &mut i32,
    index2: &mut i32,
) -> SiftStatus {
    // SAFETY: `*arg0` is a live `SiftAggState`.
    unsafe {
        let (css, tail) = state_parts((*arg0).as_ptr());
        *arg1 = PgRef::from_raw(tail.spec);
        *arg2 = PgRef::from_raw(tail.fallback.cast());
        *arg3 = PgRef::from_raw(tail.par.cast());
        *arg4 = PgRef::from_raw(tail.exec_budget.cast());
        *arg5 = tail.star.cast::<SiftAggStarRun>().as_ref();
        *arg6 = PgRef::from_raw(tail.sweep.cast());
        *arg7 = PgRef::from_raw(tail.pg_fallback.cast());
        *index0 = tail.nsources;
        *index1 = tail.eflags;
        *index2 = tail.path_avgs;
        *flag0 = tail.ran;
        *flag1 = tail.route_deferred;
        *flag2 = tail.arm.detached;
        *flag3 = (*css.ss.ps.plan).parallel_aware;
        *flag4 = !tail.arm.owner.is_null();
    }
    SiftStatus::Ok
}

pub(super) fn sift_ca_outputs<'a>(
    arg0: &mut &'a SiftAggState,
    arg1: &mut Option<PgRef<'a, SiftAggParNode>>,
    arg2: &mut Option<PgRef<'a, SiftAggTopKRun>>,
    arg3: &mut Option<PgRef<'a, SiftAggRows>>,
    arg4: &mut Option<PgRef<'a, SiftAggOrder>>,
    arg5: &mut Option<PgRef<'a, SiftAggRowBatch>>,
    arg6: &mut Option<PgRef<'a, SiftAggGroup>>,
    index0: &mut i32,
    index1: &mut i32,
) -> SiftStatus {
    // SAFETY: `*arg0` is a live `SiftAggState`.
    unsafe {
        let (_, tail) = state_parts((*arg0).as_ptr());
        *arg1 = PgRef::from_raw(tail.par.cast());
        *arg2 = PgRef::from_raw(tail.topk.cast());
        *arg3 = PgRef::from_raw(tail.rows.cast());
        *arg4 = PgRef::from_raw(tail.order.cast());
        *arg5 = PgRef::from_raw(tail.row_batch.cast());
        *arg6 = PgRef::from_raw(tail.group.cast());
        *index0 = 0;
        *index1 = tail.nsources;
    }
    SiftStatus::Ok
}

pub(super) fn sift_ca_release<'a>(
    arg0: &'a SiftAggState,
    arg1: &mut Option<PgRef<'a, HostMemCtx>>,
    arg2: &mut Option<PgRef<'a, HostMemCtx>>,
) -> SiftStatus {
    // SAFETY: `arg0` is a live `SiftAggState`.
    unsafe {
        let (_, tail) = state_parts(arg0.as_ptr());
        *arg1 = PgRef::from_raw(tail.gcx);
        *arg2 = PgRef::from_raw(tail.rcx);
        tail.gcx = ptr::null_mut();
        tail.rcx = ptr::null_mut();
        tail.group = ptr::null_mut();
        tail.row_batch = ptr::null_mut();
    }
    SiftStatus::Ok
}

pub(super) fn sift_ca_keys<'a>(
    arg0: &mut &'a SiftAggState,
    arg1: &mut Option<PgRef<'a, CSiftAggSpec>>,
    arg2: &mut Option<McxtRef<'a>>,
    arg3: &mut Option<McxtRef<'a>>,
    index0: &mut i32,
    index1: &mut i32,
) -> SiftStatus {
    // SAFETY: `*arg0` is a live `SiftAggState`.
    unsafe {
        let (css, tail) = state_parts((*arg0).as_ptr());
        *arg1 = PgRef::from_raw(tail.spec);
        *arg2 = tail.rtkeys_cx.as_ref();
        *arg3 = (*css.ss.ps.state).es_query_cxt.cast::<HostMemCtx>().as_ref();
        *index0 = 0;
        *index1 = tail.nsources;
    }
    SiftStatus::Ok
}

pub(super) fn sift_ca_source_info<'a>(
    arg0: &mut &'a SiftAggState,
    arg1: &mut Option<PgRef<'a, CSiftAggSpec>>,
    index0: &mut i32,
    index1: &mut i32,
    index2: &mut i32,
    input_s1: i32,
) -> SiftStatus {
    // SAFETY: `input_s1` indexes `tail.sources`.
    unsafe {
        let (_, tail) = state_parts((*arg0).as_ptr());
        let src = &*tail.sources.add(input_s1 as usize);
        *arg1 = PgRef::from_raw(src.spec.cast_mut());
        *index0 = 0;
        *index1 = 0;
        *index2 = src.nrt;
    }
    SiftStatus::Ok
}

pub(super) fn sift_ca_set_keys(arg0: &SiftAggState, arg1: Option<&HostMemCtx>) -> SiftStatus {
    // SAFETY: `arg0` is a live `SiftAggState`.
    unsafe {
        state_parts(arg0.as_ptr()).1.rtkeys_cx = arg1.map_or(ptr::null_mut(), |c| c.as_ptr());
    }
    SiftStatus::Ok
}

pub(super) fn sift_ca_sources<'a>(
    arg0: &'a SiftAggState,
    arg1: &mut Option<&'a CSiftAggSpec>,
    index1: i32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    run_err(err, || {
        // SAFETY: allocates `max(index1, 1)` zeroed `CSiftAggScanSrc` in the current memory context.
        unsafe {
            let (_, tail) = state_parts(arg0.as_ptr());
            tail.nsources = index1;
            let count = index1.max(1) as usize;
            tail.sources = pg_call(|| palloc0(count * size_of::<CSiftAggScanSrc>()))?.cast();
            *arg1 = tail.spec.as_ref();
        }
        Ok(())
    })
}

pub(super) fn sift_ca_entered(arg0: &SiftAggState) -> SiftStatus {
    // SAFETY: `arg0` is a live `SiftAggState`.
    unsafe {
        state_parts(arg0.as_ptr()).1.source_entered = true;
    }
    SiftStatus::Ok
}

pub(super) fn sift_ca_scan_route(enabled: bool, deferred: &mut bool, state: &SiftAggState) -> SiftStatus {
    // SAFETY: `state` and `tail.spec` are live.
    unsafe {
        let (_, tail) = state_parts(state.as_ptr());
        let route = (*tail.spec).route.cast::<sift_pg_agg_exec::shared::plan::scope_route_cache::CSiftAggScopeRoute>();
        *deferred = enabled && !route.is_null() && !(*route).keys.is_null();
        if *deferred {
            tail.route_deferred = true;
        }
    }
    SiftStatus::Ok
}

pub(super) fn sift_ca_avgs(arg0: &SiftAggState, index1: i32) -> SiftStatus {
    // SAFETY: `arg0` is a live `SiftAggState`.
    unsafe {
        state_parts(arg0.as_ptr()).1.path_avgs = index1;
    }
    SiftStatus::Ok
}

pub(super) fn sift_ca_ran(arg0: &SiftAggState, arg1: &HostMemCtx, arg2: &HostMemCtx) -> SiftStatus {
    // SAFETY: `arg0` is a live `SiftAggState`.
    unsafe {
        let (_, tail) = state_parts(arg0.as_ptr());
        tail.ran = true;
        tail.rcx = arg1.as_ptr();
        tail.gcx = arg2.as_ptr();
    }
    SiftStatus::Ok
}

pub(super) fn sift_ca_keep_ctx(
    flag0: &mut bool,
    arg0: &SiftAggState,
    arg1: &PgExecutorState,
    index1: i32,
) -> SiftStatus {
    // SAFETY: `index1` indexes `tail.sources`.
    unsafe {
        let (_, tail) = state_parts(arg0.as_ptr());
        (*tail.sources.add(index1 as usize)).keep_cx = (*arg1.as_ptr().cast::<EState>()).es_query_cxt.cast();
        *flag0 = spec_has_out_from(&*tail.spec, SAGG_OUT_HEAP);
    }
    SiftStatus::Ok
}

pub(super) fn sift_ca_skipped<'a>(
    flag0: &mut bool,
    arg0: &mut &'a SiftAggState,
    arg1: &mut Option<PgRef<'a, CSiftAggGroup>>,
    arg2: &mut Option<PgRef<'a, CSiftAggSpec>>,
    arg3: &mut Option<McxtRef<'a>>,
    value0: &mut u64,
) -> SiftStatus {
    // SAFETY: `*arg0` is a live `SiftAggState`.
    unsafe {
        let (_, tail) = state_parts((*arg0).as_ptr());
        let sp = &*tail.spec;
        *arg1 = PgRef::from_raw(tail.group.cast());
        *arg2 = PgRef::from_raw(tail.spec);
        *arg3 = tail.gcx.as_ref();
        *value0 = tail.stats.rows_skipped;
        *flag0 = spec_has_out_from(sp, SAGG_OUT_HEAP) || spec_has_out_from(sp, SAGG_OUT_DIM_HEAP);
    }
    SiftStatus::Ok
}

pub(super) unsafe fn sift_ca_totals(arg0: *mut SiftAggState, arg1: *mut u64, arg2: *mut bool) -> SiftStatus {
    // SAFETY: `arg0` is a live `SiftAggState`.
    unsafe {
        let (_, tail) = state_parts(arg0);
        tail.totals = arg1;
        tail.totals_null = arg2;
    }
    SiftStatus::Ok
}

pub(super) unsafe fn sift_ca_values(
    arg0: &mut *mut SiftAggState,
    arg1: &mut *mut PgNode,
    arg2: &mut *mut u64,
    arg3: &mut *mut bool,
    arg4: &mut *mut SiftAggGroup,
    arg5: &mut *mut u64,
    arg6: &mut *mut bool,
    input_p1: *mut HostSlot,
) -> SiftStatus {
    // SAFETY: `*arg0` and `input_p1` are live.
    unsafe {
        let (_, tail) = state_parts(*arg0);
        let slot = &*input_p1.cast::<TupleTableSlot>();
        *arg0 = ptr::null_mut();
        *arg1 = ptr::null_mut();
        *arg2 = slot.tts_values.cast();
        *arg3 = slot.tts_isnull;
        *arg4 = tail.group.cast();
        *arg5 = tail.totals;
        *arg6 = tail.totals_null;
    }
    SiftStatus::Ok
}

pub(super) fn sift_ca_deferred(arg0: &SiftAggState) -> SiftStatus {
    // SAFETY: `arg0` is a live `SiftAggState`.
    unsafe {
        state_parts(arg0.as_ptr()).1.route_deferred = false;
    }
    SiftStatus::Ok
}

pub(super) fn sift_ca_done<'a>(
    flag0: &mut bool,
    arg0: &mut &'a SiftAggState,
    arg1: &mut Option<&'a CSiftAggScanStats>,
) -> SiftStatus {
    // SAFETY: `*arg0` is a live `SiftAggState`.
    unsafe {
        let (_, tail) = state_parts((*arg0).as_ptr());
        *arg1 = Some(&tail.stats);
        *flag0 = tail.ran;
    }
    SiftStatus::Ok
}
