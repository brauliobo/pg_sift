//! Thin C-ABI shim for timezone piecewise-constant offset table (`sift_col_am::zoneoff`).

use core::ffi::{c_int, c_void};
use core::mem::{align_of, size_of};

use sift_abi::HostMemCtx;
use sift_col_am::zoneoff::{
    SECS_PER_DAY, UNIX_TO_PG_SECS, USECS_PER_DAY, USECS_PER_SEC, cover_window, floor_secs,
    zone_local_offset_in, zone_piece,
};

use crate::guard::opt_slice;

use crate::sys::root::host_alloc_in;

/// Piecewise-constant timezone offset cache (`src/core/zoneoff.h` `ZoneOff`).
#[repr(C)]
#[derive(Debug)]
pub struct ZoneOff {
    pub tz: *const c_void,
    pub cxt: *mut HostMemCtx,
    pub n: c_int,
    pub cap: c_int,
    pub from: *mut i64,
    pub off: *mut i64,
    pub lo: i64,
    pub hi: i64,
    pub reach: i64,
}

use crate::r3_core_ffi::core_entry_pg_ops::{
    flip7_tz_is_utc as sift_flip7_tz_is_utc, flip7_tz_local_offset as sift_flip7_tz_local_offset,
    flip7_tz_next_dst as sift_flip7_tz_next_dst,
};

unsafe fn zone_push(z: &mut ZoneOff, from: i64, off: i64) {
    if z.n == z.cap {
        let new_cap = if z.cap > 0 { z.cap * 2 } else { 16 };
        let len = z.n.max(0) as usize;
        // SAFETY: grows `z.from` and `z.off` in `z.cxt` without longjmp.
        let grew = unsafe {
            crate::sys::root::filter::grow_c_array(z.cxt, &mut z.from, len, new_cap as usize)
                && crate::sys::root::filter::grow_c_array(z.cxt, &mut z.off, len, new_cap as usize)
        };
        if !grew {
            return;
        }
        z.cap = new_cap;
    }
    let idx = z.n as usize;
    // SAFETY: `idx < z.cap`.
    unsafe {
        *z.from.add(idx) = from;
        *z.off.add(idx) = off;
    }
    z.n += 1;
}

unsafe fn offset_at_secs(tz: *const c_void, unix_secs: i64) -> i64 {
    let mut before = 0i64;
    let mut boundary = 0i64;
    // SAFETY: calls PG `pg_next_dst_boundary` via C shim.
    let _r = unsafe { sift_flip7_tz_next_dst(tz, unix_secs, &mut before, &mut boundary) };
    before
}

unsafe fn changes_after(tz: *const c_void, unix_secs: i64) -> bool {
    // SAFETY: `tz` is valid.
    let first = unsafe { offset_at_secs(tz, unix_secs) };
    for quarter in 1..=4i64 {
        // SAFETY: `tz` is valid.
        if unsafe { offset_at_secs(tz, unix_secs + quarter * 91 * SECS_PER_DAY) } != first {
            return true;
        }
    }
    false
}

/// Allocates a `ZoneOff` cache for timezone `tz` in `cxt`.
///
/// # Safety
/// `cxt` must be null or a valid host `MemoryContext`; `tz` must be a valid `pg_tz`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zone_open(cxt: *mut HostMemCtx, tz: *const c_void) -> *mut ZoneOff {
    // SAFETY: allocates zeroed `ZoneOff` in `cxt`.
    let z_ptr = unsafe { host_alloc_in(cxt, size_of::<ZoneOff>(), align_of::<ZoneOff>(), true) }
        .cast::<ZoneOff>();
    // SAFETY: `z_ptr` is null or newly allocated.
    if let Some(z) = unsafe { z_ptr.as_mut() } {
        z.tz = tz;
        z.cxt = cxt;
        z.lo = i64::MAX;
        z.hi = i64::MIN;
        z.reach = i64::MAX;
    }
    z_ptr
}

/// Returns true iff `tz` has constant zero offset at every instant.
///
/// # Safety
/// `tz` must be a valid `pg_tz`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zone_is_utc(tz: *const c_void) -> bool {
    // SAFETY: calls PG `pg_get_timezone_offset`.
    unsafe { sift_flip7_tz_is_utc(tz) }
}

/// Ensures `z` holds constant-offset pieces covering `[lo, hi]` with safety margin.
///
/// # Safety
/// `z` must be a valid `ZoneOff`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zone_cover(z: *mut ZoneOff, lo: i64, hi: i64) {
    // SAFETY: caller guarantees `z` is valid.
    let Some(z) = (unsafe { z.as_mut() }) else {
        return;
    };
    if z.n > 0 && lo >= z.lo && hi <= z.hi {
        return;
    }
    z.lo = z.lo.min(lo);
    z.hi = z.hi.max(hi);
    let (mut t, end) = cover_window(z.lo, z.hi);
    z.n = 0;
    z.reach = i64::MAX;
    loop {
        let at = floor_secs(t) + UNIX_TO_PG_SECS;
        let mut before = 0i64;
        let mut boundary = 0i64;
        // SAFETY: calls `pg_next_dst_boundary`.
        let r = unsafe { sift_flip7_tz_next_dst(z.tz, at, &mut before, &mut boundary) };
        if r < 0 {
            break;
        }
        // SAFETY: appends piece into `z`.
        unsafe { zone_push(z, t, before * USECS_PER_SEC) };
        // SAFETY: probes whether DST rules continue past table end.
        if r == 0 && unsafe { changes_after(z.tz, at) } {
            z.reach = t;
        }
        let next_t = (boundary - UNIX_TO_PG_SECS).saturating_mul(USECS_PER_SEC);
        if r == 0 || next_t > end {
            break;
        }
        t = next_t;
    }
}

/// Returns the UTC offset (in microseconds) of instant `t`.
///
/// # Safety
/// `z` must be a valid covered `ZoneOff`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zone_offset_at(z: *const ZoneOff, t: i64) -> i64 {
    // SAFETY: caller guarantees `z` is valid.
    let Some(z) = (unsafe { z.as_ref() }) else {
        return 0;
    };
    if t < z.reach {
        let n = z.n.max(0) as usize;
        // SAFETY: `z.from` and `z.off` hold `n` elements when `z` is covered.
        let (from, off) = unsafe { (opt_slice(z.from, n), opt_slice(z.off, n)) };
        off.get(zone_piece(from, t)).copied().unwrap_or(0)
    } else {
        // SAFETY: `z.tz` is valid.
        unsafe { offset_at_secs(z.tz, floor_secs(t) + UNIX_TO_PG_SECS) * USECS_PER_SEC }
    }
}

/// Returns the UTC offset (in microseconds) for local timestamp `local`.
///
/// # Safety
/// `z` must be a valid covered `ZoneOff`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zone_local_offset(z: *const ZoneOff, local: i64) -> i64 {
    // SAFETY: caller guarantees `z` is valid.
    let Some(z) = (unsafe { z.as_ref() }) else {
        return 0;
    };
    if local.saturating_add(2 * USECS_PER_DAY) >= z.reach {
        // SAFETY: calls PG `DetermineTimeZoneOffset` wrapped in `PG_TRY`.
        return unsafe { sift_flip7_tz_local_offset(z.tz, local) };
    }
    let n = z.n.max(0) as usize;
    // SAFETY: `z.from` and `z.off` hold `n` elements when `z` is covered.
    let (from, off) = unsafe { (opt_slice(z.from, n), opt_slice(z.off, n)) };
    zone_local_offset_in(from, off, local)
}
