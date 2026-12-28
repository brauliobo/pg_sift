use super::{CRelFileLocator, sift_fmix64, sift_fold64};
pub use crate::abi::consts::{SIFT_PART_APPEND_SLOTS, SIFT_PART_LOCK_STRIPES};
pub(crate) use crate::crt::host::runtime::{
    sift_r3_host_lwlock_acquire, sift_r3_host_lwlock_cond_acquire, sift_r3_host_lwlock_release,
    sift_r3_host_part_append_slots, sift_r3_host_part_lock_acquire,
    sift_r3_host_part_lock_mode_held, sift_r3_host_part_lock_release, sift_r3_host_part_stripes,
};
use crate::f1::scan::check_status;
use core::ffi::c_void;
use core::sync::atomic::{AtomicU64, Ordering, fence};
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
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
pub unsafe extern "C" fn sift_part_shard_stripe(
    locator: *const CRelFileLocator,
    part_id: u64,
    shard: u32,
) -> u32 {
    let loc = unsafe { &*locator };
    (part_shard_hash(loc, part_id, shard) as u32) & ((SIFT_PART_LOCK_STRIPES as u32) - 1)
}
pub unsafe extern "C" fn sift_part_lock_stripe(
    locator: *const CRelFileLocator,
    part_id: u32,
) -> u32 {
    unsafe { sift_part_shard_stripe(locator, u64::from(part_id), 0) }
}
pub(crate) unsafe fn sift_rs_r3_part_lock_conditional(
    locator: *const CRelFileLocator,
    part_id: u32,
    mode: i32,
    out_ok: *mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut base = core::ptr::null_mut();
        st_try!(sift_r3_host_part_stripes(&mut base, err));
        {
            let idx = sift_part_lock_stripe(locator, part_id) as usize;
            let lock = base.byte_add(idx * STRIPE_SIZE);
            *out_ok = sift_r3_host_lwlock_cond_acquire(lock, mode);
        }
        SiftStatus::Ok
    }
}
pub(crate) unsafe fn sift_rs_r3_part_unlock(
    locator: *const CRelFileLocator,
    part_id: u32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut base = core::ptr::null_mut();
        st_try!(sift_r3_host_part_stripes(&mut base, err));
        {
            let idx = sift_part_lock_stripe(locator, part_id) as usize;
            let lock = base.byte_add(idx * STRIPE_SIZE);
            sift_r3_host_lwlock_release(lock);
        }
        SiftStatus::Ok
    }
}
unsafe fn resolve_stripe_pair(
    locator: *const CRelFileLocator,
    part_a: u32,
    part_b: u32,
    err: &mut SiftErrBuf,
) -> Result<(*mut c_void, usize, usize), SiftStatus> {
    unsafe {
        let mut base = core::ptr::null_mut();
        check_status(sift_r3_host_part_stripes(&mut base, err))?;
        let (sa, sb) = (
            sift_part_lock_stripe(locator, part_a) as usize,
            sift_part_lock_stripe(locator, part_b) as usize,
        );
        Ok((base.cast(), sa.min(sb), sa.max(sb)))
    }
}
#[inline]
unsafe fn stripe_ptr(base: *mut u8, idx: usize) -> *mut c_void {
    unsafe { base.byte_add(idx * STRIPE_SIZE).cast() }
}
pub(crate) unsafe fn sift_rs_r3_part_lock_pair(
    locator: *const CRelFileLocator,
    part_a: u32,
    part_b: u32,
    lw_exclusive: i32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let (_base, _lo, _hi) = match unsafe { resolve_stripe_pair(locator, part_a, part_b, err) } {
        Ok(v) => v,
        Err(st) => return st,
    };
    unsafe {
        let (base, lo, hi) =
            sift_pg_base::try_status!(value, resolve_stripe_pair(locator, part_a, part_b, err));
        st_try!(sift_r3_host_lwlock_acquire(
            stripe_ptr(base.cast(), lo).cast(),
            lw_exclusive,
            err
        ));
        if lo != hi {
            let st2 =
                sift_r3_host_lwlock_acquire(stripe_ptr(base.cast(), hi).cast(), lw_exclusive, err);
            if st2 != SiftStatus::Ok {
                sift_r3_host_lwlock_release(stripe_ptr(base.cast(), lo).cast());
                return st2;
            }
        }
    }
    SiftStatus::Ok
}
pub(crate) unsafe fn sift_rs_r3_part_unlock_pair(
    locator: *const CRelFileLocator,
    part_a: u32,
    part_b: u32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let (_base, _lo, _hi) = match unsafe { resolve_stripe_pair(locator, part_a, part_b, err) } {
        Ok(v) => v,
        Err(st) => return st,
    };
    unsafe {
        let (base, lo, hi) =
            sift_pg_base::try_status!(value, resolve_stripe_pair(locator, part_a, part_b, err));
        sift_r3_host_lwlock_release(stripe_ptr(base.cast(), lo).cast());
        if lo != hi {
            sift_r3_host_lwlock_release(stripe_ptr(base.cast(), hi).cast());
        }
    }
    SiftStatus::Ok
}
pub unsafe fn sift_rs_r3_part_lock_acquire(
    rel: *mut HostRel,
    part_id: u32,
    kind: i32,
    mode: i32,
    nowait: bool,
    out_ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_r3_host_part_lock_acquire(rel, part_id, kind, mode, nowait, out_ok, &mut *err) }
}
pub unsafe extern "C" fn sift_part_lock_release(
    rel: *mut HostRel,
    part_id: u32,
    kind: i32,
    mode: i32,
) {
    unsafe { sift_r3_host_part_lock_release(rel, part_id, kind, mode) };
}
pub unsafe extern "C" fn sift_part_lock_mode_held(
    rel: *mut HostRel,
    part_id: u32,
    kind: i32,
    mode: i32,
) -> bool {
    unsafe { sift_r3_host_part_lock_mode_held(rel, part_id, kind, mode) }
}
pub(crate) unsafe fn sift_rs_r3_part_append_counter(
    locator: *const CRelFileLocator,
    part_id: u32,
    cd: bool,
    out_ptr: *mut *mut AtomicU64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut slots = core::ptr::null_mut();
        st_try!(sift_r3_host_part_append_slots(&mut slots, err));
        {
            let idx = (part_shard_hash(&*locator, u64::from(part_id), 0) as usize)
                % SIFT_PART_APPEND_SLOTS;
            let slot = slots.add(idx);
            *out_ptr = if cd {
                &raw mut (*slot).cd_appends
            } else {
                &raw mut (*slot).appends
            };
        }
        SiftStatus::Ok
    }
}
pub(crate) unsafe fn sift_rs_r3_part_appends_read(
    locator: *const CRelFileLocator,
    part_id: u32,
    cd: bool,
    out_val: *mut u64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut ctr = core::ptr::null_mut();
        st_try!(sift_rs_r3_part_append_counter(
            locator, part_id, cd, &mut ctr, err
        ));
        fence(Ordering::SeqCst);
        *out_val = (*ctr).load(Ordering::Relaxed);
        SiftStatus::Ok
    }
}
