//! CustomExec / batch / group callbacks for Sift Aggregate node.

use core::ffi::{c_int, c_void};
use core::ptr;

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
use crate::plan::node::scan::{agg_parallel, st_snap};

/* ---- Public & CustomExec callbacks ---- */

#[unsafe(no_mangle)]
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
        let snap = st_snap(arg)?;
        if agg_parallel(arg, snap.p[3])? {
            let pn = super::ca_call_b(35, 7, 5, arg, slot, false, true)?;
            return Ok(pn.b[0]);
        }
        let sl = super::ca_call(35, 9, 17, arg, slot)?;
        let vals = sl.p[2].cast::<usize>();
        let nulls = sl.p[3].cast::<bool>();
        let mut grp = sl.p[4].cast::<CSiftAggGroup>();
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
            let sl2 = super::ca_call(35, 9, 17, arg, slot)?;
            grp = sl2.p[4].cast::<CSiftAggGroup>();
        }
        Ok(true)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ca_agg_next(ss: *mut c_void) -> *mut c_void {
    rs_out(|| {
        let n0 = super::ca_call(35, 0, 0, ss, ptr::null_mut())?;
        let slot = n0.p[3];
        let snap = st_snap(ss)?;
        let spec = unsafe { &*snap.p[1].cast::<CSiftAggSpec>() };
        if !snap.b[0] && (spec.rows || !agg_parallel(ss, snap.p[3])?) {
            exec_run_run(ss, n0.p[2])?;
        }
        let mut rm = super::ca_call(35, 9, 1, ss, ptr::null_mut())?;
        if spec.nord > 0 && rm.p[4].is_null() {
            let _ = super::ca_call_b(35, 7, 6, ss, slot, false, true)?;
            rm = super::ca_call(35, 9, 1, ss, ptr::null_mut())?;
        }
        let _ = super::ca_call(30, 6, 0, slot, ptr::null_mut())?;
        let (_, _, ptm) = super::exec_slot_meta(ss, n0.p[2], slot, n0.p[4])?;
        unsafe { sift_r3_mcxt_switch(ptm.cast::<HostMemCtx>()) };
        let got = if !rm.p[3].is_null() {
            if !rm.p[5].is_null() {
                let bn = super::ca_call(35, 7, 5, ss, slot)?;
                bn.b[0]
            } else {
                let rn = super::ca_call(35, 8, 9, ss, ptr::null_mut())?;
                if rn.b[0] {
                    let sl = super::ca_call(35, 9, 17, ss, slot)?;
                    unsafe {
                        exec_project_row_out(
                            snap.p[1].cast(),
                            rm.p[3],
                            sl.p[5].cast(),
                            sl.p[6].cast(),
                            sl.p[2].cast(),
                            sl.p[3].cast(),
                        );
                    }
                    true
                } else {
                    false
                }
            }
        } else if !rm.p[2].is_null() {
            let mut tn = CoreAArgs::default();
            tn.w[0] = 7;
            tn.s[0] = 6;
            tn.b[2] = true;
            tn.p[0] = ss;
            tn.p[1] = slot;
            ca_op(35, &mut tn)?;
            tn.b[0]
        } else if !rm.p[4].is_null() {
            let on = super::ca_call(35, 7, 6, ss, slot)?;
            on.b[0]
        } else {
            unsafe { sift_ca_agg_group_next(ss, slot) }
        };
        if !got {
            return Ok(ptr::null_mut());
        }
        let sv = super::ca_call(30, 6, 1, slot, ptr::null_mut())?;
        Ok(sv.p[1])
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ca_agg_exec(node: *mut c_void) -> *mut c_void {
    rs_out(|| {
        let old = unsafe { sift_r3_mcxt_current() };
        let res: Result<*mut c_void, SiftError> = (|| {
            let n0 = super::ca_call(35, 0, 0, node, ptr::null_mut())?;
            let mut snap = st_snap(node)?;
            if snap.b[1] {
                // route_deferred
                let _ = super::ca_call(35, 9, 18, node, ptr::null_mut())?;
                let mut rb = CoreAArgs::default();
                rb.w[0] = 6;
                rb.s[0] = 1;
                rb.b[0] = true;
                rb.p[0] = node;
                rb.s[1] = snap.s[1];
                ca_op(35, &mut rb)?;
                for k in 0..snap.s[0] {
                    let mut sr = CoreAArgs::default();
                    sr.w[0] = 4;
                    sr.b[3] = true;
                    sr.p[0] = node;
                    sr.s[0] = k;
                    ca_op(35, &mut sr)?;
                }
            }
            if snap.s[2] != 0 && !snap.b[0] && !agg_parallel(node, snap.p[3])? {
                exec_run_run(node, n0.p[2])?;
                snap = st_snap(node)?;
            }
            if !snap.p[2].is_null() {
                let fb = super::ca_call(35, 7, 7, node, ptr::null_mut())?;
                Ok(fb.p[2])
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
            let mut chk = CoreAArgs::default();
            chk.w[0] = 5;
            chk.s[0] = 3;
            chk.p[0] = ctx;
            chk.p[3] = slot;
            ca_op(30, &mut chk)?;
            if !chk.b[0] {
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
        let st = super::ca_call(35, 9, 19, node, ptr::null_mut())?;
        unsafe { exec_end_run(node, st.p[1].cast::<CSiftAggScanStats>(), st.b[0]) }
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
