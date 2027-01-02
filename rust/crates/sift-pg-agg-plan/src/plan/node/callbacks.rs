use super::{SIFT_VEC_LEN, rs_out, rs_void};
use crate::pg::NodeOpt;
use crate::plan::host::client::slot_has_row;
use crate::plan::join::batch_pipe::{CSiftPipeBatch, sift_pipe_batch_finalize, sift_pipe_batch_reset};
use crate::plan::node::ca::{self, NodeOp, ScanSlotOp};
use crate::plan::node::driver::{
    exec_begin_run, exec_bind_params_run, exec_end_run, exec_par_estimate_run, exec_rescan_run, exec_run_run,
};
use crate::plan::node::scan::agg_parallel;
use crate::plan::node::snapshot;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::handles::SiftAggState;
use sift_abi::{HostSlot, PgExecutorState};
use sift_host::SiftError;
use sift_pg_base::pg::PgMcxtGuard;
use sift_pg_base::pg::borrow::{PgRef, PgRefOpt};
use sift_pg_sys::pg::{ParallelContext, ScanState};

/* ---- Public & CustomExec callbacks ---- */
pub unsafe fn exec_agg_bind_params(st: NodeOpt<'_>) {
    rs_void(|| exec_bind_params_run(unsafe { &*st.as_ptr().cast::<SiftAggState>() }));
}

pub unsafe extern "C" fn sift_ca_agg_begin(
    node: *mut sift_abi::PgCustomScanState,
    estate: *mut PgExecutorState,
    eflags: c_int,
) {
    rs_void(|| unsafe { exec_begin_run(&*node.cast(), &*estate, eflags) });
}

pub extern "C" fn sift_ca_agg_group_next(
    arg: Option<PgRef<'_, SiftAggState>>,
    slot: Option<PgRef<'_, HostSlot>>,
) -> bool {
    let (Some(arg), Some(slot)) = (arg, slot) else { return false };
    rs_out(|| unsafe {
        let (st, slot) = (&*arg.as_ptr(), &*slot.as_ptr());
        if agg_parallel(st, ca::execution(st)?.parallel)? {
            return ca::next_row_op(true, false, st, Some(slot));
        }
        ca::next_group_row(st, slot)
    })
}

pub unsafe extern "C" fn sift_ca_agg_next(ss: *mut ScanState) -> *mut HostSlot {
    unsafe {
        rs_out(|| {
            let st = &*ss.cast::<SiftAggState>();
            let n0 = snapshot::scan_node(ss.cast())?;
            let slot = &*n0.slot.cast::<HostSlot>();
            let snap = ca::execution(st)?;
            let spec = snap.spec.ok_or_else(|| SiftError::invariant("missing aggregate spec"))?;
            if !snap.ran && ((*spec.as_ptr()).rows || !agg_parallel(st, snap.parallel)?) {
                exec_run_run(st, &*n0.estate.cast::<PgExecutorState>())?;
            }
            let mut rm = ca::outputs(st)?;
            if (*spec.as_ptr()).nord > 0 && !rm.ordered {
                ca::order_op(true, false, st, slot)?;
                rm = ca::outputs(st)?;
            }
            sift_pg_base::pg::executor::Slot::clear(slot)?;
            let ptm = sift_pg_base::pg::executor::ExprScope::row_memory(&*n0.context.cast::<sift_abi::PgExprContext>());
            let _mcxt = PgMcxtGuard::switch(ptm.as_ptr());
            let got = if let Some(rows) = rm.rows {
                if rm.batched {
                    ca::next_row_op(false, false, st, Some(slot))?
                } else if snapshot::next_row(st)? {
                    ca::project_row(st, slot, spec, rows)?;
                    true
                } else {
                    false
                }
            } else if rm.topk.is_some() {
                ca::order_op(false, true, st, slot)?
            } else if rm.ordered {
                ca::order_op(false, false, st, slot)?
            } else {
                sift_ca_agg_group_next(PgRef::from_raw(ss.cast()), PgRef::from_raw(slot.as_ptr()))
            };
            if !got {
                return Ok(ptr::null_mut());
            }
            Ok(crate::plan::host::exec::runtime::ExecStoreVirtualTuple(slot.as_ptr()))
        })
        .cast()
    }
}

pub unsafe extern "C" fn sift_ca_agg_exec(node: *mut sift_abi::PgCustomScanState) -> *mut HostSlot {
    unsafe {
        rs_out(|| {
            let st = &*node.cast::<SiftAggState>();
            let _mcxt = PgMcxtGuard::switch(ptr::null_mut());
            let n0 = snapshot::scan_node(node.cast())?;
            let mut snap = ca::execution(st)?;
            if snap.deferred {
                ca::mark_deferred(st)?;
                ca::route_scan(true, st, None, snap.flags)?;
                for k in 0..snap.sources {
                    ca::runtime(false, false, true, st, None, k)?;
                }
            }
            if snap.path_avgs != 0 && !snap.ran && !agg_parallel(st, snap.parallel)? {
                exec_run_run(st, &*n0.estate.cast::<PgExecutorState>())?;
                snap = ca::execution(st)?;
            }
            if snap.has_fallback { ca::fallback_slot(st) } else { ca::scan_slot(ScanSlotOp::ExecAggregate(&*node)) }
        })
        .as_ptr()
        .cast()
    }
}

pub extern "C" fn sift_ca_agg_batch_next(
    ctx: Option<PgRef<'_, c_void>>,
    out: Option<PgRef<'_, CSiftPipeBatch>>,
) -> bool {
    let (Some(ctx), Some(out)) = (ctx, out) else { return false };
    unsafe {
        rs_out(|| {
            let batch = &mut *out.as_ptr();
            sift_pipe_batch_reset(batch);
            while usize::from(batch.nrows) < SIFT_VEC_LEN {
                let slot = sift_ca_agg_exec(ctx.as_ptr().cast());
                if !slot_has_row(slot.cast()) {
                    break;
                }
                ca::node_op(NodeOp::AppendSlot(batch, &*slot))?;
            }
            if batch.nrows == 0 {
                return Ok(false);
            }
            sift_pipe_batch_finalize(batch)?;
            Ok(true)
        })
    }
}

pub unsafe extern "C" fn sift_ca_agg_end(node: *mut sift_abi::PgCustomScanState) {
    rs_void(|| unsafe {
        let st = &*node.cast::<SiftAggState>();
        let (ran, stats) = ca::run_done(st)?;
        exec_end_run(st, stats, ran)
    });
}

pub unsafe extern "C" fn sift_ca_agg_rescan(node: *mut sift_abi::PgCustomScanState) {
    rs_void(|| exec_rescan_run(unsafe { &*node.cast::<SiftAggState>() }));
}

pub unsafe extern "C" fn sift_ca_agg_par_estimate(
    node: *mut sift_abi::PgCustomScanState,
    pcxt: *mut ParallelContext,
) -> usize {
    rs_out(|| unsafe {
        let st = &*node.cast::<SiftAggState>();
        let pcxt = PgRef::from_raw(pcxt).ok_or_else(|| SiftError::invariant("missing parallel context"))?;
        let estate = snapshot::scan_node(node.cast())?.estate.cast::<PgExecutorState>().as_ref();
        exec_par_estimate_run(st, estate, pcxt)
    })
}
