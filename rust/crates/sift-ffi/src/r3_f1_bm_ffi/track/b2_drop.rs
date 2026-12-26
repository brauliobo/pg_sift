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

use super::b2_trk::*;

// =========================================================================
// `sift_r3_drop_*` & `OrphanShm` orchestration (replacing `f1_pg_track_drop.c`)
// =========================================================================

pub(super) unsafe fn orphan_shm_ptr() -> *mut OrphanShmC {
    let mut c = CpgCall::default();
    unsafe { b2_q(17, &mut c) as usize as *mut OrphanShmC }
}

pub(super) unsafe fn orphan_spin(shm: *mut OrphanShmC, acquire: bool) {
    let mut c = CpgCall::default();
    c.p[0] = shm.cast();
    c.i[0] = i64::from(!acquire);
    unsafe { b2_q(18, &mut c) };
}

pub(super) unsafe fn orphan_slot_locked(
    shm: *mut OrphanShmC,
    db: u32,
    now: i64,
) -> *mut OrphanDbSlotC {
    let mut free_slot: *mut OrphanDbSlotC = ptr::null_mut();
    let mut idle_slot: *mut OrphanDbSlotC = ptr::null_mut();
    for i in 0..ORPHAN_SHM_SLOTS {
        let s = unsafe { (&raw mut (*shm).slots[i]) };
        let sr = unsafe { &*s };
        if sr.db == db {
            return s;
        }
        if sr.db == INVALID_OID && free_slot.is_null() {
            free_slot = s;
        } else if idle_slot.is_null()
            && (sr.state == 0 || (sr.worker_pid == 0 && now - sr.claim_ts > ORPHAN_CLAIM_LEASE_US))
        {
            idle_slot = s;
        }
    }
    if free_slot.is_null() {
        free_slot = idle_slot;
    }
    if !free_slot.is_null() {
        unsafe {
            ptr::write_bytes(free_slot, 0, 1);
            (*free_slot).db = db;
        }
    }
    free_slot
}

pub(super) unsafe fn orphan_slot_find_locked(shm: *mut OrphanShmC, db: u32) -> *mut OrphanDbSlotC {
    for i in 0..ORPHAN_SHM_SLOTS {
        let s = unsafe { &raw mut (*shm).slots[i] };
        if unsafe { (*s).db } == db {
            return s;
        }
    }
    ptr::null_mut()
}

pub(crate) unsafe fn still_orphan_rs(
    trigger: u32,
    funcoid: u32,
    out: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.u[0] = u64::from(funcoid);
    c.u[1] = 0;
    c.b[0] = false;
    let st = unsafe { b2_op(158, &mut c, eb) };
    if st != SiftStatus::Ok {
        return st;
    }
    let arr = c.p[1].cast::<TrackTriggerC>();
    let n = c.u[0] as usize;
    let mut res = false;
    for i in 0..n {
        if unsafe { (*arr.add(i)).oid } == trigger {
            let mut idx = INVALID_OID;
            let st = unsafe { sift_rs_col_track_trigger_index(trigger, &mut idx, eb) };
            if st != SiftStatus::Ok {
                return st;
            }
            res = !oid_is_valid(idx);
            break;
        }
    }
    unsafe { *out = res };
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_r3_drop_delete_trigger(trigger: u32, eb: *mut SiftErrBuf) -> SiftStatus {
    let mut c = CpgCall::default();
    c.u[0] = u64::from(trigger);
    unsafe { b2_op(145, &mut c, eb) }
}

pub(crate) unsafe fn sift_r3_drop_on_dropping(
    indexoid: u32,
    heapoid: u32,
    concurrent: bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let st = unsafe { crate::r3_f1_ws_ffi::wbuf::arena::sift_rs_cwbuf_arena_forget(indexoid, eb) };
    if st != SiftStatus::Ok {
        return st;
    }
    let mut c = CpgCall::default();
    c.u[1] = u64::from(heapoid);
    c.b[0] = concurrent;
    unsafe { b2_op(146, &mut c, eb) }
}

pub(crate) unsafe fn sift_r3_drop_ask_orphans(xid: u32, eb: *mut SiftErrBuf) -> SiftStatus {
    let mut env = CpgCall::default();
    let mydb = unsafe { b2_q(19, &mut env) } as u32;
    if !env.b[0] {
        return SiftStatus::Ok;
    }
    let shm = unsafe { orphan_shm_ptr() };
    if shm.is_null() {
        let mut rc = CpgCall::default();
        rc.u[0] = u64::from(xid);
        return unsafe { b2_op(151, &mut rc, eb) };
    }
    let valid_xid = xid_is_valid(xid);
    let now = unsafe { sift_cpg_now_ts() };
    let nap_us = i64::from(unsafe { sift_r3_trk_naptime_ms() }) * 1000;
    let mut bail = false;
    let mut need_spawn = true;
    let mut wake_procno = 0i32;
    unsafe { orphan_spin(shm, true) };
    let slot = unsafe { orphan_slot_locked(shm, mydb, now) };
    if !slot.is_null() {
        let sr = unsafe { &mut *slot };
        if sr.state != 0 && sr.worker_pid == 0 && now - sr.claim_ts > ORPHAN_CLAIM_LEASE_US {
            sr.state = 0;
        }
        if !valid_xid {
            if sr.state != 0 || now - sr.fired_at < nap_us {
                bail = true;
            } else {
                sr.fired_at = now;
            }
        } else {
            let mut queued = false;
            sr.seq += 1;
            if sr.state != 0 && (sr.nxids as usize) < ORPHAN_PENDING_XIDS {
                sr.xids[sr.nxids as usize] = xid;
                sr.nxids += 1;
                queued = true;
            }
            if sr.state != 0 && queued {
                need_spawn = false;
                wake_procno = sr.procno;
            }
        }
        if !bail {
            if need_spawn && sr.state == 0 {
                sr.state = 1;
                sr.claim_ts = now;
                sr.worker_pid = 0;
                sr.procno = 0;
            } else if need_spawn {
                wake_procno = sr.procno;
            }
        }
    }
    unsafe { orphan_spin(shm, false) };
    if bail {
        return SiftStatus::Ok;
    }
    if wake_procno > 0 {
        let mut wc = CpgCall::default();
        wc.i[1] = i64::from(wake_procno - 1);
        let st = unsafe { b2_op(154, &mut wc, eb) };
        if st != SiftStatus::Ok {
            return st;
        }
    }
    if need_spawn {
        let mut rc = CpgCall::default();
        rc.u[0] = u64::from(xid);
        let st = unsafe { b2_op(151, &mut rc, eb) };
        if st != SiftStatus::Ok {
            return st;
        }
        if rc.u[0] == 0 && !slot.is_null() {
            unsafe { orphan_spin(shm, true) };
            let sr = unsafe { &mut *slot };
            if sr.db == mydb && sr.claim_ts == now && sr.worker_pid == 0 {
                sr.state = 0;
            }
            unsafe { orphan_spin(shm, false) };
        }
    }
    SiftStatus::Ok
}

#[inline]
pub(crate) unsafe fn sift_r3_drop_track_func(
    missing_ok: bool,
    out_oid: *mut u32,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_rs_col_track_function(missing_ok, out_oid, eb) }
}

pub(crate) unsafe fn sift_r3_drop_list_orphans(
    funcoid: u32,
    heapoid_filter: u32,
    out_arr: *mut *mut TrackTriggerC,
    out_n: *mut c_int,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.u[0] = u64::from(funcoid);
    c.u[1] = u64::from(heapoid_filter);
    c.b[0] = true;
    let st = unsafe { b2_op(158, &mut c, eb) };
    if st == SiftStatus::Ok {
        unsafe {
            *out_arr = c.p[1].cast();
            *out_n = c.u[0] as c_int;
        }
    }
    st
}

pub(crate) unsafe fn sift_r3_drop_clean_heap_orphans(
    heapoid: u32,
    funcoid: u32,
    oids: *const u32,
    n: c_int,
    out_clean: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    if !unsafe { crate::r3_f1_bm_ffi::keycols::sift_catalog_write_ok() } {
        unsafe { *out_clean = false };
        return SiftStatus::Ok;
    }
    let mut lc = CpgCall::default();
    lc.u[0] = u64::from(heapoid);
    lc.i[1] = i64::from(ACCESS_EXCLUSIVE_LOCK);
    let st = unsafe { b2_op(25, &mut lc, eb) };
    if st != SiftStatus::Ok || lc.u[0] == 0 {
        if st == SiftStatus::Ok {
            unsafe { *out_clean = false };
        }
        return st;
    }
    let mut sc = CpgCall::default();
    sc.b[0] = true;
    let st = unsafe { b2_op(66, &mut sc, eb) };
    if st != SiftStatus::Ok {
        return st;
    }
    let pushed = sc.u[0] != 0;
    let mut out_st = SiftStatus::Ok;
    for i in 0..(n.max(0) as usize) {
        let trig = unsafe { *oids.add(i) };
        let mut still = false;
        let st = unsafe { still_orphan_rs(trig, funcoid, &mut still, eb) };
        if st != SiftStatus::Ok {
            out_st = st;
            break;
        }
        if still {
            let st = unsafe { sift_r3_drop_delete_trigger(trig, eb) };
            if st != SiftStatus::Ok {
                out_st = st;
                break;
            }
        }
    }
    if out_st == SiftStatus::Ok {
        let mut cc = CpgCall::default();
        out_st = unsafe { b2_op(65, &mut cc, eb) };
    }
    if pushed {
        let mut sc = CpgCall::default();
        let mut eb2 = SiftErrBuf::zeroed();
        let _ = unsafe { b2_op(67, &mut sc, &mut eb2) };
    }
    if out_st == SiftStatus::Ok {
        unsafe { *out_clean = true };
    }
    out_st
}

pub(crate) unsafe fn sift_r3_drop_cond_lock_delete(
    relid: u32,
    trig_oid: u32,
    funcoid: u32,
    out_locked: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let mut lc = CpgCall::default();
    lc.u[0] = u64::from(relid);
    lc.i[1] = i64::from(ACCESS_EXCLUSIVE_LOCK);
    let st = unsafe { b2_op(25, &mut lc, eb) };
    if st != SiftStatus::Ok || lc.u[0] == 0 {
        if st == SiftStatus::Ok {
            unsafe { *out_locked = false };
        }
        return st;
    }
    unsafe { *out_locked = true };
    let mut still = false;
    let st = unsafe { still_orphan_rs(trig_oid, funcoid, &mut still, eb) };
    if st != SiftStatus::Ok || !still {
        return st;
    }
    unsafe { sift_r3_drop_delete_trigger(trig_oid, eb) }
}

pub(crate) unsafe fn sift_r3_drop_cci(eb: *mut SiftErrBuf) -> SiftStatus {
    let mut c = CpgCall::default();
    unsafe { b2_op(65, &mut c, eb) }
}

pub(crate) unsafe fn sift_r3_drop_top_xid(out_xid: *mut u32, eb: *mut SiftErrBuf) -> SiftStatus {
    let mut c = CpgCall::default();
    let st = unsafe { b2_op(31, &mut c, eb) };
    if st == SiftStatus::Ok {
        unsafe { *out_xid = c.u[0] as u32 };
    }
    st
}

#[inline]
pub(crate) unsafe fn sift_r3_drop_top_xid_if_any() -> u32 {
    let mut c = CpgCall::default();
    unsafe { b2_q(14, &mut c) as u32 }
}

#[inline]
pub(crate) unsafe fn sift_r3_drop_stmt_start_ts() -> i64 {
    let mut c = CpgCall::default();
    unsafe { b2_q(15, &mut c) as i64 }
}

#[inline]
pub(crate) unsafe fn sift_r3_drop_xact_is_pre_end(event: c_int) -> bool {
    let mut c = CpgCall::default();
    c.i[0] = i64::from(event);
    unsafe { b2_q(16, &mut c) != 0 }
}

pub(crate) unsafe fn sift_r3_drop_rel_exists(
    oid: u32,
    out_exists: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.u[0] = u64::from(oid);
    let st = unsafe { b2_op(147, &mut c, eb) };
    if st == SiftStatus::Ok {
        unsafe { *out_exists = c.u[0] != 0 };
    }
    st
}

pub(crate) unsafe fn sift_r3_drop_finish_concurrent(
    heapoid: u32,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.u[0] = u64::from(heapoid);
    unsafe { b2_op(148, &mut c, eb) }
}

pub(crate) unsafe fn sift_r3_drop_finish_keystore(
    out_deleted: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    let st = unsafe { b2_op(149, &mut c, eb) };
    if st == SiftStatus::Ok {
        unsafe { *out_deleted = c.u[0] != 0 };
    }
    st
}

pub(crate) unsafe fn sift_r3_drop_test_gate_and_mutant(
    out_skip: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[1] = 9;
    let st = unsafe { b2_op(116, &mut c, eb) };
    if st == SiftStatus::Ok {
        unsafe { *out_skip = c.u[0] != 0 };
    }
    st
}

pub(crate) unsafe fn sift_r3_drop_init_callbacks(
    out_in_xact: *mut bool,
    out_stmt_ts: *mut i64,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    let st = unsafe { b2_op(150, &mut c, eb) };
    if st == SiftStatus::Ok {
        unsafe {
            *out_in_xact = c.u[0] != 0;
            *out_stmt_ts = c.i[1];
        }
    }
    st
}

pub(crate) unsafe fn sift_r3_drop_worker_enter(
    xid: u32,
    out_run: *mut bool,
    out_funcoid: *mut u32,
    out_slot: *mut *mut c_void,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let cur_cx = unsafe { crate::r3_col_ffi::pg_prim::sift_cpg_mcxt_current() };
    let mut scx = CpgCall::default();
    scx.i[0] = 1;
    scx.p[0] = cur_cx.cast();
    unsafe { b2_q(20, &mut scx) };
    unsafe {
        *out_run = false;
        *out_funcoid = INVALID_OID;
        *out_slot = ptr::null_mut();
    }
    let mut env = CpgCall::default();
    let mydb = unsafe { b2_q(19, &mut env) } as u32;
    let mypid = env.i[0] as i32;
    let myprocno = env.i[1] as i32;
    let shm = unsafe { orphan_shm_ptr() };
    let mut tx = CpgCall::default();
    let st = unsafe { b2_op(63, &mut tx, eb) };
    if st != SiftStatus::Ok {
        return st;
    }
    let mut lc = CpgCall::default();
    lc.b[0] = !xid_is_valid(xid);
    let st = unsafe { b2_op(27, &mut lc, eb) };
    if st != SiftStatus::Ok {
        return st;
    }
    if lc.u[0] == 0 {
        let mut wait_claim = false;
        if !shm.is_null() {
            unsafe { orphan_spin(shm, true) };
            let s = unsafe { orphan_slot_find_locked(shm, mydb) };
            wait_claim = !s.is_null() && unsafe { (*s).state != 0 && (*s).worker_pid == 0 };
            unsafe { orphan_spin(shm, false) };
        }
        if !wait_claim {
            let mut cc = CpgCall::default();
            return unsafe { b2_op(64, &mut cc, eb) };
        }
        let mut lc2 = CpgCall::default();
        lc2.b[0] = false;
        let st = unsafe { b2_op(27, &mut lc2, eb) };
        if st != SiftStatus::Ok {
            return st;
        }
    }
    let mut ec = CpgCall::default();
    let st = unsafe { b2_op(153, &mut ec, eb) };
    if st != SiftStatus::Ok {
        return st;
    }
    let mut slot: *mut OrphanDbSlotC = ptr::null_mut();
    if !shm.is_null() {
        let now = unsafe { sift_cpg_now_ts() };
        unsafe { orphan_spin(shm, true) };
        slot = unsafe { orphan_slot_locked(shm, mydb, now) };
        if !slot.is_null() {
            let idx = unsafe { slot.offset_from((*shm).slots.as_ptr()) } as i64;
            unsafe {
                (*slot).state = 1;
                (*slot).worker_pid = mypid;
                (*slot).procno = myprocno + 1;
            }
            let mut oc = CpgCall::default();
            oc.i[0] = 0;
            oc.i[1] = idx;
            oc.b[0] = true;
            unsafe { b2_q(20, &mut oc) };
        }
        unsafe { orphan_spin(shm, false) };
    }
    let mut funcoid = INVALID_OID;
    let st = unsafe { sift_rs_col_track_function(true, &mut funcoid, eb) };
    if st != SiftStatus::Ok {
        return st;
    }
    let mut cc = CpgCall::default();
    let st = unsafe { b2_op(64, &mut cc, eb) };
    if st != SiftStatus::Ok {
        return st;
    }
    unsafe { crate::r3_col_ffi::pg_prim::sift_cpg_mcxt_switch(cur_cx) };
    if !oid_is_valid(funcoid) {
        let mut xc = CpgCall::default();
        xc.i[0] = 2;
        unsafe { b2_q(20, &mut xc) };
        let mut rl = CpgCall::default();
        let _ = unsafe { b2_op(28, &mut rl, eb) };
        return SiftStatus::Ok;
    }
    unsafe {
        *out_run = true;
        *out_funcoid = funcoid;
        *out_slot = slot.cast();
    }
    SiftStatus::Ok
}
