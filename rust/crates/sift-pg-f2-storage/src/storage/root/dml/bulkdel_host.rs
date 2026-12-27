//! Rust-owned `ambulkdelete` orchestration and CIC validation lifecycle
//! (split from `write_host.rs`).

use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;

use sift_abi::{HostRel, SiftErrBuf, SiftStatus};

use crate::f2::storage::root::dml::track_prims::sift_f2s3_trk_swap_witness_try;
use crate::f2::storage::root::dml::write::sift_f2s3_write_set_cic_scope_rs;

use crate::f2::storage::root::journal::prims::{
    CJrnlXactInfo, sift_f2s3_jrnl_raise_trim_try, sift_f2s3_jrnl_xid_info_try,
};
use crate::f2::storage::root::rel::meta_api::set_probed_inner;
use crate::guard::{host_try, run_ffi};

use super::write_host::{CIndexBulkDeleteResult, wr_probe_index_parts_rs};

struct BulkDelGuard {
    irel: *mut c_void,
    heaprel: *mut HostRel,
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

            unsafe { f2e_bulk_release(self.irel.cast(), &mut SiftErrBuf::zeroed()) };
        }
        if self.active {
            self.active = false;

            unsafe {
                f2e_bulk_end(
                    self.irel.cast(),
                    self.heaprel,
                    self.ctx_buf,
                    self.tr_buf,
                    self.scope_replaced,
                    self.custom,
                    self.report_progress,
                    false,
                    &mut SiftErrBuf::zeroed(),
                )
            };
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
            let mut irel = ptr::null_mut();
            let mut heaprel = ptr::null_mut();
            let mut ctx_buf = ptr::null_mut();
            let mut tr_buf = ptr::null_mut();
            let mut report_progress = false;
            let mut custom = false;
            let mut track_on = false;
            let mut origin = 0;
            host_try(|eb| {
                f2e_bulk_begin(
                    info,
                    &mut irel,
                    &mut heaprel,
                    &mut ctx_buf,
                    &mut tr_buf,
                    &mut report_progress,
                    &mut custom,
                    &mut track_on,
                    &mut origin,
                    eb,
                )
            })?;

            let stats = if !stats_in.is_null() {
                stats_in
            } else {
                crate::f2::storage::common::pg_alloc_cur(size_of::<CIndexBulkDeleteResult>(), true)?
                    .cast()
            };

            let mut guard = BulkDelGuard {
                irel,
                heaprel: heaprel.cast(),
                ctx_buf,
                tr_buf,
                report_progress,
                custom,
                scope_replaced: false,
                horizon_active: true,
                active: true,
            };
            host_try(|eb| {
                crate::f2::storage::l0::ops::stage::stage_exports::sift_r3_stage_flush(
                    irel.cast(),
                    eb,
                )
            })?;

            let mut witness = 0u32;
            let mut own_trig = 0u32;
            let mut seal = false;
            if report_progress && track_on {
                let mut hearing = false;
                let mut valid_out = false;
                let mut trigger_out = 0;
                let mut witness_out = 0;
                host_try(|eb| {
                    f2e_bulk_witness(
                        irel.cast(),
                        heaprel.cast(),
                        &mut hearing,
                        &mut valid_out,
                        &mut trigger_out,
                        &mut witness_out,
                        eb,
                    )
                })?;
                let cs = hearing;
                let mut sw_ok = false;
                let (mut w0, mut w1) = (0u32, 0u32);
                if origin != 0 {
                    host_try(|eb| {
                        sift_f2s3_trk_swap_witness_try(
                            heaprel.cast(),
                            irel.cast(),
                            &mut w0,
                            &mut w1,
                            &mut sw_ok,
                            eb,
                        )
                    })?;
                }
                if origin != 0 && sw_ok && w0 == w1 {
                    witness = w0;
                    seal = cs;
                } else if valid_out {
                    own_trig = trigger_out;
                    witness = witness_out;
                    seal = cs;
                }
            }

            host_try(|eb| {
                wr_probe_index_parts_rs(
                    irel.cast(),
                    heaprel.cast(),
                    stats,
                    if custom { ptr::null() } else { callback },
                    callback_state,
                    report_progress,
                    false,
                    eb,
                )
            })?;

            if report_progress {
                let mut replaced = false;
                let mut def = false;
                sift_f2s3_write_set_cic_scope_rs(true, ptr::null_mut());
                let vr = host_try(|eb| {
                    f2e_bulk_validate(irel.cast(), origin, own_trig, track_on, &mut replaced, eb)
                });
                sift_f2s3_write_set_cic_scope_rs(false, &mut def);
                vr?;
                guard.scope_replaced = replaced;
                if def {
                    crate::f2::storage::compact::exec_core::vac_req_plan_api::sift_f2_maint_request(
                        irel.cast(),
                        crate::f2::storage::compact::exec_core::vac_maint_api::SIFT_MK_SLAB_FLUSH,
                        0,
                        ptr::null(),
                    );
                }
                if track_on {
                    if !seal {
                        crate::f2::storage::compact::exec_core::vac_req_plan_api::sift_f2_maint_request(
                            irel.cast(),
                            crate::f2::storage::compact::exec_core::vac_maint_api::SIFT_MK_TRACK_SEAL,
                            0,
                            ptr::null(),
                        );
                    }
                    if seal {
                        crate::f2::storage::root::rel::meta::sift_f2_track_defer_seal(
                            irel.cast(),
                            witness,
                            origin != 0,
                        );
                    }
                    let jrnl_on =
                        crate::f2::storage::root::journal::identity::peek_bound_att(irel.cast())?
                            != 0;
                    if jrnl_on && !seal && origin != 0 {
                        crate::f2::storage::root::rel::meta::sift_f2_track_defer_seal(
                            irel.cast(),
                            0,
                            true,
                        );
                    }
                    if seal && origin != 0 {
                        let mut xc = CJrnlXactInfo::default();
                        host_try(|eb| {
                            sift_f2s3_jrnl_xid_info_try(false, true, false, &mut xc, eb)
                        })?;
                        set_probed_inner(irel.cast(), witness, xc.top_xid)?;
                    }
                    if jrnl_on {
                        let mut xc = CJrnlXactInfo::default();
                        host_try(|eb| {
                            sift_f2s3_jrnl_xid_info_try(false, false, false, &mut xc, eb)
                        })?;
                        host_try(|eb| sift_f2s3_jrnl_raise_trim_try(irel.cast(), xc.next_xid, eb))?;
                    }
                }
            }

            guard.horizon_active = false;

            host_try(|eb| f2e_bulk_release(irel.cast(), eb))?;
            guard.active = false;

            host_try(|eb| {
                f2e_bulk_end(
                    irel.cast(),
                    heaprel.cast(),
                    ctx_buf,
                    tr_buf,
                    guard.scope_replaced,
                    custom,
                    report_progress,
                    true,
                    eb,
                )
            })?;
            *res_out = stats;
            Ok(())
        })
    }
}

unsafe extern "C" {
    fn f2e_bulk_end(
        rel: *mut sift_abi::HostRel,
        heap: *mut sift_abi::HostRel,
        ctx: *mut c_void,
        trace: *mut c_void,
        replaced: bool,
        custom: bool,
        progress: bool,
        success: bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn f2e_bulk_release(rel: *mut sift_abi::HostRel, err: *mut SiftErrBuf) -> SiftStatus;
    fn f2e_bulk_validate(
        rel: *mut sift_abi::HostRel,
        origin: u32,
        trigger: u32,
        track: bool,
        replaced: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn f2e_bulk_witness(
        rel: *mut sift_abi::HostRel,
        heap: *mut sift_abi::HostRel,
        hearing: *mut bool,
        valid: *mut bool,
        trigger: *mut u32,
        witness: *mut u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn f2e_bulk_begin(
        info: *mut c_void,
        irel: *mut *mut c_void,
        heaprel: *mut *mut c_void,
        ctx: *mut *mut c_void,
        trace: *mut *mut c_void,
        report_progress: *mut bool,
        custom: *mut bool,
        track_on: *mut bool,
        origin: *mut u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}
