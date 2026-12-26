#![allow(unused_imports, dead_code)]
//! Rust orchestration for Format 1 change-tracking, DV batching, trigger rows,
//! orphan worker/SHM, and direct C-ABI exports (replacing `f1_pg_track.c` and
//! `f1_pg_track_drop.c`).

use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use std::ffi::CString;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use crate::f1_tbl_dml_ffi::f1_tomb_dv::sift_dv_encode;
use crate::flip1_bm25::SiftSegEntry;
use crate::r3_col_ffi::pg_prim::{
    CpgCall, sift_cpg_arg_oid, sift_cpg_cur_cid, sift_cpg_cur_xid, sift_cpg_dir_free,
    sift_cpg_index_close, sift_cpg_index_open, sift_cpg_lock_page, sift_cpg_mem_budget,
    sift_cpg_now_ts, sift_cpg_palloc, sift_cpg_pfree, sift_cpg_rel_close, sift_cpg_rel_indrelid,
    sift_cpg_rel_kind, sift_cpg_rel_name, sift_cpg_rel_nblocks, sift_cpg_rel_oid,
    sift_cpg_rel_open, sift_cpg_result_row, sift_cpg_table_close, sift_cpg_table_open,
    sift_cpg_tomb_append, sift_cpg_tomb_find_seg, sift_cpg_tomb_set_chan, sift_cpg_unlock_page,
    sift_cpg_xid_state,
};
use crate::r3_col_ffi::track_hear::{
    sift_rs_col_hear_all_ok, sift_rs_col_hear_create, sift_rs_col_hear_drop_all,
    sift_rs_col_hear_find, sift_rs_col_hear_plan, sift_rs_col_hear_read, sift_rs_col_hear_tables,
    sift_rs_col_hear_witness,
};
use crate::r3_col_ffi::track_swap::{
    sift_rs_col_hear_apply, sift_rs_col_hear_defer_swap, sift_rs_col_hear_may_make,
    sift_rs_col_hear_remove, sift_rs_col_swap_origin_evidence, sift_rs_col_track_deaf,
    sift_rs_col_track_function, sift_rs_col_track_legacy_trigger_index,
    sift_rs_col_track_trigger_index,
};
use crate::r3_core_ffi::pg_rs_call;
use crate::r3_f1_bm_ffi::abi::SiftMemTrackerC;
use crate::r3_f1_bm_ffi::leaf_b1::{
    sift_r3_dir_segs, sift_r3_mem_assert_within, sift_r3_mem_init_sub,
};
use crate::r3_f1_bm_ffi::leaf_b2::{b2_op, b2_q, pg_sqlstate};
use crate::r3_f1_bm_ffi::track::dv::DvCutInitC;
use crate::r3_f1_bm_ffi::track::{
    HearC, INVALID_OID, SIFT_TOMB_CURRENT, SIFT_TOMB_DELETE, SiftTombC, SiftTombChanC,
    TrackSegInfoC, TrackTriggerC, oid_is_valid, xid_is_normal, xid_is_valid,
};
use crate::r3_f1_ct_ffi::core_f1_store_ops::CSiftDirSnapshot;
use crate::r3_f1_ct_ffi::core_store::sift_rs_f1_dir_reload;
use crate::r3_tbl2_ffi::col_am_lock::sift_rs_col_drain_writers;

use super::b2_drop::*;
use super::b2_trk::*;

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
    let st = unsafe { b2_op(63, &mut tx, eb) };
    if st != SiftStatus::Ok {
        return st;
    }
    for i in 0..(nxids.max(0) as usize) {
        let x = unsafe { *xids.add(i) };
        if xid_is_normal(x) {
            let mut wc = CpgCall::default();
            wc.u[0] = u64::from(x);
            let st = unsafe { b2_op(155, &mut wc, eb) };
            if st != SiftStatus::Ok {
                return st;
            }
        }
    }
    let mut cc = CpgCall::default();
    let st = unsafe { b2_op(64, &mut cc, eb) };
    let mut q = CpgCall::default();
    q.i[0] = 3;
    let wcx = unsafe { b2_q(20, &mut q) } as usize as *mut HostMemCtx;
    unsafe { crate::r3_col_ffi::pg_prim::sift_cpg_mcxt_switch(wcx) };
    st
}

pub(crate) unsafe fn sift_r3_drop_worker_list_orphans_tx(
    funcoid: u32,
    out_arr: *mut *mut TrackTriggerC,
    out_n: *mut c_int,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let mut tx = CpgCall::default();
    let st = unsafe { b2_op(63, &mut tx, eb) };
    if st != SiftStatus::Ok {
        return st;
    }
    let mut q = CpgCall::default();
    q.i[0] = 3;
    let wcx = unsafe { b2_q(20, &mut q) } as usize as *mut HostMemCtx;
    let mut c = CpgCall::default();
    c.u[0] = u64::from(funcoid);
    c.u[1] = 0;
    c.b[0] = true;
    c.p[0] = wcx.cast();
    let st = unsafe { b2_op(158, &mut c, eb) };
    if st != SiftStatus::Ok {
        return st;
    }
    let mut cc = CpgCall::default();
    let st = unsafe { b2_op(64, &mut cc, eb) };
    unsafe { crate::r3_col_ffi::pg_prim::sift_cpg_mcxt_switch(wcx) };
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
    out_done: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.u[0] = u64::from(trig_oid);
    c.u[1] = u64::from(relid);
    c.u[2] = u64::from(funcoid);
    let st = unsafe { b2_op(157, &mut c, eb) };
    if st == SiftStatus::Ok {
        unsafe { *out_done = c.u[0] != 0 };
    }
    st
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
    let st = unsafe { b2_op(156, &mut rc, eb) };
    if st != SiftStatus::Ok {
        return st;
    }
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
        let mut oc = CpgCall::default();
        oc.i[0] = 0;
        oc.i[1] = -1;
        oc.b[0] = false;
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

pub(crate) unsafe fn sift_r3_drop_worker_nap(nap_ms: c_int, eb: *mut SiftErrBuf) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[1] = i64::from(nap_ms);
    unsafe { b2_op(152, &mut c, eb) }
}

pub(crate) unsafe fn sift_r3_drop_worker_leave(eb: *mut SiftErrBuf) -> SiftStatus {
    let mut c = CpgCall::default();
    unsafe { b2_op(28, &mut c, eb) }
}

pub(crate) unsafe fn sift_r3_drop_convert_impl(
    out_n: *mut c_int,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let mut wc = CpgCall::default();
    wc.p[0] = c"sift.col_track_convert()".as_ptr().cast_mut().cast();
    let st = unsafe { b2_op(95, &mut wc, eb) };
    if st != SiftStatus::Ok {
        return st;
    }
    let mut su = CpgCall::default();
    let st = unsafe { b2_op(160, &mut su, eb) };
    if st != SiftStatus::Ok {
        return st;
    }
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
    let st = unsafe { sift_rs_col_track_function(false, &mut funcoid, eb) };
    if st != SiftStatus::Ok {
        return st;
    }
    let mut lc = CpgCall::default();
    lc.u[0] = u64::from(funcoid);
    lc.b[0] = false;
    let st = unsafe { b2_op(158, &mut lc, eb) };
    if st != SiftStatus::Ok {
        return st;
    }
    let arr = lc.p[1].cast::<TrackTriggerC>();
    let cnt = lc.u[0] as usize;
    let mut n = 0 as c_int;
    for i in 0..cnt {
        let t = unsafe { *arr.add(i) };
        let mut lkc = CpgCall::default();
        lkc.u[0] = u64::from(t.relid);
        lkc.i[1] = i64::from(SHARE_UPDATE_EXCLUSIVE_LOCK);
        let st = unsafe { b2_op(26, &mut lkc, eb) };
        if st != SiftStatus::Ok {
            return st;
        }
        let mut idx = INVALID_OID;
        let st = unsafe { sift_rs_col_track_legacy_trigger_index(t.oid, &mut idx, eb) };
        if st != SiftStatus::Ok {
            return st;
        }
        if oid_is_valid(idx) {
            let mut dc = CpgCall::default();
            dc.u[0] = u64::from(t.oid);
            dc.u[1] = u64::from(idx);
            let st = unsafe { b2_op(159, &mut dc, eb) };
            if st != SiftStatus::Ok {
                return st;
            }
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
            crate::r3_f1_bm_ffi::track::dv::sift_rs_col_dead_begin(
                index, log, old_rel, &mut out, eb,
            )
        });
    }
    out.cast()
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_dead_note_row(d: *mut c_void, old: *mut c_void, upto: i16) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::r3_f1_bm_ffi::track::dv::sift_rs_col_dead_note_row(d.cast(), old, upto, eb)
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_dead_add(d: *mut c_void, key: u64) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::r3_f1_bm_ffi::track::dv::sift_rs_col_dead_add(d.cast(), key, eb)
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_dead_end(d: *mut c_void) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::r3_f1_bm_ffi::track::dv::sift_rs_col_dead_end(d.cast(), eb)
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_track_check(heap: *mut c_void, index: *mut c_void) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::r3_f1_bm_ffi::track::track::sift_rs_col_track_check(heap, index, eb)
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_track_install(
    heap: *mut c_void,
    index: *mut c_void,
    concurrent: bool,
) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::r3_f1_bm_ffi::track::track::sift_rs_col_track_install(
                heap, index, concurrent, eb,
            )
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_track_rebaseline(index: *mut c_void, heap: *mut c_void) -> bool {
    let mut r = false;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::r3_f1_bm_ffi::track::track::sift_rs_col_track_rebaseline(index, heap, &mut r, eb)
        });
    }
    r
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_track_delete_trigger(trigger: u32) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::r3_f1_bm_ffi::track::drop::sift_rs_col_track_delete_trigger(trigger, eb)
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_track_dropping(indexoid: u32, heapoid: u32, concurrent: bool) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::r3_f1_bm_ffi::track::drop::sift_rs_col_track_dropping(
                indexoid, heapoid, concurrent, eb,
            )
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_track_orphan_fired() {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::r3_f1_bm_ffi::track::drop::sift_rs_col_track_orphan_fired(eb)
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_track_init() {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::r3_f1_bm_ffi::track::drop::sift_rs_col_track_init(eb)
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_track_orphans_main(main_arg: usize) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::r3_f1_bm_ffi::track::drop::sift_rs_col_track_orphans_main(main_arg as u32, eb)
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_f1_track_reconcile(index: *mut c_void) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::r3_f1_bm_ffi::track::track::sift_rs_col_f1_track_reconcile(index, eb)
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_track_own(log: *const c_void) -> bool {
    unsafe { crate::r3_f1_bm_ffi::track::track::sift_rs_col_track_own(log) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_track_ok_log(
    index: *mut c_void,
    heap: *mut c_void,
    snap: *mut c_void,
    log: *mut c_void,
) -> bool {
    let mut o = false;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::r3_f1_bm_ffi::track::track::sift_rs_col_track_ok_log(
                index, heap, snap, log, &mut o, eb,
            )
        });
    }
    o
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_track_incomplete(index: *mut c_void) -> bool {
    let mut o = false;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::r3_f1_bm_ffi::track::track::sift_rs_col_track_incomplete(index, &mut o, eb)
        });
    }
    o
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_f1_tracking(fcinfo: *mut c_void) -> usize {
    let mut out = 0usize;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            let relid = sift_cpg_arg_oid(fcinfo, 0);
            let mut oc = CpgCall::default();
            oc.u[0] = u64::from(relid);
            let st = b2_op(92, &mut oc, eb);
            if st != SiftStatus::Ok {
                return st;
            }
            let index = oc.u[0] as usize as *mut c_void;
            let heapoid = sift_cpg_rel_indrelid(index);
            let mut heap = ptr::null_mut();
            let st = sift_cpg_table_open(heapoid, ACCESS_SHARE_LOCK, &mut heap, eb);
            if st != SiftStatus::Ok {
                sift_cpg_index_close(index, 0);
                return st;
            }
            let mut vals = [false; 4];
            let st = crate::r3_f1_bm_ffi::track::track::sift_rs_col_f1_tracking(
                index,
                heap,
                vals.as_mut_ptr(),
                eb,
            );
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
