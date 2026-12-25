//! Rust-owned `ambulkdelete` orchestration and CIC validation lifecycle
//! (split from `write_host.rs`).

use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::f2d_storage_ffi::f2_journal_ffi::prims::sift_f2s3_jrnl_raise_trim_try;
use crate::f2d_storage_ffi::f2_root_dml_ffi::track_prims::sift_f2s3_trk_swap_witness_try;
use crate::f2d_storage_ffi::f2_root_dml_ffi::write::sift_f2s3_write_set_cic_scope_rs;
use crate::f2d_storage_ffi::f2_root_host::F2rCall;
use crate::f2d_storage_ffi::f2_root_rel_ffi::meta_api::set_probed_inner;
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
            let mut c = F2rCall::new();
            c.i[0] = 3;
            c.p[0] = self.irel;
            unsafe { c.e_void(26) };
        }
        if self.active {
            self.active = false;
            let mut c = F2rCall::new();
            c.i[0] = 4;
            c.p[0] = self.irel;
            c.p[1] = self.heaprel;
            c.p[2] = self.ctx_buf;
            c.p[3] = self.tr_buf;
            c.b[0] = self.scope_replaced;
            c.b[1] = self.custom;
            c.b[2] = self.report_progress;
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
            let mut bc = F2rCall::new();
            bc.i[0] = 0;
            bc.p[0] = info;
            bc.p[1] = stats_in;
            host_try(|eb| bc.e(26, eb))?;
            let irel = bc.p[2];
            let heaprel = bc.p[3];
            let stats = if !stats_in.is_null() {
                stats_in
            } else {
                crate::r3_f2_pc_ffi::pg_alloc_cur(size_of::<CIndexBulkDeleteResult>(), true)?.cast()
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
                crate::r3_f2_gp_ffi::l0_ffi::stage::stage_exports::sift_r3_stage_flush(irel, eb)
            })?;

            let mut witness = 0u32;
            let mut own_trig = 0u32;
            let mut seal = false;
            if report_progress && track_on {
                let mut wc = F2rCall::new();
                wc.i[0] = 1;
                wc.p[0] = irel;
                wc.p[1] = heaprel;
                wc.u[0] = u64::from(origin);
                host_try(|eb| wc.e(26, eb))?;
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
                let mut vc = F2rCall::new();
                vc.i[0] = 2;
                vc.p[0] = irel;
                vc.p[1] = heaprel;
                vc.u[0] = u64::from(origin);
                vc.u[1] = u64::from(own_trig);
                vc.u[2] = u64::from(witness);
                vc.b[0] = track_on;
                vc.b[1] = seal;
                let mut def = false;
                sift_f2s3_write_set_cic_scope_rs(true, ptr::null_mut());
                let vr = host_try(|eb| vc.e(26, eb));
                sift_f2s3_write_set_cic_scope_rs(false, &mut def);
                vr?;
                guard.scope_replaced = vc.b[2];
                if def {
                    crate::f2d_storage_ffi::compact_core_ffi::vac_req_plan_api::sift_f2_maint_request(
                        irel,
                        crate::f2d_storage_ffi::compact_core_ffi::vac_maint_api::SIFT_MK_SLAB_FLUSH,
                        0,
                        ptr::null(),
                    );
                }
                if track_on {
                    if !seal {
                        crate::f2d_storage_ffi::compact_core_ffi::vac_req_plan_api::sift_f2_maint_request(
                            irel,
                            crate::f2d_storage_ffi::compact_core_ffi::vac_maint_api::SIFT_MK_TRACK_SEAL,
                            0,
                            ptr::null(),
                        );
                    }
                    if seal {
                        crate::f2d_storage_ffi::f2_root_rel_ffi::meta::sift_f2_track_defer_seal(
                            irel,
                            witness,
                            origin != 0,
                        );
                    }
                    let jrnl_on =
                        crate::f2d_storage_ffi::f2_journal_ffi::identity::peek_bound_att(irel)?
                            != 0;
                    if jrnl_on && !seal && origin != 0 {
                        crate::f2d_storage_ffi::f2_root_rel_ffi::meta::sift_f2_track_defer_seal(
                            irel, 0, true,
                        );
                    }
                    if seal && origin != 0 {
                        let mut xc = F2rCall::new();
                        xc.b[1] = true;
                        host_try(|eb| xc.jt(51, eb))?;
                        set_probed_inner(irel, witness, xc.u[2] as u32)?;
                    }
                    if jrnl_on {
                        let mut xc = F2rCall::new();
                        host_try(|eb| xc.jt(51, eb))?;
                        host_try(|eb| sift_f2s3_jrnl_raise_trim_try(irel, xc.u[3] as u32, eb))?;
                    }
                }
            }

            guard.horizon_active = false;
            let mut hc = F2rCall::new();
            hc.i[0] = 3;
            hc.p[0] = irel;
            host_try(|eb| hc.e(26, eb))?;
            guard.active = false;
            let mut fc = F2rCall::new();
            fc.i[0] = 4;
            fc.p[0] = irel;
            fc.p[1] = heaprel;
            fc.p[2] = ctx_buf;
            fc.p[3] = tr_buf;
            fc.b[0] = guard.scope_replaced;
            fc.b[1] = custom;
            fc.b[2] = report_progress;
            fc.b[3] = true;
            host_try(|eb| fc.e(26, eb))?;
            *res_out = stats;
            Ok(())
        })
    }
}
