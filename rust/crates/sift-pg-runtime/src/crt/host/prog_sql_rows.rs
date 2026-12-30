use super::cache_prog::sift_r3_host_phase_visit;
#[cfg(feature = "testing")]
use super::cache_prog::{sift_r3_host_prog_phase_count, sift_r3_host_prog_test_off};
use super::pg;
use super::prog_sql_emit::progress_legacy_inner;
#[cfg(feature = "testing")]
use super::{ERRCODE_INVALID_PARAM, ERRCODE_OBJECT_NOT_IN_PREREQ, pg_err};
use crate::crt::PhaseVisit;
#[cfg(feature = "testing")]
use crate::crt::progress::PROGRESS_HISTORY;
use crate::crt::progress::{ProgressRead, sift_progress_visit};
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
use sift_host::SiftError;
pub(crate) unsafe fn sift_crt_progress_rows(
    fcinfo: *mut sift_abi::HostCallInfo,
) -> Result<(), SiftError> {
    unsafe {
        sift_r3_host_phase_visit(PhaseVisit::ProgressSqlRows as i32);
        let rsi = pg::sift_crt_pg_init_srf(fcinfo.cast())?;
        sift_progress_visit(ProgressRead::Existing, |row| {
            progress_legacy_inner(row, rsi)
        })?;
        Ok(())
    }
}
#[cfg(feature = "testing")]
pub(crate) unsafe fn sift_crt_test_progress_frames(
    relid: u32,
    count: c_int,
) -> Result<bool, SiftError> {
    unsafe {
        let mut inputs = [0u64; 128];
        let rel = pg::sift_crt_pg_progress_open(u64::from(relid), inputs.as_mut_ptr().cast())?;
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
            if sift_r3_host_prog_test_off() || !sift_progress_test_state().idle {
                return Err(pg_err(
                    ERRCODE_OBJECT_NOT_IN_PREREQ as u32,
                    "progress reporting must be enabled and idle",
                    None,
                    Some("Turn off sift.test_progress_off and finish any active operation."),
                ));
            }
            let phase_count = sift_r3_host_prog_phase_count();
            sift_progress_build(rel, rel, c"scan".as_ptr());
            let stale = sift_progress_test_state().handle;
            sift_progress_build_end();
            sift_progress_build(rel, rel, c"scan".as_ptr());
            sift_progress_attach(stale, 1);
            let current = sift_progress_test_state();
            let cur = current.handle;
            let mut rejected = current.ordinal == 0
                && cur.slot == stale.slot
                && cur.generation != stale.generation;
            sift_progress_detach();
            sift_progress_build_rows(7);
            let before = sift_progress_test_state().seq;
            for _ in 0..63 {
                sift_progress_page();
            }
            rejected &= sift_progress_test_state().seq == before;
            sift_progress_page();
            rejected &= sift_progress_test_state().seq == before + 1;
            sift_progress_inputs(phase_count, 4095);
            rejected &= sift_progress_test_state().seq == before + 1;
            sift_progress_inputs(phase_count, 1);
            rejected &= sift_progress_test_state().seq == before + 2;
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
