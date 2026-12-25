//! Live C-ABI cutover replacing `src/col/f2/uniq/persist.c`.

use core::ffi::{c_int, c_void};
use core::ptr;
use core::sync::atomic::{AtomicPtr, AtomicU64, Ordering};

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::r3_f2_gp_ffi::rowbuf_ffi::sift_r3_rb_alloc;
use crate::r3_f2_gp_ffi::uniq_ffi::{
    CRelFileLocator, CUniqPartId, sift_fmix64, sift_fold64, sift_r3_uniq_cache_room,
    sift_r3_uniq_dsm_try, sift_r3_uniq_lwlock_acq, sift_r3_uniq_lwlock_init,
    sift_r3_uniq_lwlock_rel, sift_r3_uniq_tranche_new, sift_r3_uniq_tranche_reg, uniq_bloom_bytes,
};
use crate::r3_f2_gp_ffi::{err_from_buf, scope_free, status_from_eb};

const UNIQ_PERSIST_SHARDS: usize = 16;
const UNIQ_PERSIST_WAYS: usize = 2;
const UNIQ_PERSIST_MAX_BYTES: usize = 131_072;
const UNIQ_PERSIST_MAX_WORDS: usize = UNIQ_PERSIST_MAX_BYTES / 8;

#[repr(C)]
struct UniqBloomSlot {
    in_use: bool,
    loc: CRelFileLocator,
    id: CUniqPartId,
    nblocks: u32,
    ntags: u32,
    tick: AtomicU64,
    words: [u64; UNIQ_PERSIST_MAX_WORDS],
}

#[repr(C, align(64))]
struct UniqBloomShard {
    lock: [u8; 128], // LWLockPadded
    slots: [UniqBloomSlot; UNIQ_PERSIST_WAYS],
}

#[repr(C, align(64))]
struct UniqBloomPool {
    tranche: c_int,
    _pad: [u8; 60],
    clock: AtomicU64,
    stores: AtomicU64,
    hits: AtomicU64,
    _pad2: [u8; 40],
    shard: [UniqBloomShard; UNIQ_PERSIST_SHARDS],
}

static POOL_PTR: AtomicPtr<UniqBloomPool> = AtomicPtr::new(ptr::null_mut());

#[inline]
fn uniq_shard_of(loc: &CRelFileLocator, id: &CUniqPartId) -> usize {
    let h1 = ((loc.db_oid as u64) << 32) | (loc.rel_number as u64);
    let h2 = sift_fold64(id.part_gen, ((id.blk as u64) << 32) | id.xmin);
    (sift_fmix64(sift_fold64(h1, h2)) as usize) & (UNIQ_PERSIST_SHARDS - 1)
}

unsafe extern "C" fn uniq_pool_init(ptr_raw: *mut c_void) {
    let u = ptr_raw.cast::<UniqBloomPool>();
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        ptr::write_bytes(u.cast::<u8>(), 0, core::mem::size_of::<UniqBloomPool>());
        let tr = sift_r3_uniq_tranche_new(c"SiftUniqBloom".as_ptr());
        (*u).tranche = tr;
        (*u).clock.store(0, Ordering::Relaxed);
        (*u).stores.store(0, Ordering::Relaxed);
        (*u).hits.store(0, Ordering::Relaxed);
        for s in 0..UNIQ_PERSIST_SHARDS {
            sift_r3_uniq_lwlock_init((*u).shard[s].lock.as_mut_ptr().cast(), tr);
            for w in 0..UNIQ_PERSIST_WAYS {
                (*u).shard[s].slots[w].tick.store(0, Ordering::Relaxed);
            }
        }
    }
}

fn uniq_pool_get() -> *mut UniqBloomPool {
    let mut p = POOL_PTR.load(Ordering::Relaxed);
    if p.is_null() {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let raw = unsafe {
            sift_r3_uniq_dsm_try(
                c"sift_uniq_bloom_1".as_ptr(),
                core::mem::size_of::<UniqBloomPool>(),
                uniq_pool_init,
            )
        };
        if !raw.is_null() {
            p = raw.cast();
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_r3_uniq_tranche_reg((*p).tranche, c"SiftUniqBloom".as_ptr()) };
            POOL_PTR.store(p, Ordering::Relaxed);
        }
    }
    p
}

#[inline]
fn slot_matches(s: &UniqBloomSlot, loc: &CRelFileLocator, id: &CUniqPartId) -> bool {
    s.in_use && s.loc == *loc && s.id == *id
}

pub(crate) fn uniq_persist_load_impl(
    loc: &CRelFileLocator,
    id: &CUniqPartId,
    cx: *mut c_void,
    bloom_out: &mut *mut u64,
    nblocks_out: &mut u32,
    ntags_out: &mut u32,
) -> Result<bool, sift_host::SiftError> {
    let u_ptr = uniq_pool_get();
    if u_ptr.is_null() {
        return Ok(false);
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let u = unsafe { &mut *u_ptr };
    let sh = &mut u.shard[uniq_shard_of(loc, id)];
    let mut bytes = 0usize;
    let mut nb = 0u32;
    let mut nt = 0u32;
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    unsafe { sift_r3_uniq_lwlock_acq(sh.lock.as_mut_ptr().cast(), false) };
    for s in &sh.slots {
        if slot_matches(s, loc, id) {
            bytes = uniq_bloom_bytes(s.nblocks);
            nb = s.nblocks;
            nt = s.ntags;
            let t = u.clock.fetch_add(1, Ordering::Relaxed) + 1;
            s.tick.store(t, Ordering::Relaxed);
            break;
        }
    }
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    unsafe { sift_r3_uniq_lwlock_rel(sh.lock.as_mut_ptr().cast()) };
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    if bytes == 0 || bytes > UNIQ_PERSIST_MAX_BYTES || !unsafe { sift_r3_uniq_cache_room(bytes) } {
        return Ok(false);
    }
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let copy = unsafe { sift_r3_rb_alloc(cx, bytes, false, false, &mut eb) }.cast::<u64>();
    if copy.is_null() {
        return Err(err_from_buf(status_from_eb(&eb, SiftStatus::ErrOom), &eb));
    }
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    unsafe { sift_r3_uniq_lwlock_acq(sh.lock.as_mut_ptr().cast(), false) };
    for s in &sh.slots {
        if slot_matches(s, loc, id) && uniq_bloom_bytes(s.nblocks) == bytes {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe {
                ptr::copy_nonoverlapping(s.words.as_ptr().cast::<u8>(), copy.cast::<u8>(), bytes)
            };
            let t = u.clock.fetch_add(1, Ordering::Relaxed) + 1;
            s.tick.store(t, Ordering::Relaxed);
            u.hits.fetch_add(1, Ordering::Relaxed);
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_r3_uniq_lwlock_rel(sh.lock.as_mut_ptr().cast()) };
            *bloom_out = copy;
            *nblocks_out = nb;
            *ntags_out = nt;
            return Ok(true);
        }
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        sift_r3_uniq_lwlock_rel(sh.lock.as_mut_ptr().cast());
        scope_free(copy.cast());
    }
    Ok(false)
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_uniq_persist_load(
    loc: *const CRelFileLocator,
    id: *const CUniqPartId,
    cx: *mut c_void,
    bloom: *mut *mut u64,
    nblocks: *mut u32,
    ntags: *mut u32,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let ok = uniq_persist_load_impl(
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { &*loc },
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { &*id },
            cx,
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { &mut *bloom },
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { &mut *nblocks },
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { &mut *ntags },
        )?;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out = ok };
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_uniq_persist_store(
    loc: *const CRelFileLocator,
    id: *const CUniqPartId,
    bloom: *const u64,
    nblocks: u32,
    ntags: u32,
) {
    let u_ptr = uniq_pool_get();
    let bytes = uniq_bloom_bytes(nblocks);
    if u_ptr.is_null() || bloom.is_null() || bytes == 0 || bytes > UNIQ_PERSIST_MAX_BYTES {
        return;
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let loc_r = unsafe { &*loc };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let id_r = unsafe { &*id };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let u = unsafe { &mut *u_ptr };
    let sh = &mut u.shard[uniq_shard_of(loc_r, id_r)];
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    unsafe { sift_r3_uniq_lwlock_acq(sh.lock.as_mut_ptr().cast(), true) };
    let mut victim: isize = -1;
    let mut oldest = u64::MAX;
    for (i, s) in sh.slots.iter().enumerate() {
        if slot_matches(s, loc_r, id_r) {
            victim = i as isize;
            break;
        }
        if !s.in_use {
            victim = i as isize;
            oldest = 0;
        } else {
            let t = s.tick.load(Ordering::Relaxed);
            if t < oldest {
                oldest = t;
                victim = i as isize;
            }
        }
    }
    if victim >= 0 {
        let s = &mut sh.slots[victim as usize];
        s.in_use = true;
        s.loc = *loc_r;
        s.id = *id_r;
        s.nblocks = nblocks;
        s.ntags = ntags;
        let t = u.clock.fetch_add(1, Ordering::Relaxed) + 1;
        s.tick.store(t, Ordering::Relaxed);
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            ptr::copy_nonoverlapping(bloom.cast::<u8>(), s.words.as_mut_ptr().cast::<u8>(), bytes)
        };
        u.stores.fetch_add(1, Ordering::Relaxed);
    }
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    unsafe { sift_r3_uniq_lwlock_rel(sh.lock.as_mut_ptr().cast()) };
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_uniq_persist_stats(stores: *mut u64, hits: *mut u64) {
    let u_ptr = uniq_pool_get();
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        if !u_ptr.is_null() {
            *stores = (*u_ptr).stores.load(Ordering::Relaxed);
            *hits = (*u_ptr).hits.load(Ordering::Relaxed);
        } else {
            *stores = 0;
            *hits = 0;
        }
    }
}
