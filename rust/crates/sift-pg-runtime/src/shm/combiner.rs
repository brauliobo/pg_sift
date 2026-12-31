pub(crate) use crate::crt::host::shm::{
    sift_shm_host_comb_apply_try, sift_shm_host_comb_backoff, sift_shm_host_comb_wait, sift_shm_host_comb_wait_done,
    sift_shm_host_hold_interrupts, sift_shm_host_interrupts_pending, sift_shm_host_my_procno,
    sift_shm_host_resume_interrupts, sift_shm_host_wake,
};
use crate::pg::externs::sift_shm_host_backoff_no_cfi;
use core::cell::RefCell;
use core::ffi::{c_int, c_void};
use core::mem::{offset_of, size_of};
use core::ptr;
use core::sync::atomic::{AtomicU32, Ordering, fence};
const SIFT_COMB_NONE: u32 = u32::MAX;
const SIFT_COMB_POOL_SLOTS: usize = 64;
use sift_pg_base::pg::shmem::{ShmGuard, ShmLock};
use sift_pg_f2_storage::host::SIFT_COMB_SHARDS;
const SIFT_COMB_MAX_SLOTS: usize = SIFT_COMB_POOL_SLOTS * SIFT_COMB_SHARDS;
const SIFT_COMB_BATCH_MAX: usize = 32;
use crate::abi::consts::{SIFT_COMB_HOT_EPOCHS, SIFT_COMB_HOT_STREAK};
const SIFT_COMB_WAITING: u32 = 1;
const SIFT_COMB_DONE: u32 = 2;
const SIFT_COMB_RETRY: u32 = 3;
const SIFT_COMB_LEAD: u32 = 4;
const SIFT_COMB_APPLYING: u32 = 5;
const SIFT_COMB_CANCELLED: u32 = 6;
use crate::abi::consts::SIFT_COMB_APPLIED;
const SIFT_COMB_MAX_RETRIES: i32 = 64;
pub const COMB_SUBMIT_OK: i32 = 0;
pub const COMB_SUBMIT_ERROR: i32 = 1;
pub const COMB_SUBMIT_CHECK_INTERRUPTS: i32 = 2;
#[repr(C)]
#[derive(Debug)]
pub struct CCombHdr {
    pub state: AtomicU32,
    pub next: AtomicU32,
    pub procno: i32,
    pub result: u32,
    pub out: u64,
}
const _: () = assert!(size_of::<CCombHdr>() == 24);
pub use sift_pg_f2_storage::host::CCombShard;
const _: () = assert!(size_of::<CCombShard>() == 128);
pub use sift_pg_f2_storage::host::CCombPool;
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CCombArena {
    pub pool: *mut CCombPool,
    pub slots: *mut u8,
    pub stride: usize,
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CCombOps {
    pub same_group: unsafe extern "C" fn(*const CCombHdr, *const CCombHdr) -> bool,
    pub apply: unsafe extern "C" fn(*mut c_void, *const *mut CCombHdr, u32),
    pub max_batch: u32,
    pub gather_spins: u32,
    pub apply_unlocked: bool,
}
/// `SiftCombQueue` of C. The value of the lock counts the leaders that apply a batch without holding it.
#[repr(C, align(128))]
#[derive(Debug)]
pub struct CombQueue {
    appliers: ShmLock<u32>,
    wait_head: AtomicU32,
    contend_streak: AtomicU32,
    hot_epoch: AtomicU32,
    #[cfg(feature = "testing")]
    gathering: AtomicU32,
}
const _: () = assert!(size_of::<CombQueue>() == 128 && offset_of!(CombQueue, wait_head) == 20);
/// What a leader applies a batch with: the operations of the queue and where their error goes.
#[derive(Copy, Clone)]
struct Applier<'a> {
    ops: &'a CCombOps,
    ctx: *mut c_void,
    saved_err: *mut *mut sift_abi::PgErrorData,
}
/// The lock of a queue. Its holder leads.
type Lead<'q> = ShmGuard<'q, u32>;
impl CombQueue {
    /// # Safety
    /// `at` must point to memory for a queue that no other process uses yet.
    pub unsafe fn init(at: *mut Self, tranche: c_int) {
        unsafe {
            sift_pg_base::zero::zero_slice(at, 1);
            ShmLock::init(&raw mut (*at).appliers, tranche, |_| ());
            (*at).wait_head.store(SIFT_COMB_NONE, Ordering::Relaxed);
        }
    }

    /// The lock if it is free and no leader applies a batch.
    fn try_lead(&self) -> Option<Lead<'_>> {
        self.appliers.try_lock().filter(|appliers| **appliers == 0)
    }

    /// Waits until no leader applies a batch. `None` when an interrupt is to be handled first.
    fn wait_to_lead(&self) -> Option<Lead<'_>> {
        let mut spins = 0;
        loop {
            let appliers = self.appliers.lock();
            if *appliers == 0 {
                return Some(appliers);
            }
            drop(appliers);
            if sift_shm_host_interrupts_pending() {
                return None;
            }
            unsafe { sift_shm_host_backoff_no_cfi(&mut spins) };
        }
    }

    /// A queue without contention cools down.
    fn cool(&self) {
        let epoch = self.hot_epoch.load(Ordering::Relaxed);
        let is_quiet = self.wait_head.load(Ordering::Relaxed) == SIFT_COMB_NONE;
        if is_quiet && self.contend_streak.load(Ordering::Relaxed) < SIFT_COMB_HOT_STREAK && epoch > 0 {
            self.hot_epoch.store(epoch - 1, Ordering::Relaxed);
        }
    }

    /// Lets a test fill the queue behind its leader.
    #[cfg(feature = "testing")]
    fn gather(&self, a: &CCombArena) {
        unsafe { sift_pg_base::pg::externs::sift_test_phase_wait(65) };
        let spec = crate::crt::vis_dsm::dsm_host_test_fail_spec();
        for flag in unsafe { sift_pg_base::cstr::cstr_bytes(spec) }.split(|byte| *byte == b',') {
            let want = match flag {
                b"l0_shard_gather" => 1,
                b"l0_shard_gather_2" => 2,
                _ => continue,
            };
            let mut spins = 0;
            self.gathering.store(1, Ordering::SeqCst);
            let start = crate::crt::host::shm::sift_shm_host_now();
            while crate::crt::host::shm::sift_shm_host_now() - start < 5_000_000 {
                let first = self.wait_head.load(Ordering::Acquire);
                if first != SIFT_COMB_NONE
                    && (want == 1 || unsafe { &*slot_at(a, first) }.next.load(Ordering::Relaxed) != SIFT_COMB_NONE)
                {
                    break;
                }
                unsafe { sift_shm_host_backoff_no_cfi(&mut spins) };
            }
            self.gathering.store(0, Ordering::Release);
        }
    }
}
struct CombLead {
    arena: CCombArena,
    own: u32,
    /// The queue whose batch is applied without its lock.
    applying: Option<&'static CombQueue>,
    handoff: i32,
    n: usize,
    idx: [u32; SIFT_COMB_MAX_SLOTS],
    fin: [u32; SIFT_COMB_MAX_SLOTS],
}
impl Default for CombLead {
    fn default() -> Self {
        Self {
            arena: CCombArena { pool: ptr::null_mut(), slots: ptr::null_mut(), stride: 0 },
            own: SIFT_COMB_NONE,
            applying: None,
            handoff: -1,
            n: 0,
            idx: [0; SIFT_COMB_MAX_SLOTS],
            fin: [0; SIFT_COMB_MAX_SLOTS],
        }
    }
}
sift_pg_base::pg_backend_local! {
    static LEAD_STATE: RefCell<CombLead> = RefCell::new(CombLead::default());
}
#[inline]
unsafe fn slot_at(a: &CCombArena, idx: u32) -> *mut CCombHdr {
    unsafe { a.slots.add((idx as usize) * a.stride).cast::<CCombHdr>() }
}
pub unsafe fn sift_comb_pool_init(pool: *mut CCombPool) {
    let p = unsafe { &*pool };
    for s in &p.shard {
        s.free_mask.store(u64::MAX, Ordering::Relaxed);
    }
}
fn pool_claim(p: &CCombPool) -> i32 {
    let home = (sift_shm_host_my_procno() as usize) % SIFT_COMB_SHARDS;
    for i in 0..SIFT_COMB_SHARDS {
        let shard = (home + i) % SIFT_COMB_SHARDS;
        let word = &p.shard[shard].free_mask;
        let mut mask = word.load(Ordering::Relaxed);
        while mask != 0 {
            let pos = mask.trailing_zeros() as usize;
            match word.compare_exchange_weak(mask, mask & !(1u64 << pos), Ordering::AcqRel, Ordering::Relaxed) {
                Ok(_) => return (shard * SIFT_COMB_POOL_SLOTS + pos) as i32,
                Err(cur) => mask = cur,
            }
        }
    }
    -1
}
fn pool_release(pool: *mut CCombPool, idx: u32) {
    let iu = idx as usize;
    unsafe {
        (&*pool).shard[iu / SIFT_COMB_POOL_SLOTS]
            .free_mask
            .fetch_or(1u64 << (iu % SIFT_COMB_POOL_SLOTS), Ordering::AcqRel);
    }
}
// Raw pointer (not `&mut`) + atomic `next` prevents LLVM from hoisting/sinking
// the `next` store past the `AcqRel` CAS that publishes `idx` to other backends.
fn push(q: &CombQueue, slot: *mut CCombHdr, idx: u32) -> u32 {
    unsafe {
        let wh = &q.wait_head;
        let s = &*slot;
        let mut head = wh.load(Ordering::Relaxed);
        loop {
            s.next.store(head, Ordering::Relaxed);
            match wh.compare_exchange_weak(head, idx, Ordering::AcqRel, Ordering::Relaxed) {
                Ok(_) => return head,
                Err(cur) => head = cur,
            }
        }
    }
}
fn detach(a: &CCombArena, q: &CombQueue, ld: &mut CombLead) {
    unsafe {
        let wh = &q.wait_head;
        if wh.load(Ordering::Relaxed) == SIFT_COMB_NONE {
            return;
        }
        let mut n = 0usize;
        let mut i = wh.swap(SIFT_COMB_NONE, Ordering::AcqRel);
        while i != SIFT_COMB_NONE {
            ld.idx[n] = i;
            ld.fin[n] = SIFT_COMB_RETRY;
            n += 1;
            i = (&*slot_at(a, i)).next.load(Ordering::Relaxed);
        }
        ld.n = n;
        ld.idx[..n].reverse();
    }
}
fn resolve(a: &CCombArena, ld: &mut CombLead, own_idx: u32) {
    unsafe {
        for i in 0..ld.n {
            let hdr = &*slot_at(a, ld.idx[i]);
            let procno = hdr.procno;
            let st = hdr.state.load(Ordering::Relaxed);
            let fin = ld.fin[i];
            let out = if fin == SIFT_COMB_DONE || st == SIFT_COMB_APPLIED {
                SIFT_COMB_DONE
            } else if fin == SIFT_COMB_WAITING || fin == SIFT_COMB_CANCELLED {
                SIFT_COMB_RETRY
            } else {
                fin
            };
            hdr.state.store(out, Ordering::SeqCst);
            if ld.idx[i] != own_idx {
                sift_shm_host_wake(procno);
            }
        }
        ld.n = 0;
        if ld.handoff >= 0 {
            sift_shm_host_wake(ld.handoff);
        }
        ld.handoff = -1;
    }
}
unsafe fn select_group(
    a: &CCombArena,
    ld: &CombLead,
    ops: &CCombOps,
    key: *mut CCombHdr,
    batch: &mut [*mut CCombHdr; SIFT_COMB_BATCH_MAX],
    sel: &mut [usize; SIFT_COMB_BATCH_MAX],
    mut nb: usize,
) -> usize {
    let max_b = (ops.max_batch as usize).min(SIFT_COMB_BATCH_MAX);
    unsafe {
        for i in 0..ld.n {
            if nb >= max_b {
                break;
            }
            let s = slot_at(a, ld.idx[i]);
            if ld.fin[i] == SIFT_COMB_RETRY
                && (s == key || (&*s).state.load(Ordering::Relaxed) != SIFT_COMB_CANCELLED)
                && (ops.same_group)(key, s)
            {
                sel[nb] = i;
                batch[nb] = s;
                nb += 1;
            }
        }
    }
    nb
}
fn requeue(a: &CCombArena, q: &CombQueue, appliers: u32, ld: &mut CombLead) {
    let (mut kept, mut bottom) = (0usize, true);
    unsafe {
        for i in 0..ld.n {
            let s = slot_at(a, ld.idx[i]);
            let s_ref = &*s;
            if ld.fin[i] != SIFT_COMB_RETRY {
                ld.idx[kept] = ld.idx[i];
                ld.fin[kept] = ld.fin[i];
                kept += 1;
                continue;
            }
            if s_ref.state.load(Ordering::Relaxed) == SIFT_COMB_CANCELLED {
                ld.idx[kept] = ld.idx[i];
                ld.fin[kept] = SIFT_COMB_CANCELLED;
                kept += 1;
                continue;
            }
            if push(q, s, ld.idx[i]) == SIFT_COMB_NONE && bottom && appliers == 0 {
                fence(Ordering::Release);
                s_ref.state.store(SIFT_COMB_LEAD, Ordering::Relaxed);
                ld.handoff = s_ref.procno;
            }
            bottom = false;
        }
        ld.n = kept;
    }
}
fn end_apply(a: &CCombArena, ld: &mut CombLead) {
    let Some(q) = ld.applying.take() else { return };
    let mut appliers = q.appliers.lock_to_finish();
    *appliers -= 1;
    if *appliers == 0 {
        detach(a, q, ld);
        requeue(a, q, 0, ld);
    }
    drop(appliers);
    resolve(a, ld, SIFT_COMB_NONE);
}
fn wait_slot(slot: *mut CCombHdr, interruptible: bool) {
    let mut waited = false;
    if !interruptible {
        sift_shm_host_hold_interrupts();
    }
    let s = unsafe { &*slot };
    loop {
        let st = s.state.load(Ordering::Relaxed);
        if st != SIFT_COMB_WAITING && st != SIFT_COMB_APPLYING && st != SIFT_COMB_CANCELLED && st != SIFT_COMB_APPLIED {
            break;
        }
        if interruptible && st == SIFT_COMB_WAITING && sift_shm_host_interrupts_pending() {
            let _ =
                s.state.compare_exchange(SIFT_COMB_WAITING, SIFT_COMB_CANCELLED, Ordering::AcqRel, Ordering::Relaxed);
        }
        sift_shm_host_comb_wait();
        waited = true;
    }
    fence(Ordering::Acquire);
    if !interruptible {
        sift_shm_host_resume_interrupts();
    }
    if waited {
        sift_shm_host_comb_wait_done();
    }
}
pub(crate) fn sift_rs_comb_lead_exit() {
    LEAD_STATE.with(|cell| {
        let mut ld = cell.borrow_mut();
        let (arena, own) = (ld.arena, ld.own);
        unsafe {
            if ld.n > 0 || ld.handoff >= 0 {
                resolve(&arena, &mut ld, own);
            }
            end_apply(&arena, &mut ld);
            if own != SIFT_COMB_NONE {
                wait_slot(slot_at(&arena, own), false);
                pool_release(arena.pool, own);
                ld.own = SIFT_COMB_NONE;
            }
        }
    });
}
unsafe fn run_leader(
    a: &CCombArena,
    q: &'static CombQueue,
    lead: Lead<'static>,
    applier: Applier<'_>,
    key: *mut CCombHdr,
    key_idx: u32,
) -> bool {
    let Applier { ops, ctx, saved_err } = applier;
    let key_local = key_idx == SIFT_COMB_NONE;
    unsafe {
        let mut lead = Some(lead);
        let mut ok = true;
        let mut batch = [ptr::null_mut::<CCombHdr>(); SIFT_COMB_BATCH_MAX];
        let mut sel = [0usize; SIFT_COMB_BATCH_MAX];
        batch[0] = key;
        LEAD_STATE.with(|cell| {
            let mut ld = cell.borrow_mut();
            ld.n = 0;
            ld.handoff = -1;
            ld.arena = *a;
            ld.own = key_idx;
        });
        #[cfg(feature = "testing")]
        q.gather(a);
        q.cool();
        let (mut nb, mut holds_key) = (0usize, false);
        LEAD_STATE.with(|cell| {
            let mut ld = cell.borrow_mut();
            detach(a, q, &mut ld);
            nb = select_group(a, &ld, ops, key, &mut batch, &mut sel, usize::from(key_local));
            holds_key = batch[..nb].contains(&key);
            if !holds_key {
                requeue(a, q, 0, &mut ld);
                return;
            }
            for b in usize::from(key_local)..nb {
                if batch[b] == key
                    || (&*batch[b])
                        .state
                        .compare_exchange(SIFT_COMB_WAITING, SIFT_COMB_APPLYING, Ordering::AcqRel, Ordering::Relaxed)
                        .is_ok()
                {
                    ld.fin[sel[b]] = SIFT_COMB_WAITING;
                } else {
                    ld.fin[sel[b]] = SIFT_COMB_CANCELLED;
                }
            }
            let mut applied = 0usize;
            for b in 0..nb {
                if applied >= SIFT_COMB_BATCH_MAX {
                    break;
                }
                if batch[b] == key || ld.fin[sel[b]] == SIFT_COMB_WAITING {
                    batch[applied] = batch[b];
                    applied += 1;
                }
            }
            nb = applied;
            let unlocked = if ops.apply_unlocked { lead.take() } else { None };
            requeue(a, q, u32::from(unlocked.is_some()), &mut ld);
            if let Some(mut appliers) = unlocked {
                *appliers += 1;
                ld.applying = Some(q);
                drop(appliers);
                if ld.handoff >= 0 {
                    sift_shm_host_wake(ld.handoff);
                }
                ld.handoff = -1;
            }
        });
        if holds_key {
            ok = sift_shm_host_comb_apply_try(ops.apply, ctx.cast(), batch.as_ptr(), nb as u32, saved_err);
            if ok {
                LEAD_STATE.with(|cell| {
                    let mut ld = cell.borrow_mut();
                    for i in 0..ld.n {
                        if ld.fin[i] == SIFT_COMB_WAITING {
                            ld.fin[i] = SIFT_COMB_DONE;
                        }
                    }
                });
            }
        }
        LEAD_STATE.with(|cell| {
            let mut ld = cell.borrow_mut();
            drop(lead.take());
            resolve(a, &mut ld, key_idx);
            end_apply(a, &mut ld);
            if !ok && !key_local {
                wait_slot(key, false);
                pool_release(a.pool, key_idx);
            }
            ld.own = SIFT_COMB_NONE;
        });
        ok
    }
}
fn note_contention(q: &CombQueue) {
    let cs = &q.contend_streak;
    let he = &q.hot_epoch;
    if cs.load(Ordering::Relaxed) < SIFT_COMB_HOT_STREAK {
        cs.fetch_add(1, Ordering::Relaxed);
    }
    if cs.load(Ordering::Relaxed) >= SIFT_COMB_HOT_STREAK && he.load(Ordering::Relaxed) != SIFT_COMB_HOT_EPOCHS {
        he.store(SIFT_COMB_HOT_EPOCHS, Ordering::Relaxed);
    }
}
unsafe fn leader_parked(
    a: &CCombArena,
    q: &'static CombQueue,
    applier: Applier<'_>,
    slot: *mut CCombHdr,
    idx: u32,
) -> bool {
    unsafe {
        let lead = q.appliers.lock();
        match (&*slot).state.load(Ordering::Relaxed) {
            SIFT_COMB_WAITING if *lead == 0 => {
                if !run_leader(a, q, lead, applier, slot, idx) {
                    return false;
                }
            }
            SIFT_COMB_CANCELLED if *lead == 0 => cancel_detach_resolve(a, q, lead, idx),
            _ => drop(lead),
        }
        wait_slot(slot, true);
        true
    }
}
fn cancel_detach_resolve(a: &CCombArena, q: &CombQueue, lead: Lead<'_>, idx: u32) {
    LEAD_STATE.with(|cell| {
        let mut ld = cell.borrow_mut();
        ld.n = 0;
        ld.handoff = -1;
        detach(a, q, &mut ld);
        for i in 0..ld.n {
            if ld.idx[i] == idx {
                ld.fin[i] = SIFT_COMB_CANCELLED;
            }
        }
        requeue(a, q, *lead, &mut ld);
        drop(lead);
        resolve(a, &mut ld, idx);
    });
}
unsafe fn cancel_lead(a: &CCombArena, q: &CombQueue, slot: *mut CCombHdr, idx: u32) {
    let lead = q.appliers.lock();
    let state = &unsafe { &*slot }.state;
    if state.load(Ordering::Relaxed) == SIFT_COMB_WAITING && *lead == 0 {
        cancel_detach_resolve(a, q, lead, idx);
    } else {
        let _ = state.compare_exchange(SIFT_COMB_WAITING, SIFT_COMB_CANCELLED, Ordering::AcqRel, Ordering::Relaxed);
        drop(lead);
        wait_slot(slot, false);
    }
}

unsafe fn park(
    a: &'_ CCombArena,
    q: &'static CombQueue,
    applier: Applier<'_>,
    req: *mut CCombHdr,
    used: usize,
    idx: u32,
) -> Option<u32> {
    unsafe {
        let slot = slot_at(a, idx);
        sift_pg_base::guard::copy_opt(req.cast::<u8>(), slot.cast::<u8>(), used);
        {
            let s = &mut *slot;
            s.procno = sift_shm_host_my_procno();
            s.result = 0;
            s.out = 0;
            s.state.store(SIFT_COMB_WAITING, Ordering::Relaxed);
        }
        fence(Ordering::Release);
        let mut lead = push(q, slot, idx) == SIFT_COMB_NONE;
        loop {
            if lead {
                if !leader_parked(a, q, applier, slot, idx) {
                    return None;
                }
            } else {
                wait_slot(slot, true);
            }
            lead = true;
            let s = &*slot;
            let took_lead = s.state.load(Ordering::Relaxed) == SIFT_COMB_LEAD
                && s.state
                    .compare_exchange(SIFT_COMB_LEAD, SIFT_COMB_WAITING, Ordering::AcqRel, Ordering::Relaxed)
                    .is_ok();
            if !took_lead {
                break;
            }
            if sift_shm_host_interrupts_pending() {
                cancel_lead(a, q, slot, idx);
                break;
            }
        }
        Some((&*slot).state.load(Ordering::Relaxed))
    }
}
pub(crate) unsafe fn sift_rs_comb_submit(
    a: *const CCombArena,
    q: &'static CombQueue,
    ops: &'_ CCombOps,
    ctx: *mut c_void,
    req: *mut CCombHdr,
    used: usize,
    force_lead: bool,
    saved_err: *mut *mut sift_abi::PgErrorData,
) -> i32 {
    unsafe {
        let (arena, applier) = (&*a, Applier { ops, ctx, saved_err });
        let run = |lead: Lead<'static>| {
            if run_leader(arena, q, lead, applier, req, SIFT_COMB_NONE) { COMB_SUBMIT_OK } else { COMB_SUBMIT_ERROR }
        };
        if force_lead {
            return q.wait_to_lead().map_or(COMB_SUBMIT_CHECK_INTERRUPTS, run);
        }
        if let Some(lead) = q.try_lead() {
            let cs = &q.contend_streak;
            if cs.load(Ordering::Relaxed) != 0 {
                cs.store(0, Ordering::Relaxed);
            }
            return run(lead);
        }
        note_contention(q);
        let idx = pool_claim(&*arena.pool);
        if idx < 0 {
            return q.wait_to_lead().map_or(COMB_SUBMIT_CHECK_INTERRUPTS, run);
        }
        let (uidx, mut retries) = (idx as u32, 0i32);
        loop {
            let Some(state) = park(arena, q, applier, req, used, uidx) else {
                return COMB_SUBMIT_ERROR;
            };
            if state != SIFT_COMB_RETRY {
                break;
            }
            if sift_shm_host_interrupts_pending() {
                pool_release(arena.pool, uidx);
                return COMB_SUBMIT_CHECK_INTERRUPTS;
            }
            if retries >= SIFT_COMB_MAX_RETRIES {
                pool_release(arena.pool, uidx);
                return q.wait_to_lead().map_or(COMB_SUBMIT_CHECK_INTERRUPTS, run);
            }
            sift_shm_host_comb_backoff(retries);
            retries += 1;
        }
        let (r, s) = (&mut *req, &*slot_at(arena, uidx));
        r.result = s.result;
        r.out = s.out;
        pool_release(arena.pool, uidx);
        COMB_SUBMIT_OK
    }
}
