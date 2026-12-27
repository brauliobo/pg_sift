//! CustomExec / batch / group callbacks for Sift Aggregate node.

use core::ffi::{c_int, c_void};
use core::ptr;

use crate::plan::host::client::slot_has_row;
use sift_abi::HostMemCtx;
use sift_host::SiftError;

use crate::plan::join::batch_pipe::{
    CSiftPipeBatch, sift_pipe_batch_finalize, sift_pipe_batch_reset,
};
use crate::plan::node::driver::{
    exec_begin_run, exec_bind_params_run, exec_end_run, exec_par_estimate_run,
    exec_project_row_out, exec_rescan_run, exec_run_run,
};
use sift_pg_agg_abi::agg::{CSiftAggScanStats, CSiftAggSpec};
use sift_pg_agg_abi::externs::{
    sift_cpg_mcxt_current as sift_r3_mcxt_current, sift_cpg_mcxt_switch as sift_r3_mcxt_switch,
};
use sift_pg_agg_abi::group::CSiftAggGroup;

use super::{CoreAArgs, SIFT_VEC_LEN, ca_op, rs_out, rs_void};
use crate::plan::group::node::sift_agg_group_next;
use crate::plan::node::scan::agg_parallel;

/* ---- Public & CustomExec callbacks ---- */

pub unsafe extern "C" fn exec_agg_bind_params(st: *mut c_void) {
    rs_void(|| exec_bind_params_run(st));
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ca_agg_begin(node: *mut c_void, estate: *mut c_void, eflags: c_int) {
    rs_void(|| exec_begin_run(node, estate, eflags));
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ca_agg_group_next(arg: *mut c_void, slot: *mut c_void) -> bool {
    rs_out(|| {
        let snap = crate::plan::node::snapshot::aggregate(arg)?;
        if agg_parallel(arg, snap.parallel)? {
            let pn = super::ca_call_b(35, 7, 5, arg, slot, false, true)?;
            return Ok(pn.b[0]);
        }
        let sl = crate::plan::node::snapshot::result_slot(arg, slot)?;
        let vals = sl.values.cast::<usize>();
        let nulls = sl.nulls.cast::<bool>();
        let mut grp = sl.group.cast::<CSiftAggGroup>();
        while !unsafe { sift_agg_group_next(grp, vals, nulls) } {
            let mut np = CoreAArgs::default();
            np.w[0] = 7;
            np.s[0] = 5;
            np.b[2] = true;
            np.p[0] = arg;
            ca_op(35, &mut np)?;
            if !np.b[0] {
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
    rs_out(|| {
        let n0 = crate::plan::node::snapshot::scan_node(ss)?;
        let slot = n0.slot;
        let snap = crate::plan::node::snapshot::aggregate(ss)?;
        let spec = unsafe { &*snap.spec.cast::<CSiftAggSpec>() };
        if !snap.ran && (spec.rows || !agg_parallel(ss, snap.parallel)?) {
            exec_run_run(ss, n0.estate)?;
        }
        let mut rm = crate::plan::node::snapshot::run_state(ss)?;
        if spec.nord > 0 && rm.order.is_null() {
            let _ = super::ca_call_b(35, 7, 6, ss, slot, false, true)?;
            rm = super::snapshot::run_state(ss)?;
        }
        crate::plan::node::clear_slot(slot)?;
        let (_, _, ptm) = super::exec_slot_meta(ss, n0.estate, slot, n0.context)?;
        unsafe { sift_r3_mcxt_switch(ptm.cast::<HostMemCtx>()) };
        let got = if !rm.rows.is_null() {
            if !rm.batch.is_null() {
                let bn = crate::plan::node::snapshot::next_batch(ss, slot)?;
                bn.found
            } else {
                let rn = crate::plan::node::snapshot::next_row(ss)?;
                if rn.found {
                    let sl = crate::plan::node::snapshot::result_slot(ss, slot)?;
                    unsafe {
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
            let mut tn = CoreAArgs::default();
            tn.w[0] = 7;
            tn.s[0] = 6;
            tn.b[2] = true;
            tn.p[0] = ss;
            tn.p[1] = slot;
            ca_op(35, &mut tn)?;
            tn.b[0]
        } else if !rm.order.is_null() {
            let on = crate::plan::node::snapshot::next_ordered(ss, slot)?;
            on.found
        } else {
            unsafe { sift_ca_agg_group_next(ss, slot) }
        };
        if !got {
            return Ok(ptr::null_mut());
        }
        // SAFETY: The scan has populated every attribute in the virtual slot.
        Ok(unsafe { crate::plan::host::exec::runtime::ExecStoreVirtualTuple(slot) })
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ca_agg_exec(node: *mut c_void) -> *mut c_void {
    rs_out(|| {
        let old = unsafe { sift_r3_mcxt_current() };
        let res: Result<*mut c_void, SiftError> = (|| {
            let n0 = crate::plan::node::snapshot::scan_node(node)?;
            let mut snap = crate::plan::node::snapshot::aggregate(node)?;
            if snap.deferred {
                // route_deferred
                crate::plan::node::snapshot::clear_deferred(node)?;
                let mut rb = CoreAArgs::default();
                rb.w[0] = 6;
                rb.s[0] = 1;
                rb.b[0] = true;
                rb.p[0] = node;
                rb.s[1] = snap.flags;
                ca_op(35, &mut rb)?;
                for k in 0..snap.sources {
                    let mut sr = CoreAArgs::default();
                    sr.w[0] = 4;
                    sr.b[3] = true;
                    sr.p[0] = node;
                    sr.s[0] = k;
                    ca_op(35, &mut sr)?;
                }
            }
            if snap.path_avgs != 0 && !snap.ran && !agg_parallel(node, snap.parallel)? {
                exec_run_run(node, n0.estate)?;
                snap = crate::plan::node::snapshot::aggregate(node)?;
            }
            if !snap.fallback.is_null() {
                let fb = crate::plan::node::snapshot::fallback_slot(node)?;
                Ok(fb.slot)
            } else {
                let es = super::ca_call(32, 8, 1, node, ptr::null_mut())?;
                Ok(es.p[1])
            }
        })();
        unsafe { sift_r3_mcxt_switch(old) };
        res
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ca_agg_batch_next(
    ctx: *mut c_void,
    out: *mut CSiftPipeBatch,
) -> bool {
    rs_out(|| {
        unsafe { sift_pipe_batch_reset(out) };
        while usize::from(unsafe { (*out).nrows }) < SIFT_VEC_LEN {
            let slot = unsafe { sift_ca_agg_exec(ctx) };
            if !slot_has_row(slot) {
                break;
            }
            let mut ap = CoreAArgs::default();
            ap.w[0] = 7;
            ap.s[0] = 8;
            ap.p[0] = ctx;
            ap.p[1] = out.cast();
            ap.p[2] = slot;
            ca_op(35, &mut ap)?;
        }
        if unsafe { (*out).nrows } == 0 {
            return Ok(false);
        }
        unsafe { sift_pipe_batch_finalize(out) };
        Ok(true)
    })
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
