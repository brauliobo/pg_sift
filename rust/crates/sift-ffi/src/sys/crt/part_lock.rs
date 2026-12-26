//! Rust cutover of `src/core/part_lock.c`.

pub(crate) use crate::sys::crt::host::runtime::{
    sift_r3_host_lwlock_acquire, sift_r3_host_lwlock_cond_acquire, sift_r3_host_lwlock_release,
    sift_r3_host_part_append_slots, sift_r3_host_part_lock_acquire,
    sift_r3_host_part_lock_mode_held, sift_r3_host_part_lock_release, sift_r3_host_part_stripes,
};
use core::ffi::c_void;
use core::sync::atomic::{AtomicU64, Ordering, fence};
use sift_abi::{SiftErrBuf, SiftStatus};

use super::{CRelFileLocator, sift_fmix64, sift_fold64};
pub use crate::abi::consts::SIFT_PART_APPEND_SLOTS;
use crate::r3_f1_ws_ffi::scan::check_status;

pub use crate::abi::consts::SIFT_PART_LOCK_STRIPES;
const STRIPE_SIZE: usize = 128;

#[repr(C, align(128))]
#[derive(Debug)]
pub struct CAppendSlot {
    pub appends: AtomicU64,
    pub cd_appends: AtomicU64,
    pub _pad: [u8; 112],
}

#[inline]
pub const fn part_shard_hash(loc: &CRelFileLocator, part_id: u64, shard: u32) -> u64 {
    let h = ((loc.db_oid as u64) << 32) | (loc.spc_oid as u64);
    let h = sift_fold64(h, ((loc.rel_number as u64) << 32) | (shard as u64));
    sift_fmix64(sift_fold64(h, part_id))
}

/// Replaces `sift_part_shard_stripe` from `src/core/part_lock.c`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_part_shard_stripe(
    locator: *const CRelFileLocator,
    part_id: u64,
    shard: u32,
) -> u32 {
    // SAFETY: caller passes a valid `RelFileLocator`.
    let loc = unsafe { &*locator };
    (part_shard_hash(loc, part_id, shard) as u32) & ((SIFT_PART_LOCK_STRIPES as u32) - 1)
}

/// Replaces `sift_part_lock_stripe` from `src/core/part_lock.c`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_part_lock_stripe(
    locator: *const CRelFileLocator,
    part_id: u32,
) -> u32 {
    // SAFETY: delegates to `sift_part_shard_stripe` with shard 0.
    unsafe { sift_part_shard_stripe(locator, u64::from(part_id), 0) }
}

/// Acquires the LWLock stripe for `(locator, part_id)`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub(crate) unsafe extern "C" fn sift_rs_r3_part_lock(
    locator: *const CRelFileLocator,
    part_id: u32,
    mode: i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut base: *mut c_void = core::ptr::null_mut();
    // SAFETY: host helper initializes/joins DSM stripe table inside `SIFT_HOST_TRY`.
    st_try!(unsafe { sift_r3_host_part_stripes(&mut base, err) });
    // SAFETY: stripe index is bounded by `SIFT_PART_LOCK_STRIPES`, each `STRIPE_SIZE` bytes; lock is at offset 0.
    unsafe {
        let idx = sift_part_lock_stripe(locator, part_id) as usize;
        let lock = base.cast::<u8>().add(idx * STRIPE_SIZE).cast::<c_void>();
        sift_r3_host_lwlock_acquire(lock, mode, err)
    }
}

/// Conditionally acquires the LWLock stripe for `(locator, part_id)`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub(crate) unsafe extern "C" fn sift_rs_r3_part_lock_conditional(
    locator: *const CRelFileLocator,
    part_id: u32,
    mode: i32,
    out_ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut base: *mut c_void = core::ptr::null_mut();
    // SAFETY: host helper joins DSM stripe table inside `SIFT_HOST_TRY`.
    st_try!(unsafe { sift_r3_host_part_stripes(&mut base, err) });
    // SAFETY: stripe index is bounded and `out_ok` is writable.
    unsafe {
        let idx = sift_part_lock_stripe(locator, part_id) as usize;
        let lock = base.cast::<u8>().add(idx * STRIPE_SIZE).cast::<c_void>();
        *out_ok = sift_r3_host_lwlock_cond_acquire(lock, mode);
    }
    SiftStatus::Ok
}

/// Releases the LWLock stripe for `(locator, part_id)`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub(crate) unsafe extern "C" fn sift_rs_r3_part_unlock(
    locator: *const CRelFileLocator,
    part_id: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut base: *mut c_void = core::ptr::null_mut();
    // SAFETY: host helper joins DSM stripe table.
    st_try!(unsafe { sift_r3_host_part_stripes(&mut base, err) });
    // SAFETY: stripe index is bounded and lock is at offset 0 of `SiftPartStripe`.
    unsafe {
        let idx = sift_part_lock_stripe(locator, part_id) as usize;
        let lock = base.cast::<u8>().add(idx * STRIPE_SIZE).cast::<c_void>();
        sift_r3_host_lwlock_release(lock);
    }
    SiftStatus::Ok
}

unsafe fn resolve_stripe_pair(
    locator: *const CRelFileLocator,
    part_a: u32,
    part_b: u32,
    err: *mut SiftErrBuf,
) -> Result<(*mut c_void, usize, usize), SiftStatus> {
    let mut base: *mut c_void = core::ptr::null_mut();
    // SAFETY: host helper joins DSM stripe table.
    check_status(unsafe { sift_r3_host_part_stripes(&mut base, err) })?;
    // SAFETY: computes stripe indices from caller-validated `locator`.
    let (sa, sb) = unsafe {
        (
            sift_part_lock_stripe(locator, part_a) as usize,
            sift_part_lock_stripe(locator, part_b) as usize,
        )
    };
    Ok((base, sa.min(sb), sa.max(sb)))
}

#[inline]
unsafe fn stripe_ptr(base: *mut c_void, idx: usize) -> *mut c_void {
    // SAFETY: `idx` is within stripe table bounds.
    unsafe { base.cast::<u8>().add(idx * STRIPE_SIZE).cast::<c_void>() }
}

/// Acquires two partition stripes in ascending order (deduplicating identical stripes).
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub(crate) unsafe extern "C" fn sift_rs_r3_part_lock_pair(
    locator: *const CRelFileLocator,
    part_a: u32,
    part_b: u32,
    lw_exclusive: i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: resolves stripe table and ascending stripe indices.
    let (base, lo, hi) = match unsafe { resolve_stripe_pair(locator, part_a, part_b, err) } {
        Ok(v) => v,
        Err(st) => return st,
    };
    // SAFETY: acquires stripes in ascending index order; deduplicates when `lo == hi`.
    unsafe {
        st_try!(sift_r3_host_lwlock_acquire(
            stripe_ptr(base, lo),
            lw_exclusive,
            err
        ));
        if lo != hi {
            let st2 = sift_r3_host_lwlock_acquire(stripe_ptr(base, hi), lw_exclusive, err);
            if st2 != SiftStatus::Ok {
                sift_r3_host_lwlock_release(stripe_ptr(base, lo));
                return st2;
            }
        }
    }
    SiftStatus::Ok
}

/// Releases two partition stripes.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub(crate) unsafe extern "C" fn sift_rs_r3_part_unlock_pair(
    locator: *const CRelFileLocator,
    part_a: u32,
    part_b: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: resolves stripe table and indices.
    let (base, lo, hi) = match unsafe { resolve_stripe_pair(locator, part_a, part_b, err) } {
        Ok(v) => v,
        Err(st) => return st,
    };
    // SAFETY: releases the same stripe(s) acquired by `sift_rs_r3_part_lock_pair`.
    unsafe {
        sift_r3_host_lwlock_release(stripe_ptr(base, lo));
        if lo != hi {
            sift_r3_host_lwlock_release(stripe_ptr(base, hi));
        }
    }
    SiftStatus::Ok
}

/// Heavyweight advisory partition lock acquire wrapper.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub(crate) unsafe extern "C" fn sift_rs_r3_part_lock_acquire(
    rel: *mut c_void,
    part_id: u32,
    kind: i32,
    mode: i32,
    nowait: bool,
    out_ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates to PG `LockAcquire` guarded by `SIFT_HOST_TRY`.
    unsafe { sift_r3_host_part_lock_acquire(rel, part_id, kind, mode, nowait, out_ok, err) }
}

/// Replaces `sift_part_lock_release` from `src/core/part_lock.c`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_part_lock_release(
    rel: *mut c_void,
    part_id: u32,
    kind: i32,
    mode: i32,
) {
    // SAFETY: `LockRelease` does not throw on a held lock.
    unsafe { sift_r3_host_part_lock_release(rel, part_id, kind, mode) };
}

/// Replaces `sift_part_lock_mode_held` from `src/core/part_lock.c`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_part_lock_mode_held(
    rel: *mut c_void,
    part_id: u32,
    kind: i32,
    mode: i32,
) -> bool {
    // SAFETY: `LockHeldByMe` is infallible.
    unsafe { sift_r3_host_part_lock_mode_held(rel, part_id, kind, mode) }
}

/// Resolves the append counter pointer for `(locator, part_id)` (`cd == false` => appends, `true` => cd_appends).
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub(crate) unsafe extern "C" fn sift_rs_r3_part_append_counter(
    locator: *const CRelFileLocator,
    part_id: u32,
    cd: bool,
    out_ptr: *mut *mut AtomicU64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut slots: *mut CAppendSlot = core::ptr::null_mut();
    // SAFETY: host helper joins DSM append counters table inside `SIFT_HOST_TRY`.
    st_try!(unsafe { sift_r3_host_part_append_slots(&mut slots, err) });
    // SAFETY: slot index is modulo `SIFT_PART_APPEND_SLOTS`.
    unsafe {
        let idx =
            (part_shard_hash(&*locator, u64::from(part_id), 0) as usize) % SIFT_PART_APPEND_SLOTS;
        let slot = slots.add(idx);
        *out_ptr = if cd {
            &raw mut (*slot).cd_appends
        } else {
            &raw mut (*slot).appends
        };
    }
    SiftStatus::Ok
}

/// Reads the append counter with a full memory fence.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub(crate) unsafe extern "C" fn sift_rs_r3_part_appends_read(
    locator: *const CRelFileLocator,
    part_id: u32,
    cd: bool,
    out_val: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut ctr: *mut AtomicU64 = core::ptr::null_mut();
    // SAFETY: resolves counter pointer inside `SIFT_HOST_TRY`.
    st_try!(unsafe { sift_rs_r3_part_append_counter(locator, part_id, cd, &mut ctr, err) });
    fence(Ordering::SeqCst);
    // SAFETY: `ctr` is a valid shared-memory `AtomicU64` and `out_val` is writable.
    unsafe {
        *out_val = (*ctr).load(Ordering::Relaxed);
    }
    SiftStatus::Ok
}
