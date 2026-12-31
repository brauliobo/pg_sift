use super::transaction_hooks::*;
use crate::col::pg_prim::sift_cpg_now_ts;
use crate::col::track::swap::{sift_rs_col_track_function, sift_rs_col_track_trigger_index};
use crate::common::host_out;
use crate::leaf::pg;
use crate::track::{INVALID_OID, TrackTriggerC, oid_is_valid, xid_is_valid};
use core::ffi::c_int;
use core::ptr::{self, NonNull};
use sift_abi::HostMemCtx;
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::host_result;

/// Owned spinlock guard over the orphan shared-memory table.
pub(super) struct OrphanSpinGuard(NonNull<OrphanShmC>);
impl OrphanSpinGuard {
    pub(super) fn acquire(shm: NonNull<OrphanShmC>) -> Self {
        unsafe { pg::spin_acquire(shm.as_ptr().cast()) };
        Self(shm)
    }
}
impl Drop for OrphanSpinGuard {
    fn drop(&mut self) {
        unsafe { pg::spin_release(self.0.as_ptr().cast()) };
    }
}

/// Checked handle to one database slot in the shared-memory orphan table.
pub(super) struct OrphanSlotHandle {
    shm: NonNull<OrphanShmC>,
    slot: NonNull<OrphanDbSlotC>,
}
impl OrphanSlotHandle {
    pub(super) fn take_work(&self, first: bool, last_seq: &mut u64, out_xids: &mut [u32]) -> (u64, usize, bool) {
        let _lock = OrphanSpinGuard::acquire(self.shm);
        let sr = unsafe { &mut *self.slot.as_ptr() };
        let seq = sr.seq;
        let take = (sr.nxids.max(0) as usize).min(out_xids.len());
        if take > 0 {
            out_xids[..take].copy_from_slice(&sr.xids[..take]);
            sr.nxids = 0;
        }
        let new_work = (!first && seq != *last_seq) || take > 0;
        *last_seq = seq;
        (seq, take, new_work)
    }

    pub(super) fn check_done(&self, seen_seq: u64, all: bool, expired: bool) -> Result<(bool, bool), SiftError> {
        unsafe { pg::run(|eb| pg::raw::reset_latch(eb))? };
        let _lock = OrphanSpinGuard::acquire(self.shm);
        let sr = unsafe { &mut *self.slot.as_ptr() };
        let rerun = sr.seq != seen_seq;
        let mut done = false;
        if !rerun && (all || expired) {
            sr.worker_pid = 0;
            sr.procno = 0;
            sr.state = 0;
            unsafe { pg::worker_slot(false, -1) };
            done = true;
        }
        Ok((done, rerun))
    }
}

fn orphan_shm() -> Option<NonNull<OrphanShmC>> {
    NonNull::new(unsafe { pg::orphan_shm_get() as *mut OrphanShmC })
}

unsafe fn orphan_slot_locked(shm: NonNull<OrphanShmC>, db: u32, now: i64) -> Option<NonNull<OrphanDbSlotC>> {
    unsafe {
        let slots = &mut (*shm.as_ptr()).slots;
        let mut free_idx: Option<usize> = None;
        let mut idle_idx: Option<usize> = None;
        for (i, sr) in slots.iter().enumerate() {
            if sr.db == db {
                return NonNull::new(&raw mut slots[i]);
            }
            if sr.db == INVALID_OID && free_idx.is_none() {
                free_idx = Some(i);
            } else if idle_idx.is_none()
                && (sr.state == 0 || (sr.worker_pid == 0 && now - sr.claim_ts > ORPHAN_CLAIM_LEASE_US))
            {
                idle_idx = Some(i);
            }
        }
        let idx = free_idx.or(idle_idx)?;
        let slot = &raw mut slots[idx];
        sift_pg_base::zero::zero_slice(slot, 1);
        (*slot).db = db;
        NonNull::new(slot)
    }
}

unsafe fn orphan_slot_find_locked(shm: NonNull<OrphanShmC>, db: u32) -> Option<NonNull<OrphanDbSlotC>> {
    unsafe {
        let slots = &mut (*shm.as_ptr()).slots;
        for sr in slots.iter_mut() {
            if sr.db == db {
                return NonNull::new(ptr::from_mut(sr));
            }
        }
        None
    }
}

pub(super) fn scan_triggers(
    funcoid: u32,
    heapoid: u32,
    only_orphan: bool,
    mcxt: Option<&HostMemCtx>,
) -> Result<Vec<TrackTriggerC>, SiftError> {
    unsafe {
        let raw_cx = mcxt.map_or(ptr::null_mut(), |c| c.as_ptr().cast());
        let (n, raw) = pg::run(|eb| {
            pg::raw::host_oid_scan_begin(u64::from(funcoid), u64::from(heapoid), only_orphan, raw_cx, eb)
        })?;
        let typed: *const TrackTriggerC = raw.cast();
        let out = opt_slice(typed, n.max(0) as usize).to_vec();
        crate::c::sift_host_free(raw);
        Ok(out)
    }
}

pub(crate) fn still_orphan_rs(trigger: u32, funcoid: u32) -> Result<bool, SiftError> {
    let triggers = scan_triggers(funcoid, 0, false, None)?;
    if triggers.iter().any(|t| t.oid == trigger) {
        let idx = host_out(INVALID_OID, |o, eb| unsafe { sift_rs_col_track_trigger_index(trigger, o, eb) })?;
        return Ok(!oid_is_valid(idx));
    }
    Ok(false)
}

pub(super) fn drop_delete_trigger(trigger: u32) -> Result<(), SiftError> {
    unsafe { pg::run(|eb| pg::raw::object_address_set(u64::from(trigger), eb)) }
}

pub(super) fn drop_on_dropping(indexoid: u32, heapoid: u32, concurrent: bool) -> Result<(), SiftError> {
    unsafe {
        host_result!(crate::wbuf::arena::sift_rs_cwbuf_arena_forget(indexoid))?;
        pg::run(|eb| pg::raw::phase_visit(concurrent, u64::from(heapoid), eb))
    }
}

pub(super) fn drop_ask_orphans(xid: u32) -> Result<(), SiftError> {
    unsafe {
        let env = pg::worker_env();
        let mydb = env.0 as u32;
        if !env.3 {
            return Ok(());
        }
        let Some(shm) = orphan_shm() else {
            pg::run(|eb| pg::raw::worker_register(u64::from(xid), eb))?;
            return Ok(());
        };
        let valid_xid = xid_is_valid(xid);
        let now = sift_cpg_now_ts();
        let nap_us = i64::from(sift_r3_trk_naptime_ms()) * 1000;
        let (mut bail, mut need_spawn, mut wake_procno) = (false, true, 0i32);
        let slot = {
            let _lock = OrphanSpinGuard::acquire(shm);
            let slot = orphan_slot_locked(shm, mydb, now);
            if let Some(s) = slot {
                let sr = &mut *s.as_ptr();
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
            slot
        };
        if bail {
            return Ok(());
        }
        if wake_procno > 0 {
            pg::run(|eb| pg::raw::shm_wake(i64::from(wake_procno - 1), eb))?;
        }
        if need_spawn {
            let rc = pg::run(|eb| pg::raw::worker_register(u64::from(xid), eb))?;
            if rc == 0
                && let Some(s) = slot
            {
                let _lock = OrphanSpinGuard::acquire(shm);
                let sr = &mut *s.as_ptr();
                if sr.db == mydb && sr.claim_ts == now && sr.worker_pid == 0 {
                    sr.state = 0;
                }
            }
        }
        Ok(())
    }
}

#[inline]
pub(super) fn drop_track_func(missing_ok: bool) -> Result<u32, SiftError> {
    host_out(INVALID_OID, |o, eb| unsafe { sift_rs_col_track_function(missing_ok, o, eb) })
}

pub(super) fn drop_list_orphans(funcoid: u32, heapoid_filter: u32) -> Result<Vec<TrackTriggerC>, SiftError> {
    scan_triggers(funcoid, heapoid_filter, true, None)
}

fn drop_cond_lock_rel(relid: u32) -> Result<bool, SiftError> {
    let lc = unsafe {
        pg::run(|eb| pg::raw::conditional_lock_relation_oid(u64::from(relid), i64::from(ACCESS_EXCLUSIVE_LOCK), eb))?
    };
    Ok(lc != 0)
}

struct ActiveSnapGuard(bool);
impl Drop for ActiveSnapGuard {
    fn drop(&mut self) {
        if self.0 {
            let _ = unsafe { pg::run(|eb| pg::raw::pop_active_snapshot(eb)) };
        }
    }
}

pub(super) fn drop_clean_heap_orphans(heapoid: u32, funcoid: u32, oids: &[u32]) -> Result<bool, SiftError> {
    if !unsafe { crate::keycols::sift_catalog_write_ok() } || !drop_cond_lock_rel(heapoid)? {
        return Ok(false);
    }
    let pushed = unsafe { pg::run(|eb| pg::raw::active_snapshot_set(true, eb))? } != 0;
    let _snap = ActiveSnapGuard(pushed);
    for &trig in oids {
        if still_orphan_rs(trig, funcoid)? {
            drop_delete_trigger(trig)?;
        }
    }
    drop_cci()?;
    Ok(true)
}

pub(super) fn drop_cond_lock_delete(relid: u32, trig_oid: u32, funcoid: u32) -> Result<bool, SiftError> {
    if !drop_cond_lock_rel(relid)? {
        return Ok(false);
    }
    if still_orphan_rs(trig_oid, funcoid)? {
        drop_delete_trigger(trig_oid)?;
    }
    Ok(true)
}

pub(super) fn drop_cci() -> Result<(), SiftError> {
    unsafe { pg::run(|eb| pg::raw::command_counter_increment(eb)) }
}

pub(super) fn drop_top_xid() -> Result<u32, SiftError> {
    Ok(unsafe { pg::get_top_transaction_id()? } as u32)
}

#[inline]
pub(super) fn drop_top_xid_if_any() -> u32 {
    unsafe { pg::get_top_transaction_id_if_any() as u32 }
}

#[inline]
pub(super) fn drop_stmt_start_ts() -> i64 {
    unsafe { pg::get_current_statement_start_timestamp() as i64 }
}

#[inline]
pub(super) fn drop_xact_is_pre_end(event: c_int) -> bool {
    unsafe { pg::xact_is_pre_end(i64::from(event)) != 0 }
}

pub(super) fn drop_rel_exists(oid: u32) -> Result<bool, SiftError> {
    Ok(unsafe { pg::search_sys_cache_exists1(u64::from(oid))? } != 0)
}

pub(super) fn drop_finish_concurrent(heapoid: u32) -> Result<(), SiftError> {
    unsafe { pg::note_drop(u64::from(heapoid)) }
}

pub(super) fn drop_finish_keystore() -> Result<bool, SiftError> {
    Ok(unsafe { pg::keystore_finish_drops()? } != 0)
}

pub(super) fn drop_test_gate_and_mutant() -> Result<bool, SiftError> {
    Ok(unsafe { pg::orphan_gate()? } != 0)
}

pub(super) fn drop_init_callbacks() -> Result<(bool, i64), SiftError> {
    let c = unsafe { pg::run(|eb| pg::raw::xact_callback(eb))? };
    Ok((c.0 != 0, c.1))
}

pub(super) fn drop_worker_enter(xid: u32) -> Result<Option<(u32, Option<OrphanSlotHandle>)>, SiftError> {
    unsafe {
        let cur_cx = crate::col::pg_prim::sift_cpg_mcxt_current();
        pg::worker_context(cur_cx);
        let env = pg::worker_env();
        let (mydb, mypid, myprocno) = (env.0 as u32, env.1 as i32, env.2 as i32);
        let shm = orphan_shm();
        pg::run(|eb| pg::raw::set_current_statement_start_timestamp(eb))?;
        let lc = pg::run(|eb| pg::raw::set_locktag_advisory(!xid_is_valid(xid), eb))?;
        if lc == 0 {
            let wait_claim = if let Some(s_shm) = shm {
                let _lock = OrphanSpinGuard::acquire(s_shm);
                orphan_slot_find_locked(s_shm, mydb).is_some_and(|s| {
                    let sr = &*s.as_ptr();
                    sr.state != 0 && sr.worker_pid == 0
                })
            } else {
                false
            };
            if !wait_claim {
                pg::run(|eb| pg::raw::commit_transaction_command(eb))?;
                return Ok(None);
            }
            pg::run(|eb| pg::raw::set_locktag_advisory(false, eb))?;
        }
        pg::run(|eb| pg::raw::shm_register_before_exit(eb))?;
        let handle = if let Some(s_shm) = shm {
            let now = sift_cpg_now_ts();
            let _lock = OrphanSpinGuard::acquire(s_shm);
            orphan_slot_locked(s_shm, mydb, now).map(|slot| {
                let idx = slot.as_ptr().offset_from((*s_shm.as_ptr()).slots.as_ptr()) as i64;
                let sr = &mut *slot.as_ptr();
                sr.state = 1;
                sr.worker_pid = mypid;
                sr.procno = myprocno + 1;
                pg::worker_slot(true, idx);
                OrphanSlotHandle { shm: s_shm, slot }
            })
        } else {
            None
        };
        let funcoid = drop_track_func(true)?;
        pg::run(|eb| pg::raw::commit_transaction_command(eb))?;
        core::mem::forget(sift_pg_base::pg::PgMcxtGuard::switch(cur_cx));
        if !oid_is_valid(funcoid) {
            pg::worker_cleanup();
            let _ = pg::run(|eb| pg::raw::lock_release(eb));
            return Ok(None);
        }
        Ok(Some((funcoid, handle)))
    }
}
