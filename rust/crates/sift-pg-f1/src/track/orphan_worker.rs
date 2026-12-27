//! Rust orchestration for Format 1 change-tracking, DV batching, trigger rows,
//! orphan worker/SHM, and direct C-ABI exports (replacing `f1_pg_track.c` and
//! `f1_pg_track_drop.c`).

use core::ffi::{c_int, c_void};
use core::ptr;
use sift_pg_base::pg::frame::pg_rs_call_out;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use crate::col::pg_prim::{
    CpgCall, sift_cpg_arg_oid, sift_cpg_index_close, sift_cpg_rel_indrelid, sift_cpg_result_row,
    sift_cpg_table_close, sift_cpg_table_open,
};
use crate::col::track::swap::{sift_rs_col_track_function, sift_rs_col_track_legacy_trigger_index};
use crate::leaf::maintenance_callbacks::{b2_op, b2_q};
use crate::track::{INVALID_OID, TrackTriggerC, oid_is_valid, xid_is_normal};
use sift_pg_base::pg::frame::pg_rs_call;

use super::orphan_queue::*;
use super::transaction_hooks::*;

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_r3_drop_worker_take_work(
    slot_p: *mut c_void,
    first: bool,
    last_seq: *mut u64,
    seen_seq: *mut u64,
    out_xids: *mut u32,
    max_xids: c_int,
    out_nxids: *mut c_int,
    out_new_work: *mut bool,
) {
    let shm = unsafe { orphan_shm_ptr() };
    let slot = slot_p.cast::<OrphanDbSlotC>();
    unsafe { orphan_spin(shm, true) };
    let sr = unsafe { &mut *slot };
    let seq = sr.seq;
    let take = sr.nxids.min(max_xids).max(0) as usize;
    if take > 0 {
        unsafe { ptr::copy_nonoverlapping(sr.xids.as_ptr(), out_xids, take) };
        sr.nxids = 0;
    }
    unsafe {
        *seen_seq = seq;
        *out_new_work = (!first && seq != *last_seq) || take > 0;
        *last_seq = seq;
        *out_nxids = take as c_int;
    }
    unsafe { orphan_spin(shm, false) };
}

pub(crate) unsafe fn sift_r3_drop_worker_wait_xids(
    xids: *const u32,
    nxids: c_int,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let mut tx = CpgCall::default();
    crate::try_status!(unsafe { b2_op(63, &mut tx, eb) });
    for i in 0..(nxids.max(0) as usize) {
        let x = unsafe { *xids.add(i) };
        if xid_is_normal(x) {
            let mut wc = CpgCall::default().u(0, u64::from(x));
            crate::try_status!(unsafe { b2_op(155, &mut wc, eb) });
        }
    }
    let mut cc = CpgCall::default();
    let st = unsafe { b2_op(64, &mut cc, eb) };
    let mut q = CpgCall::default().i(0, 3);
    let wcx = unsafe { b2_q(20, &mut q) } as usize as *mut HostMemCtx;
    unsafe { crate::col::pg_prim::sift_cpg_mcxt_switch(wcx) };
    st
}

pub(crate) unsafe fn sift_r3_drop_worker_list_orphans_tx(
    funcoid: u32,
    out_arr: *mut *mut TrackTriggerC,
    out_n: *mut c_int,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let mut tx = CpgCall::default();
    crate::try_status!(unsafe { b2_op(63, &mut tx, eb) });
    let mut q = CpgCall::default().i(0, 3);
    let wcx = unsafe { b2_q(20, &mut q) } as usize as *mut HostMemCtx;
    let mut c = CpgCall::default()
        .u(0, u64::from(funcoid))
        .u(1, 0)
        .b(0, true)
        .p(0, wcx.cast());
    crate::try_status!(unsafe { b2_op(158, &mut c, eb) });
    let mut cc = CpgCall::default();
    let st = unsafe { b2_op(64, &mut cc, eb) };
    unsafe { crate::col::pg_prim::sift_cpg_mcxt_switch(wcx) };
    if st == SiftStatus::Ok {
        unsafe {
            *out_arr = c.p[1].cast();
            *out_n = c.u[0] as c_int;
        }
    }
    st
}

pub(crate) unsafe fn sift_r3_drop_worker_drop_one(
    trig_oid: u32,
    relid: u32,
    funcoid: u32,
) -> Result<bool, sift_host::SiftError> {
    let c = crate::f1_cpg_op!(@rust b2_op, 157,
        u[0] = u64::from(trig_oid),
        u[1] = u64::from(relid),
        u[2] = u64::from(funcoid))?;
    Ok(c.u[0] != 0)
}

pub(crate) unsafe fn sift_r3_drop_worker_check_done(
    slot_p: *mut c_void,
    seen_seq: u64,
    all: bool,
    expired: bool,
    out_done: *mut bool,
    out_rerun: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let mut rc = CpgCall::default();
    crate::try_status!(unsafe { b2_op(156, &mut rc, eb) });
    let shm = unsafe { orphan_shm_ptr() };
    let slot = slot_p.cast::<OrphanDbSlotC>();
    unsafe { orphan_spin(shm, true) };
    let sr = unsafe { &mut *slot };
    let rerun = sr.seq != seen_seq;
    let mut done = false;
    if !rerun && (all || expired) {
        sr.worker_pid = 0;
        sr.procno = 0;
        sr.state = 0;
        let mut oc = CpgCall::default().i(0, 0).i(1, -1).b(0, false);
        unsafe { b2_q(20, &mut oc) };
        done = true;
    }
    unsafe { orphan_spin(shm, false) };
    unsafe {
        *out_rerun = rerun;
        *out_done = done;
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_r3_drop_worker_nap(nap_ms: c_int) -> Result<(), sift_host::SiftError> {
    crate::f1_cpg_op!(@rust b2_op, 152, i[1] = i64::from(nap_ms)).map(|_| ())
}

pub(crate) unsafe fn sift_r3_drop_worker_leave(eb: *mut SiftErrBuf) -> SiftStatus {
    let mut c = CpgCall::default();
    unsafe { b2_op(28, &mut c, eb) }
}

pub(crate) unsafe fn sift_r3_drop_convert_impl(
    out_n: *mut c_int,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let mut wc = CpgCall::default().p(0, c"sift.col_track_convert()".as_ptr().cast_mut().cast());
    crate::try_status!(unsafe { b2_op(95, &mut wc, eb) });
    let mut su = CpgCall::default();
    crate::try_status!(unsafe { b2_op(160, &mut su, eb) });
    if su.u[0] == 0 {
        return unsafe {
            ereport_b2(
                PG_ERROR,
                ERRCODE_INSUFFICIENT_PRIVILEGE,
                "must be superuser to convert the triggers of track_changes",
                None,
                None,
                eb,
            )
        };
    }
    let mut funcoid = INVALID_OID;
    crate::try_status!(unsafe { sift_rs_col_track_function(false, &mut funcoid, eb) });
    let mut lc = CpgCall::default().u(0, u64::from(funcoid)).b(0, false);
    crate::try_status!(unsafe { b2_op(158, &mut lc, eb) });
    let arr = lc.p[1].cast::<TrackTriggerC>();
    let cnt = lc.u[0] as usize;
    let mut n = 0;
    for i in 0..cnt {
        let t = unsafe { *arr.add(i) };
        let mut lkc = CpgCall::default()
            .u(0, u64::from(t.relid))
            .i(1, i64::from(SHARE_UPDATE_EXCLUSIVE_LOCK));
        crate::try_status!(unsafe { b2_op(26, &mut lkc, eb) });
        let mut idx = INVALID_OID;
        crate::try_status!(unsafe { sift_rs_col_track_legacy_trigger_index(t.oid, &mut idx, eb) });
        if oid_is_valid(idx) {
            let mut dc = CpgCall::default()
                .u(0, u64::from(t.oid))
                .u(1, u64::from(idx));
            crate::try_status!(unsafe { b2_op(159, &mut dc, eb) });
            n += 1;
        }
    }
    unsafe { *out_n = n };
    SiftStatus::Ok
}

// =========================================================================
// Direct C-ABI exports (replacing C trampolines in `f1_pg_track*.c`)
// =========================================================================

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_dead_begin(
    index: *mut c_void,
    log: *mut c_void,
    old_rel: *mut c_void,
) -> *mut c_void {
    let mut out = ptr::null_mut();
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::track::dv::sift_rs_col_dead_begin(index, log, old_rel, &mut out, eb)
        });
    }
    out.cast()
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_dead_note_row(d: *mut c_void, old: *mut c_void, upto: i16) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::track::dv::sift_rs_col_dead_note_row(d.cast(), old, upto, eb)
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_dead_add(d: *mut c_void, key: u64) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::track::dv::sift_rs_col_dead_add(d.cast(), key, eb)
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_dead_end(d: *mut c_void) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::track::dv::sift_rs_col_dead_end(d.cast(), eb)
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_track_check(heap: *mut c_void, index: *mut c_void) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::track::track::sift_rs_col_track_check(heap, index, eb)
        });
    }
}

pub unsafe fn sift_col_track_install(heap: *mut c_void, index: *mut c_void, concurrent: bool) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::track::track::sift_rs_col_track_install(heap, index, concurrent, eb)
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_track_rebaseline(index: *mut c_void, heap: *mut c_void) -> bool {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), false, |r, eb| {
            crate::track::track::sift_rs_col_track_rebaseline(index, heap, r, eb)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_track_delete_trigger(trigger: u32) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::track::drop::sift_rs_col_track_delete_trigger(trigger, eb)
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_track_dropping(indexoid: u32, heapoid: u32, concurrent: bool) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::track::drop::sift_rs_col_track_dropping(indexoid, heapoid, concurrent, eb)
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_track_orphan_fired() {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::track::drop::sift_rs_col_track_orphan_fired(eb)
        });
    }
}

pub unsafe fn sift_col_track_init() {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::track::drop::sift_rs_col_track_init(eb)
        });
    }
}

pub unsafe extern "C" fn sift_col_track_orphans_main(main_arg: usize) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::track::drop::sift_rs_col_track_orphans_main(main_arg as u32, eb)
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_f1_track_reconcile(index: *mut c_void) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::track::track::sift_rs_col_f1_track_reconcile(index, eb)
        });
    }
}

pub unsafe fn sift_col_track_own(log: *const c_void) -> bool {
    unsafe { crate::track::track::sift_rs_col_track_own(log) }
}

pub unsafe fn sift_col_track_ok_log(
    index: *mut c_void,
    heap: *mut c_void,
    snap: *mut c_void,
    log: *mut c_void,
) -> bool {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), false, |o, eb| {
            crate::track::track::sift_rs_col_track_ok_log(index, heap, snap, log, o, eb)
        })
    }
}

pub unsafe fn sift_col_track_incomplete(index: *mut c_void) -> bool {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), false, |o, eb| {
            crate::track::track::sift_rs_col_track_incomplete(index, o, eb)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_f1_tracking(fcinfo: *mut c_void) -> usize {
    let mut out = 0usize;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            let relid = sift_cpg_arg_oid(fcinfo, 0);
            let mut oc = CpgCall::default().u(0, u64::from(relid));
            crate::try_status!(b2_op(92, &mut oc, eb));
            let index = oc.u[0] as usize as *mut c_void;
            let heapoid = sift_cpg_rel_indrelid(index);
            let mut heap = ptr::null_mut();
            let st = sift_cpg_table_open(heapoid, ACCESS_SHARE_LOCK, &mut heap, eb);
            if st != SiftStatus::Ok {
                sift_cpg_index_close(index, 0);
                return st;
            }
            let mut vals = [false; 4];
            let st =
                crate::track::track::sift_rs_col_f1_tracking(index, heap, vals.as_mut_ptr(), eb);
            sift_cpg_table_close(heap, 0);
            sift_cpg_index_close(index, 0);
            if st != SiftStatus::Ok {
                return st;
            }
            let d = [
                usize::from(vals[0]),
                usize::from(vals[1]),
                usize::from(vals[2]),
                usize::from(vals[3]),
            ];
            let nl = [false; 4];
            sift_cpg_result_row(fcinfo, d.as_ptr(), nl.as_ptr(), &mut out, eb)
        });
    }
    out
}
