use crate::f2::storage::compact::runner::vac::maint_api::{SIFT_MK_SLAB_FLUSH, SIFT_MK_TRACK_SEAL};
use crate::f2::storage::compact::runner::vac::req_plan_api::maint_request;
use crate::f2::storage::root::dml::track_prims::trk_swap_witness;
use crate::f2::storage::root::dml::write::sift_f2s3_write_set_cic_scope_rs;
use crate::f2::storage::root::journal::prims::{
    CJrnlXactInfo, sift_f2s3_jrnl_raise_trim_try, sift_f2s3_jrnl_xid_info_try,
};
use crate::f2::storage::root::rel::meta_ops::meta_edit_inner;
use crate::storage::root::dml::write_host::{IndexBulkDeleteResult, wr_probe_index_parts_rs};
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f2_manifest::meta::edit::MetaEdit;
use sift_pg_base::host_result;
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
            unsafe { f2e_bulk_release(self.irel.cast(), &mut SiftErrBuf::default()) };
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
                    &mut SiftErrBuf::default(),
                )
            };
        }
    }
}
pub(super) unsafe fn wr_ambulkdelete_rs<'a>(
    info: &'a mut sift_pg_sys::pg::IndexVacuumInfo,
    stats_in: Option<&'a mut sift_pg_sys::pg::IndexBulkDeleteResult>,
    callback: crate::storage::root::HostCallback,
) -> Result<&'a mut sift_pg_sys::pg::IndexBulkDeleteResult, sift_host::SiftError> {
    unsafe {
        let mut irel = ptr::null_mut();
        let mut heaprel = ptr::null_mut();
        let mut ctx_buf = ptr::null_mut();
        let mut tr_buf = ptr::null_mut();
        let mut report_progress = false;
        let mut custom = false;
        let mut track_on = false;
        let origin = sift_pg_base::guard::host_out(0, |output, eb| {
            f2e_bulk_begin(
                info,
                &mut irel,
                &mut heaprel,
                &mut ctx_buf,
                &mut tr_buf,
                &mut report_progress,
                &mut custom,
                &mut track_on,
                output,
                eb,
            )
        })?;
        let stats = if let Some(stats) = stats_in {
            ptr::from_mut(stats)
        } else {
            crate::f2::storage::common::pg_alloc_cur(size_of::<IndexBulkDeleteResult>(), true)?.cast()
        };
        let mut guard = BulkDelGuard {
            irel: irel.cast(),
            heaprel: heaprel.cast(),
            ctx_buf,
            tr_buf,
            report_progress,
            custom,
            scope_replaced: false,
            horizon_active: true,
            active: true,
        };
        {
            crate::f2::storage::l0::ops::stage::stage_exports::sift_r3_stage_flush(sift_pg_base::pg::held(
                irel.cast::<sift_abi::HostRel>(),
            ))
        }?;
        let mut witness = 0u32;
        let mut own_trig = 0u32;
        let mut seal = false;
        if report_progress && track_on {
            let mut hearing = false;
            let mut valid_out = false;
            let mut trigger_out = 0;
            let witness_out = sift_pg_base::guard::host_out(0, |output, eb| {
                f2e_bulk_witness(
                    irel.cast(),
                    heaprel.cast(),
                    &mut hearing,
                    &mut valid_out,
                    &mut trigger_out,
                    output,
                    eb,
                )
            })?;
            let cs = hearing;
            let (sw_ok, w0, w1) = if origin != 0 {
                trk_swap_witness(&*heaprel.cast::<sift_abi::HostRel>(), &*irel.cast::<sift_abi::HostRel>())?
            } else {
                (false, 0, 0)
            };
            if origin != 0 && sw_ok && w0 == w1 {
                witness = w0;
                seal = cs;
            } else if valid_out {
                own_trig = trigger_out;
                witness = witness_out;
                seal = cs;
            }
        }
        let counts = stats;
        wr_probe_index_parts_rs(
            &*irel.cast(),
            &*heaprel.cast(),
            super::write_host::VacCounts::new(&mut (*counts).num_index_tuples, &mut (*counts).tuples_removed),
            if custom { crate::storage::root::HostCallback { function: ptr::null(), ..callback } } else { callback },
            report_progress,
            false,
        )?;
        if report_progress {
            let mut replaced = false;
            sift_f2s3_write_set_cic_scope_rs(true);
            let vr = sift_pg_base::host_result!(f2e_bulk_validate(irel.cast(), &mut replaced));
            let def = sift_f2s3_write_set_cic_scope_rs(false);
            vr?;
            guard.scope_replaced = replaced;
            if def {
                maint_request(&*irel.cast(), SIFT_MK_SLAB_FLUSH, None)?;
            }
            if track_on {
                if !seal {
                    maint_request(&*irel.cast(), SIFT_MK_TRACK_SEAL, None)?;
                }
                if seal {
                    crate::f2::storage::root::rel::meta::sift_f2_track_defer_seal(
                        &*irel.cast::<sift_abi::HostRel>(),
                        witness,
                        origin != 0,
                    );
                }
                if origin != 0 && own_trig != 0 {
                    sift_pg_col::track::swap::sift_rs_col_hear_defer_swap(origin, &*irel.cast())?;
                }
                let jrnl_on =
                    crate::f2::storage::root::journal::identity::peek_bound_att(&*irel.cast::<sift_abi::HostRel>())?
                        != 0;
                if jrnl_on && !seal && origin != 0 {
                    crate::f2::storage::root::rel::meta::sift_f2_track_defer_seal(
                        &*irel.cast::<sift_abi::HostRel>(),
                        0,
                        true,
                    );
                }
                if seal && origin != 0 {
                    let xc = sift_pg_base::guard::host_out(CJrnlXactInfo::default(), |output, eb| {
                        sift_f2s3_jrnl_xid_info_try(false, true, false, output, eb)
                    })?;
                    meta_edit_inner(&*irel.cast::<sift_abi::HostRel>(), MetaEdit::Probed { witness, xid: xc.top_xid })?;
                }
                if jrnl_on {
                    let xc = sift_pg_base::guard::host_out(CJrnlXactInfo::default(), |output, eb| {
                        sift_f2s3_jrnl_xid_info_try(false, false, false, output, eb)
                    })?;
                    sift_f2s3_jrnl_raise_trim_try(&*irel.cast::<sift_abi::HostRel>(), xc.next_xid)?;
                }
            }
        }
        guard.horizon_active = false;
        host_result!(f2e_bulk_release(irel.cast()))?;
        guard.active = false;
        host_result!(f2e_bulk_end(
            irel.cast(),
            heaprel.cast(),
            ctx_buf,
            tr_buf,
            guard.scope_replaced,
            custom,
            report_progress,
            true
        ))?;
        Ok(&mut *stats)
    }
}
sift_pg_base::pg_status! {
    fn f2e_bulk_end(rel: *mut sift_abi::HostRel, heap: *mut sift_abi::HostRel, ctx: *mut c_void, trace: *mut c_void, replaced: bool, custom: bool, progress: bool, success: bool);
    fn f2e_bulk_release(rel: *mut sift_abi::HostRel);
    fn f2e_bulk_validate(rel: *mut sift_abi::HostRel, replaced: *mut bool);
    fn f2e_bulk_witness(rel: *mut sift_abi::HostRel, heap: *mut sift_abi::HostRel, hearing: *mut bool, valid: *mut bool, trigger: *mut u32, witness: *mut u32);
    fn f2e_bulk_begin(info: *mut sift_pg_sys::pg::IndexVacuumInfo, irel: *mut *mut sift_abi::HostRel, heaprel: *mut *mut sift_abi::HostRel, ctx: *mut *mut c_void, trace: *mut *mut c_void, report_progress: *mut bool, custom: *mut bool, track_on: *mut bool, origin: *mut u32);
}
