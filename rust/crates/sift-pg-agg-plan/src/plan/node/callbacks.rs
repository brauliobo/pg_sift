use super::{SIFT_VEC_LEN, rs_out, rs_void};
use crate::plan::group::node::sift_agg_group_next;
use crate::plan::host::client::slot_has_row;
use crate::plan::join::batch_pipe::{
    CSiftPipeBatch, sift_pipe_batch_finalize, sift_pipe_batch_reset,
};
use crate::plan::node::ca::{self, Request};
use crate::plan::node::driver::{
    exec_begin_run, exec_bind_params_run, exec_end_run, exec_par_estimate_run,
    exec_project_row_out, exec_rescan_run, exec_run_run,
};
use crate::plan::node::scan::agg_parallel;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::HostMemCtx;
use sift_abi::handles::{ParallelContext, ScanState};
use sift_host::SiftError;
use sift_pg_agg_abi::agg::{CSiftAggScanStats, CSiftAggSpec};
use sift_pg_agg_abi::externs::{
    sift_cpg_mcxt_current as sift_r3_mcxt_current, sift_cpg_mcxt_switch as sift_r3_mcxt_switch,
};
use sift_pg_agg_abi::group::CSiftAggGroup;
/* ---- Public & CustomExec callbacks ---- */
pub unsafe fn exec_agg_bind_params(st: *mut sift_abi::PgNode) {
    rs_void(|| exec_bind_params_run(st));
}
pub unsafe extern "C" fn sift_ca_agg_begin(
    node: *mut sift_abi::PgCustomScanState,
    estate: *mut sift_abi::PgExecutorState,
    eflags: c_int,
) {
    rs_void(|| exec_begin_run(node.cast(), estate, eflags));
}
pub unsafe extern "C" fn sift_ca_agg_group_next(
    arg: *mut c_void,
    slot: *mut sift_abi::HostSlot,
) -> bool {
    rs_out(|| {
        let snap = crate::plan::node::snapshot::aggregate(arg.cast())?;
        if agg_parallel(arg.cast(), snap.parallel)? {
            let pn =
                sift_pg_base::req!(ca::Next; state: arg.cast(), slot: slot.cast(), flag1: true)
                    .run()?;
            return Ok(pn.found);
        }
        let sl = crate::plan::node::snapshot::result_slot(arg.cast(), slot.cast())?;
        let vals = sl.values.cast::<usize>();
        let nulls = sl.nulls.cast::<bool>();
        let mut grp = sl.group.cast::<CSiftAggGroup>();
        while !unsafe { sift_agg_group_next(grp, vals, nulls) } {
            let np = sift_pg_base::req!(ca::Next; flag2: true, state: arg.cast()).run()?;
            if !np.found {
                return Ok(false);
            }
            let sl2 = crate::plan::node::snapshot::result_slot(arg.cast(), slot.cast())?;
            grp = sl2.group.cast::<CSiftAggGroup>();
        }
        Ok(true)
    })
}
pub unsafe extern "C" fn sift_ca_agg_next(ss: *mut ScanState) -> *mut sift_abi::HostSlot {
    unsafe {
        rs_out(|| {
            let n0 = crate::plan::node::snapshot::scan_node(ss.cast())?;
            let slot = n0.slot;
            let snap = crate::plan::node::snapshot::aggregate(ss.cast())?;
            let spec = &*snap.spec.cast::<CSiftAggSpec>();
            if !snap.ran && (spec.rows || !agg_parallel(ss.cast(), snap.parallel)?) {
                exec_run_run(ss.cast(), n0.estate.cast())?;
            }
            let mut rm = crate::plan::node::snapshot::run_state(ss.cast())?;
            if spec.nord > 0 && rm.order.is_null() {
                sift_pg_base::req!(ca::Order; state: ss.cast(), slot, flag1: true).execute()?;
                rm = super::snapshot::run_state(ss.cast())?;
            }
            crate::plan::node::clear_slot(slot.cast())?;
            let (_, _, ptm) =
                super::exec_slot_meta(ss.cast(), n0.estate.cast(), slot.cast(), n0.context)?;
            sift_r3_mcxt_switch(ptm.cast::<HostMemCtx>());
            let got = if !rm.rows.is_null() {
                if !rm.batch.is_null() {
                    let bn = crate::plan::node::snapshot::next_batch(ss.cast(), slot)?;
                    bn.found
                } else {
                    let rn = crate::plan::node::snapshot::next_row(ss.cast())?;
                    if rn.found {
                        let sl = crate::plan::node::snapshot::result_slot(ss.cast(), slot)?;
                        {
                            exec_project_row_out(
                                snap.spec.cast(),
                                rm.rows,
                                sl.totals.cast(),
                                sl.totals_null.cast(),
                                sl.values.cast(),
                                sl.nulls.cast(),
                            );
                        }
                        true
                    } else {
                        false
                    }
                }
            } else if !rm.topk.is_null() {
                let tn = sift_pg_base::req!(ca::Order; flag2: true, state: ss.cast(), slot: slot)
                    .run()?;
                tn.found
            } else if !rm.order.is_null() {
                let on = crate::plan::node::snapshot::next_ordered(ss.cast(), slot)?;
                on.found
            } else {
                sift_ca_agg_group_next(ss.cast(), slot.cast())
            };
            if !got {
                return Ok(ptr::null_mut());
            }
            Ok(crate::plan::host::exec::runtime::ExecStoreVirtualTuple(
                slot.cast(),
            ))
        })
        .cast()
    }
}
pub unsafe extern "C" fn sift_ca_agg_exec(
    node: *mut sift_abi::PgCustomScanState,
) -> *mut sift_abi::HostSlot {
    unsafe {
        rs_out(|| {
        let old = sift_r3_mcxt_current();
        let res: Result<*mut sift_abi::PgNode, SiftError> = (|| {
            let n0 = crate::plan::node::snapshot::scan_node(node.cast())?;
            let mut snap = crate::plan::node::snapshot::aggregate(node.cast())?;
            if snap.deferred {
                crate::plan::node::snapshot::clear_deferred(node.cast())?;
                sift_pg_base::req!(ca::Route; flag0: true, arg0: node.cast(), index1: snap.flags)
                    .execute()?;
                for k in 0..snap.sources {
                    sift_pg_base::req!(ca::Runtime; flag3: true, arg0: node.cast(), index0: k)
                        .execute()?;
                }
            }
            if snap.path_avgs != 0 && !snap.ran && !agg_parallel(node.cast(), snap.parallel)? {
                exec_run_run(node.cast(), n0.estate.cast())?;
                snap = crate::plan::node::snapshot::aggregate(node.cast())?;
            }
            if !snap.fallback.is_null() {
                let fb = crate::plan::node::snapshot::fallback_slot(node.cast())?;
                Ok(fb.slot)
            } else {
                let es = sift_pg_base::req!(ca::Scan; index0: 1, arg0: node.cast()).run()?;
                Ok(es.arg1)
            }
        })();
        sift_r3_mcxt_switch(old);
        res
    })
    .cast()
    }
}
pub unsafe extern "C" fn sift_ca_agg_batch_next(
    ctx: *mut c_void,
    out: *mut CSiftPipeBatch,
) -> bool {
    unsafe {
        rs_out(|| {
            sift_pipe_batch_reset(out);
            while usize::from((*out).nrows) < SIFT_VEC_LEN {
                let slot = sift_ca_agg_exec(ctx.cast());
                if !slot_has_row(slot.cast()) {
                    break;
                }
                let ap = ca::RescanNode {
                    arg0: ctx.cast(),
                    arg1: out.cast(),
                    arg2: slot.cast(),
                    ..Default::default()
                };
                ap.run()?;
            }
            if (*out).nrows == 0 {
                return Ok(false);
            }
            sift_pipe_batch_finalize(&mut *out);
            Ok(true)
        })
    }
}
pub unsafe extern "C" fn sift_ca_agg_end(node: *mut sift_abi::PgCustomScanState) {
    rs_void(|| {
        let st = crate::plan::node::snapshot::run_stats(node.cast())?;
        unsafe { exec_end_run(node.cast(), st.stats.cast::<CSiftAggScanStats>(), st.ran) }
    });
}
pub unsafe extern "C" fn sift_ca_agg_rescan(node: *mut sift_abi::PgCustomScanState) {
    rs_void(|| exec_rescan_run(node.cast()));
}
pub unsafe extern "C" fn sift_ca_agg_par_estimate(
    node: *mut sift_abi::PgCustomScanState,
    pcxt: *mut ParallelContext,
) -> usize {
    rs_out(|| exec_par_estimate_run(node.cast(), pcxt.cast()))
}
