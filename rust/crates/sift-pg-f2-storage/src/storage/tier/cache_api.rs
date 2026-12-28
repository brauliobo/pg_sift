use crate::f2::storage::tier::cache::{CSiftTierCache, CTierCacheStats, sift_rs_tier_cache_init};
use crate::f2::storage::tier::cache_batch::{
    SiftRsTierCacheReadBatchArgs, sift_rs_tier_cache_prime, sift_rs_tier_cache_read_batch,
};
use crate::f2::storage::tier::cache_io::{
    SiftRsTierCacheReadArgs, sift_rs_tier_cache_forget, sift_rs_tier_cache_has_range,
    sift_rs_tier_cache_read, sift_rs_tier_cache_slot_gen, sift_rs_tier_cache_stage_abort,
    sift_rs_tier_cache_stage_commit,
};
use crate::f2::storage::tier::core::{SIFT_TIER_OK, SiftTierErrC};
use crate::f2::storage::tier::io::CTierBackend;
use crate::f2::storage::tier::obj::SiftTierPartRefC;
use crate::f2::storage::tier::upload::{CTierReadReq, CTierReadStage};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_pg_base::pg::frame::global as pg_global;
const TIER_QUOTA_SLOTS: usize = 32;
#[repr(C)]
struct TierQuotaSlot {
    hash: u64,
    bytes: u64,
    inited: bool,
}
use crate::host::sift_tier_quota_dsm_get;
#[inline]
unsafe fn sift_shm_host_spin_lock(lock: *mut u8) {
    unsafe { crate::pg::externs::sift_shm_host_spin_lock(lock) };
}
#[inline]
unsafe fn sift_shm_host_spin_unlock(lock: *mut u8) {
    unsafe { crate::pg::externs::sift_shm_host_spin_unlock(lock) };
}
#[repr(C)]
struct TierCacheCleanup {
    cache: *mut CSiftTierCache,
}
unsafe extern "C" fn tier_cache_reset_cb(arg: *mut c_void) {
    unsafe {
        let cl = &mut *arg.cast::<TierCacheCleanup>();
        let c = cl.cache;
        if !c.is_null() {
            cl.cache = ptr::null_mut();
            crate::f2::storage::tier::cache::tier_cache_destroy_rs(c);
        }
    }
}
fn sift_tier_cache_alloc_host() -> *mut CSiftTierCache {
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
            let mut eb = sift_abi::SiftErrBuf::default();
            let _ = crate::f2::storage::col_delta::sift_host_mcxt_register_cb(
                cx,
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
        crate::c::sift_host_free(c);
    }
}
unsafe fn quota_slot_find(
    slots: *mut TierQuotaSlot,
    hash: u64,
    create: bool,
) -> *mut TierQuotaSlot {
    unsafe {
        let start = (hash as u32 as usize) % TIER_QUOTA_SLOTS;
        for k in 0..TIER_QUOTA_SLOTS {
            let s = slots.add((start + k) % TIER_QUOTA_SLOTS);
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
        ptr::null_mut()
    }
}
unsafe fn with_quota_slot<R>(
    c: *const CSiftTierCache,
    create: bool,
    default: R,
    f: impl FnOnce(&mut TierQuotaSlot) -> R,
) -> R {
    unsafe {
        let dir_hash = (*c).dir_hash;
        let (mut lock, mut slots_raw) = (ptr::null_mut(), ptr::null_mut());
        if !sift_tier_quota_dsm_get(&mut lock, &mut slots_raw) || slots_raw.is_null() {
            return default;
        }
        if !lock.is_null() {
            sift_shm_host_spin_lock(lock.cast());
        }
        let s = quota_slot_find(slots_raw.cast::<TierQuotaSlot>(), dir_hash, create);
        let out = if !s.is_null() { f(&mut *s) } else { default };
        if !lock.is_null() {
            sift_shm_host_spin_unlock(lock.cast());
        }
        out
    }
}
pub(crate) unsafe fn sift_tier_quota_total(c: *const CSiftTierCache) -> u64 {
    unsafe {
        let resident = (*c).st.resident_bytes;
        with_quota_slot(c, false, resident, |s| {
            if s.inited {
                s.bytes.max(resident)
            } else {
                resident
            }
        })
    }
}
pub(crate) unsafe fn sift_tier_cache_quota_add(c: *const CSiftTierCache, delta: i64) {
    if delta == 0 {
        return;
    }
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
pub unsafe extern "C" fn sift_tier_quota_recalibrate(c: *const CSiftTierCache, bytes: u64) {
    unsafe {
        with_quota_slot(c, true, (), |s| {
            s.inited = true;
            s.bytes = bytes;
        });
    }
}
pub unsafe extern "C" fn sift_tier_cache_open_ext(
    dir: *const c_char,
    budget_bytes: u64,
    chunk_bytes: u32,
    persistent: bool,
    err: *mut SiftTierErrC,
) -> *mut CSiftTierCache {
    unsafe {
        let c = sift_tier_cache_alloc_host();
        let mut ok = false;
        pg_global::result(|| {
            sift_rs_tier_cache_init(c, dir, budget_bytes, chunk_bytes, persistent, err, &mut ok)
        });
        if !ok {
            sift_tier_cache_close(c);
            return ptr::null_mut();
        }
        c
    }
}
pub unsafe extern "C" fn sift_tier_cache_close(c: *mut CSiftTierCache) {
    unsafe { sift_tier_cache_free_host(c) };
}
pub unsafe extern "C" fn sift_tier_cache_stats(c: *const CSiftTierCache) -> *const CTierCacheStats {
    unsafe { &raw const (*c).st }
}
pub(crate) unsafe fn sift_tier_cache_forget(
    c: *mut CSiftTierCache,
    ref_p: *const SiftTierPartRefC,
    off: u64,
    len: u64,
) {
    unsafe {
        pg_global::result(|| sift_rs_tier_cache_forget(c, &*ref_p, off, len));
    }
}
pub(crate) unsafe fn sift_tier_cache_stage_commit(
    c: *mut CSiftTierCache,
    ref_p: *const SiftTierPartRefC,
    stage: *mut CTierReadStage,
) {
    unsafe {
        pg_global::result(|| sift_rs_tier_cache_stage_commit(c, &*ref_p, stage));
    }
}
pub(crate) unsafe fn sift_tier_cache_stage_abort(
    c: *mut CSiftTierCache,
    ref_p: *const SiftTierPartRefC,
    stage: *mut CTierReadStage,
    off: u64,
    len: u64,
) {
    unsafe {
        pg_global::result(|| sift_rs_tier_cache_stage_abort(c, ref_p, stage, off, len));
    }
}
pub(crate) unsafe fn sift_tier_cache_slot_gen(
    c: *mut CSiftTierCache,
    ref_p: *const SiftTierPartRefC,
    off: u64,
    len: u64,
) -> u64 {
    let mut gen_out = 0u64;
    unsafe {
        pg_global::result(|| sift_rs_tier_cache_slot_gen(&*c, &*ref_p, off, len, &mut gen_out));
    }
    gen_out
}
pub(crate) unsafe fn sift_tier_cache_has_range(
    c: *mut CSiftTierCache,
    ref_p: *const SiftTierPartRefC,
    off: u64,
    len: u64,
) -> bool {
    let mut has = false;
    unsafe {
        pg_global::result(|| sift_rs_tier_cache_has_range(c, ref_p, off, len, &mut has));
    }
    has
}
pub unsafe extern "C" fn sift_tier_cache_read_staged(
    c: *mut CSiftTierCache,
    be: *mut CTierBackend,
    key: *const c_char,
    ref_p: *const SiftTierPartRefC,
    off: u64,
    len: u64,
    dst: *mut u8,
    stage: *mut CTierReadStage,
    err: *mut SiftTierErrC,
) -> c_int {
    let mut rc = SIFT_TIER_OK;
    unsafe {
        pg_global::result(|| {
            sift_rs_tier_cache_read(SiftRsTierCacheReadArgs {
                c,
                be,
                key,
                ref_p,
                off,
                len,
                dst,
                stage,
                tier_err: err,
                rc_out: &mut rc,
            })
        });
    }
    rc
}
pub unsafe extern "C" fn sift_tier_cache_prime(
    c: *mut CSiftTierCache,
    be: *mut CTierBackend,
    keys: *const *const c_char,
    refs: *const SiftTierPartRefC,
    n: c_int,
    err: *mut SiftTierErrC,
) -> c_int {
    let mut rc = SIFT_TIER_OK;
    unsafe {
        pg_global::result(|| sift_rs_tier_cache_prime(c, be, keys, refs, n, err, &mut rc));
    }
    rc
}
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
    unsafe {
        pg_global::result(|| {
            sift_rs_tier_cache_read_batch(SiftRsTierCacheReadBatchArgs {
                c,
                be,
                key,
                ref_p,
                reqs,
                nreqs,
                stage,
                tier_err: err,
                rc_out: &mut rc,
            })
        });
    }
    rc
}
