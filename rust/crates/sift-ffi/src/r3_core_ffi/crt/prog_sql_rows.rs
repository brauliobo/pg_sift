//! Progress SQL SRF rows and testing harnesses.

use super::cache_prog::{
    sift_r3_host_mcxt_delete, sift_r3_host_my_db, sift_r3_host_phase_visit,
    sift_r3_host_prog_phase_count, sift_r3_host_prog_test_off,
};
use super::prog_sql::{
    Fields, IO_NAMES, PROG_LOSSES, PROG_STATES, Reading, ReportCtx, SIFT_BOUND_OBSERVED,
    SIFT_BOUND_UNBOUNDED, SIFT_REDUCE_GAUGE, datum_cstr, datum_lim_ids, datum_num, explain_close,
    explain_int, explain_open, explain_resource_inner, explain_text, explain_uint, io_byte_name,
    phases_slice, resources_slice,
};
use super::prog_sql_emit::{LegacyCtx, legacy_visit_cb};
use super::{
    ERRCODE_INVALID_PARAM, ERRCODE_OBJECT_NOT_IN_PREREQ, OP_DATUM_NUMERIC_SUB,
    OP_MCXT_CREATE_ALLOCSET, OP_PROG_PHASE_INPUTS, OP_PROG_ROW_VIS_SYS, OP_PROG_TEST_OPEN,
    OP_SRF_INIT, OP_TUPLESTORE_PUT, Q_BOUNDS_DIGEST, Q_BOUNDS_VER, Q_EXPLAIN_IS_TEXT,
    Q_MAY_READ_STATS, Q_MCXT_RESET, Q_MCXT_SWITCH, Q_PROG_CLOSE_REL, Q_PROG_CONSTS, Q_USER_IDS,
    Q_WAIT_EVENT_NAME, crt_q, crt_q_bool, crt_q_ptr, crt_ret_bool, crt_ret_ptr, crt_ret_u64,
    crt_void, set_pg_err,
};
use crate::r3_core_ffi::progress::{
    CBoundValue, CProgressHandle, CProgressRow, CProgressSample, IO_COUNT, IO_PAGES,
    IO_TEMP_BLKS_WRITTEN, IO_WAL_BYTES, IO_WAL_RECORDS, PROGRESS_HISTORY, PROGRESS_PARTICIPANTS,
    PROGRESS_SPILLING, PROGRESS_TRUNCATED, PROGRESS_WAITING, SIFT_JOB_NONE, SIFT_JOB_ROLLUP,
    sift_progress_last, sift_progress_visit,
};
#[cfg(feature = "testing")]
use crate::r3_core_ffi::progress_ops::sift_progress_test_state;
use crate::r3_core_ffi::progress_ops::{
    sift_progress_attach, sift_progress_build, sift_progress_build_end, sift_progress_build_rows,
    sift_progress_detach, sift_progress_end, sift_progress_enter, sift_progress_inputs,
    sift_progress_page, sift_progress_reservation,
};
use crate::r3_core_ffi::progress_sql::{
    sift_progress_sum, sift_rs_r3_prog_count_workers, sift_rs_r3_prog_format_reason,
    sift_rs_r3_prog_operation, sift_rs_r3_prog_pages_to_bytes,
};
use crate::r3_core_ffi::worker::sift_job_name;
use crate::r3_core_ffi::{R3PhaseVisit, cstr_or_empty, pg_rs_call, st_try};
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};

pub(crate) unsafe extern "C" fn sift_crt_progress_rows(
    fcinfo: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: phase visit + SRF init + visit rows.
    unsafe { sift_r3_host_phase_visit(R3PhaseVisit::ProgressSqlRows as i32) };
    let mut rsi: *mut c_void = ptr::null_mut();
    st_try!(unsafe { crt_ret_ptr(OP_SRF_INIT, &[fcinfo], &[], &[], &mut rsi, err) });
    let mut ctx = LegacyCtx {
        rsi,
        err,
        status: SiftStatus::Ok,
    };
    unsafe {
        sift_progress_visit(
            Some(legacy_visit_cb),
            (&raw mut ctx).cast(),
            ptr::null_mut(),
            ptr::null_mut(),
        )
    };
    ctx.status
}

#[cfg(feature = "testing")]
pub(crate) unsafe extern "C" fn sift_crt_test_progress_frames(
    relid: u32,
    count: c_int,
    out_rejected: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut rel: *mut c_void = ptr::null_mut();
    st_try!(unsafe {
        crt_ret_ptr(
            OP_PROG_TEST_OPEN,
            &[],
            &[u64::from(relid)],
            &[],
            &mut rel,
            err,
        )
    });
    let st = (|| -> SiftStatus {
        let mut inputs = [0u64; 128];
        let mut dummy = [0u64; 128];
        st_try!(unsafe {
            crt_void(
                OP_PROG_PHASE_INPUTS,
                &[inputs.as_mut_ptr().cast(), dummy.as_mut_ptr().cast()],
                &[],
                &[1], // populate test frame inputs (budget=8192, shared/active/leader=0, consumers=1)
                err,
            )
        });
        let phase_id = unsafe { crt_q(Q_PROG_CONSTS, ptr::null(), ptr::null(), 0) as c_int };
        let res_id = unsafe { crt_q(Q_PROG_CONSTS, ptr::null(), ptr::null(), 1) as c_int };
        if count < 0 || count > (PROGRESS_HISTORY as c_int) + 1 {
            return unsafe {
                set_pg_err(
                    err,
                    ERRCODE_INVALID_PARAM,
                    "invalid progress frame count",
                    None,
                    None,
                )
            };
        }
        let mut idle = false;
        unsafe {
            sift_progress_test_state(&mut idle, ptr::null_mut(), ptr::null_mut(), ptr::null_mut())
        };
        if unsafe { sift_r3_host_prog_test_off() } || !idle {
            return unsafe {
                set_pg_err(
                    err,
                    ERRCODE_OBJECT_NOT_IN_PREREQ,
                    "progress reporting must be enabled and idle",
                    None,
                    Some("Turn off sift.test_progress_off and finish any active operation."),
                )
            };
        }
        let mut stale = CProgressHandle::default();
        let mut cur = CProgressHandle::default();
        let mut ordinal: c_int = 0;
        let mut before = 0u64;
        let mut seq = 0u64;
        let phase_count = unsafe { sift_r3_host_prog_phase_count() };
        unsafe {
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
            *out_rejected = rejected;
        }
        SiftStatus::Ok
    })();
    // SAFETY: closes relation with AccessShareLock.
    unsafe {
        crt_q(Q_PROG_CLOSE_REL, rel, ptr::null(), 0);
    }
    st
}
