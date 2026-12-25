//! Live C-ABI cutover replacing `src/col/f2/uniq/shm.c`.

use core::cell::RefCell;
use core::ffi::{CStr, c_int, c_void};
use core::ptr;
use core::sync::atomic::{AtomicPtr, Ordering};

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::r3_f2_gp_ffi::uniq_ffi::{
    CItemPointerData, CRelFileLocator, CShmUniqEntry, CUniqHit, CUniqHits, CUniqKey, SIFT_FIB64,
    SIFT_UNIQ_HITS, SIFT_UNIQ_INLINE_MAX, SIFT_UNIQ_LEN_EXTERNAL, SIFT_UNIQ_SHM_BUCKETS,
    SIFT_UNIQ_SHM_SLOTS, SIFT_UNIQ_SHM_SPARE, SIFT_UNIQ_SHM_STRIPES, sift_fmix64,
    sift_r3_uniq_completions, sift_r3_uniq_cur_subxid, sift_r3_uniq_dsm_try, sift_r3_uniq_dsm_why,
    sift_r3_uniq_gate_abort, sift_r3_uniq_lwlock_acq, sift_r3_uniq_lwlock_init,
    sift_r3_uniq_lwlock_rel, sift_r3_uniq_register_shm_cbs_try, sift_r3_uniq_step_unlink,
    sift_r3_uniq_test_dsm_fail_owned, sift_r3_uniq_tranche_new, sift_r3_uniq_tranche_reg,
    sift_r3_uniq_varlena_inline, sift_r3_uniq_xid_runs,
};
use crate::r3_f2_gp_ffi::{err_from_buf, scope_alloc};

const SLOTS_PER_STRIPE: usize = SIFT_UNIQ_SHM_SLOTS / SIFT_UNIQ_SHM_STRIPES;
const BUCKETS_PER_STRIPE: usize = SIFT_UNIQ_SHM_BUCKETS / SIFT_UNIQ_SHM_STRIPES;
const STRIPE_BITS: u32 = 8;
const SWEEP_EVERY: u64 = SLOTS_PER_STRIPE as u64;
const SIFT_UNIQ_FREE: u16 = 0;
const SIFT_UNIQ_ACTIVE: u16 = 1;

#[repr(C, align(64))]
struct Stripe {
    lock: [u8; 16], // LWLock
    free_head: u32,
    used: u32,
    swept_at: u64,
    _pad: [u8; 32],
}

#[repr(C, align(64))]
struct UniqShm {
    tranche: c_int,
    _pad: [u8; 60],
    stripe: [Stripe; SIFT_UNIQ_SHM_STRIPES],
    spare: Stripe,
    bucket: [u32; SIFT_UNIQ_SHM_BUCKETS],
    slot: [CShmUniqEntry; SIFT_UNIQ_SHM_SLOTS + SIFT_UNIQ_SHM_SPARE],
}

#[derive(Copy, Clone)]
struct Owned {
    slot: u32,
    stripe: u32,
    xid: u32,
    subid: u32,
    locator: CRelFileLocator,
}

static SHM_PTR: AtomicPtr<UniqShm> = AtomicPtr::new(ptr::null_mut());

thread_local! {
    static OWNED: RefCell<Vec<Owned>> = const { RefCell::new(Vec::new()) };
}

#[inline]
fn base_of(raw: *mut c_void) -> *mut UniqShm {
    let addr = raw as usize;
    ((addr + 63) & !63) as *mut UniqShm
}

#[inline]
fn bucket_of(hash: u32) -> usize {
    let stripe = (hash as usize) & (SIFT_UNIQ_SHM_STRIPES - 1);
    let sub = ((hash >> STRIPE_BITS) as usize) & (BUCKETS_PER_STRIPE - 1);
    (stripe * BUCKETS_PER_STRIPE) | sub
}

unsafe extern "C" fn uniq_init(raw: *mut c_void) {
    let u = base_of(raw);
    let zero_len = core::mem::offset_of!(UniqShm, slot);
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        ptr::write_bytes(u.cast::<u8>(), 0, zero_len);
        let tr = sift_r3_uniq_tranche_new(c"SiftUniqReg".as_ptr());
        (*u).tranche = tr;
        for i in 0..SIFT_UNIQ_SHM_STRIPES {
            sift_r3_uniq_lwlock_init((*u).stripe[i].lock.as_mut_ptr().cast(), tr);
        }
        sift_r3_uniq_lwlock_init((*u).spare.lock.as_mut_ptr().cast(), tr);
    }
}

fn registry() -> Result<*mut UniqShm, SiftError> {
    let mut p = SHM_PTR.load(Ordering::Relaxed);
    if p.is_null() {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let raw = unsafe {
            sift_r3_uniq_dsm_try(
                c"sift_f2_uniq_registry".as_ptr(),
                core::mem::size_of::<UniqShm>() + 64,
                uniq_init,
            )
        };
        if raw.is_null() {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let why = unsafe {
                let s = sift_r3_uniq_dsm_why();
                if s.is_null() {
                    String::new()
                } else {
                    CStr::from_ptr(s).to_string_lossy().into_owned()
                }
            };
            return Err(SiftError::Oom {
                msg: format!("could not map the registry of the keys of UNIQUE sift_col indexes: {why}"),
                hint: "Make room for dynamic shared memory (dynamic_shared_memory_type, the size of /dev/shm).".to_owned(),
            });
        }
        p = base_of(raw);
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_r3_uniq_tranche_reg((*p).tranche, c"SiftUniqReg".as_ptr()) };
        SHM_PTR.store(p, Ordering::Relaxed);
    }
    Ok(p)
}

#[inline]
fn entry_is(e: &CShmUniqEntry, k: &CUniqKey) -> bool {
    if e.key_hash != k.hash
        || e.key_fp64 != k.fp64
        || e.inline_len != k.len
        || e.locator != k.locator
    {
        return false;
    }
    k.len == SIFT_UNIQ_LEN_EXTERNAL || e.inline_key[..k.len as usize] == k.bytes[..k.len as usize]
}

unsafe fn entry_free(u: &mut UniqShm, i: u32) {
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    unsafe { sift_r3_uniq_step_unlink() };
    let e_hash = u.slot[i as usize].key_hash;
    let prev = u.slot[i as usize].prev_slot;
    let next = u.slot[i as usize].next_slot;
    if prev != 0 {
        u.slot[prev as usize - 1].next_slot = next;
    } else {
        u.bucket[bucket_of(e_hash)] = next;
    }
    if next != 0 {
        u.slot[next as usize - 1].prev_slot = prev;
    }
    u.slot[i as usize].state = SIFT_UNIQ_FREE;
    if (i as usize) < SIFT_UNIQ_SHM_SLOTS {
        let st_idx = (e_hash as usize) & (SIFT_UNIQ_SHM_STRIPES - 1);
        u.slot[i as usize].next_slot = u.stripe[st_idx].free_head;
        u.stripe[st_idx].free_head = i + 1;
    } else {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_r3_uniq_lwlock_acq(u.spare.lock.as_mut_ptr().cast(), true) };
        u.slot[i as usize].next_slot = u.spare.free_head;
        u.spare.free_head = i + 1;
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_r3_uniq_lwlock_rel(u.spare.lock.as_mut_ptr().cast()) };
    }
}

fn owned_release_where<F: Fn(&Owned) -> bool>(first: usize, pick: F) {
    let shm_ptr = SHM_PTR.load(Ordering::Relaxed);
    OWNED.with(|cell| {
        let mut owned = cell.borrow_mut();
        if first >= owned.len() {
            return;
        }
        let mut kept = first;
        for n in first..owned.len() {
            if !pick(&owned[n]) {
                owned.swap(kept, n);
                kept += 1;
            }
        }
        let drop_n = owned.len() - kept;
        if drop_n > 0 && !shm_ptr.is_null() {
            if drop_n > 4 {
                owned[kept..].sort_by_key(|o| o.stripe);
            }
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let u = unsafe { &mut *shm_ptr };
            let mut n = kept;
            while n < owned.len() {
                let st_idx = owned[n].stripe as usize;
                let lock_ptr = u.stripe[st_idx].lock.as_mut_ptr().cast();
                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                unsafe { sift_r3_uniq_lwlock_acq(lock_ptr, true) };
                while n < owned.len() && owned[n].stripe as usize == st_idx {
                    let sl = owned[n].slot;
                    if u.slot[sl as usize].state == SIFT_UNIQ_ACTIVE
                        && u.slot[sl as usize].xid == owned[n].xid
                    {
                        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                        unsafe { entry_free(u, sl) };
                    }
                    n += 1;
                }
                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                unsafe { sift_r3_uniq_lwlock_rel(lock_ptr) };
            }
        }
        owned.truncate(kept);
    });
}

fn take_free(u: &mut UniqShm, st_idx: usize) -> u32 {
    let s = &mut u.stripe[st_idx];
    if s.free_head != 0 {
        let i = s.free_head;
        s.free_head = u.slot[i as usize - 1].next_slot;
        return i;
    }
    if (s.used as usize) < SLOTS_PER_STRIPE {
        let i = (st_idx * SLOTS_PER_STRIPE) as u32 + s.used + 1;
        s.used += 1;
        i
    } else {
        0
    }
}

fn take_spare(u: &mut UniqShm) -> u32 {
    let lock_ptr = u.spare.lock.as_mut_ptr().cast();
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    unsafe { sift_r3_uniq_lwlock_acq(lock_ptr, true) };
    let i = if u.spare.free_head != 0 {
        let v = u.spare.free_head;
        u.spare.free_head = u.slot[v as usize - 1].next_slot;
        v
    } else if (u.spare.used as usize) < SIFT_UNIQ_SHM_SPARE {
        let v = (SIFT_UNIQ_SHM_SLOTS as u32) + u.spare.used + 1;
        u.spare.used += 1;
        v
    } else {
        0
    };
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    unsafe { sift_r3_uniq_lwlock_rel(lock_ptr) };
    i
}

fn sweep_ended(u: &mut UniqShm, st_idx: usize) {
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let at = unsafe { sift_r3_uniq_completions() };
    let lock_ptr = u.stripe[st_idx].lock.as_mut_ptr().cast();
    let bbase = st_idx * BUCKETS_PER_STRIPE;
    let mut xids: Vec<u32> = Vec::new();
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    unsafe { sift_r3_uniq_lwlock_acq(lock_ptr, false) };
    for b in 0..BUCKETS_PER_STRIPE {
        let mut link = u.bucket[bbase + b];
        while link != 0 {
            let e = &u.slot[link as usize - 1];
            if e.state == SIFT_UNIQ_ACTIVE {
                xids.push(e.xid);
            }
            link = e.next_slot;
        }
    }
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    unsafe { sift_r3_uniq_lwlock_rel(lock_ptr) };
    xids.sort_unstable();
    xids.dedup();
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    xids.retain(|&x| !unsafe { sift_r3_uniq_xid_runs(x) });

    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    unsafe { sift_r3_uniq_lwlock_acq(lock_ptr, true) };
    u.stripe[st_idx].swept_at = at;
    if !xids.is_empty() {
        for b in 0..BUCKETS_PER_STRIPE {
            let mut link = u.bucket[bbase + b];
            while link != 0 {
                let next = u.slot[link as usize - 1].next_slot;
                let st = u.slot[link as usize - 1].state;
                let x = u.slot[link as usize - 1].xid;
                if st == SIFT_UNIQ_ACTIVE && xids.binary_search(&x).is_ok() {
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    unsafe { entry_free(u, link - 1) };
                }
                link = next;
            }
        }
    }
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    unsafe { sift_r3_uniq_lwlock_rel(lock_ptr) };
}

fn reserve_slot(u: &mut UniqShm, st_idx: usize) -> u32 {
    let lock_ptr = u.stripe[st_idx].lock.as_mut_ptr().cast();
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    unsafe { sift_r3_uniq_lwlock_acq(lock_ptr, true) };
    let i = take_free(u, st_idx);
    if i != 0 {
        return i;
    }
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let comp = unsafe { sift_r3_uniq_completions() };
    let swept = u.stripe[st_idx].swept_at;
    if comp.wrapping_sub(swept) < SWEEP_EVERY {
        let sp = take_spare(u);
        if sp != 0 {
            return sp;
        }
    }
    if comp == swept {
        return 0;
    }
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    unsafe { sift_r3_uniq_lwlock_rel(lock_ptr) };
    sweep_ended(u, st_idx);
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    unsafe { sift_r3_uniq_lwlock_acq(lock_ptr, true) };
    let i = take_free(u, st_idx);
    if i != 0 { i } else { take_spare(u) }
}

// ---- Direct C exports ----

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_uniq_key_begin(
    k: *mut CUniqKey,
    locator: *const CRelFileLocator,
    hash: u32,
    ncols: c_int,
) {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        *k = CUniqKey {
            locator: *locator,
            hash,
            fp64: SIFT_FIB64,
            len: 0,
            bytes: [0; SIFT_UNIQ_INLINE_MAX],
            _pad0: 0,
            ncols,
            added: 0,
            _pad1: 0,
        };
    }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_uniq_key_add(
    k_ptr: *mut CUniqKey,
    value: usize,
    isnull: bool,
    typlen: i16,
    typbyval: bool,
    hash64: u64,
) {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let k = unsafe { &mut *k_ptr };
    k.fp64 = sift_fmix64(
        k.fp64
            ^ hash64
                .wrapping_add(SIFT_FIB64)
                .wrapping_add(k.fp64 << 6)
                .wrapping_add(k.fp64 >> 2),
    );
    k.added += 1;
    if k.len == SIFT_UNIQ_LEN_EXTERNAL || isnull || typlen == 0 || (typlen < 0 && k.ncols > 1) {
        k.len = SIFT_UNIQ_LEN_EXTERNAL;
        return;
    }
    let mut p: *const u8 = ptr::null();
    let mut len: c_int = typlen as c_int;
    if typlen < 0 {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        if !unsafe { sift_r3_uniq_varlena_inline(value, &mut p, &mut len) } {
            k.len = SIFT_UNIQ_LEN_EXTERNAL;
            return;
        }
    } else if !typbyval {
        p = value as *const u8;
    }
    if (k.len as usize) + (len as usize) > SIFT_UNIQ_INLINE_MAX {
        k.len = SIFT_UNIQ_LEN_EXTERNAL;
        return;
    }
    if !p.is_null() {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            ptr::copy_nonoverlapping(p, k.bytes.as_mut_ptr().add(k.len as usize), len as usize);
        }
    } else {
        let v = value as u64;
        for b in 0..len as usize {
            k.bytes[k.len as usize + b] = (v >> (8 * b)) as u8;
        }
    }
    k.len += len as u16;
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_uniq_shm_release(locator: *const CRelFileLocator) {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let loc = unsafe { *locator };
    owned_release_where(0, |o| o.locator == loc);
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_uniq_shm_on_exit() {
    owned_release_where(0, |_| true);
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_uniq_shm_on_xact_end() {
    owned_release_where(0, |_| true);
    OWNED.with(|c| c.borrow_mut().clear());
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_uniq_shm_on_subxact(
    is_abort: bool,
    my_subid: u32,
    parent_subid: u32,
) {
    if is_abort {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_r3_uniq_gate_abort() };
        let first = OWNED.with(|c| {
            let o = c.borrow();
            let mut n = o.len();
            while n > 0 && o[n - 1].subid == my_subid {
                n -= 1;
            }
            n
        });
        owned_release_where(first, |_| true);
    } else {
        OWNED.with(|c| {
            let mut o = c.borrow_mut();
            let mut n = o.len();
            while n > 0 && o[n - 1].subid == my_subid {
                n -= 1;
            }
            for e in &mut o[n..] {
                e.subid = parent_subid;
            }
        });
    }
}

pub(crate) fn uniq_shm_probe_impl(k: &CUniqKey, hits_out: &mut CUniqHits) -> Result<(), SiftError> {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let u = unsafe { &mut *registry()? };
    let st_idx = (k.hash as usize) & (SIFT_UNIQ_SHM_STRIPES - 1);
    let lock_ptr = u.stripe[st_idx].lock.as_mut_ptr().cast();
    let bidx = bucket_of(k.hash);
    let mut cand: Vec<(u32, u32)> = Vec::with_capacity((2 * SIFT_UNIQ_HITS) as usize);
    let mut seen: Vec<CUniqHit> = Vec::with_capacity((2 * SIFT_UNIQ_HITS) as usize);

    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    unsafe { sift_r3_uniq_lwlock_acq(lock_ptr, false) };
    let mut link = u.bucket[bidx];
    while link != 0 {
        let e = &u.slot[link as usize - 1];
        if entry_is(e, k) {
            cand.push((link - 1, e.xid));
            seen.push(CUniqHit {
                xid: e.xid,
                tid: CItemPointerData::from_u64(e.heap_tid),
                external: e.inline_len == SIFT_UNIQ_LEN_EXTERNAL,
                _pad: 0,
            });
        }
        link = e.next_slot;
    }
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    unsafe { sift_r3_uniq_lwlock_rel(lock_ptr) };

    let n = cand.len();
    let hit_buf =
        scope_alloc(n.max(1) * core::mem::size_of::<CUniqHit>(), false)?.cast::<CUniqHit>();
    let mut ended = vec![false; n];
    let mut any_ended = false;
    let mut nhits = 0usize;
    for c in 0..n {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        if !unsafe { sift_r3_uniq_xid_runs(cand[c].1) } {
            ended[c] = true;
            any_ended = true;
        } else {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { *hit_buf.add(nhits) = seen[c] };
            nhits += 1;
        }
    }
    if any_ended {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_r3_uniq_lwlock_acq(lock_ptr, true) };
        for c in 0..n {
            if ended[c] {
                let sl = cand[c].0;
                let e = &u.slot[sl as usize];
                if e.state == SIFT_UNIQ_ACTIVE && e.xid == cand[c].1 && entry_is(e, k) {
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    unsafe { entry_free(u, sl) };
                }
            }
        }
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_r3_uniq_lwlock_rel(lock_ptr) };
    }
    hits_out.n = nhits as c_int;
    hits_out.hit = hit_buf;
    Ok(())
}

pub(crate) fn uniq_shm_reserve_impl(
    k: &CUniqKey,
    xid: u32,
    tid: CItemPointerData,
) -> Result<bool, SiftError> {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let u = unsafe { &mut *registry()? };
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let rc = unsafe { sift_r3_uniq_register_shm_cbs_try(&mut eb) };
    if rc != SiftStatus::Ok {
        return Err(err_from_buf(rc, &eb));
    }
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    if unsafe { sift_r3_uniq_test_dsm_fail_owned() } {
        return Err(SiftError::Oom {
            msg: "could not list the unique key entries of the transaction (test)".to_owned(),
            hint: String::new(),
        });
    }
    OWNED.with(|c| c.borrow_mut().reserve(1));

    let st_idx = (k.hash as usize) & (SIFT_UNIQ_SHM_STRIPES - 1);
    let bidx = bucket_of(k.hash);
    let i1 = reserve_slot(u, st_idx);
    let lock_ptr = u.stripe[st_idx].lock.as_mut_ptr().cast();
    if i1 == 0 {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_r3_uniq_lwlock_rel(lock_ptr) };
        return Ok(false);
    }
    let i = i1 - 1;
    let head = u.bucket[bidx];
    u.slot[i as usize] = CShmUniqEntry {
        locator: k.locator,
        key_hash: k.hash,
        key_fp64: k.fp64,
        xid,
        prev_slot: 0,
        heap_tid: tid.to_u64(),
        inline_key: k.bytes,
        inline_len: k.len,
        state: SIFT_UNIQ_ACTIVE,
        next_slot: head,
    };
    if head != 0 {
        u.slot[head as usize - 1].prev_slot = i + 1;
    }
    u.bucket[bidx] = i + 1;
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let subid = unsafe { sift_r3_uniq_cur_subxid() };
    OWNED.with(|c| {
        c.borrow_mut().push(Owned {
            slot: i,
            stripe: st_idx as u32,
            xid,
            subid,
            locator: k.locator,
        });
    });
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    unsafe { sift_r3_uniq_lwlock_rel(lock_ptr) };
    Ok(true)
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_uniq_shm_probe(
    k: *const CUniqKey,
    hits: *mut CUniqHits,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        uniq_shm_probe_impl(unsafe { &*k }, unsafe { &mut *hits })
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_uniq_shm_reserve(
    k: *const CUniqKey,
    xid: u32,
    tid: *const CItemPointerData,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let ok = uniq_shm_reserve_impl(unsafe { &*k }, xid, unsafe { *tid })?;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out = ok };
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_uniq_shm_test_active(
    out: *mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let u = unsafe { &*registry()? };
        let mut n = 0i64;
        for e in &u.slot {
            if e.state == SIFT_UNIQ_ACTIVE {
                n += 1;
            }
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out = n };
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_uniq_shm_test_sweep(
    stripe: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let u = unsafe { &mut *registry()? };
        sweep_ended(u, stripe as usize);
        Ok(())
    })
}
