use super::cache_prog::sift_r3_host_phase_visit;
#[cfg(feature = "testing")]
use super::cache_prog::{sift_r3_host_prog_phase_count, sift_r3_host_prog_test_off};
use super::pg;
use super::prog_sql_emit::{LegacyCtx, legacy_visit_cb};
#[cfg(feature = "testing")]
use super::{ERRCODE_INVALID_PARAM, ERRCODE_OBJECT_NOT_IN_PREREQ, pg_err};
use crate::crt::PhaseVisit;
use crate::crt::progress::sift_progress_visit;
#[cfg(feature = "testing")]
use crate::crt::progress::{CProgressHandle, PROGRESS_HISTORY};
#[cfg(feature = "testing")]
use crate::crt::progress_ops::sift_progress_test_state;
#[cfg(feature = "testing")]
use crate::crt::progress_ops::{
    sift_progress_attach, sift_progress_build, sift_progress_build_end, sift_progress_build_rows,
    sift_progress_detach, sift_progress_end, sift_progress_enter, sift_progress_inputs,
    sift_progress_page, sift_progress_reservation,
};
#[cfg(feature = "testing")]
use core::ffi::c_int;
use core::ptr;
use sift_host::SiftError;
pub(crate) unsafe fn sift_crt_progress_rows(
    fcinfo: *mut sift_abi::HostCallInfo,
) -> Result<(), SiftError> {
    unsafe {
        sift_r3_host_phase_visit(PhaseVisit::ProgressSqlRows as i32);
        let rsi = pg::sift_crt_pg_init_srf(fcinfo.cast())?;
        let mut ctx = LegacyCtx { rsi, err: None };
        sift_progress_visit(
            Some(legacy_visit_cb),
            (&raw mut ctx).cast(),
            ptr::null_mut(),
            ptr::null_mut(),
        );
        match ctx.err {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }
}
#[cfg(feature = "testing")]
pub(crate) unsafe fn sift_crt_test_progress_frames(
    relid: u32,
    count: c_int,
) -> Result<bool, SiftError> {
    unsafe {
        let mut inputs = [0u64; 128];
        let rel = pg::sift_crt_pg_progress_open(u64::from(relid), inputs.as_mut_ptr().cast())?
            as usize as *mut sift_abi::HostRel;
        let res = (|| -> Result<bool, SiftError> {
            let phase_id = super::pg::sift_crt_pg_agg_phase() as i32;
            let res_id = super::pg::sift_crt_pg_agg_resource() as i32;
            if count < 0 || count > (PROGRESS_HISTORY as i32) + 1 {
                return Err(pg_err(
                    ERRCODE_INVALID_PARAM,
                    "invalid progress frame count",
                    None,
                    None,
                ));
            }
            let mut idle = false;
            sift_progress_test_state(&mut idle, ptr::null_mut(), ptr::null_mut(), ptr::null_mut());
            if sift_r3_host_prog_test_off() || !idle {
                return Err(pg_err(
                    ERRCODE_OBJECT_NOT_IN_PREREQ as u32,
                    "progress reporting must be enabled and idle",
                    None,
                    Some("Turn off sift.test_progress_off and finish any active operation."),
                ));
            }
            let mut stale = CProgressHandle::default();
            let mut cur = CProgressHandle::default();
            let mut ordinal: c_int = 0;
            let mut before = 0u64;
            let mut seq = 0u64;
            let phase_count = sift_r3_host_prog_phase_count();
            sift_progress_build(rel, rel, c"scan".as_ptr());
            sift_progress_test_state(
                ptr::null_mut(),
                &mut stale,
                ptr::null_mut(),
                ptr::null_mut(),
            );
            sift_progress_build_end();
            sift_progress_build(rel, rel, c"scan".as_ptr());
            sift_progress_attach(stale, 1);
            sift_progress_test_state(ptr::null_mut(), &mut cur, &mut ordinal, ptr::null_mut());
            let mut rejected =
                ordinal == 0 && cur.slot == stale.slot && cur.generation != stale.generation;
            sift_progress_detach();
            sift_progress_build_rows(7);
            sift_progress_test_state(
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                &mut before,
            );
            for _ in 0..63 {
                sift_progress_page();
            }
            sift_progress_test_state(ptr::null_mut(), ptr::null_mut(), ptr::null_mut(), &mut seq);
            rejected &= seq == before;
            sift_progress_page();
            sift_progress_test_state(ptr::null_mut(), ptr::null_mut(), ptr::null_mut(), &mut seq);
            rejected &= seq == before + 1;
            sift_progress_inputs(phase_count, 4095);
            sift_progress_test_state(ptr::null_mut(), ptr::null_mut(), ptr::null_mut(), &mut seq);
            rejected &= seq == before + 1;
            sift_progress_inputs(phase_count, 1);
            sift_progress_test_state(ptr::null_mut(), ptr::null_mut(), ptr::null_mut(), &mut seq);
            rejected &= seq == before + 2;
            for i in 0..count {
                sift_progress_enter(rel, phase_id, inputs.as_ptr().cast());
                sift_progress_reservation(res_id, 8000, if i != 0 { 8193 } else { 8192 });
                sift_progress_reservation(res_id, 0, 0);
                sift_progress_end(true);
            }
            sift_progress_build_rows(9);
            sift_progress_build_end();
            Ok(rejected)
        })();
        super::pg_syms::relation_close(rel.cast(), super::pg_syms::ACCESS_SHARE_LOCK);
        res
    }
}
