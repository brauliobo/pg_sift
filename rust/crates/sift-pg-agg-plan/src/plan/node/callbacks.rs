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
use sift_host::SiftError;
use sift_pg_agg_abi::agg::{CSiftAggScanStats, CSiftAggSpec};
use sift_pg_agg_abi::externs::{
    sift_cpg_mcxt_current as sift_r3_mcxt_current, sift_cpg_mcxt_switch as sift_r3_mcxt_switch,
};
use sift_pg_agg_abi::group::CSiftAggGroup;
/* ---- Public & CustomExec callbacks ---- */
pub unsafe extern "C" fn exec_agg_bind_params(st: *mut c_void) {
    rs_void(|| exec_bind_params_run(st));
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ca_agg_begin(
    node: *mut c_void,
    estate: *mut sift_abi::PgExecutorState,
    eflags: c_int,
) {
    rs_void(|| exec_begin_run(node, estate, eflags));
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ca_agg_group_next(arg: *mut c_void, slot: *mut c_void) -> bool {
    rs_out(|| {
        let snap = crate::plan::node::snapshot::aggregate(arg)?;
        if agg_parallel(arg, snap.parallel)? {
            let pn = ca::Next {
                state: arg,
                slot,
                flag1: true,
                ..Default::default()
            }
            .run()?;
            return Ok(pn.found);
        }
        let sl = crate::plan::node::snapshot::result_slot(arg, slot)?;
        let vals = sl.values.cast::<usize>();
        let nulls = sl.nulls.cast::<bool>();
        let mut grp = sl.group.cast::<CSiftAggGroup>();
        while !unsafe { sift_agg_group_next(grp, vals, nulls) } {
            let mut np = ca::Next::default();
            np.flag2 = true;
            np.state = arg;
            np.execute()?;
            if !np.found {
                return Ok(false);
            }
            let sl2 = crate::plan::node::snapshot::result_slot(arg, slot)?;
            grp = sl2.group.cast::<CSiftAggGroup>();
        }
        Ok(true)
    })
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ca_agg_next(ss: *mut c_void) -> *mut c_void {
    unsafe {
        rs_out(|| {
            let n0 = crate::plan::node::snapshot::scan_node(ss)?;
            let slot = n0.slot;
            let snap = crate::plan::node::snapshot::aggregate(ss)?;
            let spec = &*snap.spec.cast::<CSiftAggSpec>();
            if !snap.ran && (spec.rows || !agg_parallel(ss, snap.parallel)?) {
                exec_run_run(ss, n0.estate.cast())?;
            }
            let mut rm = crate::plan::node::snapshot::run_state(ss)?;
            if spec.nord > 0 && rm.order.is_null() {
                ca::Order {
                    state: ss,
                    slot,
                    flag1: true,
                    ..Default::default()
                }
                .execute()?;
                rm = super::snapshot::run_state(ss)?;
            }
            crate::plan::node::clear_slot(slot.cast())?;
            let (_, _, ptm) = super::exec_slot_meta(ss, n0.estate.cast(), slot.cast(), n0.context)?;
            sift_r3_mcxt_switch(ptm.cast::<HostMemCtx>());
            let got = if !rm.rows.is_null() {
                if !rm.batch.is_null() {
                    let bn = crate::plan::node::snapshot::next_batch(ss, slot)?;
                    bn.found
                } else {
                    let rn = crate::plan::node::snapshot::next_row(ss)?;
                    if rn.found {
                        let sl = crate::plan::node::snapshot::result_slot(ss, slot)?;
                        exec_project_row_out(
                            snap.spec.cast(),
                            rm.rows,
                            sl.totals.cast(),
                            sl.totals_null.cast(),
                            sl.values.cast(),
                            sl.nulls.cast(),
                        );
                        true
                    } else {
                        false
                    }
                }
            } else if !rm.topk.is_null() {
                let mut tn = ca::Order::default();
                tn.flag2 = true;
                tn.state = ss;
                tn.slot = slot;
                tn.execute()?;
                tn.found
            } else if !rm.order.is_null() {
                let on = crate::plan::node::snapshot::next_ordered(ss, slot)?;
                on.found
            } else {
                sift_ca_agg_group_next(ss, slot)
            };
            if !got {
                return Ok(ptr::null_mut());
            }
            Ok(crate::plan::host::exec::runtime::ExecStoreVirtualTuple(
                slot.cast(),
            ))
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ca_agg_exec(node: *mut c_void) -> *mut c_void {
    unsafe {
        rs_out(|| {
            let old = sift_r3_mcxt_current();
            let res: Result<*mut c_void, SiftError> = (|| {
                let n0 = crate::plan::node::snapshot::scan_node(node)?;
                let mut snap = crate::plan::node::snapshot::aggregate(node)?;
                if snap.deferred {
                    crate::plan::node::snapshot::clear_deferred(node)?;
                    let mut rb = ca::Route::default();
                    rb.flag0 = true;
                    rb.arg0 = node;
                    rb.index1 = snap.flags;
                    rb.execute()?;
                    for k in 0..snap.sources {
                        let mut sr = ca::Runtime::default();
                        sr.flag3 = true;
                        sr.arg0 = node;
                        sr.index0 = k;
                        sr.execute()?;
                    }
                }
                if snap.path_avgs != 0 && !snap.ran && !agg_parallel(node, snap.parallel)? {
                    exec_run_run(node, n0.estate.cast())?;
                    snap = crate::plan::node::snapshot::aggregate(node)?;
                }
                if !snap.fallback.is_null() {
                    let fb = crate::plan::node::snapshot::fallback_slot(node)?;
                    Ok(fb.slot)
                } else {
                    let es = ca::Scan {
                        index0: 1,
                        arg0: node,
                        ..Default::default()
                    }
                    .run()?;
                    Ok(es.arg1)
                }
            })();
            sift_r3_mcxt_switch(old);
            res
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ca_agg_batch_next(
    ctx: *mut c_void,
    out: *mut CSiftPipeBatch,
) -> bool {
    unsafe {
        rs_out(|| {
            sift_pipe_batch_reset(out);
            while usize::from((*out).nrows) < SIFT_VEC_LEN {
                let slot = sift_ca_agg_exec(ctx);
                if !slot_has_row(slot.cast()) {
                    break;
                }
                let mut ap = ca::RescanNode::default();
                ap.arg0 = ctx;
                ap.arg1 = out.cast();
                ap.arg2 = slot;
                ap.execute()?;
            }
            if (*out).nrows == 0 {
                return Ok(false);
            }
            sift_pipe_batch_finalize(out);
            Ok(true)
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ca_agg_end(node: *mut c_void) {
    rs_void(|| {
        let st = crate::plan::node::snapshot::run_stats(node)?;
        unsafe { exec_end_run(node, st.stats.cast::<CSiftAggScanStats>(), st.ran) }
    });
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ca_agg_rescan(node: *mut c_void) {
    rs_void(|| exec_rescan_run(node));
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ca_agg_par_estimate(node: *mut c_void, pcxt: *mut c_void) -> usize {
    rs_out(|| exec_par_estimate_run(node, pcxt))
}
