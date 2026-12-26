//! Direct C-ABI entrypoints for the 32-shard shared-memory FileCache
//! (replaces `src/col/f2/tier/filecache.c`).

use core::ffi::{c_char, c_int, c_void};
use core::mem::MaybeUninit;
use core::ptr;
use core::sync::atomic::{AtomicU64, Ordering};

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_tier::fc_shm::FC_DIR_COUNT;

use crate::f2_store::common::pg_rs_call;
use crate::f2_store::tier::cache::CFcEvicted;
use crate::f2_store::tier::fc_shm::{
    CFcDirEntry, CFcSlot, sift_rs_fc_dir_op, sift_rs_fc_shm_insert_locked,
    sift_rs_fc_shm_pin_locked, sift_rs_fc_shm_remove_locked, sift_rs_fc_shm_remove_seg_locked,
    sift_rs_fc_shm_unpin_locked, sift_rs_fc_sweep_dead_tmp,
};
use crate::f2_store::tier::nvmeseg::CFcLoc;
use crate::f2_store::tier::vac::sift_rs_fc_key_route;

const FC_SHARDS: usize = 32;
const FC_SLOTS_PER_SHARD: u32 = 256;

#[repr(C)]
struct CFcShmView {
    cache_gen: *mut AtomicU64,
    dir_lock: *mut c_void,
    dirs: *mut CFcDirEntry,
    shard_lock: [*mut c_void; FC_SHARDS],
    shard_clock: [*mut u64; FC_SHARDS],
    shard_entries: [*mut u32; FC_SHARDS],
    shard_bytes: [*mut u64; FC_SHARDS],
    shard_slots: [*mut CFcSlot; FC_SHARDS],
}

use crate::r3_core_ffi::crt::shm_host::sift_fc_shm_host_get;

#[allow(unused_imports)]
use crate::pg::externs::sift_fc_host_my_pid;

#[inline]
unsafe fn sift_shm_host_lwlock_acq(lock: *mut c_void, exclusive: bool) {
    unsafe { crate::pg::externs::sift_shm_host_lwlock_acq(lock, exclusive) };
}

#[inline]
unsafe fn sift_shm_host_lwlock_rel(lock: *mut c_void) {
    unsafe { crate::pg::externs::sift_shm_host_lwlock_rel(lock) };
}

fn get_shm_view() -> Option<CFcShmView> {
    let mut v = MaybeUninit::<CFcShmView>::uninit();
    // SAFETY: `sift_fc_shm_host_get` initializes `v` when returning true.
    unsafe {
        if sift_fc_shm_host_get(v.as_mut_ptr().cast()) {
            Some(v.assume_init())
        } else {
            None
        }
    }
}

fn shard_idx(dh: u64, hi: u64, lo: u64, idx: u32) -> usize {
    let mut sh = 0u32;
    // SAFETY: routes key to shard index `0..FC_SHARDS`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_fc_key_route(
                dh,
                hi,
                lo,
                idx,
                ptr::null_mut(),
                &mut sh,
                ptr::null_mut(),
                eb,
            )
        });
    }
    (sh as usize) % FC_SHARDS
}

unsafe fn run_shard_locked<F>(v: &CFcShmView, si: usize, f: F)
where
    F: FnOnce(&CFcShmView, usize, *mut u64, *mut SiftErrBuf) -> SiftStatus,
{
    let mut delta = 0u64;
    // SAFETY: acquires/releases shard `si` LWLock exclusively around `pg_rs_call`.
    unsafe {
        sift_shm_host_lwlock_acq(v.shard_lock[si], true);
        pg_rs_call(ptr::null_mut(), |eb| f(v, si, &mut delta, eb));
        if delta > 0 {
            (*v.cache_gen).fetch_add(delta, Ordering::SeqCst);
        }
        sift_shm_host_lwlock_rel(v.shard_lock[si]);
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn fc_dir_call(
    op: c_int,
    exclusive: bool,
    dh: u64,
    path: *const c_char,
    flag: bool,
    a: u32,
    b: u32,
    bout: *mut bool,
    uout: *mut u32,
) {
    let Some(v) = get_shm_view() else {
        return;
    };
    // SAFETY: acquires/releases `dir_lock` around `sift_rs_fc_dir_op`.
    unsafe {
        sift_shm_host_lwlock_acq(v.dir_lock, exclusive);
        let pid = sift_fc_host_my_pid();
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_fc_dir_op(v.dirs, op, dh, path, flag, a, b, pid, bout, uout, eb)
        });
        sift_shm_host_lwlock_rel(v.dir_lock);
    }
}

/// Registers a FileCache directory in shared memory (`sift_fc_shm_register_dir`).
///
/// # Safety
/// `dir` must be a valid NUL-terminated string.
pub(crate) unsafe fn sift_fc_shm_register_dir(dir: *const c_char, dh: u64) -> bool {
    let mut ok = false;
    // SAFETY: `dir` is valid.
    unsafe { fc_dir_call(0, true, dh, dir, false, 0, 0, &mut ok, ptr::null_mut()) };
    ok
}

/// Queries or publishes directory readiness (`sift_fc_directory_ready`).
pub(crate) fn sift_fc_directory_ready(hash: u64, publish: bool) -> bool {
    let mut ready = false;
    // SAFETY: acquires dir lock in shared or exclusive mode.
    unsafe {
        fc_dir_call(
            1,
            publish,
            hash,
            ptr::null(),
            publish,
            0,
            0,
            &mut ready,
            ptr::null_mut(),
        );
    }
    ready
}

/// Claims single-owner recovery for `hash` (`sift_fc_recover_begin`).
///
/// # Safety
/// `last_seg_id` may be null or writable.
pub(crate) unsafe fn sift_fc_recover_begin(hash: u64, last_seg_id: *mut u32) -> bool {
    let mut claimed = false;
    let mut last = 0u32;
    // SAFETY: acquires exclusive dir lock.
    unsafe {
        fc_dir_call(
            2,
            true,
            hash,
            ptr::null(),
            false,
            0,
            0,
            &mut claimed,
            &mut last,
        );
        if !last_seg_id.is_null() {
            *last_seg_id = last;
        }
    }
    claimed
}

/// Advances recovery checkpoint (`sift_fc_recover_advance`).
pub(crate) fn sift_fc_recover_advance(hash: u64, seg_id: u32, next_seg_id: u32) {
    // SAFETY: acquires exclusive dir lock.
    unsafe {
        fc_dir_call(
            3,
            true,
            hash,
            ptr::null(),
            false,
            seg_id,
            next_seg_id,
            ptr::null_mut(),
            ptr::null_mut(),
        );
    }
}

/// Completes or releases recovery ownership (`sift_fc_recover_end`).
pub(crate) fn sift_fc_recover_end(hash: u64, finished: bool) {
    // SAFETY: acquires exclusive dir lock.
    unsafe {
        fc_dir_call(
            4,
            true,
            hash,
            ptr::null(),
            finished,
            0,
            0,
            ptr::null_mut(),
            ptr::null_mut(),
        );
    }
}

/// Returns active NVMe segment id (`sift_fc_dir_get_active_seg`).
pub(crate) fn sift_fc_dir_get_active_seg(hash: u64) -> u32 {
    let mut seg = 0u32;
    // SAFETY: acquires shared dir lock.
    unsafe {
        fc_dir_call(
            5,
            false,
            hash,
            ptr::null(),
            false,
            0,
            0,
            ptr::null_mut(),
            &mut seg,
        );
    }
    seg
}

/// Updates active and next NVMe segment ids (`sift_fc_dir_set_active_seg`).
pub(crate) fn sift_fc_dir_set_active_seg(hash: u64, seg_id: u32, next_seg_id: u32) {
    // SAFETY: acquires exclusive dir lock.
    unsafe {
        fc_dir_call(
            6,
            true,
            hash,
            ptr::null(),
            false,
            seg_id,
            next_seg_id,
            ptr::null_mut(),
            ptr::null_mut(),
        );
    }
}

/// Allocates the next NVMe segment id (`sift_fc_dir_next_seg_id`).
pub(crate) fn sift_fc_dir_next_seg_id(hash: u64) -> u32 {
    let mut seg = 1u32;
    // SAFETY: acquires exclusive dir lock.
    unsafe {
        fc_dir_call(
            7,
            true,
            hash,
            ptr::null(),
            false,
            0,
            0,
            ptr::null_mut(),
            &mut seg,
        );
    }
    seg
}

unsafe fn run_key_shard_bool<F>(dh: u64, hi: u64, lo: u64, idx: u32, default: bool, f: F) -> bool
where
    F: FnOnce(&CFcShmView, usize, *mut bool, *mut u64, *mut SiftErrBuf) -> SiftStatus,
{
    let Some(v) = get_shm_view() else {
        return default;
    };
    let si = shard_idx(dh, hi, lo, idx);
    let mut out = default;
    // SAFETY: locks shard `si` exclusively around `f`.
    unsafe { run_shard_locked(&v, si, |v, si, delta, eb| f(v, si, &mut out, delta, eb)) };
    out
}

/// Pins a chunk in its FileCache shard (`sift_fc_shm_pin_loc`).
///
/// # Safety
/// `loc_out` may be null or writable.
pub(crate) unsafe extern "C" fn sift_fc_shm_pin_loc(
    dh: u64,
    hi: u64,
    lo: u64,
    idx: u32,
    loc_out: *mut CFcLoc,
) -> bool {
    // SAFETY: locks shard exclusively while pinning.
    unsafe {
        run_key_shard_bool(dh, hi, lo, idx, false, |v, si, found, _, eb| {
            sift_rs_fc_shm_pin_locked(
                v.shard_slots[si],
                FC_SLOTS_PER_SHARD,
                v.shard_clock[si],
                dh,
                hi,
                lo,
                idx,
                loc_out,
                found,
                eb,
            )
        })
    }
}

/// Unpins a chunk in its FileCache shard (`sift_fc_shm_unpin`).
///
/// # Safety
/// `unlink_out` may be null or writable.
pub(crate) unsafe fn sift_fc_shm_unpin(
    dh: u64,
    hi: u64,
    lo: u64,
    idx: u32,
    unlink_out: *mut CFcEvicted,
) -> bool {
    // SAFETY: locks shard exclusively while unpinning.
    unsafe {
        run_key_shard_bool(dh, hi, lo, idx, false, |v, si, do_unlink, _, eb| {
            sift_rs_fc_shm_unpin_locked(
                v.shard_slots[si],
                FC_SLOTS_PER_SHARD,
                v.dirs,
                dh,
                hi,
                lo,
                idx,
                unlink_out,
                do_unlink,
                eb,
            )
        })
    }
}

/// Inserts a chunk location and evicts LRU victims over budget (`sift_fc_shm_insert_loc`).
///
/// # Safety
/// `loc` and `evicted[..max_evicted]` must be valid.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe extern "C" fn sift_fc_shm_insert_loc(
    dh: u64,
    hi: u64,
    lo: u64,
    idx: u32,
    loc: *const CFcLoc,
    budget_bytes: u64,
    evicted: *mut CFcEvicted,
    max_evicted: c_int,
) -> c_int {
    let Some(v) = get_shm_view() else {
        return 0;
    };
    let mut dir_id = u8::MAX;
    // SAFETY: `v.dirs` holds `FC_DIR_COUNT` entries.
    unsafe {
        for i in 0..FC_DIR_COUNT {
            let d = &*v.dirs.add(i);
            if d.in_use && d.dir_hash == dh {
                dir_id = i as u8;
                break;
            }
        }
    }
    let si = shard_idx(dh, hi, lo, idx);
    let mut nev = 0;
    // SAFETY: locks shard `si` exclusively while inserting.
    unsafe {
        run_shard_locked(&v, si, |v, si, delta, eb| {
            sift_rs_fc_shm_insert_locked(
                v.shard_slots[si],
                FC_SLOTS_PER_SHARD,
                v.dirs,
                v.shard_clock[si],
                v.shard_entries[si],
                v.shard_bytes[si],
                dh,
                dir_id,
                hi,
                lo,
                idx,
                loc,
                budget_bytes,
                evicted,
                max_evicted,
                &mut nev,
                delta,
                eb,
            )
        });
    }
    nev
}

/// Removes one chunk from its FileCache shard (`sift_fc_shm_remove`).
pub(crate) extern "C" fn sift_fc_shm_remove(dh: u64, hi: u64, lo: u64, idx: u32) -> bool {
    let Some(v) = get_shm_view() else {
        return true;
    };
    let si = shard_idx(dh, hi, lo, idx);
    let mut unlink_now = true;
    // SAFETY: locks shard `si` exclusively while removing.
    unsafe {
        run_shard_locked(&v, si, |v, si, delta, eb| {
            sift_rs_fc_shm_remove_locked(
                v.shard_slots[si],
                FC_SLOTS_PER_SHARD,
                v.shard_entries[si],
                v.shard_bytes[si],
                dh,
                hi,
                lo,
                idx,
                &mut unlink_now,
                delta,
                eb,
            )
        });
    }
    unlink_now
}

/// Removes all entries of NVMe segment `seg_id` across all 32 shards (`sift_fc_shm_remove_seg`).
pub(crate) fn sift_fc_shm_remove_seg(dh: u64, seg_id: u32) {
    if seg_id == 0 {
        return;
    }
    let Some(v) = get_shm_view() else {
        return;
    };
    for si in 0..FC_SHARDS {
        // SAFETY: locks shard `si` exclusively while sweeping `seg_id`.
        unsafe {
            run_shard_locked(&v, si, |v, si, delta, eb| {
                sift_rs_fc_shm_remove_seg_locked(
                    v.shard_slots[si],
                    FC_SLOTS_PER_SHARD,
                    v.shard_entries[si],
                    v.shard_bytes[si],
                    dh,
                    seg_id,
                    delta,
                    eb,
                )
            });
        }
    }
}

/// Sweeps dead `.tmp.<pid>` orphan files in `dir` (`sift_fc_sweep_dead_tmp_files`).
///
/// # Safety
/// `dir` must be a valid NUL-terminated string.
pub(crate) unsafe fn sift_fc_sweep_dead_tmp_files(dir: *const c_char) {
    // SAFETY: delegates to `sift_rs_fc_sweep_dead_tmp` via `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| sift_rs_fc_sweep_dead_tmp(dir, eb));
    }
}
