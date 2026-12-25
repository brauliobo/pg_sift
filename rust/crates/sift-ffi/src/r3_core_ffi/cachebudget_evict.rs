//! Rust cutover of `src/core/cachebudget.c` (eviction, budget limits, xact hooks, DISCARD ALL, GUC assign).

use crate::flip7_core_root::cachelimit::sift_cache_auto_cap_kb;
use crate::flip7_core_root::cachelimit::sift_cache_host_ram_bytes;
use crate::r3_col_ffi::compress::sift_colz_cctx_release;
use crate::r3_col_ffi::compress::sift_colz_thread_fini;
pub(crate) use crate::r3_core_ffi::crt::cache_prog::{
    sift_r3_host_cache_call_evict_all, sift_r3_host_cache_call_evict_one,
    sift_r3_host_cache_call_oldest, sift_r3_host_cache_guc_kb, sift_r3_host_cache_max_conns,
    sift_r3_host_cache_stress,
};
pub(crate) use crate::r3_core_ffi::crt::shm_budget_host::{
    sift_shm_backend_cache_reserve, sift_shm_mem_pressure,
};
use core::ffi::c_void;
use sift_abi::{SiftErrBuf, SiftStatus};

use super::cachebudget::{
    CACHE, CACHE_IDLE_TRIM_FREE_BYTES, CACHE_TRIM_BYTES, CACHE_UNSEEN_SYNC_COMMITS, CCacheKind,
    SIFT_CACHE_MAX_KINDS, cache_reconcile, cache_sync_fast,
};
use super::cachebudget_ops::compact_tracking;
use super::memtrack::{
    sift_mem_budget_bytes, sift_mem_idle_trim_due, sift_mem_note_freed, sift_mem_release_os,
    sift_mem_trim_if_free, sift_mem_trim_os,
};
use super::sift_r3_host_xact_touch;
use crate::r3_f1_ws_ffi::scan::check_status;

const SIFT_BUDGET_WORK_MEM: i32 = 0;
const SIFT_MEM_MIN_QUERY_BYTES: usize = 256 * 1024;
const SIFT_ADMIT_SPILL: i32 = 1;
const SIFT_ADMIT_DENY: i32 = 2;

unsafe extern "C" {
    fn sift_r3_host_mcxt_allocated(cx: *mut c_void, recurse: bool) -> usize;
}

fn effective_limit_bytes(configured_kb: i32) -> usize {
    let explicit = CACHE.with(|c| c.borrow().backend_cache_explicit);
    let kb = if !explicit && configured_kb > 0 {
        // SAFETY: `sift_cache_host_ram_bytes` / `sift_cache_auto_cap_kb` / `MaxConnections` are infallible.
        unsafe {
            sift_cache_auto_cap_kb(
                configured_kb,
                sift_cache_host_ram_bytes(),
                sift_r3_host_cache_max_conns(),
            )
        }
    } else {
        configured_kb
    };
    (kb.max(0) as usize) * 1024
}

/// Replaces `sift_cache_limit_bytes` from `src/core/cachebudget.c`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_cache_limit_bytes() -> usize {
    // SAFETY: reading `sift_backend_cache_kb` is infallible.
    effective_limit_bytes(unsafe { sift_r3_host_cache_guc_kb() })
}

/// Replaces `sift_cache_budget_explicit` from `src/core/cachebudget.c`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_cache_budget_explicit() -> bool {
    CACHE.with(|c| c.borrow().backend_cache_explicit)
}

/// Fallible Rust core of `sift_cache_total_bytes`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub(crate) unsafe extern "C" fn sift_rs_r3_cache_total_bytes(
    out_bytes: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if let Err(st) = cache_sync_fast(err) {
        return st;
    }
    let total = CACHE.with(|c| c.borrow().total_bytes);
    // SAFETY: `out_bytes` is writable.
    unsafe { *out_bytes = total };
    SiftStatus::Ok
}

/// Replaces `sift_cache_scan_bytes` from `src/core/cachebudget.c`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_cache_scan_bytes() -> usize {
    let cap = sift_mem_budget_bytes(SIFT_BUDGET_WORK_MEM, 1, 1).min(sift_cache_limit_bytes());
    // SAFETY: `sift_shm_mem_pressure` is infallible.
    let p = unsafe { sift_shm_mem_pressure(0) };
    if p == SIFT_ADMIT_DENY {
        cap.min(SIFT_MEM_MIN_QUERY_BYTES)
    } else if p == SIFT_ADMIT_SPILL {
        cap.min((cap / 2).max(SIFT_MEM_MIN_QUERY_BYTES))
    } else {
        cap
    }
}

/// Replaces `sift_cache_tick` from `src/core/cachebudget.c`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_cache_tick() -> u64 {
    // SAFETY: `sift_xact_touch` is infallible.
    unsafe { sift_r3_host_xact_touch() };
    CACHE.with(|c| {
        let mut s = c.borrow_mut();
        s.clock_now = s.clock_now.wrapping_add(1);
        s.clock_now
    })
}

/// Replaces `sift_cache_used_in_xact` from `src/core/cachebudget.c`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_cache_used_in_xact(tick: u64) -> bool {
    CACHE.with(|c| tick > c.borrow().xact_floor)
}

/// Replaces `sift_cache_register` from `src/core/cachebudget.c`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cache_register(kind: *const CCacheKind) {
    CACHE.with(|c| {
        let mut s = c.borrow_mut();
        let idx = s.nkinds;
        if idx < SIFT_CACHE_MAX_KINDS {
            s.kinds[idx] = kind;
            s.nkinds += 1;
        }
    });
}

/// Replaces `sift_cache_kind_at` from `src/core/cachebudget.c`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cache_kind_at(i: i32, evicted: *mut u64) -> *const CCacheKind {
    CACHE.with(|c| {
        let s = c.borrow();
        if i < 0 || (i as usize) >= s.nkinds {
            return core::ptr::null();
        }
        let idx = i as usize;
        // SAFETY: `evicted` is writable.
        unsafe { *evicted = s.evictions[idx] };
        s.kinds[idx]
    })
}

/// Replaces `sift_cache_cx_bytes` from `src/core/cachebudget.c`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cache_cx_bytes(cx: *mut c_void) -> usize {
    if cx.is_null() {
        0
    } else {
        // SAFETY: `MemoryContextMemAllocated` is infallible.
        unsafe { sift_r3_host_mcxt_allocated(cx, true) }
    }
}

fn note_reclaimed(before: usize, after: usize) {
    let f = before.saturating_sub(after);
    CACHE.with(|c| c.borrow_mut().reclaimed += f);
    sift_mem_note_freed(f);
}

fn trim_reclaimed() {
    let rec = CACHE.with(|c| {
        let mut s = c.borrow_mut();
        if s.reclaimed >= CACHE_TRIM_BYTES {
            let r = s.reclaimed;
            s.reclaimed = 0;
            r
        } else {
            0
        }
    });
    if rec > 0 {
        sift_mem_release_os(rec);
    }
}

fn evict_oldest(
    oldest: &mut [u64; SIFT_CACHE_MAX_KINDS],
    nkinds: usize,
    keep_from: u64,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    let mut victim: Option<usize> = None;
    let mut best = u64::MAX;
    for (i, &tick) in oldest.iter().enumerate().take(nkinds) {
        if tick < best {
            best = tick;
            victim = Some(i);
        }
    }
    let Some(v) = victim else {
        return Ok(false);
    };
    if best >= keep_from {
        return Ok(false);
    }
    let (before, kind) = CACHE.with(|c| {
        let s = c.borrow();
        (s.total_bytes, s.kinds[v])
    });
    let mut did = false;
    // SAFETY: calls `evict_one` callback inside `SIFT_HOST_TRY`.
    check_status(unsafe { sift_r3_host_cache_call_evict_one(kind, &mut did, err) })?;
    if !did {
        return Ok(false);
    }
    let after = CACHE.with(|c| {
        let mut s = c.borrow_mut();
        s.evictions[v] += 1;
        s.total_bytes
    });
    let mut next_tick = u64::MAX;
    // SAFETY: calls `oldest` callback inside `SIFT_HOST_TRY`.
    check_status(unsafe { sift_r3_host_cache_call_oldest(kind, &mut next_tick, err) })?;
    oldest[v] = next_tick;
    note_reclaimed(before, after);
    Ok(true)
}

fn evict_to(limit: usize, keep_from: u64, err: *mut SiftErrBuf) -> Result<bool, SiftStatus> {
    let (nkinds, kinds_snap) = CACHE.with(|c| {
        let s = c.borrow();
        (s.nkinds, s.kinds)
    });
    let mut oldest = [u64::MAX; SIFT_CACHE_MAX_KINDS];
    for i in 0..nkinds {
        let mut tick = u64::MAX;
        // SAFETY: calls `oldest` callback inside `SIFT_HOST_TRY`.
        check_status(unsafe { sift_r3_host_cache_call_oldest(kinds_snap[i], &mut tick, err) })?;
        oldest[i] = tick;
    }

    CACHE.with(|c| c.borrow_mut().evicting = true);
    let res = (|| -> Result<bool, SiftStatus> {
        // SAFETY: reading `sift_cache_stress` is infallible.
        if unsafe { sift_r3_host_cache_stress() } {
            while evict_oldest(&mut oldest, nkinds, keep_from, err)? {}
        }
        let mut fits = true;
        while fits && CACHE.with(|c| c.borrow().total_bytes > limit) {
            fits = evict_oldest(&mut oldest, nkinds, keep_from, err)?;
        }
        Ok(fits)
    })();
    CACHE.with(|c| c.borrow_mut().evicting = false);
    res
}

fn make_room(need: usize, keep_from: u64, err: *mut SiftErrBuf) -> Result<bool, SiftStatus> {
    let mut limit = sift_cache_limit_bytes();
    // SAFETY: `sift_shm_mem_pressure` is infallible.
    let pressure = unsafe { sift_shm_mem_pressure(need) };
    let gained = cache_sync_fast(err)?;

    if pressure == SIFT_ADMIT_DENY {
        limit = 0;
    } else if pressure == SIFT_ADMIT_SPILL {
        limit /= 2;
    }
    let mut fits = need <= limit;

    let need_reconcile = CACHE.with(|c| {
        let mut s = c.borrow_mut();
        if need == 0 {
            s.unseen_commits = if gained > 0 { 0 } else { s.unseen_commits + 1 };
        }
        (s.unseen_room > 0 && fits && s.total_bytes + s.unseen_room > limit - need)
            || s.unseen_commits >= CACHE_UNSEEN_SYNC_COMMITS
    });
    if need_reconcile {
        cache_reconcile(err)?;
    }

    // SAFETY: reading `sift_cache_stress` is infallible.
    if unsafe { sift_r3_host_cache_stress() } {
        let _ = evict_to(if fits { limit - need } else { 0 }, keep_from, err)?;
    }
    let total = CACHE.with(|c| c.borrow().total_bytes);
    if fits && total > limit - need {
        fits = evict_to(limit - need, keep_from, err)?;
    } else if pressure == SIFT_ADMIT_DENY && total > 0 {
        let _ = evict_to(0, keep_from, err)?;
    }

    let cur_total = CACHE.with(|c| c.borrow().total_bytes);
    // SAFETY: `sift_shm_backend_cache_reserve` is infallible.
    if !unsafe { sift_shm_backend_cache_reserve(if fits { cur_total + need } else { cur_total }) } {
        fits = false;
        if cur_total > 0 {
            let _ = evict_to(0, keep_from, err)?;
            let after_total = CACHE.with(|c| c.borrow().total_bytes);
            // SAFETY: updates reservation after eviction.
            let _ = unsafe { sift_shm_backend_cache_reserve(after_total) };
        }
    }
    if fits && need > 0 {
        CACHE.with(|c| c.borrow_mut().unseen_room += need);
    }
    trim_reclaimed();
    Ok(fits)
}

/// Fallible Rust core of `sift_cache_room`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub(crate) unsafe extern "C" fn sift_rs_r3_cache_room(
    need: usize,
    out_ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    match make_room(need, u64::MAX, err) {
        Ok(ok) => {
            // SAFETY: `out_ok` is writable.
            unsafe { *out_ok = ok };
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

/// Fallible Rust core of `sift_cache_commit`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub(crate) unsafe extern "C" fn sift_rs_r3_cache_commit(
    out_ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let keep_from = CACHE.with(|c| c.borrow().clock_now);
    match make_room(0, keep_from, err) {
        Ok(ok) => {
            // SAFETY: `out_ok` is writable.
            unsafe { *out_ok = ok };
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

fn evict_all_kinds(err: *mut SiftErrBuf) -> Result<(), SiftStatus> {
    let _ = cache_sync_fast(err)?;
    let (before, nkinds, kinds_snap) = CACHE.with(|c| {
        let s = c.borrow();
        (s.total_bytes, s.nkinds, s.kinds)
    });
    for i in 0..(nkinds * 2) {
        // SAFETY: calls `evict_all` or loops `evict_one` inside `SIFT_HOST_TRY`.
        check_status(unsafe { sift_r3_host_cache_call_evict_all(kinds_snap[i % nkinds], err) })?;
    }
    let _ = cache_sync_fast(err)?;
    let after = CACHE.with(|c| c.borrow().total_bytes);
    note_reclaimed(before, after);
    Ok(())
}

/// Fallible Rust core of `cache_xact_event`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub(crate) unsafe extern "C" fn sift_rs_r3_cache_xact_end(err: *mut SiftErrBuf) -> SiftStatus {
    let limit = sift_cache_limit_bytes();
    sift_colz_cctx_release();
    let (used, has_root) = CACHE.with(|c| {
        let mut s = c.borrow_mut();
        let u = s.clock_now != s.xact_floor;
        s.xact_floor = s.clock_now;
        (u, !s.cache_root.is_null())
    });
    if used && has_root {
        if let Err(st) = cache_sync_fast(err) {
            return st;
        }
        let need_rec = CACHE.with(|c| {
            let s = c.borrow();
            s.unseen_room > 0 || s.unseen_commits > 0
        });
        if need_rec && let Err(st) = cache_reconcile(err) {
            return st;
        }
        if CACHE.with(|c| c.borrow().total_bytes > limit)
            && let Err(st) = evict_to(limit, u64::MAX, err)
        {
            return st;
        }
        let cur = CACHE.with(|c| c.borrow().total_bytes);
        // SAFETY: `sift_shm_backend_cache_reserve` is infallible.
        if !unsafe { sift_shm_backend_cache_reserve(cur) } && cur > 0 {
            if let Err(st) = evict_to(0, u64::MAX, err) {
                return st;
            }
            let after = CACHE.with(|c| c.borrow().total_bytes);
            // SAFETY: updates reservation.
            let _ = unsafe { sift_shm_backend_cache_reserve(after) };
        }
    } else {
        let cur = CACHE.with(|c| c.borrow().total_bytes);
        // SAFETY: updates reservation.
        let _ = unsafe { sift_shm_backend_cache_reserve(cur) };
    }
    CACHE.with(|c| c.borrow_mut().reclaimed = 0);
    if sift_mem_idle_trim_due() {
        sift_colz_thread_fini();
        sift_mem_trim_if_free(CACHE_IDLE_TRIM_FREE_BYTES);
    }
    SiftStatus::Ok
}

/// Fallible Rust core of `cache_reclaim_for_admit`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub(crate) unsafe extern "C" fn sift_rs_r3_cache_reclaim_for_admit(
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let keep = CACHE.with(|c| {
        let mut s = c.borrow_mut();
        if s.cache_root.is_null() || s.evicting {
            return None;
        }
        s.evicting = true;
        Some(s.unseen_room)
    });
    let Some(keep) = keep else {
        return SiftStatus::Ok;
    };
    let res = (|| -> Result<(), SiftStatus> {
        evict_all_kinds(err)?;
        cache_reconcile(err)?;
        CACHE.with(|c| c.borrow_mut().unseen_room = keep);
        Ok(())
    })();
    CACHE.with(|c| c.borrow_mut().evicting = false);
    if let Err(st) = res {
        return st;
    }
    let total_plus = CACHE.with(|c| {
        let s = c.borrow();
        s.total_bytes + s.unseen_room
    });
    // SAFETY: updates reservation.
    let _ = unsafe { sift_shm_backend_cache_reserve(total_plus) };
    trim_reclaimed();
    SiftStatus::Ok
}

/// Fallible Rust core of `sift_cache_discard_all`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub(crate) unsafe extern "C" fn sift_rs_r3_cache_discard_all(err: *mut SiftErrBuf) -> SiftStatus {
    if CACHE.with(|c| c.borrow().cache_root.is_null()) {
        // SAFETY: updates reservation to 0.
        let _ = unsafe { sift_shm_backend_cache_reserve(0) };
        return SiftStatus::Ok;
    }
    if let Err(st) = evict_all_kinds(err) {
        return st;
    }
    compact_tracking();
    if let Err(st) = cache_sync_fast(err) {
        return st;
    }
    let total = CACHE.with(|c| c.borrow().total_bytes);
    // SAFETY: updates reservation.
    let _ = unsafe { sift_shm_backend_cache_reserve(total) };
    sift_mem_trim_os();
    CACHE.with(|c| c.borrow_mut().reclaimed = 0);
    SiftStatus::Ok
}

/// Fallible Rust core of `backend_cache_assign`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub(crate) unsafe extern "C" fn sift_rs_r3_cache_assign(
    newval: i32,
    is_explicit: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    CACHE.with(|c| c.borrow_mut().backend_cache_explicit = is_explicit);
    if CACHE.with(|c| c.borrow().cache_root.is_null()) {
        // SAFETY: updates reservation to 0.
        let _ = unsafe { sift_shm_backend_cache_reserve(0) };
        return SiftStatus::Ok;
    }
    if newval == 0 {
        if let Err(st) = evict_all_kinds(err) {
            return st;
        }
        compact_tracking();
    } else {
        if let Err(st) = cache_sync_fast(err) {
            return st;
        }
        if let Err(st) = evict_to(effective_limit_bytes(newval), u64::MAX, err) {
            return st;
        }
    }
    if let Err(st) = cache_sync_fast(err) {
        return st;
    }
    let total = CACHE.with(|c| c.borrow().total_bytes);
    // SAFETY: updates reservation.
    let _ = unsafe { sift_shm_backend_cache_reserve(total) };
    trim_reclaimed();
    SiftStatus::Ok
}
