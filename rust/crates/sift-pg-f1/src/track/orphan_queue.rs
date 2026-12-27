use super::transaction_hooks::*;
use crate::col::pg_prim::sift_cpg_now_ts;
use crate::col::track::swap::{sift_rs_col_track_function, sift_rs_col_track_trigger_index};
use crate::leaf::pg;
use crate::track::{INVALID_OID, TrackTriggerC, oid_is_valid, xid_is_valid};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};
pub(super) fn orphan_shm_ptr() -> *mut OrphanShmC {
    unsafe { pg::orphan_shm_get() as *mut OrphanShmC }
}
pub(super) unsafe fn orphan_spin(shm: *mut OrphanShmC, acquire: bool) {
    unsafe {
        if acquire {
            pg::spin_acquire(shm.cast())
        } else {
            pg::spin_release(shm.cast())
        }
    };
}
pub(super) unsafe fn orphan_slot_locked(
    shm: *mut OrphanShmC,
    db: u32,
    now: i64,
) -> *mut OrphanDbSlotC {
    unsafe {
        let mut free_slot: *mut OrphanDbSlotC = ptr::null_mut();
        let mut idle_slot: *mut OrphanDbSlotC = ptr::null_mut();
        for i in 0..ORPHAN_SHM_SLOTS {
            let s = (&raw mut (*shm).slots[i]);
            let sr = &*s;
            if sr.db == db {
                return s;
            }
            if sr.db == INVALID_OID && free_slot.is_null() {
                free_slot = s;
            } else if idle_slot.is_null()
                && (sr.state == 0
                    || (sr.worker_pid == 0 && now - sr.claim_ts > ORPHAN_CLAIM_LEASE_US))
            {
                idle_slot = s;
            }
        }
        if free_slot.is_null() {
            free_slot = idle_slot;
        }
        if !free_slot.is_null() {
            ptr::write_bytes(free_slot, 0, 1);
            (*free_slot).db = db;
        }
        free_slot
    }
}
pub(super) unsafe fn orphan_slot_find_locked(shm: *mut OrphanShmC, db: u32) -> *mut OrphanDbSlotC {
    unsafe {
        for i in 0..ORPHAN_SHM_SLOTS {
            let s = &raw mut (*shm).slots[i];
            if (*s).db == db {
                return s;
            }
        }
        ptr::null_mut()
    }
}
pub(crate) unsafe fn still_orphan_rs(
    trigger: u32,
    funcoid: u32,
    out: &mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let c = crate::pg_value!(pg::raw::host_oid_scan_begin(
            u64::from(funcoid),
            0,
            false,
            core::ptr::null_mut(),
            eb
        ));
        let arr = c.1.cast::<TrackTriggerC>();
        let (n, mut res) = (c.0 as usize, false);
        for i in 0..n {
            if (*arr.add(i)).oid == trigger {
                let mut idx = INVALID_OID;
                crate::try_status!(sift_rs_col_track_trigger_index(trigger, &mut idx, eb));
                res = !oid_is_valid(idx);
                break;
            }
        }
        *out = res;
        SiftStatus::Ok
    }
}
pub(crate) unsafe fn sift_r3_drop_delete_trigger(trigger: u32, eb: *mut SiftErrBuf) -> SiftStatus {
    unsafe { pg::raw::object_address_set(u64::from(trigger), eb) }.0
}
pub(crate) unsafe fn sift_r3_drop_on_dropping(
    indexoid: u32,
    heapoid: u32,
    concurrent: bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::try_status!(crate::wbuf::arena::sift_rs_cwbuf_arena_forget(indexoid, eb));
        pg::raw::phase_visit(concurrent, u64::from(heapoid), eb).0
    }
}
pub(crate) unsafe fn sift_r3_drop_ask_orphans(xid: u32, eb: *mut SiftErrBuf) -> SiftStatus {
    unsafe {
        let env = pg::worker_env();
        let mydb = env.0 as u32;
        if !env.3 {
            return SiftStatus::Ok;
        }
        let shm = orphan_shm_ptr();
        if shm.is_null() {
            return pg::raw::worker_register(u64::from(xid), eb).0;
        }
        let valid_xid = xid_is_valid(xid);
        let now = sift_cpg_now_ts();
        let nap_us = i64::from(sift_r3_trk_naptime_ms()) * 1000;
        let (mut bail, mut need_spawn, mut wake_procno) = (false, true, 0i32);
        orphan_spin(shm, true);
        let slot = orphan_slot_locked(shm, mydb, now);
        if !slot.is_null() {
            let sr = &mut *slot;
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
        orphan_spin(shm, false);
        if bail {
            return SiftStatus::Ok;
        }
        if wake_procno > 0 {
            crate::pg_value!(pg::raw::shm_wake(i64::from(wake_procno - 1), eb));
        }
        if need_spawn {
            let rc = crate::pg_value!(pg::raw::worker_register(u64::from(xid), eb));
            if rc == 0 && !slot.is_null() {
                orphan_spin(shm, true);
                let sr = &mut *slot;
                if sr.db == mydb && sr.claim_ts == now && sr.worker_pid == 0 {
                    sr.state = 0;
                }
                orphan_spin(shm, false);
            }
        }
        SiftStatus::Ok
    }
}
#[inline]
pub(crate) unsafe fn sift_r3_drop_track_func(
    missing_ok: bool,
    out_oid: &mut u32,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_rs_col_track_function(missing_ok, out_oid, eb) }
}
pub(crate) unsafe fn sift_r3_drop_list_orphans(
    funcoid: u32,
    heapoid_filter: u32,
    out_arr: &mut *mut TrackTriggerC,
    out_n: *mut c_int,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let (st, c) = pg::raw::host_oid_scan_begin(
            u64::from(funcoid),
            u64::from(heapoid_filter),
            true,
            core::ptr::null_mut(),
            eb,
        );
        if st == SiftStatus::Ok {
            *out_arr = c.1.cast();
            *out_n = c.0 as c_int;
        }
        st
    }
}
unsafe fn drop_cond_lock_rel(
    relid: u32,
    out_flag: &mut bool,
    eb: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    let (st, lc) = unsafe {
        pg::raw::conditional_lock_relation_oid(
            u64::from(relid),
            i64::from(ACCESS_EXCLUSIVE_LOCK),
            eb,
        )
    };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    if lc == 0 {
        *out_flag = false;
        return Ok(false);
    }
    Ok(true)
}
pub(crate) unsafe fn sift_r3_drop_clean_heap_orphans(
    heapoid: u32,
    funcoid: u32,
    oids: *const u32,
    n: c_int,
    out_clean: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        if !crate::keycols::sift_catalog_write_ok() {
            *out_clean = false;
            return SiftStatus::Ok;
        }
        match drop_cond_lock_rel(heapoid, &mut *(out_clean), eb) {
            Ok(true) => {}
            Ok(false) => return SiftStatus::Ok,
            Err(st) => return st,
        }
        let sc = crate::pg_value!(pg::raw::active_snapshot_set(true, eb));
        let pushed = sc != 0;
        let mut out_st = SiftStatus::Ok;
        for &trig in sift_pg_base::guard::opt_slice(oids, n.max(0) as usize) {
            let mut still = false;
            let st = still_orphan_rs(trig, funcoid, &mut still, eb);
            if st != SiftStatus::Ok {
                out_st = st;
                break;
            }
            if still {
                let st = sift_r3_drop_delete_trigger(trig, eb);
                if st != SiftStatus::Ok {
                    out_st = st;
                    break;
                }
            }
        }
        if out_st == SiftStatus::Ok {
            out_st = pg::raw::command_counter_increment(eb).0;
        }
        if pushed {
            let mut eb2 = SiftErrBuf::zeroed();
            let _ = pg::raw::pop_active_snapshot(&mut eb2).0;
        }
        if out_st == SiftStatus::Ok {
            *out_clean = true;
        }
        out_st
    }
}
pub(crate) unsafe fn sift_r3_drop_cond_lock_delete(
    relid: u32,
    trig_oid: u32,
    funcoid: u32,
    out_locked: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        match drop_cond_lock_rel(relid, &mut *(out_locked), eb) {
            Ok(true) => {}
            Ok(false) => return SiftStatus::Ok,
            Err(st) => return st,
        }
        *out_locked = true;
        let mut still = false;
        let st = still_orphan_rs(trig_oid, funcoid, &mut still, eb);
        if st != SiftStatus::Ok || !still {
            return st;
        }
        sift_r3_drop_delete_trigger(trig_oid, eb)
    }
}
pub(crate) unsafe fn sift_r3_drop_cci(eb: *mut SiftErrBuf) -> SiftStatus {
    unsafe { pg::raw::command_counter_increment(eb).0 }
}
pub(crate) fn sift_r3_drop_top_xid() -> Result<u32, sift_host::SiftError> {
    let c = unsafe { pg::get_top_transaction_id() }?;
    Ok(c as u32)
}
#[inline]
pub(crate) fn sift_r3_drop_top_xid_if_any() -> u32 {
    unsafe { pg::get_top_transaction_id_if_any() as u32 }
}
#[inline]
pub(crate) fn sift_r3_drop_stmt_start_ts() -> i64 {
    unsafe { pg::get_current_statement_start_timestamp() as i64 }
}
#[inline]
pub(crate) fn sift_r3_drop_xact_is_pre_end(event: c_int) -> bool {
    unsafe { pg::xact_is_pre_end(i64::from(event)) != 0 }
}
pub(crate) fn sift_r3_drop_rel_exists(oid: u32) -> Result<bool, sift_host::SiftError> {
    let c = unsafe { pg::search_sys_cache_exists1(u64::from(oid)) }?;
    Ok(c != 0)
}
pub(crate) fn sift_r3_drop_finish_concurrent(heapoid: u32) -> Result<(), sift_host::SiftError> {
    unsafe { pg::note_drop(u64::from(heapoid)) }
}
pub(crate) fn sift_r3_drop_finish_keystore() -> Result<bool, sift_host::SiftError> {
    let c = unsafe { pg::keystore_finish_drops() }?;
    Ok(c != 0)
}
pub(crate) fn sift_r3_drop_test_gate_and_mutant() -> Result<bool, sift_host::SiftError> {
    let c = unsafe { pg::orphan_gate() }?;
    Ok(c != 0)
}
pub(crate) unsafe fn sift_r3_drop_init_callbacks(
    out_in_xact: &mut bool,
    out_stmt_ts: *mut i64,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let (st, c) = pg::raw::xact_callback(eb);
        if st == SiftStatus::Ok {
            *out_in_xact = c.0 != 0;
            *out_stmt_ts = c.1;
        }
        st
    }
}
pub(crate) unsafe fn sift_r3_drop_worker_enter(
    xid: u32,
    out_run: &mut bool,
    out_funcoid: &mut u32,
    out_slot: *mut *mut c_void,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let cur_cx = crate::col::pg_prim::sift_cpg_mcxt_current();
        pg::worker_context(cur_cx);
        *out_run = false;
        *out_funcoid = INVALID_OID;
        *out_slot = ptr::null_mut();
        let env = pg::worker_env();
        let (mydb, mypid, myprocno) = (env.0 as u32, env.1 as i32, env.2 as i32);
        let shm = orphan_shm_ptr();
        crate::pg_value!(pg::raw::set_current_statement_start_timestamp(eb));
        let lc = crate::pg_value!(pg::raw::set_locktag_advisory(!xid_is_valid(xid), eb));
        if lc == 0 {
            let mut wait_claim = false;
            if !shm.is_null() {
                orphan_spin(shm, true);
                let s = orphan_slot_find_locked(shm, mydb);
                wait_claim = !s.is_null() && (*s).state != 0 && (*s).worker_pid == 0;
                orphan_spin(shm, false);
            }
            if !wait_claim {
                return pg::raw::commit_transaction_command(eb).0;
            }
            crate::pg_value!(pg::raw::set_locktag_advisory(false, eb));
        }
        crate::pg_value!(pg::raw::shm_register_before_exit(eb));
        let mut slot: *mut OrphanDbSlotC = ptr::null_mut();
        if !shm.is_null() {
            let now = sift_cpg_now_ts();
            orphan_spin(shm, true);
            slot = orphan_slot_locked(shm, mydb, now);
            if !slot.is_null() {
                let idx = (slot.offset_from((*shm).slots.as_ptr())) as i64;
                (*slot).state = 1;
                (*slot).worker_pid = mypid;
                (*slot).procno = myprocno + 1;
                pg::worker_slot(true, idx);
            }
            orphan_spin(shm, false);
        }
        let mut funcoid = INVALID_OID;
        crate::try_status!(sift_rs_col_track_function(true, &mut funcoid, eb));
        crate::pg_value!(pg::raw::commit_transaction_command(eb));
        crate::col::pg_prim::sift_cpg_mcxt_switch(cur_cx);
        if !oid_is_valid(funcoid) {
            pg::worker_cleanup();
            pg::raw::lock_release(eb);
            return SiftStatus::Ok;
        }
        *out_run = true;
        *out_funcoid = funcoid;
        *out_slot = slot.cast();
        SiftStatus::Ok
    }
}
