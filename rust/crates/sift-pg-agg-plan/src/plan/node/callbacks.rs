use super::{SIFT_VEC_LEN, rs_out, rs_void};
use crate::plan::group::node::sift_agg_group_next;
use crate::plan::host::client::slot_has_row;
use crate::plan::join::batch_pipe::{CSiftPipeBatch, sift_pipe_batch_finalize, sift_pipe_batch_reset};
use crate::plan::node::ca::{self, NodeOp, ScanSlotOp};
use crate::plan::node::driver::{
    exec_begin_run, exec_bind_params_run, exec_end_run, exec_par_estimate_run, exec_project_row_out, exec_rescan_run,
    exec_run_run,
};
use crate::plan::node::scan::agg_parallel;
use crate::plan::node::snapshot;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::handles::SiftAggState;
use sift_abi::{HostMemCtx, HostSlot, PgExecutorState};
use sift_host::SiftError;
use sift_pg_base::pg::PgMcxtGuard;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_sys::pg::{ParallelContext, ScanState};

/* ---- Public & CustomExec callbacks ---- */
pub unsafe fn exec_agg_bind_params(st: *mut sift_abi::PgNode) {
    rs_void(|| exec_bind_params_run(unsafe { &*st.cast::<SiftAggState>() }));
}

pub unsafe extern "C" fn sift_ca_agg_begin(
    node: *mut sift_abi::PgCustomScanState,
    estate: *mut PgExecutorState,
    eflags: c_int,
) {
    rs_void(|| unsafe { exec_begin_run(&*node.cast(), &*estate, eflags) });
}

pub unsafe extern "C" fn sift_ca_agg_group_next(arg: *mut c_void, slot: *mut HostSlot) -> bool {
    rs_out(|| unsafe {
        let (st, slot) = (&*arg.cast::<SiftAggState>(), &*slot);
        if agg_parallel(st, ca::execution(st)?.parallel)? {
            return ca::next_row_op(true, false, st, Some(slot));
        }
        let sl = ca::values(st, slot)?;
        let (vals, nulls, mut grp) = (sl.values.cast::<usize>(), sl.nulls, sl.group);
        while !sift_agg_group_next(grp, vals, nulls) {
            if !ca::next_row_op(false, true, st, None)? {
                return Ok(false);
            }
            grp = ca::values(st, slot)?.group;
        }
        Ok(true)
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
            crate::plan::node::clear_slot(slot.as_ptr())?;
            let (_, _, ptm) = super::exec_slot_meta(&*n0.estate.cast(), slot, &*n0.context.cast())?;
            let _mcxt = PgMcxtGuard::switch(ptm.cast::<HostMemCtx>());
            let got = if let Some(rows) = rm.rows {
                if rm.batched {
                    ca::next_row_op(false, false, st, Some(slot))?
                } else if snapshot::next_row(st)? {
                    let sl = ca::values(st, slot)?;
                    exec_project_row_out(&*spec.as_ptr(), rows, sl.totals, sl.totals_null, sl.values, sl.nulls);
                    true
                } else {
                    false
                }
            } else if rm.topk.is_some() {
                ca::order_op(false, true, st, slot)?
            } else if rm.ordered {
                ca::order_op(false, false, st, slot)?
            } else {
                sift_ca_agg_group_next(ss.cast(), slot.as_ptr())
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
        .cast()
    }
}

pub unsafe extern "C" fn sift_ca_agg_batch_next(ctx: *mut c_void, out: *mut CSiftPipeBatch) -> bool {
    unsafe {
        rs_out(|| {
            let batch = &mut *out;
            sift_pipe_batch_reset(batch);
            while usize::from(batch.nrows) < SIFT_VEC_LEN {
                let slot = sift_ca_agg_exec(ctx.cast());
                if !slot_has_row(slot.cast()) {
                    break;
                }
                ca::node_op(NodeOp::AppendSlot(batch, &*slot))?;
            }
            if batch.nrows == 0 {
                return Ok(false);
            }
            sift_pipe_batch_finalize(batch);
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
