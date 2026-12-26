//! Direct C-ABI entrypoints for TierCache quota accounting and lifecycle
//! (replaces `src/col/f2/tier/cache.c`).

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use crate::f2::storage::tier::core::{SIFT_TIER_OK, SiftTierErrC};
use crate::f2::storage::tier::obj::SiftTierPartRefC;

use crate::f2::storage::common::pg_rs_call;
use crate::f2::storage::tier::cache::{CSiftTierCache, CTierCacheStats, sift_rs_tier_cache_init};
use crate::f2::storage::tier::cache_batch::{
    sift_rs_tier_cache_prime, sift_rs_tier_cache_read_batch,
};
use crate::f2::storage::tier::cache_io::{
    sift_rs_tier_cache_forget, sift_rs_tier_cache_has_range, sift_rs_tier_cache_read,
    sift_rs_tier_cache_slot_gen, sift_rs_tier_cache_stage_abort, sift_rs_tier_cache_stage_commit,
};
use crate::f2::storage::tier::io::CTierBackend;
use crate::f2::storage::tier::upload::{CTierReadReq, CTierReadStage};

const TIER_QUOTA_SLOTS: usize = 32;

#[repr(C)]
struct TierQuotaSlot {
    hash: u64,
    bytes: u64,
    inited: bool,
}

use crate::sys::crt::host::shm_host::sift_tier_quota_dsm_get;

#[inline]
unsafe fn sift_shm_host_spin_lock(lock: *mut c_void) {
    unsafe { crate::pg::externs::sift_shm_host_spin_lock(lock) };
}

#[inline]
unsafe fn sift_shm_host_spin_unlock(lock: *mut c_void) {
    unsafe { crate::pg::externs::sift_shm_host_spin_unlock(lock) };
}

#[repr(C)]
struct TierCacheCleanup {
    cache: *mut CSiftTierCache,
}

unsafe extern "C" fn tier_cache_reset_cb(arg: *mut c_void) {
    // SAFETY: `arg` points to a PG-allocated `TierCacheCleanup`.
    unsafe {
        let cl = &mut *arg.cast::<TierCacheCleanup>();
        let c = cl.cache;
        if !c.is_null() {
            cl.cache = ptr::null_mut();
            crate::f2::storage::tier::cache::tier_cache_destroy_rs(c);
        }
    }
}

unsafe fn sift_tier_cache_alloc_host() -> *mut CSiftTierCache {
    unsafe {
        let cx = crate::f2::storage::col_delta::sift_cd_pg_mcxt_op(0, ptr::null_mut());
        let Ok(c_raw) =
            crate::f2::storage::common::pg_alloc_in(cx, size_of::<CSiftTierCache>(), true)
        else {
            return ptr::null_mut();
        };
        let c = c_raw.cast::<CSiftTierCache>();
        (*c).cx = cx;
        if let Ok(cl_raw) =
            crate::f2::storage::common::pg_alloc_in(cx, size_of::<TierCacheCleanup>(), true)
        {
            let cl = cl_raw.cast::<TierCacheCleanup>();
            (*cl).cache = c;
            (*c).cleanup = cl.cast();
            let mut eb = sift_abi::SiftErrBuf::zeroed();
            let _ = crate::f2::storage::col_delta::sift_host_mcxt_register_cb(
                cx.cast(),
                tier_cache_reset_cb,
                cl.cast(),
                &mut eb,
            );
        }
        c
    }
}

unsafe fn sift_tier_cache_free_host(c: *mut CSiftTierCache) {
    unsafe {
        if !(*c).cleanup.is_null() {
            (*(*c).cleanup.cast::<TierCacheCleanup>()).cache = ptr::null_mut();
        }
        crate::f2::storage::tier::cache::tier_cache_destroy_rs(c);
        crate::c_host::sift_host_free(c.cast());
    }
}

unsafe fn quota_slot_find(
    slots: *mut TierQuotaSlot,
    hash: u64,
    create: bool,
) -> *mut TierQuotaSlot {
    let start = (hash as u32 as usize) % TIER_QUOTA_SLOTS;
    for k in 0..TIER_QUOTA_SLOTS {
        // SAFETY: `slots` holds `TIER_QUOTA_SLOTS` entries under spinlock.
        let s = unsafe { slots.add((start + k) % TIER_QUOTA_SLOTS) };
        // SAFETY: `s` is within bounds.
        unsafe {
            if (*s).hash == hash {
                return s;
            }
            if (*s).hash == 0 {
                if !create {
                    return ptr::null_mut();
                }
                (*s).hash = hash;
                (*s).bytes = 0;
                (*s).inited = false;
                return s;
            }
        }
    }
    ptr::null_mut()
}

unsafe fn with_quota_slot<R>(
    c: *const CSiftTierCache,
    create: bool,
    default: R,
    f: impl FnOnce(&mut TierQuotaSlot) -> R,
) -> R {
    // SAFETY: `c` is valid.
    let dir_hash = unsafe { (*c).dir_hash };
    let mut lock: *mut c_void = ptr::null_mut();
    let mut slots_raw: *mut c_void = ptr::null_mut();
    // SAFETY: queries DSM or standalone static quota table.
    if !unsafe { sift_tier_quota_dsm_get(&mut lock, &mut slots_raw) } || slots_raw.is_null() {
        return default;
    }
    // SAFETY: locks spinlock (when non-null) while accessing quota slot.
    unsafe {
        if !lock.is_null() {
            sift_shm_host_spin_lock(lock);
        }
        let s = quota_slot_find(slots_raw.cast::<TierQuotaSlot>(), dir_hash, create);
        let out = if !s.is_null() { f(&mut *s) } else { default };
        if !lock.is_null() {
            sift_shm_host_spin_unlock(lock);
        }
        out
    }
}

/// Returns total cached bytes across backends sharing `c->dir_hash` (`sift_tier_quota_total`).
///
/// # Safety
/// `c` must be valid.
pub(crate) unsafe fn sift_tier_quota_total(c: *const CSiftTierCache) -> u64 {
    // SAFETY: `c` is valid.
    let resident = unsafe { (*c).st.resident_bytes };
    // SAFETY: reads shared quota slot under spinlock.
    unsafe {
        with_quota_slot(c, false, resident, |s| {
            if s.inited {
                s.bytes.max(resident)
            } else {
                resident
            }
        })
    }
}

/// Adds signed byte delta to shared quota slot for `c->dir_hash` (`sift_tier_cache_quota_add`).
///
/// # Safety
/// `c` must be valid.
pub(crate) unsafe extern "C" fn sift_tier_cache_quota_add(c: *const CSiftTierCache, delta: i64) {
    if delta == 0 {
        return;
    }
    // SAFETY: updates shared quota slot under spinlock.
    unsafe {
        with_quota_slot(c, true, (), |s| {
            s.inited = true;
            if delta > 0 {
                s.bytes = s.bytes.wrapping_add(delta as u64);
            } else {
                s.bytes = s.bytes.saturating_sub(delta.unsigned_abs());
            }
        });
    }
}

/// Recalibrates shared quota slot for `c->dir_hash` to `bytes` (`sift_tier_quota_recalibrate`).
///
/// # Safety
/// `c` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tier_quota_recalibrate(c: *const CSiftTierCache, bytes: u64) {
    // SAFETY: recalibrates shared quota slot under spinlock.
    unsafe {
        with_quota_slot(c, true, (), |s| {
            s.inited = true;
            s.bytes = bytes;
        });
    }
}

/// Opens a tiered local cache instance (`sift_tier_cache_open_ext`).
///
/// # Safety
/// `dir` must be a valid C string; `err` may be null or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tier_cache_open_ext(
    dir: *const c_char,
    budget_bytes: u64,
    chunk_bytes: u32,
    persistent: bool,
    err: *mut SiftTierErrC,
) -> *mut CSiftTierCache {
    // SAFETY: allocates `CSiftTierCache` and registers PG MemoryContext cleanup callback.
    let c = unsafe { sift_tier_cache_alloc_host() };
    let mut ok = false;
    // SAFETY: initializes Rust cache engine via `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_tier_cache_init(
                c,
                dir,
                budget_bytes,
                chunk_bytes,
                persistent,
                err,
                &mut ok,
                eb,
            )
        });
    }
    if !ok {
        // SAFETY: closes and frees failed cache instance.
        unsafe { sift_tier_cache_close(c) };
        return ptr::null_mut();
    }
    c
}

/// Closes and frees a tiered local cache instance (`sift_tier_cache_close`).
///
/// # Safety
/// `c` must be a valid `CSiftTierCache`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tier_cache_close(c: *mut CSiftTierCache) {
    // SAFETY: disarms cleanup callback, drops Rust engine, and pfrees `c`.
    unsafe { sift_tier_cache_free_host(c) };
}

/// Returns read-only pointer to `c->st` (`sift_tier_cache_stats`).
///
/// # Safety
/// `c` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tier_cache_stats(c: *const CSiftTierCache) -> *const CTierCacheStats {
    // SAFETY: `c` is valid.
    unsafe { &raw const (*c).st }
}

/// Forgets cached chunks covering `[off, off + len)` (`sift_tier_cache_forget`).
///
/// # Safety
/// `c` and `ref_p` must be valid.
pub(crate) unsafe fn sift_tier_cache_forget(
    c: *mut CSiftTierCache,
    ref_p: *const SiftTierPartRefC,
    off: u64,
    len: u64,
) {
    // SAFETY: invokes `sift_rs_tier_cache_forget` under `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_tier_cache_forget(c, ref_p, off, len, eb)
        });
    }
}

/// Commits staged read chunks into the local cache (`sift_tier_cache_stage_commit`).
///
/// # Safety
/// `c`, `ref_p`, and `stage` must be valid.
pub(crate) unsafe extern "C" fn sift_tier_cache_stage_commit(
    c: *mut CSiftTierCache,
    ref_p: *const SiftTierPartRefC,
    stage: *mut CTierReadStage,
) {
    // SAFETY: invokes `sift_rs_tier_cache_stage_commit` under `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_tier_cache_stage_commit(c, ref_p, stage, eb)
        });
    }
}

/// Aborts staged read chunks and drops covering entries (`sift_tier_cache_stage_abort`).
///
/// # Safety
/// `c`, `ref_p`, and `stage` must be valid.
pub(crate) unsafe extern "C" fn sift_tier_cache_stage_abort(
    c: *mut CSiftTierCache,
    ref_p: *const SiftTierPartRefC,
    stage: *mut CTierReadStage,
    off: u64,
    len: u64,
) {
    // SAFETY: invokes `sift_rs_tier_cache_stage_abort` under `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_tier_cache_stage_abort(c, ref_p, stage, off, len, eb)
        });
    }
}

/// Returns resident slot generation fingerprint for `[off, off + len)` (`sift_tier_cache_slot_gen`).
///
/// # Safety
/// `c` and `ref_p` must be valid.
pub(crate) unsafe extern "C" fn sift_tier_cache_slot_gen(
    c: *mut CSiftTierCache,
    ref_p: *const SiftTierPartRefC,
    off: u64,
    len: u64,
) -> u64 {
    let mut gen_out = 0u64;
    // SAFETY: invokes `sift_rs_tier_cache_slot_gen` under `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_tier_cache_slot_gen(c, ref_p, off, len, &mut gen_out, eb)
        });
    }
    gen_out
}

/// Returns whether every chunk covering `[off, off + len)` is resident (`sift_tier_cache_has_range`).
///
/// # Safety
/// `c` and `ref_p` must be valid.
pub(crate) unsafe fn sift_tier_cache_has_range(
    c: *mut CSiftTierCache,
    ref_p: *const SiftTierPartRefC,
    off: u64,
    len: u64,
) -> bool {
    let mut has = false;
    // SAFETY: invokes `sift_rs_tier_cache_has_range` under `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_tier_cache_has_range(c, ref_p, off, len, &mut has, eb)
        });
    }
    has
}

/// Reads `[off, off + len)` through the local cache (`sift_tier_cache_read_staged`).
///
/// # Safety
/// All pointers must be valid per `sift_tier_cache_read_staged` contract.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tier_cache_read_staged(
    c: *mut CSiftTierCache,
    be: *mut CTierBackend,
    key: *const c_char,
    ref_p: *const SiftTierPartRefC,
    off: u64,
    len: u64,
    dst: *mut c_void,
    stage: *mut CTierReadStage,
    err: *mut SiftTierErrC,
) -> c_int {
    let mut rc = SIFT_TIER_OK;
    // SAFETY: invokes `sift_rs_tier_cache_read` under `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_tier_cache_read(c, be, key, ref_p, off, len, dst, stage, err, &mut rc, eb)
        });
    }
    rc
}

/// Primes local cache chunks for `n` remote objects (`sift_tier_cache_prime`).
///
/// # Safety
/// All pointers must be valid per `sift_tier_cache_prime` contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tier_cache_prime(
    c: *mut CSiftTierCache,
    be: *mut CTierBackend,
    keys: *const *const c_char,
    refs: *const SiftTierPartRefC,
    n: c_int,
    err: *mut SiftTierErrC,
) -> c_int {
    let mut rc = SIFT_TIER_OK;
    // SAFETY: invokes `sift_rs_tier_cache_prime` under `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_tier_cache_prime(c, be, keys, refs, n, err, &mut rc, eb)
        });
    }
    rc
}

/// Coalesced batch read through the local cache (`sift_tier_cache_read_batch_staged`).
///
/// # Safety
/// All pointers must be valid per `sift_tier_cache_read_batch_staged` contract.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tier_cache_read_batch_staged(
    c: *mut CSiftTierCache,
    be: *mut CTierBackend,
    key: *const c_char,
    ref_p: *const SiftTierPartRefC,
    reqs: *const CTierReadReq,
    nreqs: c_int,
    stage: *mut CTierReadStage,
    err: *mut SiftTierErrC,
) -> c_int {
    let mut rc = SIFT_TIER_OK;
    // SAFETY: invokes `sift_rs_tier_cache_read_batch` under `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_tier_cache_read_batch(c, be, key, ref_p, reqs, nreqs, stage, err, &mut rc, eb)
        });
    }
    rc
}
