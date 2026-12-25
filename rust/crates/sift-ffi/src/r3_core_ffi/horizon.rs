//! Rust cutover of `src/core/horizon.c`.

pub(crate) use crate::r3_core_ffi::crt::runtime::{
    sift_r3_host_current_subxid, sift_r3_host_horizon_compute, sift_r3_host_horizon_removable,
    sift_r3_host_in_parallel_mode, sift_r3_host_proc_needs_read_guard,
    sift_r3_host_register_horizon_cbs, sift_r3_host_rel_lock_id,
    sift_r3_host_standby_feedback_horizon, sift_r3_host_standby_replay_floor,
    sift_r3_host_vac_cond_lock_excl_and_unlock, sift_r3_host_vac_lock_held,
    sift_r3_host_vac_lock_share, sift_r3_host_vac_unlock_share, sift_r3_host_vac_unlock_share_lr,
};
use core::cell::RefCell;
use core::ffi::c_void;
use sift_abi::{SiftErrBuf, SiftStatus};

use super::{CFullTransactionId, CLockRelId, fxid_is_valid, sift_r3_host_xact_touch};

const MAX_VACUUM_READ_HOLDS: usize = 32;
const MAX_VACUUM_HOLD_FRAMES: usize = 32;

#[derive(Clone, Copy, Debug, Default)]
struct VacuumHoldFrame {
    subxid: u32,
    is_pin: bool,
}

#[derive(Clone, Copy, Debug, Default)]
struct VacuumReadHold {
    lock_rel: CLockRelId,
    depth: u32,
    pin_depth: u32,
    fence: u64,
    nframes: usize,
    frames: [VacuumHoldFrame; MAX_VACUUM_HOLD_FRAMES],
}

struct HorizonState {
    holds: [VacuumReadHold; MAX_VACUUM_READ_HOLDS],
    callbacks_registered: bool,
}

impl HorizonState {
    const fn new() -> Self {
        Self {
            holds: [VacuumReadHold {
                lock_rel: CLockRelId {
                    rel_id: 0,
                    db_id: 0,
                },
                depth: 0,
                pin_depth: 0,
                fence: 0,
                nframes: 0,
                frames: [VacuumHoldFrame {
                    subxid: 0,
                    is_pin: false,
                }; MAX_VACUUM_HOLD_FRAMES],
            }; MAX_VACUUM_READ_HOLDS],
            callbacks_registered: false,
        }
    }

    fn find(&mut self, lr: CLockRelId, create: bool) -> Option<usize> {
        let mut free_slot = None;
        for i in 0..MAX_VACUUM_READ_HOLDS {
            if self.holds[i].depth > 0 && self.holds[i].lock_rel == lr {
                return Some(i);
            }
            if self.holds[i].depth == 0 && free_slot.is_none() {
                free_slot = Some(i);
            }
        }
        if !create {
            return None;
        }
        let idx = free_slot?;
        self.holds[idx] = VacuumReadHold {
            lock_rel: lr,
            ..Default::default()
        };
        Some(idx)
    }
}

thread_local! {
    static HORIZON: RefCell<HorizonState> = const { RefCell::new(HorizonState::new()) };
}

/// Called from C xact end callback.
pub(crate) extern "C" fn sift_rs_r3_horizon_xact_end() {
    HORIZON.with(|cell| {
        let mut st = cell.borrow_mut();
        for h in &mut st.holds {
            *h = VacuumReadHold::default();
        }
    });
}

/// Called from C subxact callback (`is_abort == true` for ABORT_SUB, `false` for COMMIT_SUB).
pub(crate) extern "C" fn sift_rs_r3_horizon_subxact(
    is_abort: bool,
    my_subid: u32,
    parent_subid: u32,
) {
    HORIZON.with(|cell| {
        let mut st = cell.borrow_mut();
        if is_abort {
            for h in &mut st.holds {
                if h.depth == 0 {
                    continue;
                }
                let mut kept = 0usize;
                let limit = h.nframes.min(MAX_VACUUM_HOLD_FRAMES);
                for k in 0..limit {
                    if h.frames[k].subxid == my_subid {
                        if h.depth > 0 {
                            h.depth -= 1;
                        }
                        if h.frames[k].is_pin && h.pin_depth > 0 {
                            h.pin_depth -= 1;
                        }
                    } else if kept < MAX_VACUUM_HOLD_FRAMES {
                        h.frames[kept] = h.frames[k];
                        kept += 1;
                    }
                }
                h.nframes = kept;
                if h.depth == 0 {
                    *h = VacuumReadHold::default();
                }
            }
        } else {
            for h in &mut st.holds {
                if h.depth == 0 {
                    continue;
                }
                for k in 0..h.nframes.min(MAX_VACUUM_HOLD_FRAMES) {
                    if h.frames[k].subxid == my_subid {
                        h.frames[k].subxid = parent_subid;
                    }
                }
            }
        }
    });
}

/// Fallible Rust core of `sift_horizon_removable`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub(crate) unsafe extern "C" fn sift_rs_r3_horizon_removable(
    index: *mut c_void,
    xid: u64,
    out_rem: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: calls `GlobalVisCheckRemovableFullXid` inside `SIFT_HOST_TRY`.
    unsafe { sift_r3_host_horizon_removable(index, xid, out_rem, err) }
}

/// Fallible Rust core of `sift_horizon`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub(crate) unsafe extern "C" fn sift_rs_r3_horizon(
    index: *mut c_void,
    out_fxid: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: computes horizon inside `SIFT_HOST_TRY`.
    unsafe { sift_r3_host_horizon_compute(index, out_fxid, err) }
}

/// Fallible Rust core of `sift_horizon_vacuum_read_begin` (`pin_existing == false`) and `sift_horizon_vacuum_read_pin` (`true`).
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub(crate) unsafe extern "C" fn sift_rs_r3_horizon_vac_acquire(
    index: *mut c_void,
    pin_existing: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: reading relation `rd_lockInfo.lockRelId` and `LockHeldByMe` are infallible.
    let lr = unsafe { sift_r3_host_rel_lock_id(index) };
    // SAFETY: `LockHeldByMe` is infallible.
    if !unsafe { sift_r3_host_vac_lock_held(lr) } {
        HORIZON.with(|cell| {
            let mut st = cell.borrow_mut();
            if let Some(idx) = st.find(lr, false) {
                st.holds[idx] = VacuumReadHold::default();
            }
        });
    }
    // SAFETY: `LockPage` wrapped in `SIFT_HOST_TRY`.
    st_try!(unsafe { sift_r3_host_vac_lock_share(index, err) });
    // SAFETY: `sift_xact_touch` is infallible.
    unsafe { sift_r3_host_xact_touch() };

    if HORIZON.with(|cell| !core::mem::replace(&mut cell.borrow_mut().callbacks_registered, true)) {
        // SAFETY: registers xact/subxact callbacks.
        unsafe { sift_r3_host_register_horizon_cbs() };
    }

    let need_fence = HORIZON.with(|cell| {
        let mut st = cell.borrow_mut();
        let idx = st.find(lr, true)?;
        let h = &st.holds[idx];
        let want = (h.depth == 0 && !pin_existing)
            || (h.depth > 0 && !pin_existing && !fxid_is_valid(h.fence));
        Some((idx, want))
    });
    let Some((idx, want_fence)) = need_fence else {
        return SiftStatus::Ok;
    };

    let mut fence = 0u64;
    if want_fence {
        // SAFETY: computes horizon inside `SIFT_HOST_TRY`.
        st_try!(unsafe { sift_r3_host_horizon_compute(index, &mut fence, err) });
    }
    // SAFETY: `GetCurrentSubTransactionId` is infallible.
    let subxid = unsafe { sift_r3_host_current_subxid() };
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
    SiftStatus::Ok
}

fn vacuum_read_release(lr: CLockRelId, prefer_pin: bool) {
    HORIZON.with(|cell| {
        let mut st = cell.borrow_mut();
        let Some(slot) = st.find(lr, false) else {
            return;
        };
        let h = &mut st.holds[slot];
        if h.depth == 0 {
            return;
        }
        h.depth -= 1;
        if h.nframes > 0 {
            let mut idx = h.nframes - 1;
            if prefer_pin && h.pin_depth > 0 {
                for k in (1..=h.nframes).rev() {
                    if h.frames[k - 1].is_pin {
                        idx = k - 1;
                        break;
                    }
                }
            }
            if h.frames[idx].is_pin && h.pin_depth > 0 {
                h.pin_depth -= 1;
            }
            if idx + 1 < h.nframes {
                h.frames.copy_within((idx + 1)..h.nframes, idx);
            }
            h.nframes -= 1;
        } else if h.pin_depth > h.depth {
            h.pin_depth = h.depth;
        }
        if h.depth == 0 {
            *h = VacuumReadHold::default();
        }
    });
}

/// Replaces `sift_horizon_vacuum_read_end` from `src/core/horizon.c`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_horizon_vacuum_read_end(index: *mut c_void) {
    // SAFETY: `index` is valid; `UnlockPage` does not throw on a held lock.
    let lr = unsafe { sift_r3_host_rel_lock_id(index) };
    vacuum_read_release(lr, false);
    // SAFETY: releases the matching ShareLock.
    unsafe { sift_r3_host_vac_unlock_share(index) };
}

/// Replaces `sift_horizon_vacuum_read_end_lockrel` from `src/core/horizon.c`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_horizon_vacuum_read_end_lockrel(lock_rel: CLockRelId) {
    vacuum_read_release(lock_rel, true);
    // SAFETY: checks `LockHeldByMe` and calls `LockRelease`.
    unsafe { sift_r3_host_vac_unlock_share_lr(lock_rel) };
}

/// Fallible Rust core of `sift_horizon_read_guard`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub(crate) unsafe extern "C" fn sift_rs_r3_horizon_read_guard(
    index: *mut c_void,
    out_guarded: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: reads `MyProc->xmin` and `MyProc->statusFlags`.
    let guarded = unsafe { sift_r3_host_proc_needs_read_guard() };
    if guarded {
        // SAFETY: acquires read pin inside `SIFT_HOST_TRY`.
        st_try!(unsafe { sift_rs_r3_horizon_vac_acquire(index, true, err) });
    }
    // SAFETY: `out_guarded` is writable.
    unsafe { *out_guarded = guarded };
    SiftStatus::Ok
}

/// Replaces `sift_horizon_read_unguard` from `src/core/horizon.c`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_horizon_read_unguard(index: *mut c_void, guarded: bool) {
    if guarded {
        // SAFETY: releases the guard acquired by `sift_horizon_read_guard`.
        unsafe { sift_horizon_vacuum_read_end(index) };
    }
}

/// Replaces `sift_horizon_vacuum_reading` from `src/core/horizon.c`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_horizon_vacuum_reading(index: *mut c_void) -> bool {
    // SAFETY: `LockHeldByMe` and conditional lock+unlock are infallible.
    unsafe {
        let lr = sift_r3_host_rel_lock_id(index);
        if sift_r3_host_vac_lock_held(lr) {
            return true;
        }
        !sift_r3_host_vac_cond_lock_excl_and_unlock(index)
    }
}

/// Replaces `sift_horizon_vacuum_reading_other` from `src/core/horizon.c`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_horizon_vacuum_reading_other(
    index: *mut c_void,
    self_fence: *mut CFullTransactionId,
) -> bool {
    if !self_fence.is_null() {
        // SAFETY: `self_fence` is non-null and writable.
        unsafe { (*self_fence).value = 0 };
    }
    // SAFETY: conditional exclusive lock probe is infallible.
    if !unsafe { sift_r3_host_vac_cond_lock_excl_and_unlock(index) } {
        return true;
    }
    // SAFETY: `IsInParallelMode` is infallible.
    if unsafe { sift_r3_host_in_parallel_mode() } {
        return !self_fence.is_null();
    }
    // SAFETY: reads lockRelId and checks `LockHeldByMe`.
    let lr = unsafe { sift_r3_host_rel_lock_id(index) };
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    if unsafe { sift_r3_host_vac_lock_held(lr) } {
        let fence_opt = HORIZON.with(|cell| {
            let mut st = cell.borrow_mut();
            let idx = st.find(lr, false)?;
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
                    // SAFETY: `self_fence` is non-null and writable.
                    unsafe { (*self_fence).value = f };
                }
                return false;
            }
        }
    }
    false
}

/// Replaces `sift_standby_replay_floor` from `src/core/horizon.c`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_standby_replay_floor() -> u64 {
    // SAFETY: delegates to `sift_maint_standby_info`.
    unsafe { sift_r3_host_standby_replay_floor() }
}

/// Replaces `sift_standby_feedback_horizon` from `src/core/horizon.c`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_standby_feedback_horizon() -> CFullTransactionId {
    // SAFETY: scans PG replication slots & walsenders under PG locks.
    CFullTransactionId {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        value: unsafe { sift_r3_host_standby_feedback_horizon() },
    }
}
