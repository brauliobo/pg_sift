//! Rust-owned `ambulkdelete` orchestration and CIC validation lifecycle
//! (split from `write_host.rs`).

use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::f2::storage::root::dml::track_prims::sift_f2s3_trk_swap_witness_try;
use crate::f2::storage::root::dml::write::sift_f2s3_write_set_cic_scope_rs;
use crate::f2::storage::root::host::F2rCall;
use crate::f2::storage::root::journal::prims::sift_f2s3_jrnl_raise_trim_try;
use crate::f2::storage::root::rel::meta_api::set_probed_inner;
use crate::guard::{host_try, run_ffi};

use super::write_host::{CIndexBulkDeleteResult, wr_probe_index_parts_rs};

struct BulkDelGuard {
    irel: *mut c_void,
    heaprel: *mut c_void,
    ctx_buf: *mut c_void,
    tr_buf: *mut c_void,
    report_progress: bool,
    custom: bool,
    scope_replaced: bool,
    horizon_active: bool,
    active: bool,
}

impl Drop for BulkDelGuard {
    fn drop(&mut self) {
        if self.horizon_active {
            self.horizon_active = false;
            let mut c = F2rCall::new().with_i([3]).with_ptrs([self.irel]);
            unsafe { c.e_void(26) };
        }
        if self.active {
            self.active = false;
            let mut c = F2rCall::new()
                .with_i([4])
                .with_ptrs([self.irel, self.heaprel, self.ctx_buf, self.tr_buf])
                .with_b([self.scope_replaced, self.custom, self.report_progress]);
            unsafe { c.e_void(26) };
        }
    }
}

pub(super) unsafe fn wr_ambulkdelete_rs(
    info: *mut c_void,
    stats_in: *mut c_void,
    callback: *const c_void,
    callback_state: *mut c_void,
    res_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        run_ffi(err, || {
            let mut bc = F2rCall::new().with_i([0]).with_ptrs([info, stats_in]);
            bc.e_res(26)?;
            let irel = bc.p[2];
            let heaprel = bc.p[3];
            let stats = if !stats_in.is_null() {
                stats_in
            } else {
                crate::f2::storage::common::pg_alloc_cur(size_of::<CIndexBulkDeleteResult>(), true)?
                    .cast()
            };
            let ctx_buf = bc.p[5];
            let tr_buf = bc.p[6];
            let report_progress = bc.b[0];
            let custom = bc.b[1];
            let track_on = bc.b[2];
            let origin = bc.u[0] as u32;
            let mut guard = BulkDelGuard {
                irel,
                heaprel,
                ctx_buf,
                tr_buf,
                report_progress,
                custom,
                scope_replaced: false,
                horizon_active: true,
                active: true,
            };
            host_try(|eb| {
                crate::f2::storage::l0::ops::stage::stage_exports::sift_r3_stage_flush(irel, eb)
            })?;

            let mut witness = 0u32;
            let mut own_trig = 0u32;
            let mut seal = false;
            if report_progress && track_on {
                let mut wc = F2rCall::new()
                    .with_i([1])
                    .with_ptrs([irel, heaprel])
                    .with_u([u64::from(origin)]);
                wc.e_res(26)?;
                let cs = wc.b[0];
                let mut sw_ok = false;
                let (mut w0, mut w1) = (0u32, 0u32);
                if origin != 0 {
                    host_try(|eb| {
                        sift_f2s3_trk_swap_witness_try(
                            heaprel, irel, &mut w0, &mut w1, &mut sw_ok, eb,
                        )
                    })?;
                }
                if origin != 0 && sw_ok && w0 == w1 {
                    witness = w0;
                    seal = cs;
                } else if wc.b[1] {
                    own_trig = wc.u[1] as u32;
                    witness = wc.u[2] as u32;
                    seal = cs;
                }
            }

            host_try(|eb| {
                wr_probe_index_parts_rs(
                    irel,
                    heaprel,
                    stats,
                    if custom { ptr::null() } else { callback },
                    callback_state,
                    report_progress,
                    false,
                    eb,
                )
            })?;

            if report_progress {
                let mut vc = F2rCall::new()
                    .with_i([2])
                    .with_ptrs([irel, heaprel])
                    .with_u([u64::from(origin), u64::from(own_trig), u64::from(witness)])
                    .with_b([track_on, seal]);
                let mut def = false;
                sift_f2s3_write_set_cic_scope_rs(true, ptr::null_mut());
                let vr = vc.e_res(26);
                sift_f2s3_write_set_cic_scope_rs(false, &mut def);
                vr?;
                guard.scope_replaced = vc.b[2];
                if def {
                    crate::f2::storage::compact::exec_core::vac_req_plan_api::sift_f2_maint_request(
                        irel,
                        crate::f2::storage::compact::exec_core::vac_maint_api::SIFT_MK_SLAB_FLUSH,
                        0,
                        ptr::null(),
                    );
                }
                if track_on {
                    if !seal {
                        crate::f2::storage::compact::exec_core::vac_req_plan_api::sift_f2_maint_request(
                            irel,
                            crate::f2::storage::compact::exec_core::vac_maint_api::SIFT_MK_TRACK_SEAL,
                            0,
                            ptr::null(),
                        );
                    }
                    if seal {
                        crate::f2::storage::root::rel::meta::sift_f2_track_defer_seal(
                            irel,
                            witness,
                            origin != 0,
                        );
                    }
                    let jrnl_on =
                        crate::f2::storage::root::journal::identity::peek_bound_att(irel)? != 0;
                    if jrnl_on && !seal && origin != 0 {
                        crate::f2::storage::root::rel::meta::sift_f2_track_defer_seal(
                            irel, 0, true,
                        );
                    }
                    if seal && origin != 0 {
                        let mut xc = F2rCall::new();
                        xc.b[1] = true;
                        xc.jt_res(51)?;
                        set_probed_inner(irel, witness, xc.u[2] as u32)?;
                    }
                    if jrnl_on {
                        let mut xc = F2rCall::new();
                        xc.jt_res(51)?;
                        host_try(|eb| sift_f2s3_jrnl_raise_trim_try(irel, xc.u[3] as u32, eb))?;
                    }
                }
            }

            guard.horizon_active = false;
            let mut hc = F2rCall::new().with_i([3]).with_ptrs([irel]);
            hc.e_res(26)?;
            guard.active = false;
            let mut fc = F2rCall::new()
                .with_i([4])
                .with_ptrs([irel, heaprel, ctx_buf, tr_buf])
                .with_b([guard.scope_replaced, custom, report_progress, true]);
            fc.e_res(26)?;
            *res_out = stats;
            Ok(())
        })
    }
}
