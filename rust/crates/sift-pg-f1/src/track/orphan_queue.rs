use super::transaction_hooks::*;
use crate::col::pg_prim::sift_cpg_now_ts;
use crate::col::track::swap::{sift_rs_col_track_function, sift_rs_col_track_trigger_index};
use crate::common::host_out;
use crate::leaf::pg;
use crate::track::{INVALID_OID, TrackTriggerC, oid_is_valid, xid_is_valid};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_host::SiftError;
use sift_pg_base::host_result;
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
            sift_pg_base::zero::zero_slice(free_slot, 1);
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
pub(crate) unsafe fn still_orphan_rs(trigger: u32, funcoid: u32) -> Result<bool, SiftError> {
    unsafe {
        let c = pg::run(|eb| {
            pg::raw::host_oid_scan_begin(u64::from(funcoid), 0, false, ptr::null_mut(), eb)
        })?;
        let arr = c.1.cast::<TrackTriggerC>();
        for i in 0..(c.0 as usize) {
            if (*arr.add(i)).oid == trigger {
                let idx = host_out(INVALID_OID, |o, eb| {
                    sift_rs_col_track_trigger_index(trigger, o, eb)
                })?;
                return Ok(!oid_is_valid(idx));
            }
        }
        Ok(false)
    }
}
pub(crate) unsafe fn sift_r3_drop_delete_trigger(trigger: u32) -> Result<(), SiftError> {
    unsafe { pg::run(|eb| pg::raw::object_address_set(u64::from(trigger), eb)) }
}
pub(crate) unsafe fn sift_r3_drop_on_dropping(
    indexoid: u32,
    heapoid: u32,
    concurrent: bool,
) -> Result<(), SiftError> {
    unsafe {
        host_result!(crate::wbuf::arena::sift_rs_cwbuf_arena_forget(indexoid))?;
        pg::run(|eb| pg::raw::phase_visit(concurrent, u64::from(heapoid), eb))
    }
}
pub(crate) unsafe fn sift_r3_drop_ask_orphans(xid: u32) -> Result<(), SiftError> {
    unsafe {
        let env = pg::worker_env();
        let mydb = env.0 as u32;
        if !env.3 {
            return Ok(());
        }
        let shm = orphan_shm_ptr();
        if shm.is_null() {
            pg::run(|eb| pg::raw::worker_register(u64::from(xid), eb))?;
            return Ok(());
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
            return Ok(());
        }
        if wake_procno > 0 {
            pg::run(|eb| pg::raw::shm_wake(i64::from(wake_procno - 1), eb))?;
        }
        if need_spawn {
            let rc = pg::run(|eb| pg::raw::worker_register(u64::from(xid), eb))?;
            if rc == 0 && !slot.is_null() {
                orphan_spin(shm, true);
                let sr = &mut *slot;
                if sr.db == mydb && sr.claim_ts == now && sr.worker_pid == 0 {
                    sr.state = 0;
                }
                orphan_spin(shm, false);
            }
        }
        Ok(())
    }
}
#[inline]
pub(crate) unsafe fn sift_r3_drop_track_func(missing_ok: bool) -> Result<u32, SiftError> {
    host_out(INVALID_OID, |o, eb| unsafe {
        sift_rs_col_track_function(missing_ok, o, eb)
    })
}
pub(crate) unsafe fn sift_r3_drop_list_orphans(
    funcoid: u32,
    heapoid_filter: u32,
) -> Result<(*mut TrackTriggerC, c_int), SiftError> {
    let c = unsafe {
        pg::run(|eb| {
            pg::raw::host_oid_scan_begin(
                u64::from(funcoid),
                u64::from(heapoid_filter),
                true,
                ptr::null_mut(),
                eb,
            )
        })?
    };
    Ok((c.1.cast(), c.0 as c_int))
}
unsafe fn drop_cond_lock_rel(relid: u32) -> Result<bool, SiftError> {
    let lc = unsafe {
        pg::run(|eb| {
            pg::raw::conditional_lock_relation_oid(
                u64::from(relid),
                i64::from(ACCESS_EXCLUSIVE_LOCK),
                eb,
            )
        })?
    };
    Ok(lc != 0)
}
pub(crate) unsafe fn sift_r3_drop_clean_heap_orphans(
    heapoid: u32,
    funcoid: u32,
    oids: &[u32],
) -> Result<bool, SiftError> {
    unsafe {
        if !crate::keycols::sift_catalog_write_ok() || !drop_cond_lock_rel(heapoid)? {
            return Ok(false);
        }
        let pushed = pg::run(|eb| pg::raw::active_snapshot_set(true, eb))? != 0;
        let res = (|| -> Result<(), SiftError> {
            for &trig in oids {
                if still_orphan_rs(trig, funcoid)? {
                    sift_r3_drop_delete_trigger(trig)?;
                }
            }
            pg::run(|eb| pg::raw::command_counter_increment(eb))
        })();
        if pushed {
            let _ = pg::run(|eb| pg::raw::pop_active_snapshot(eb));
        }
        res?;
        Ok(true)
    }
}
pub(crate) unsafe fn sift_r3_drop_cond_lock_delete(
    relid: u32,
    trig_oid: u32,
    funcoid: u32,
) -> Result<bool, SiftError> {
    unsafe {
        if !drop_cond_lock_rel(relid)? {
            return Ok(false);
        }
        if still_orphan_rs(trig_oid, funcoid)? {
            sift_r3_drop_delete_trigger(trig_oid)?;
        }
        Ok(true)
    }
}
pub(crate) unsafe fn sift_r3_drop_cci() -> Result<(), SiftError> {
    unsafe { pg::run(|eb| pg::raw::command_counter_increment(eb)) }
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
pub(crate) unsafe fn sift_r3_drop_init_callbacks() -> Result<(bool, i64), SiftError> {
    let c = unsafe { pg::run(|eb| pg::raw::xact_callback(eb))? };
    Ok((c.0 != 0, c.1))
}
pub(crate) unsafe fn sift_r3_drop_worker_enter(
    xid: u32,
) -> Result<Option<(u32, *mut c_void)>, SiftError> {
    unsafe {
        let cur_cx = crate::col::pg_prim::sift_cpg_mcxt_current();
        pg::worker_context(cur_cx);
        let env = pg::worker_env();
        let (mydb, mypid, myprocno) = (env.0 as u32, env.1 as i32, env.2 as i32);
        let shm = orphan_shm_ptr();
        pg::run(|eb| pg::raw::set_current_statement_start_timestamp(eb))?;
        let lc = pg::run(|eb| pg::raw::set_locktag_advisory(!xid_is_valid(xid), eb))?;
        if lc == 0 {
            let mut wait_claim = false;
            if !shm.is_null() {
                orphan_spin(shm, true);
                let s = orphan_slot_find_locked(shm, mydb);
                wait_claim = !s.is_null() && (*s).state != 0 && (*s).worker_pid == 0;
                orphan_spin(shm, false);
            }
            if !wait_claim {
                pg::run(|eb| pg::raw::commit_transaction_command(eb))?;
                return Ok(None);
            }
            pg::run(|eb| pg::raw::set_locktag_advisory(false, eb))?;
        }
        pg::run(|eb| pg::raw::shm_register_before_exit(eb))?;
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
        let funcoid = sift_r3_drop_track_func(true)?;
        pg::run(|eb| pg::raw::commit_transaction_command(eb))?;
        core::mem::forget(sift_pg_base::pg::PgMcxtGuard::switch(cur_cx));
        if !oid_is_valid(funcoid) {
            pg::worker_cleanup();
            let _ = pg::run(|eb| pg::raw::lock_release(eb));
            return Ok(None);
        }
        Ok(Some((funcoid, slot.cast())))
    }
}
