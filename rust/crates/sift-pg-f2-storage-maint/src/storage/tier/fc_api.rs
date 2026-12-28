use crate::f2::storage::tier::cache::CFcEvicted;
use crate::f2::storage::tier::fc_shm::{
    CFcDirEntry, CFcSlot, SiftRsFcDirOpArgs, SiftRsFcShmInsertLockedArgs, SiftRsFcShmPinLockedArgs,
    SiftRsFcShmRemoveLockedArgs, SiftRsFcShmUnpinLockedArgs, sift_rs_fc_dir_op,
    sift_rs_fc_shm_insert_locked, sift_rs_fc_shm_pin_locked, sift_rs_fc_shm_remove_locked,
    sift_rs_fc_shm_remove_seg_locked, sift_rs_fc_shm_unpin_locked, sift_rs_fc_sweep_dead_tmp,
};
use crate::f2::storage::tier::nvmeseg::CFcLoc;
use crate::f2::storage::tier::vac::sift_rs_fc_key_route;
use core::ffi::{c_char, c_int, c_void};
use core::mem::MaybeUninit;
use core::ptr;
use core::sync::atomic::{AtomicU64, Ordering};
use sift_f2_tier::fc_shm::FC_DIR_COUNT;
use sift_pg_base::pg::frame::global as pg_global;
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
use crate::host::sift_fc_shm_host_get;
use crate::pg::externs::sift_fc_host_my_pid;
#[inline]
unsafe fn sift_shm_host_lwlock_acq(lock: *mut sift_abi::handles::LWLock, exclusive: bool) {
    unsafe { crate::pg::externs::sift_shm_host_lwlock_acq(lock, exclusive) };
}
#[inline]
unsafe fn sift_shm_host_lwlock_rel(lock: *mut sift_abi::handles::LWLock) {
    unsafe { crate::pg::externs::sift_shm_host_lwlock_rel(lock) };
}
fn get_shm_view() -> Option<CFcShmView> {
    let mut v = MaybeUninit::<CFcShmView>::uninit();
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
    unsafe {
        pg_global::result(|| {
            sift_rs_fc_key_route(dh, hi, lo, idx, ptr::null_mut(), &mut sh, ptr::null_mut())
        });
    }
    (sh as usize) % FC_SHARDS
}
fn run_shard_locked<F>(v: &CFcShmView, si: usize, f: F)
where
    F: FnOnce(&CFcShmView, usize, *mut u64) -> Result<(), sift_host::SiftError>,
{
    let mut delta = 0u64;
    unsafe {
        sift_shm_host_lwlock_acq(v.shard_lock[si].cast(), true);
        pg_global::result(|| f(v, si, &mut delta));
        if delta > 0 {
            (*v.cache_gen).fetch_add(delta, Ordering::SeqCst);
        }
        sift_shm_host_lwlock_rel(v.shard_lock[si].cast());
    }
}
struct FcDirCallArgs {
    b: u32,
    bout: *mut bool,
    uout: *mut u32,
}
unsafe fn fc_dir_call(
    op: c_int,
    exclusive: bool,
    dh: u64,
    path: *const c_char,
    flag: bool,
    a: u32,
    FcDirCallArgs { b, bout, uout }: FcDirCallArgs,
) {
    let Some(v) = get_shm_view() else {
        return;
    };
    unsafe {
        sift_shm_host_lwlock_acq(v.dir_lock.cast(), exclusive);
        let pid = sift_fc_host_my_pid();
        pg_global::result(|| {
            sift_rs_fc_dir_op(SiftRsFcDirOpArgs {
                dirs: v.dirs,
                op,
                dir_hash: dh,
                path,
                flag,
                a,
                b,
                my_pid: pid,
                bool_out: bout,
                u32_out: uout,
            })
        });
        sift_shm_host_lwlock_rel(v.dir_lock.cast());
    }
}
pub(crate) unsafe fn sift_fc_shm_register_dir(dir: *const c_char, dh: u64) -> bool {
    let mut ok = false;
    unsafe {
        fc_dir_call(
            0,
            true,
            dh,
            dir,
            false,
            0,
            FcDirCallArgs {
                b: 0,
                bout: &mut ok,
                uout: ptr::null_mut(),
            },
        )
    };
    ok
}
pub(crate) fn sift_fc_directory_ready(hash: u64, publish: bool) -> bool {
    let mut ready = false;
    unsafe {
        fc_dir_call(
            1,
            publish,
            hash,
            ptr::null(),
            publish,
            0,
            FcDirCallArgs {
                b: 0,
                bout: &mut ready,
                uout: ptr::null_mut(),
            },
        );
    }
    ready
}
pub(crate) fn sift_fc_recover_begin(hash: u64, last_seg_id: &mut u32) -> bool {
    let (mut claimed, mut last) = (false, 0u32);
    unsafe {
        fc_dir_call(
            2,
            true,
            hash,
            ptr::null(),
            false,
            0,
            FcDirCallArgs {
                b: 0,
                bout: &mut claimed,
                uout: &mut last,
            },
        );
        *last_seg_id = last;
    }
    claimed
}
pub(crate) fn sift_fc_recover_advance(hash: u64, seg_id: u32, next_seg_id: u32) {
    unsafe {
        fc_dir_call(
            3,
            true,
            hash,
            ptr::null(),
            false,
            seg_id,
            FcDirCallArgs {
                b: next_seg_id,
                bout: ptr::null_mut(),
                uout: ptr::null_mut(),
            },
        );
    }
}
pub(crate) fn sift_fc_recover_end(hash: u64, finished: bool) {
    unsafe {
        fc_dir_call(
            4,
            true,
            hash,
            ptr::null(),
            finished,
            0,
            FcDirCallArgs {
                b: 0,
                bout: ptr::null_mut(),
                uout: ptr::null_mut(),
            },
        );
    }
}
pub(crate) fn sift_fc_dir_get_active_seg(hash: u64) -> u32 {
    let mut seg = 0u32;
    unsafe {
        fc_dir_call(
            5,
            false,
            hash,
            ptr::null(),
            false,
            0,
            FcDirCallArgs {
                b: 0,
                bout: ptr::null_mut(),
                uout: &mut seg,
            },
        );
    }
    seg
}
pub(crate) fn sift_fc_dir_set_active_seg(hash: u64, seg_id: u32, next_seg_id: u32) {
    unsafe {
        fc_dir_call(
            6,
            true,
            hash,
            ptr::null(),
            false,
            seg_id,
            FcDirCallArgs {
                b: next_seg_id,
                bout: ptr::null_mut(),
                uout: ptr::null_mut(),
            },
        );
    }
}
pub(crate) fn sift_fc_dir_next_seg_id(hash: u64) -> u32 {
    let mut seg = 1u32;
    unsafe {
        fc_dir_call(
            7,
            true,
            hash,
            ptr::null(),
            false,
            0,
            FcDirCallArgs {
                b: 0,
                bout: ptr::null_mut(),
                uout: &mut seg,
            },
        );
    }
    seg
}
fn run_key_shard_bool<F>(dh: u64, hi: u64, lo: u64, idx: u32, default: bool, f: F) -> bool
where
    F: FnOnce(&CFcShmView, usize, *mut bool, *mut u64) -> Result<(), sift_host::SiftError>,
{
    let Some(v) = get_shm_view() else {
        return default;
    };
    let si = shard_idx(dh, hi, lo, idx);
    let mut out = default;
    run_shard_locked(&v, si, |v, si, delta| f(v, si, &mut out, delta));
    out
}
pub(crate) unsafe fn sift_fc_shm_pin_loc(
    dh: u64,
    hi: u64,
    lo: u64,
    idx: u32,
    loc_out: *mut CFcLoc,
) -> bool {
    unsafe {
        run_key_shard_bool(dh, hi, lo, idx, false, |v, si, found, _| {
            sift_rs_fc_shm_pin_locked(SiftRsFcShmPinLockedArgs {
                slots: v.shard_slots[si],
                nslots: FC_SLOTS_PER_SHARD,
                clock: v.shard_clock[si],
                dir_hash: dh,
                hi,
                lo,
                idx,
                loc_out,
                found_out: found,
            })
        })
    }
}
pub(crate) fn sift_fc_shm_unpin(
    dh: u64,
    hi: u64,
    lo: u64,
    idx: u32,
    unlink_out: &mut CFcEvicted,
) -> bool {
    unsafe {
        run_key_shard_bool(dh, hi, lo, idx, false, |v, si, do_unlink, _| {
            sift_rs_fc_shm_unpin_locked(SiftRsFcShmUnpinLockedArgs {
                slots: v.shard_slots[si],
                nslots: FC_SLOTS_PER_SHARD,
                dirs: v.dirs,
                dir_hash: dh,
                hi,
                lo,
                idx,
                unlink_out,
                do_unlink_out: do_unlink,
            })
        })
    }
}
pub(crate) struct SiftFcShmInsertLocArgs<'a0> {
    pub(crate) dh: u64,
    pub(crate) hi: u64,
    pub(crate) lo: u64,
    pub(crate) idx: u32,
    pub(crate) loc: &'a0 CFcLoc,
    pub(crate) budget_bytes: u64,
    pub(crate) evicted: *mut CFcEvicted,
    pub(crate) max_evicted: c_int,
}
pub(crate) unsafe fn sift_fc_shm_insert_loc(
    SiftFcShmInsertLocArgs {
        dh,
        hi,
        lo,
        idx,
        loc,
        budget_bytes,
        evicted,
        max_evicted,
    }: SiftFcShmInsertLocArgs<'_>,
) -> c_int {
    unsafe {
        let Some(v) = get_shm_view() else {
            return 0;
        };
        let mut dir_id = u8::MAX;
        for (i, d) in sift_pg_base::guard::opt_slice(v.dirs, FC_DIR_COUNT)
            .iter()
            .enumerate()
        {
            if d.in_use && d.dir_hash == dh {
                dir_id = i as u8;
                break;
            }
        }
        let si = shard_idx(dh, hi, lo, idx);
        let mut nev = 0;
        run_shard_locked(&v, si, |v, si, delta| {
            sift_rs_fc_shm_insert_locked(SiftRsFcShmInsertLockedArgs {
                slots: v.shard_slots[si],
                nslots: FC_SLOTS_PER_SHARD,
                dirs: v.dirs,
                clock: v.shard_clock[si],
                total_entries: v.shard_entries[si],
                total_bytes: v.shard_bytes[si],
                dir_hash: dh,
                dir_id,
                hi,
                lo,
                idx,
                loc,
                budget_bytes,
                evicted_out: evicted,
                max_evicted,
                nev_out: &mut nev,
                gen_delta_out: delta,
            })
        });
        nev
    }
}
pub(crate) fn sift_fc_shm_remove(dh: u64, hi: u64, lo: u64, idx: u32) -> bool {
    let Some(v) = get_shm_view() else {
        return true;
    };
    let si = shard_idx(dh, hi, lo, idx);
    let mut unlink_now = true;
    unsafe {
        run_shard_locked(&v, si, |v, si, delta| {
            sift_rs_fc_shm_remove_locked(SiftRsFcShmRemoveLockedArgs {
                slots: v.shard_slots[si],
                nslots: FC_SLOTS_PER_SHARD,
                total_entries: v.shard_entries[si],
                total_bytes: v.shard_bytes[si],
                dir_hash: dh,
                hi,
                lo,
                idx,
                unlink_now_out: &mut unlink_now,
                gen_delta_out: delta,
            })
        });
    }
    unlink_now
}
pub(crate) fn sift_fc_shm_remove_seg(dh: u64, seg_id: u32) {
    if seg_id == 0 {
        return;
    }
    let Some(v) = get_shm_view() else {
        return;
    };
    for si in 0..FC_SHARDS {
        unsafe {
            run_shard_locked(&v, si, |v, si, delta| {
                sift_rs_fc_shm_remove_seg_locked(
                    v.shard_slots[si],
                    FC_SLOTS_PER_SHARD,
                    v.shard_entries[si],
                    v.shard_bytes[si],
                    dh,
                    seg_id,
                    delta,
                )
            });
        }
    }
}
pub(crate) unsafe fn sift_fc_sweep_dead_tmp_files(dir: *const c_char) {
    unsafe { pg_global::result(|| sift_rs_fc_sweep_dead_tmp(dir)) };
}
