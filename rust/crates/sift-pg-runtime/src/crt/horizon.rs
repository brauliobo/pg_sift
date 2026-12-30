use super::{CFullTransactionId, CLockRelId, fxid_is_valid, sift_r3_host_xact_touch};
pub(crate) use crate::crt::host::runtime::{
    sift_r3_host_current_subxid, sift_r3_host_horizon_compute, sift_r3_host_horizon_removable,
    sift_r3_host_in_parallel_mode, sift_r3_host_proc_needs_read_guard,
    sift_r3_host_register_horizon_cbs, sift_r3_host_rel_lock_id,
    sift_r3_host_standby_feedback_horizon, sift_r3_host_standby_replay_floor,
    sift_r3_host_vac_cond_lock_excl_and_unlock, sift_r3_host_vac_lock_held,
    sift_r3_host_vac_lock_share, sift_r3_host_vac_unlock_share, sift_r3_host_vac_unlock_share_lr,
};
use core::cell::RefCell;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_maint::horizon_holds::{
    HorizonHoldTable, MAX_VACUUM_HOLD_FRAMES, VacuumHoldFrame, VacuumHoldKey, VacuumReadHold,
};
#[inline]
const fn hold_key(lr: CLockRelId) -> VacuumHoldKey {
    VacuumHoldKey {
        rel_id: lr.rel_id,
        db_id: lr.db_id,
    }
}
sift_pg_base::pg_backend_local! {
    static HORIZON: RefCell<HorizonHoldTable> = const { RefCell::new(HorizonHoldTable::new()) };
}
pub(crate) fn sift_rs_r3_horizon_xact_end() {
    HORIZON.with(|cell| cell.borrow_mut().clear_all());
}
pub(crate) fn sift_rs_r3_horizon_subxact(is_abort: bool, my_subid: u32, parent_subid: u32) {
    HORIZON.with(|cell| cell.borrow_mut().on_subxact(is_abort, my_subid, parent_subid));
}
pub(crate) use self::sift_r3_host_horizon_compute as sift_rs_r3_horizon;
pub(crate) use self::sift_r3_host_horizon_removable as sift_rs_r3_horizon_removable;
pub unsafe fn sift_rs_r3_horizon_vac_acquire(
    index: *mut HostRel,
    pin_existing: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res: Result<(), sift_host::SiftError> = (|| unsafe {
        let lr = sift_r3_host_rel_lock_id(index);
        if !sift_r3_host_vac_lock_held(lr) {
            HORIZON.with(|cell| {
                let mut st = cell.borrow_mut();
                if let Some(idx) = st.find(hold_key(lr), false) {
                    st.holds[idx] = VacuumReadHold::default();
                }
            });
        }
        sift_pg_base::host_result!(sift_r3_host_vac_lock_share(index))?;
        sift_r3_host_xact_touch();
        if HORIZON
            .with(|cell| !core::mem::replace(&mut cell.borrow_mut().callbacks_registered, true))
        {
            sift_r3_host_register_horizon_cbs();
        }
        let need_fence = HORIZON.with(|cell| {
            let mut st = cell.borrow_mut();
            let idx = st.find(hold_key(lr), true)?;
            let h = &st.holds[idx];
            let want = (h.depth == 0 && !pin_existing)
                || (h.depth > 0 && !pin_existing && !fxid_is_valid(h.fence));
            Some((idx, want))
        });
        let Some((idx, want_fence)) = need_fence else {
            return Ok(());
        };
        let mut fence = 0u64;
        if want_fence {
            sift_pg_base::host_result!(sift_r3_host_horizon_compute(index, &mut fence))?;
        }
        let subxid = sift_r3_host_current_subxid();
        HORIZON.with(|cell| {
            let mut st = cell.borrow_mut();
            let h = &mut st.holds[idx];
            if h.depth == 0 {
                h.pin_depth = 0;
                h.nframes = 0;
                h.fence = if pin_existing { 0 } else { fence };
            } else if !pin_existing && !fxid_is_valid(h.fence) {
                h.fence = fence;
            }
            h.depth += 1;
            if pin_existing {
                h.pin_depth += 1;
            }
            if h.nframes < MAX_VACUUM_HOLD_FRAMES {
                h.frames[h.nframes] = VacuumHoldFrame {
                    subxid,
                    is_pin: pin_existing,
                };
                h.nframes += 1;
            }
        });
        Ok(())
    })();
    match res {
        Ok(()) => SiftStatus::Ok,
        Err(e) => unsafe { sift_pg_base::guard::write_error(err, &e) },
    }
}
fn vacuum_read_release(lr: CLockRelId, prefer_pin: bool) {
    HORIZON.with(|cell| cell.borrow_mut().release(hold_key(lr), prefer_pin));
}
pub unsafe extern "C" fn sift_horizon_vacuum_read_end(index: *mut HostRel) {
    let lr = unsafe { sift_r3_host_rel_lock_id(index) };
    vacuum_read_release(lr, false);
    unsafe { sift_r3_host_vac_unlock_share(index) };
}
pub extern "C" fn sift_horizon_vacuum_read_end_lockrel(lock_rel: CLockRelId) {
    vacuum_read_release(lock_rel, true);
    sift_r3_host_vac_unlock_share_lr(lock_rel);
}
pub unsafe extern "C" fn sift_rs_r3_horizon_read_guard(
    index: *mut HostRel,
    out_guarded: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let guarded = sift_r3_host_proc_needs_read_guard();
        if guarded {
            let st = sift_rs_r3_horizon_vac_acquire(index, true, err);
            if !st.is_ok() {
                return st;
            }
        }
        *out_guarded = guarded;
        SiftStatus::Ok
    }
}
pub unsafe extern "C" fn sift_horizon_read_unguard(index: *mut HostRel, guarded: bool) {
    if guarded {
        unsafe { sift_horizon_vacuum_read_end(index) };
    }
}
pub unsafe fn sift_horizon_vacuum_reading(index: *mut sift_abi::HostRel) -> bool {
    unsafe {
        let lr = sift_r3_host_rel_lock_id(index);
        if sift_r3_host_vac_lock_held(lr) {
            return true;
        }
        !sift_r3_host_vac_cond_lock_excl_and_unlock(index)
    }
}
pub unsafe fn sift_horizon_vacuum_reading_other(
    index: *mut sift_abi::HostRel,
    self_fence: *mut CFullTransactionId,
) -> bool {
    unsafe {
        if !self_fence.is_null() {
            (*self_fence).value = 0;
        }
        if !sift_r3_host_vac_cond_lock_excl_and_unlock(index) {
            return true;
        }
        if sift_r3_host_in_parallel_mode() {
            return !self_fence.is_null();
        }
        let lr = sift_r3_host_rel_lock_id(index);
        if sift_r3_host_vac_lock_held(lr) {
            let fence_opt = HORIZON.with(|cell| {
                let mut st = cell.borrow_mut();
                let idx = st.find(hold_key(lr), false)?;
                let h = &st.holds[idx];
                if h.depth == 0 || h.pin_depth > 0 || !fxid_is_valid(h.fence) {
                    None
                } else {
                    Some(h.fence)
                }
            });
            match fence_opt {
                None => return true,
                Some(f) => {
                    if !self_fence.is_null() {
                        (*self_fence).value = f;
                    }
                    return false;
                }
            }
        }
        false
    }
}
pub extern "C" fn sift_standby_replay_floor() -> u64 {
    sift_r3_host_standby_replay_floor()
}
pub fn sift_standby_feedback_horizon() -> CFullTransactionId {
    CFullTransactionId {
        value: sift_r3_host_standby_feedback_horizon(),
    }
}
