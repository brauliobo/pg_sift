//! Live C-ABI cutover for `src/core/shm/lease.c` metadata/page leases (deleted).

pub(crate) use crate::crt::host::shm::sift_shm_host_lease_claim_lock;
pub(crate) use crate::crt::host::shm::sift_shm_host_lease_ensure_fill_exit;
pub(crate) use crate::crt::host::shm::sift_shm_host_lease_nslots;
pub(crate) use crate::crt::host::shm::sift_shm_host_lease_registry;
pub(crate) use crate::crt::host::shm::sift_shm_host_lease_retire_pause;
pub(crate) use crate::crt::host::shm::sift_shm_host_lease_retired_ptr;
pub(crate) use crate::crt::host::shm::sift_shm_host_lease_slot_at;
pub(crate) use crate::crt::host::shm::sift_shm_host_lease_slot_view;
pub(crate) use crate::crt::host::shm::sift_shm_host_loc_hash;
pub(crate) use crate::crt::host::shm::sift_shm_host_lwlock_try;
pub(crate) use crate::crt::host::shm::sift_shm_host_now;
pub(crate) use crate::crt::host::shm::sift_shm_host_xact_track_file;
use core::cell::Cell;
use core::ffi::c_void;
use core::ptr;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering, fence};

use sift_shm::RelFileLocator;

use crate::pg::externs::{
    sift_shm_host_backoff_no_cfi, sift_shm_host_lwlock_acq, sift_shm_host_lwlock_rel,
};
use crate::shm::retired::SIFT_LEASE_PAGES;
use crate::shm::retired::sift_retired_pool_forget;
use crate::shm::retired::sift_retired_pool_forget_db;
use crate::shm::retired::sift_retired_pool_put;
use crate::shm::retired::sift_retired_pool_take;

use crate::abi::consts::{SIFT_LEASE_CLAIM_SHARDS, SIFT_LEASE_SLOTS};
const SIFT_LEASE_SCALE_CAP: u32 = 32768;
const SIFT_LEASE_PROBES: u32 = 32;

const LEASE_EVICTING: u32 = u32::MAX;
const SIFT_LEASE_GEN: u32 = 0;

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CLeaseSlotView {
    pub raw: *mut c_void,
    pub seq: *mut AtomicU64,
    pub locator: *mut RelFileLocator,
    pub live: *mut AtomicU32,
    pub lock: *mut c_void,
    pub gen_cur: *mut AtomicU64,
    pub gen_end: *mut AtomicU64,
    pub vb_cur: *mut AtomicU64,
    pub vb_end: *mut AtomicU64,
    pub pool_word: *mut AtomicU64,
    pub pool_filling: *mut AtomicU32,
    pub pool_page: *mut AtomicU32,
    pub tick: *mut AtomicU64,
}

thread_local! {
    static FILLING_SLOT: Cell<*mut c_void> = const { Cell::new(ptr::null_mut()) };
    static FILLING_SEQ: Cell<u64> = const { Cell::new(0) };
    static TICK_USES: Cell<u32> = const { Cell::new(0) };
}

#[inline]
const fn pool_mask(w: u64) -> u32 {
    w as u32
}

#[inline]
const fn pool_claim(w: u64) -> u32 {
    (w >> 48) as u32
}

#[inline]
const fn pool_fills(w: u64) -> u16 {
    (w >> 32) as u16
}

#[inline]
const fn pool_fills_next(w: u64) -> u16 {
    let f = pool_fills(w);
    if f == u16::MAX { 1 } else { f + 1 }
}

#[inline]
const fn pool_word(claim: u32, count: u16, mask: u32) -> u64 {
    (((claim as u16) as u64) << 48) | ((count as u64) << 32) | (mask as u64)
}

#[inline]
const fn seq_claim(seq: u64) -> u16 {
    (seq >> 1) as u16
}

#[inline]
fn loc_eq(a: RelFileLocator, b: RelFileLocator) -> bool {
    a.spc_oid == b.spc_oid && a.db_oid == b.db_oid && a.rel_number == b.rel_number
}

#[inline]
unsafe fn load_loc_relaxed(p: *const RelFileLocator) -> RelFileLocator {
    // SAFETY: `RelFileLocator` consists of three `u32`s aligned to 4 bytes.
    unsafe {
        let a = p.cast::<AtomicU32>();
        RelFileLocator {
            spc_oid: (*a).load(Ordering::Relaxed),
            db_oid: (*a.add(1)).load(Ordering::Relaxed),
            rel_number: (*a.add(2)).load(Ordering::Relaxed),
        }
    }
}

#[inline]
unsafe fn store_loc_relaxed(p: *mut RelFileLocator, loc: RelFileLocator) {
    // SAFETY: `RelFileLocator` consists of three `u32`s aligned to 4 bytes.
    unsafe {
        let a = p.cast::<AtomicU32>();
        (*a).store(loc.spc_oid, Ordering::Relaxed);
        (*a.add(1)).store(loc.db_oid, Ordering::Relaxed);
        (*a.add(2)).store(loc.rel_number, Ordering::Relaxed);
    }
}

#[inline]
unsafe fn slot_view(slot_raw: *mut c_void) -> CLeaseSlotView {
    let mut sv = core::mem::MaybeUninit::<CLeaseSlotView>::zeroed();
    // SAFETY: `sift_shm_host_lease_slot_view` fills all pointer fields.
    unsafe {
        sift_shm_host_lease_slot_view(slot_raw, sv.as_mut_ptr());
        sv.assume_init()
    }
}

#[inline]
unsafe fn lease_slot_at_probe(t: *mut c_void, loc: *const RelFileLocator, p: u32) -> *mut c_void {
    // SAFETY: `t` is valid and `nslots` is a power of two >= `SIFT_LEASE_SLOTS`.
    unsafe {
        let h = sift_shm_host_loc_hash(loc);
        let sh = h & ((SIFT_LEASE_CLAIM_SHARDS as u32) - 1);
        let nslots = sift_shm_host_lease_nslots(t);
        let per_shard = nslots / (SIFT_LEASE_CLAIM_SHARDS as u32);
        let off = ((h >> 6).wrapping_add(p)) & (per_shard - 1);
        sift_shm_host_lease_slot_at(t, sh * per_shard + off)
    }
}

#[inline]
unsafe fn claim_shard(loc: *const RelFileLocator) -> u32 {
    // SAFETY: `loc` is valid.
    unsafe { sift_shm_host_loc_hash(loc) & ((SIFT_LEASE_CLAIM_SHARDS as u32) - 1) }
}

unsafe fn slot_find(t: *mut c_void, loc: *const RelFileLocator, seq: &mut u64) -> *mut c_void {
    // SAFETY: lock-free seqlock probe over `SIFT_LEASE_PROBES` slots.
    unsafe {
        let target = *loc;
        for p in 0..SIFT_LEASE_PROBES {
            let raw = lease_slot_at_probe(t, loc, p);
            let sv = slot_view(raw);
            let q = (*sv.seq).load(Ordering::Relaxed);
            if (q & 1) != 0 {
                continue;
            }
            fence(Ordering::Acquire);
            let mine = (*sv.live).load(Ordering::Relaxed) != 0
                && loc_eq(load_loc_relaxed(sv.locator), target);
            fence(Ordering::Acquire);
            if mine && (*sv.seq).load(Ordering::Relaxed) == q {
                *seq = q;
                return raw;
            }
        }
        ptr::null_mut()
    }
}

unsafe fn retire_pool(
    t: *mut c_void,
    sv: &CLeaseSlotView,
    discarded: *mut RelFileLocator,
    mut npages: Option<&mut i32>,
) -> bool {
    // SAFETY: caller holds `sv.lock` exclusively and `pool.filling == LEASE_EVICTING`.
    unsafe {
        let mut word = (*sv.pool_word).load(Ordering::Relaxed);
        let mut pages = [0u32; SIFT_LEASE_PAGES];
        let mut n = 0usize;
        if let Some(np) = npages.as_deref_mut() {
            *np = 0;
        }
        if pool_fills(word) == 0 {
            return false;
        }
        word = (*sv.pool_word).swap(
            pool_word(pool_claim(word), pool_fills(word), 0),
            Ordering::AcqRel,
        );
        let mut mask = pool_mask(word);
        while mask != 0 && n < SIFT_LEASE_PAGES {
            let bit = mask.trailing_zeros() as usize;
            pages[n] = (*sv.pool_page.add(bit)).load(Ordering::Relaxed);
            n += 1;
            mask &= mask - 1;
        }
        if let Some(np) = npages {
            *np = n as i32;
        }
        if n > 0 {
            sift_shm_host_lease_retire_pause();
        }
        sift_retired_pool_put(
            sift_shm_host_lease_retired_ptr(t),
            sv.locator,
            pages.as_ptr(),
            n as i32,
            discarded,
        )
    }
}

fn slot_reset(sv: &CLeaseSlotView, loc: RelFileLocator, odd_seq: u64, now: i64) {
    // SAFETY: caller holds `sv.lock` exclusively while `seq` is odd.
    unsafe {
        store_loc_relaxed(sv.locator, loc);
        (*sv.live).store(1, Ordering::Relaxed);
        (*sv.tick).store(now as u64, Ordering::Relaxed);
        (*sv.gen_cur).store(0, Ordering::Relaxed);
        (*sv.gen_end).store(0, Ordering::Relaxed);
        (*sv.vb_cur).store(0, Ordering::Relaxed);
        (*sv.vb_end).store(0, Ordering::Relaxed);
        (*sv.pool_filling).store(0, Ordering::Relaxed);
        (*sv.pool_word).store(
            pool_word(u32::from(seq_claim(odd_seq.wrapping_add(1))), 0, 0),
            Ordering::Relaxed,
        );
    }
}

unsafe fn slot_take(
    t: *mut c_void,
    loc: *const RelFileLocator,
    now: i64,
    seq: &mut u64,
    discarded: &mut RelFileLocator,
    has_discarded: &mut bool,
) -> *mut c_void {
    // SAFETY: caller holds claim shard lock exclusively.
    unsafe {
        let mut best: *mut c_void = ptr::null_mut();
        let mut oldest = u64::MAX;
        for p in 0..SIFT_LEASE_PROBES {
            let raw = lease_slot_at_probe(t, loc, p);
            let sv = slot_view(raw);
            let is_live = (*sv.live).load(Ordering::Relaxed) != 0;
            let tick = if is_live {
                (*sv.tick).load(Ordering::Relaxed)
            } else {
                0
            };
            if tick >= oldest || !sift_shm_host_lwlock_try(sv.lock) {
                continue;
            }
            if (*sv.pool_filling)
                .compare_exchange(0, LEASE_EVICTING, Ordering::AcqRel, Ordering::Relaxed)
                .is_err()
            {
                sift_shm_host_lwlock_rel(sv.lock);
                continue;
            }
            if !best.is_null() {
                let bsv = slot_view(best);
                (*bsv.pool_filling).store(0, Ordering::Relaxed);
                sift_shm_host_lwlock_rel(bsv.lock);
            }
            best = raw;
            oldest = tick;
            if !is_live {
                break;
            }
        }
        if !best.is_null() {
            let bsv = slot_view(best);
            let q = (*bsv.seq).load(Ordering::Relaxed);
            *has_discarded = retire_pool(t, &bsv, discarded, None);
            (*bsv.seq).store(q.wrapping_add(1), Ordering::SeqCst);
            slot_reset(&bsv, *loc, q.wrapping_add(1), now);
            fence(Ordering::Release);
            (*bsv.seq).store(q.wrapping_add(2), Ordering::Relaxed);
            *seq = q.wrapping_add(2);
            sift_shm_host_lwlock_rel(bsv.lock);
        }
        best
    }
}

unsafe fn slot_claim(t: *mut c_void, loc: *const RelFileLocator, seq: &mut u64) -> *mut c_void {
    // SAFETY: acquires claim shard lock for `loc`.
    unsafe {
        let now = sift_shm_host_now();
        let cl = sift_shm_host_lease_claim_lock(t, claim_shard(loc));
        let mut discarded = RelFileLocator::default();
        let mut has_discarded = false;
        sift_shm_host_lwlock_acq(cl, true);
        let mut s = slot_find(t, loc, seq);
        if s.is_null() {
            s = slot_take(t, loc, now, seq, &mut discarded, &mut has_discarded);
        }
        sift_shm_host_lwlock_rel(cl);
        if has_discarded {
            sift_fsm_note_orphans(&discarded);
        }
        if !s.is_null() {
            sift_shm_host_xact_track_file(loc);
        }
        s
    }
}

unsafe fn slot_get(t: *mut c_void, loc: *const RelFileLocator, seq: &mut u64) -> *mut c_void {
    // SAFETY: fast lock-free find, else claim under shard lock.
    unsafe {
        let s = slot_find(t, loc, seq);
        if !s.is_null() {
            s
        } else {
            slot_claim(t, loc, seq)
        }
    }
}

unsafe fn slot_forget(raw: *mut c_void, seq: u64) {
    // SAFETY: locks slot and bumps seqlock if unchanged.
    unsafe {
        let sv = slot_view(raw);
        sift_shm_host_lwlock_acq(sv.lock, true);
        if (*sv.seq).load(Ordering::Relaxed) == seq {
            (*sv.seq).store(seq.wrapping_add(1), Ordering::Relaxed);
            fence(Ordering::Release);
            let cur_loc = load_loc_relaxed(sv.locator);
            slot_reset(&sv, cur_loc, seq.wrapping_add(1), 0);
            (*sv.live).store(0, Ordering::Relaxed);
            fence(Ordering::Release);
            (*sv.seq).store(seq.wrapping_add(2), Ordering::Relaxed);
        }
        sift_shm_host_lwlock_rel(sv.lock);
    }
}

pub fn sift_lease_slot_count(max_backends: i32) -> u32 {
    if max_backends <= 256 {
        SIFT_LEASE_SLOTS as u32
    } else {
        let want = (max_backends as u32)
            .saturating_mul(16)
            .min(SIFT_LEASE_SCALE_CAP);
        want.next_power_of_two()
    }
}

/// # Safety
/// `loc` must point to a valid `RelFileLocator`.
pub(crate) unsafe fn sift_lease_invalidate(loc: *const RelFileLocator) {
    // SAFETY: forgets any slot for `loc` and clears retired pool.
    unsafe {
        let t = sift_shm_host_lease_registry();
        if t.is_null() {
            return;
        }
        let cl = sift_shm_host_lease_claim_lock(t, claim_shard(loc));
        let mut seq = 0u64;
        sift_shm_host_lwlock_acq(cl, true);
        let s = slot_find(t, loc, &mut seq);
        sift_shm_host_lwlock_rel(cl);
        if !s.is_null() {
            slot_forget(s, seq);
        }
        sift_retired_pool_forget(sift_shm_host_lease_retired_ptr(t), loc);
    }
}

pub(crate) fn sift_lease_invalidate_db(db: u32) {
    // SAFETY: scans all lease slots and retired pools for `db`.
    unsafe {
        let t = sift_shm_host_lease_registry();
        if t.is_null() {
            return;
        }
        let nslots = sift_shm_host_lease_nslots(t);
        for i in 0..nslots {
            let raw = sift_shm_host_lease_slot_at(t, i);
            let sv = slot_view(raw);
            let seq = (*sv.seq).load(Ordering::Relaxed);
            fence(Ordering::Acquire);
            let ours = (seq & 1) == 0
                && (*sv.live).load(Ordering::Relaxed) != 0
                && load_loc_relaxed(sv.locator).db_oid == db;
            fence(Ordering::Acquire);
            if ours && (*sv.seq).load(Ordering::Relaxed) == seq {
                slot_forget(raw, seq);
            }
        }
        sift_retired_pool_forget_db(sift_shm_host_lease_retired_ptr(t), db);
    }
}

fn chunk_take(
    cur: &AtomicU64,
    end: &AtomicU64,
    n: u64,
    min: u64,
    first: &mut u64,
    got: &mut u64,
) -> bool {
    let mut spins = 0u32;
    // SAFETY: lock-free CAS on monotonic chunk range `[cur, end)`.
    unsafe {
        loop {
            let e = end.load(Ordering::Relaxed);
            fence(Ordering::Acquire);
            let c = cur.load(Ordering::Relaxed);
            if c >= e || e - c < min {
                return false;
            }
            let k = n.min(e - c);
            if cur
                .compare_exchange(c, c + k, Ordering::AcqRel, Ordering::Relaxed)
                .is_ok()
            {
                *first = c;
                *got = k;
                return true;
            }
            sift_shm_host_backoff_no_cfi(&mut spins);
        }
    }
}

fn tick_sample(sv: &CLeaseSlotView) {
    let next = TICK_USES.with(|c| {
        let v = c.get().wrapping_add(1);
        c.set(v);
        v
    });
    if (next & 63) == 0 {
        // SAFETY: updates relaxed timestamp hint on slot.
        unsafe { (*sv.tick).store(sift_shm_host_now() as u64, Ordering::Relaxed) };
    }
}

/// Step outcomes for C `sift_lease_take` (so `grow()` runs strictly on C side with zero longjmp across Rust):
/// `0` = done (`*out_first`, `*out_got` set),
/// `1` = no slot (C calls `grow(arg, n, got)` directly),
/// `2` = retry (caller backs off and retries),
/// `3` = slot locked & needs grow (`*out_slot`, `*out_seq` set; C calls `grow` and `sift_rs_lease_grow_commit`, or releases slot lock on error!).
///
/// # Safety
/// All output pointers and `loc` must be valid.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_lease_take_step(
    kind: u32,
    loc: *const RelFileLocator,
    n: u64,
    min: u64,
    out_first: &mut u64,
    out_got: &mut u64,
    out_slot: &mut *mut c_void,
    out_seq: &mut u64,
) -> i32 {
    // SAFETY: tries fast CAS take, else locks slot and checks if grow is needed.
    unsafe {
        let t = sift_shm_host_lease_registry();
        if t.is_null() {
            return 1;
        }
        let mut seq = 0u64;
        let raw = slot_get(t, loc, &mut seq);
        if raw.is_null() {
            return 1;
        }
        let sv = slot_view(raw);
        let (cur, end) = if kind == SIFT_LEASE_GEN {
            (sv.gen_cur, sv.gen_end)
        } else {
            (sv.vb_cur, sv.vb_end)
        };
        let mut first = 0u64;
        let mut got = 0u64;
        if chunk_take(&*(cur), &*(end), n, min, &mut first, &mut got) {
            if (*sv.seq).load(Ordering::Relaxed) == seq {
                tick_sample(&sv);
                *out_first = first;
                *out_got = got;
                return 0;
            }
            return 2;
        }
        sift_shm_host_lwlock_acq(sv.lock, true);
        if (*sv.seq).load(Ordering::Relaxed) != seq {
            sift_shm_host_lwlock_rel(sv.lock);
            return 2;
        }
        let e = (*end).load(Ordering::Relaxed);
        let c = (*cur).load(Ordering::Relaxed).min(e);
        if e - c >= min {
            sift_shm_host_lwlock_rel(sv.lock);
            return 2;
        }
        *out_slot = raw;
        *out_seq = seq;
        3
    }
}

/// Commits a chunk returned by C `grow()` while `slot->lock` is held and releases `slot->lock`.
/// Returns `true` if `got < min` (tail handed directly to caller).
///
/// # Safety
/// `slot_raw` must be a valid locked slot returned by `sift_rs_lease_take_step`.
pub(crate) unsafe extern "C" fn sift_rs_lease_grow_commit(
    kind: u32,
    slot_raw: *mut c_void,
    min: u64,
    first: u64,
    got: u64,
) -> bool {
    // SAFETY: caller holds `sv.lock` exclusively.
    unsafe {
        let sv = slot_view(slot_raw);
        let (cur, end) = if kind == SIFT_LEASE_GEN {
            (sv.gen_cur, sv.gen_end)
        } else {
            (sv.vb_cur, sv.vb_end)
        };
        let now = sift_shm_host_now() as u64;
        if got < min {
            (*cur).store(first + got, Ordering::Relaxed);
            fence(Ordering::Release);
            (*end).store(first + got, Ordering::Relaxed);
            (*sv.tick).store(now, Ordering::Relaxed);
            sift_shm_host_lwlock_rel(sv.lock);
            return true;
        }
        (*cur).store(first, Ordering::Relaxed);
        fence(Ordering::Release);
        (*end).store(first + got, Ordering::Relaxed);
        (*sv.tick).store(now, Ordering::Relaxed);
        sift_shm_host_lwlock_rel(sv.lock);
        false
    }
}

unsafe fn lease_cursor(kind: u32, loc: *const RelFileLocator) -> u64 {
    // SAFETY: seqlock read of chunk cursor.
    unsafe {
        let t = sift_shm_host_lease_registry();
        if t.is_null() {
            return u64::MAX;
        }
        let mut seq = 0u64;
        let raw = slot_find(t, loc, &mut seq);
        if raw.is_null() {
            return u64::MAX;
        }
        let sv = slot_view(raw);
        let (cur_p, end_p) = if kind == SIFT_LEASE_GEN {
            (sv.gen_cur, sv.gen_end)
        } else {
            (sv.vb_cur, sv.vb_end)
        };
        let end = (*end_p).load(Ordering::Relaxed);
        fence(Ordering::Acquire);
        let cur = if end == 0 {
            u64::MAX
        } else {
            (*cur_p).load(Ordering::Relaxed)
        };
        fence(Ordering::Acquire);
        if (*sv.seq).load(Ordering::Relaxed) == seq {
            cur
        } else {
            u64::MAX
        }
    }
}

/// # Safety
/// `loc` must point to a valid `RelFileLocator`.
pub unsafe fn sift_lease_vblock_cursor(loc: *const RelFileLocator) -> u64 {
    // SAFETY: delegates to `lease_cursor`.
    unsafe { lease_cursor(1, loc) }
}

/// # Safety
/// `loc` must point to a valid `RelFileLocator`.
pub unsafe fn sift_lease_gen_cursor(loc: *const RelFileLocator) -> u64 {
    // SAFETY: delegates to `lease_cursor`.
    unsafe { lease_cursor(SIFT_LEASE_GEN, loc) }
}

/// # Safety
/// `loc` and `first` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_lease_take_try(
    kind: u32,
    loc: *const RelFileLocator,
    n: u64,
    first: *mut u64,
) -> bool {
    // SAFETY: lock-free chunk take verified against slot `seq`.
    unsafe {
        let Some((_, sv, seq)) = lookup_lease_slot(loc, false) else {
            return false;
        };
        let (cur, end) = if kind == SIFT_LEASE_GEN {
            (sv.gen_cur, sv.gen_end)
        } else {
            (sv.vb_cur, sv.vb_end)
        };
        let mut got = 0u64;
        let mut f = 0u64;
        if chunk_take(&*(cur), &*(end), n, n, &mut f, &mut got)
            && (*sv.seq).load(Ordering::Relaxed) == seq
        {
            *first = f;
            true
        } else {
            false
        }
    }
}

/// # Safety
/// `loc` must point to a valid `RelFileLocator`.
#[cfg(feature = "testing")]
pub unsafe fn sift_lease_vblock_forget(loc: *const RelFileLocator) {
    // SAFETY: sets `vb_cur = vb_end` for testing.
    unsafe {
        let t = sift_shm_host_lease_registry();
        if t.is_null() {
            return;
        }
        let mut seq = 0u64;
        let raw = slot_find(t, loc, &mut seq);
        if !raw.is_null() {
            let sv = slot_view(raw);
            (*sv.vb_cur).store((*sv.vb_end).load(Ordering::Relaxed), Ordering::Relaxed);
        }
    }
}

/// # Safety
/// `loc` must point to a valid `RelFileLocator`.
#[cfg(feature = "testing")]
pub unsafe fn sift_lease_test_evict(loc: *const RelFileLocator) -> i32 {
    // SAFETY: evicts slot under claim shard + slot lock and retires its pool.
    unsafe {
        let t = sift_shm_host_lease_registry();
        if t.is_null() {
            return -1;
        }
        let cl = sift_shm_host_lease_claim_lock(t, claim_shard(loc));
        let mut seq = 0u64;
        let mut discarded = RelFileLocator::default();
        let mut has_discarded = false;
        let mut evicted = -1i32;
        sift_shm_host_lwlock_acq(cl, true);
        let raw = slot_find(t, loc, &mut seq);
        if !raw.is_null() {
            let sv = slot_view(raw);
            sift_shm_host_lwlock_acq(sv.lock, true);
            if (*sv.seq).load(Ordering::Relaxed) == seq
                && (*sv.pool_filling)
                    .compare_exchange(0, LEASE_EVICTING, Ordering::AcqRel, Ordering::Relaxed)
                    .is_ok()
            {
                has_discarded = retire_pool(t, &sv, &mut discarded, Some(&mut evicted));
                (*sv.seq).store(seq.wrapping_add(1), Ordering::SeqCst);
                let cur_loc = load_loc_relaxed(sv.locator);
                slot_reset(&sv, cur_loc, seq.wrapping_add(1), 0);
                (*sv.live).store(0, Ordering::Relaxed);
                fence(Ordering::Release);
                (*sv.seq).store(seq.wrapping_add(2), Ordering::Relaxed);
            }
            sift_shm_host_lwlock_rel(sv.lock);
        }
        sift_shm_host_lwlock_rel(cl);
        if has_discarded {
            sift_fsm_note_orphans(&discarded);
        }
        evicted
    }
}

/// # Safety
/// `loc` and `blks` (with room for `n` `u32`s) must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_lease_page_take(
    loc: *const RelFileLocator,
    blks: *mut u32,
    n: i32,
) -> bool {
    // SAFETY: lock-free CAS taking `n` pages from the slot's page pool bitmask.
    unsafe {
        let Some((_, sv, seq)) = lookup_lease_slot(loc, false) else {
            return false;
        };
        let mut w = (*sv.pool_word).load(Ordering::Relaxed);
        let mut spins = 0u32;
        loop {
            let mask = pool_mask(w);
            let mut left = mask;
            if (mask.count_ones() as i32) < n || pool_claim(w) != u32::from(seq_claim(seq)) {
                return false;
            }
            fence(Ordering::Acquire);
            for k in 0..(n.max(0) as usize) {
                let bit = left.trailing_zeros() as usize;
                *blks.add(k) = (*sv.pool_page.add(bit)).load(Ordering::Relaxed);
                left &= left - 1;
            }
            let next_w = (w & !0xFFFF_FFFFu64) | u64::from(left);
            match (*sv.pool_word).compare_exchange_weak(
                w,
                next_w,
                Ordering::AcqRel,
                Ordering::Relaxed,
            ) {
                Ok(_) => {
                    tick_sample(&sv);
                    return true;
                }
                Err(cur) => w = cur,
            }
            sift_shm_host_backoff_no_cfi(&mut spins);
        }
    }
}

pub(crate) extern "C" fn sift_rs_lease_fill_exit() {
    let raw = FILLING_SLOT.with(|c| c.replace(ptr::null_mut()));
    if raw.is_null() {
        return;
    }
    let fseq = FILLING_SEQ.with(Cell::get);
    let flag = (u32::from(seq_claim(fseq)) << 1) | 1;
    // SAFETY: clears our filling claim on backend exit.
    unsafe {
        let sv = slot_view(raw);
        let _ = (*sv.pool_filling).compare_exchange(flag, 0, Ordering::AcqRel, Ordering::Relaxed);
    }
}

unsafe fn lookup_lease_slot(
    loc: *const RelFileLocator,
    create: bool,
) -> Option<(*mut c_void, CLeaseSlotView, u64)> {
    // SAFETY: accesses shared-memory lease registry.
    unsafe {
        let t = sift_shm_host_lease_registry();
        if t.is_null() {
            return None;
        }
        let mut seq = 0u64;
        let raw = if create {
            slot_get(t, loc, &mut seq)
        } else {
            slot_find(t, loc, &mut seq)
        };
        if raw.is_null() {
            None
        } else {
            Some((raw, slot_view(raw), seq))
        }
    }
}

/// # Safety
/// `loc` and `lost` must be valid.
pub unsafe fn sift_lease_page_room(loc: *const RelFileLocator, lost: *mut bool) -> bool {
    // SAFETY: claims pool filling ownership via CAS on `pool.filling`.
    unsafe {
        let Some((raw, sv, seq)) = lookup_lease_slot(loc, true) else {
            return false;
        };
        let flag = (u32::from(seq_claim(seq)) << 1) | 1;
        if pool_mask((*sv.pool_word).load(Ordering::Relaxed)) != 0
            || (*sv.pool_filling)
                .compare_exchange(0, flag, Ordering::AcqRel, Ordering::Relaxed)
                .is_err()
        {
            return false;
        }
        let w = (*sv.pool_word).load(Ordering::Relaxed);
        if pool_mask(w) != 0 || (*sv.seq).load(Ordering::Relaxed) != seq {
            let _ =
                (*sv.pool_filling).compare_exchange(flag, 0, Ordering::AcqRel, Ordering::Relaxed);
            return false;
        }
        *lost = pool_fills(w) == 0;
        FILLING_SLOT.with(|c| c.set(raw));
        FILLING_SEQ.with(|c| c.set(seq));
        sift_shm_host_lease_ensure_fill_exit();
        true
    }
}

pub fn sift_lease_page_recovered() {
    let raw = FILLING_SLOT.with(Cell::get);
    if raw.is_null() {
        return;
    }
    // SAFETY: marks recovered empty pool as filled (count = 1).
    unsafe {
        let sv = slot_view(raw);
        let word = (*sv.pool_word).load(Ordering::Relaxed);
        (*sv.pool_word).store(pool_word(pool_claim(word), 1, 0), Ordering::Relaxed);
    }
}

/// # Safety
/// `blks` must hold at least `n` `u32`s when `n > 0`.
pub unsafe fn sift_lease_page_fill(blks: *const u32, n: i32) -> i32 {
    let raw = FILLING_SLOT.with(|c| c.replace(ptr::null_mut()));
    if raw.is_null() {
        return 0;
    }
    let fseq = FILLING_SEQ.with(Cell::get);
    let flag = (u32::from(seq_claim(fseq)) << 1) | 1;
    let mut kept = 0i32;
    // SAFETY: locks slot, inserts free pages into bitmask, clears `pool.filling`.
    unsafe {
        let sv = slot_view(raw);
        sift_shm_host_lwlock_acq(sv.lock, true);
        if n > 0 && (*sv.seq).load(Ordering::Relaxed) == fseq {
            let mut w = (*sv.pool_word).load(Ordering::Relaxed);
            let mut fresh = 0u32;
            let mut free = !pool_mask(w);
            while kept < n && free != 0 {
                let i = free.trailing_zeros() as usize;
                (*sv.pool_page.add(i)).store(*blks.add(kept as usize), Ordering::Relaxed);
                kept += 1;
                fresh |= 1u32 << i;
                free &= free - 1;
            }
            if fresh != 0 {
                let mut spins = 0u32;
                loop {
                    let next_w = pool_word(pool_claim(w), pool_fills_next(w), pool_mask(w) | fresh);
                    match (*sv.pool_word).compare_exchange_weak(
                        w,
                        next_w,
                        Ordering::AcqRel,
                        Ordering::Relaxed,
                    ) {
                        Ok(_) => break,
                        Err(cur) => w = cur,
                    }
                    sift_shm_host_backoff_no_cfi(&mut spins);
                }
            }
            (*sv.tick).store(sift_shm_host_now() as u64, Ordering::Relaxed);
        }
        let _ = (*sv.pool_filling).compare_exchange(flag, 0, Ordering::AcqRel, Ordering::Relaxed);
        sift_shm_host_lwlock_rel(sv.lock);
    }
    kept
}

/// # Safety
/// `loc` and `blks` (with room for `SIFT_LEASE_PAGES` `u32`s) must be valid.
pub unsafe fn sift_lease_page_drain(loc: *const RelFileLocator, blks: *mut u32) -> i32 {
    // SAFETY: serializes with `slot_take`/`retire_pool` via claim shard lock.
    unsafe {
        let t = sift_shm_host_lease_registry();
        if t.is_null() {
            return 0;
        }
        let cl = sift_shm_host_lease_claim_lock(t, claim_shard(loc));
        let mut n = 0usize;
        sift_shm_host_lwlock_acq(cl, true);
        while n < SIFT_LEASE_PAGES && sift_lease_page_take(loc, blks.add(n), 1) {
            n += 1;
        }
        sift_shm_host_lwlock_rel(cl);
        n as i32
    }
}

/// # Safety
/// `loc` and `pages` (with room for `SIFT_LEASE_PAGES` `u32`s) must be valid.
pub unsafe fn sift_lease_retired_drain(loc: *const RelFileLocator, pages: *mut u32) -> i32 {
    // SAFETY: delegates to `sift_retired_pool_take`.
    unsafe {
        let t = sift_shm_host_lease_registry();
        if t.is_null() {
            -1
        } else {
            sift_retired_pool_take(sift_shm_host_lease_retired_ptr(t), loc, pages)
        }
    }
}

#[cfg(feature = "host-pg")]
#[inline]
unsafe fn sift_fsm_note_orphans(loc: *const RelFileLocator) {
    // SAFETY: `RelFileLocator` and `CRelFileLocator` have identical 12-byte C layout.
    unsafe {
        sift_pg_f2_storage::manifest::legacy_fsm::fsm_rt_sweep::sift_fsm_note_orphans(
            loc.cast::<crate::crt::CRelFileLocator>(),
        );
    }
}

#[cfg(not(feature = "host-pg"))]
#[inline]
unsafe fn sift_fsm_note_orphans(_loc: *const RelFileLocator) {}
