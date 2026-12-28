pub(crate) use crate::crt::host::shm::{
    sift_shm_host_comb_apply_try, sift_shm_host_comb_backoff, sift_shm_host_comb_gather,
    sift_shm_host_comb_qview, sift_shm_host_comb_wait, sift_shm_host_comb_wait_done,
    sift_shm_host_hold_interrupts, sift_shm_host_interrupts_pending, sift_shm_host_lwlock_try,
    sift_shm_host_my_procno, sift_shm_host_resume_interrupts, sift_shm_host_wake,
};
use crate::pg::externs::{
    sift_shm_host_backoff_no_cfi, sift_shm_host_lwlock_acq, sift_shm_host_lwlock_rel,
};
use core::cell::RefCell;
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::{AtomicU32, Ordering, fence};
const SIFT_COMB_NONE: u32 = u32::MAX;
const SIFT_COMB_POOL_SLOTS: usize = 64;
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
    pub next: u32,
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
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CCombQueueView {
    pub lock: *mut c_void,
    pub wait_head: *mut AtomicU32,
    pub contend_streak: *mut AtomicU32,
    pub hot_epoch: *mut AtomicU32,
    pub appliers: *mut u32,
}
struct CombLead {
    arena: CCombArena,
    own: u32,
    locked: bool,
    applying: *mut c_void,
    handoff: i32,
    n: usize,
    idx: [u32; SIFT_COMB_MAX_SLOTS],
    fin: [u32; SIFT_COMB_MAX_SLOTS],
}
impl Default for CombLead {
    fn default() -> Self {
        Self {
            arena: CCombArena {
                pool: ptr::null_mut(),
                slots: ptr::null_mut(),
                stride: 0,
            },
            own: SIFT_COMB_NONE,
            locked: false,
            applying: ptr::null_mut(),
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
unsafe fn qview(q: *mut c_void) -> CCombQueueView {
    let mut v = CCombQueueView::default();
    unsafe {
        sift_shm_host_comb_qview(q.cast(), &raw mut v);
        v
    }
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
unsafe fn pool_claim(pool: *mut CCombPool) -> i32 {
    unsafe {
        let p = &*pool;
        let home = (sift_shm_host_my_procno() as usize) % SIFT_COMB_SHARDS;
        for i in 0..SIFT_COMB_SHARDS {
            let shard = (home + i) % SIFT_COMB_SHARDS;
            let word = &p.shard[shard].free_mask;
            let mut mask = word.load(Ordering::Relaxed);
            while mask != 0 {
                let pos = mask.trailing_zeros() as usize;
                match word.compare_exchange_weak(
                    mask,
                    mask & !(1u64 << pos),
                    Ordering::AcqRel,
                    Ordering::Relaxed,
                ) {
                    Ok(_) => return (shard * SIFT_COMB_POOL_SLOTS + pos) as i32,
                    Err(cur) => mask = cur,
                }
            }
        }
        -1
    }
}
fn pool_release(pool: &mut CCombPool, idx: u32) {
    let iu = idx as usize;
    {
        pool.shard[iu / SIFT_COMB_POOL_SLOTS]
            .free_mask
            .fetch_or(1u64 << (iu % SIFT_COMB_POOL_SLOTS), Ordering::AcqRel);
    }
}
fn push(qv: &CCombQueueView, slot: &mut CCombHdr, idx: u32) -> u32 {
    unsafe {
        let wh = &*qv.wait_head;
        let mut head = wh.load(Ordering::Relaxed);
        loop {
            slot.next = head;
            match wh.compare_exchange_weak(head, idx, Ordering::AcqRel, Ordering::Relaxed) {
                Ok(_) => return head,
                Err(cur) => head = cur,
            }
        }
    }
}
fn detach(a: &CCombArena, qv: &CCombQueueView, ld: &mut CombLead) {
    unsafe {
        let wh = &*qv.wait_head;
        if wh.load(Ordering::Relaxed) == SIFT_COMB_NONE {
            return;
        }
        let mut n = 0usize;
        let mut i = wh.swap(SIFT_COMB_NONE, Ordering::AcqRel);
        while i != SIFT_COMB_NONE {
            ld.idx[n] = i;
            ld.fin[n] = SIFT_COMB_RETRY;
            n += 1;
            i = (*slot_at(a, i)).next;
        }
        ld.n = n;
        ld.idx[..n].reverse();
    }
}
fn resolve(a: &CCombArena, ld: &mut CombLead, own_idx: u32) {
    unsafe {
        for i in 0..ld.n {
            let hdr = slot_at(a, ld.idx[i]);
            let procno = (*hdr).procno;
            let st = (*hdr).state.load(Ordering::Relaxed);
            let fin = ld.fin[i];
            let out = if fin == SIFT_COMB_DONE || st == SIFT_COMB_APPLIED {
                SIFT_COMB_DONE
            } else if fin == SIFT_COMB_WAITING || fin == SIFT_COMB_CANCELLED {
                SIFT_COMB_RETRY
            } else {
                fin
            };
            (*hdr).state.store(out, Ordering::SeqCst);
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
                && (s == key || (*s).state.load(Ordering::Relaxed) != SIFT_COMB_CANCELLED)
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
fn requeue(a: &CCombArena, qv: &CCombQueueView, ld: &mut CombLead) {
    let (mut kept, mut bottom) = (0usize, true);
    unsafe {
        for i in 0..ld.n {
            let s = slot_at(a, ld.idx[i]);
            if ld.fin[i] != SIFT_COMB_RETRY {
                ld.idx[kept] = ld.idx[i];
                ld.fin[kept] = ld.fin[i];
                kept += 1;
                continue;
            }
            if (*s).state.load(Ordering::Relaxed) == SIFT_COMB_CANCELLED {
                ld.idx[kept] = ld.idx[i];
                ld.fin[kept] = SIFT_COMB_CANCELLED;
                kept += 1;
                continue;
            }
            if push(qv, &mut *(s), ld.idx[i]) == SIFT_COMB_NONE && bottom && *qv.appliers == 0 {
                fence(Ordering::Release);
                (*s).state.store(SIFT_COMB_LEAD, Ordering::Relaxed);
                ld.handoff = (*s).procno;
            }
            bottom = false;
        }
        ld.n = kept;
    }
}
fn end_apply(a: &CCombArena, ld: &mut CombLead) {
    let q = ld.applying;
    if q.is_null() {
        return;
    }
    unsafe {
        let qv = qview(q);
        sift_shm_host_lwlock_acq(qv.lock.cast(), true);
        ld.applying = ptr::null_mut();
        *qv.appliers -= 1;
        if *qv.appliers == 0 {
            detach(a, &qv, ld);
            requeue(a, &qv, ld);
        }
        sift_shm_host_lwlock_rel(qv.lock.cast());
        resolve(a, ld, SIFT_COMB_NONE);
    }
}
fn wait_slot(slot: &mut CCombHdr, interruptible: bool) {
    let mut waited = false;
    if !interruptible {
        sift_shm_host_hold_interrupts();
    }
    loop {
        let st = slot.state.load(Ordering::Relaxed);
        if st != SIFT_COMB_WAITING
            && st != SIFT_COMB_APPLYING
            && st != SIFT_COMB_CANCELLED
            && st != SIFT_COMB_APPLIED
        {
            break;
        }
        if interruptible && st == SIFT_COMB_WAITING && sift_shm_host_interrupts_pending() {
            let _ = slot.state.compare_exchange(
                SIFT_COMB_WAITING,
                SIFT_COMB_CANCELLED,
                Ordering::AcqRel,
                Ordering::Relaxed,
            );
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
                wait_slot(&mut *(slot_at(&arena, own)), false);
                pool_release(&mut *(arena.pool), own);
                ld.own = SIFT_COMB_NONE;
            }
        }
    });
}
unsafe fn run_leader(
    a: &CCombArena,
    q: *mut c_void,
    ops: &CCombOps,
    ctx: *mut c_void,
    key: *mut CCombHdr,
    key_idx: u32,
    saved_err: *mut *mut sift_abi::PgErrorData,
) -> bool {
    let key_local = key_idx == SIFT_COMB_NONE;
    unsafe {
        let qv = qview(q);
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
            ld.locked = true;
        });
        sift_shm_host_comb_gather(a, q.cast());
        let (mut nb, mut holds_key) = (0usize, false);
        LEAD_STATE.with(|cell| {
            let mut ld = cell.borrow_mut();
            detach(a, &qv, &mut ld);
            nb = select_group(
                a,
                &ld,
                ops,
                key,
                &mut batch,
                &mut sel,
                usize::from(key_local),
            );
            holds_key = batch[..nb].contains(&key);
            if !holds_key {
                requeue(a, &qv, &mut ld);
                return;
            }
            for b in usize::from(key_local)..nb {
                if batch[b] == key
                    || (*batch[b])
                        .state
                        .compare_exchange(
                            SIFT_COMB_WAITING,
                            SIFT_COMB_APPLYING,
                            Ordering::AcqRel,
                            Ordering::Relaxed,
                        )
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
            if ops.apply_unlocked {
                *qv.appliers += 1;
                ld.applying = q;
            }
            requeue(a, &qv, &mut ld);
            if ops.apply_unlocked {
                sift_shm_host_lwlock_rel(qv.lock.cast());
                ld.locked = false;
                if ld.handoff >= 0 {
                    sift_shm_host_wake(ld.handoff);
                }
                ld.handoff = -1;
            }
        });
        if holds_key {
            ok = sift_shm_host_comb_apply_try(
                ops.apply,
                ctx.cast(),
                batch.as_ptr(),
                nb as u32,
                saved_err,
            );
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
            if ld.locked {
                sift_shm_host_lwlock_rel(qv.lock.cast());
                ld.locked = false;
            }
            resolve(a, &mut ld, key_idx);
            end_apply(a, &mut ld);
            if !ok && !key_local {
                wait_slot(&mut *(key), false);
                pool_release(&mut *(a.pool), key_idx);
            }
            ld.own = SIFT_COMB_NONE;
        });
        ok
    }
}
fn note_contention(qv: &CCombQueueView) {
    unsafe {
        if (*qv.contend_streak).load(Ordering::Relaxed) < SIFT_COMB_HOT_STREAK {
            (*qv.contend_streak).fetch_add(1, Ordering::Relaxed);
        }
        if (*qv.contend_streak).load(Ordering::Relaxed) >= SIFT_COMB_HOT_STREAK
            && (*qv.hot_epoch).load(Ordering::Relaxed) != SIFT_COMB_HOT_EPOCHS
        {
            (*qv.hot_epoch).store(SIFT_COMB_HOT_EPOCHS, Ordering::Relaxed);
        }
    }
}
unsafe fn leader_parked(
    a: &CCombArena,
    q: *mut c_void,
    ops: &CCombOps,
    ctx: *mut c_void,
    slot: *mut CCombHdr,
    idx: u32,
    saved_err: *mut *mut sift_abi::PgErrorData,
) -> bool {
    unsafe {
        let qv = qview(q);
        sift_shm_host_lwlock_acq(qv.lock.cast(), true);
        let st = (*slot).state.load(Ordering::Relaxed);
        if st == SIFT_COMB_WAITING && *qv.appliers == 0 {
            if !run_leader(a, q, ops, ctx, slot, idx, saved_err) {
                return false;
            }
        } else if st == SIFT_COMB_CANCELLED && *qv.appliers == 0 {
            cancel_detach_resolve(a, &qv, idx);
        } else {
            sift_shm_host_lwlock_rel(qv.lock.cast());
        }
        wait_slot(&mut *(slot), true);
        true
    }
}
fn cancel_detach_resolve(a: &CCombArena, qv: &CCombQueueView, idx: u32) {
    LEAD_STATE.with(|cell| {
        let mut ld = cell.borrow_mut();
        ld.n = 0;
        ld.handoff = -1;
        unsafe {
            detach(a, qv, &mut ld);
            for i in 0..ld.n {
                if ld.idx[i] == idx {
                    ld.fin[i] = SIFT_COMB_CANCELLED;
                }
            }
            requeue(a, qv, &mut ld);
            sift_shm_host_lwlock_rel(qv.lock.cast());
            resolve(a, &mut ld, idx);
        }
    });
}
unsafe fn cancel_lead(a: &CCombArena, q: *mut c_void, slot: *mut CCombHdr, idx: u32) {
    unsafe {
        let qv = qview(q);
        sift_shm_host_lwlock_acq(qv.lock.cast(), true);
        if (*slot).state.load(Ordering::Relaxed) == SIFT_COMB_WAITING && *qv.appliers == 0 {
            cancel_detach_resolve(a, &qv, idx);
        } else {
            let _ = (*slot).state.compare_exchange(
                SIFT_COMB_WAITING,
                SIFT_COMB_CANCELLED,
                Ordering::AcqRel,
                Ordering::Relaxed,
            );
            sift_shm_host_lwlock_rel(qv.lock.cast());
            wait_slot(&mut *(slot), false);
        }
    }
}
struct ParkArgs<'a0, 'a1> {
    a: &'a0 CCombArena,
    q: *mut c_void,
    ops: &'a1 CCombOps,
    ctx: *mut c_void,
    req: *mut CCombHdr,
    used: usize,
    idx: u32,
    saved_err: *mut *mut sift_abi::PgErrorData,
}
unsafe fn park(
    ParkArgs {
        a,
        q,
        ops,
        ctx,
        req,
        used,
        idx,
        saved_err,
    }: ParkArgs<'_, '_>,
) -> Option<u32> {
    unsafe {
        let qv = qview(q);
        let slot = slot_at(a, idx);
        ptr::copy_nonoverlapping(req.cast::<u8>(), slot.cast::<u8>(), used);
        (*slot).procno = sift_shm_host_my_procno();
        (*slot).result = 0;
        (*slot).out = 0;
        (*slot).state.store(SIFT_COMB_WAITING, Ordering::Relaxed);
        fence(Ordering::Release);
        let mut lead = push(&qv, &mut *(slot), idx) == SIFT_COMB_NONE;
        loop {
            if lead {
                if !leader_parked(a, q, ops, ctx, slot, idx, saved_err) {
                    return None;
                }
            } else {
                wait_slot(&mut *(slot), true);
            }
            lead = true;
            let took_lead = (*slot).state.load(Ordering::Relaxed) == SIFT_COMB_LEAD
                && (*slot)
                    .state
                    .compare_exchange(
                        SIFT_COMB_LEAD,
                        SIFT_COMB_WAITING,
                        Ordering::AcqRel,
                        Ordering::Relaxed,
                    )
                    .is_ok();
            if !took_lead {
                break;
            }
            if sift_shm_host_interrupts_pending() {
                cancel_lead(a, q, slot, idx);
                break;
            }
        }
        Some((*slot).state.load(Ordering::Relaxed))
    }
}
fn lead_now(qv: &CCombQueueView) -> bool {
    unsafe {
        if !sift_shm_host_lwlock_try(qv.lock.cast()) {
            return false;
        }
        if *qv.appliers == 0 {
            return true;
        }
        sift_shm_host_lwlock_rel(qv.lock.cast());
        false
    }
}
fn lock_for_lead(qv: &CCombQueueView) -> bool {
    let mut spins = 0u32;
    unsafe {
        loop {
            sift_shm_host_lwlock_acq(qv.lock.cast(), true);
            if *qv.appliers == 0 {
                return true;
            }
            sift_shm_host_lwlock_rel(qv.lock.cast());
            if sift_shm_host_interrupts_pending() {
                return false;
            }
            sift_shm_host_backoff_no_cfi(&mut spins);
        }
    }
}
pub(crate) struct SiftRsCombSubmitArgs<'a0> {
    pub(crate) a: *const CCombArena,
    pub(crate) q: *mut c_void,
    pub(crate) ops: &'a0 CCombOps,
    pub(crate) ctx: *mut c_void,
    pub(crate) req: *mut CCombHdr,
    pub(crate) used: usize,
    pub(crate) force_lead: bool,
    pub(crate) saved_err: *mut *mut sift_abi::PgErrorData,
}
pub(crate) unsafe fn sift_rs_comb_submit(
    SiftRsCombSubmitArgs {
        a,
        q,
        ops,
        ctx,
        req,
        used,
        force_lead,
        saved_err,
    }: SiftRsCombSubmitArgs<'_>,
) -> i32 {
    unsafe {
        let (arena, ops_ref) = (&*a, ops);
        let qv = qview(q);
        if force_lead {
            if !lock_for_lead(&qv) {
                return COMB_SUBMIT_CHECK_INTERRUPTS;
            }
            return if run_leader(arena, q, ops_ref, ctx, req, SIFT_COMB_NONE, saved_err) {
                COMB_SUBMIT_OK
            } else {
                COMB_SUBMIT_ERROR
            };
        }
        if lead_now(&qv) {
            if (*qv.contend_streak).load(Ordering::Relaxed) != 0 {
                (*qv.contend_streak).store(0, Ordering::Relaxed);
            }
            return if run_leader(arena, q, ops_ref, ctx, req, SIFT_COMB_NONE, saved_err) {
                COMB_SUBMIT_OK
            } else {
                COMB_SUBMIT_ERROR
            };
        }
        note_contention(&qv);
        let idx = pool_claim(arena.pool);
        if idx < 0 {
            if !lock_for_lead(&qv) {
                return COMB_SUBMIT_CHECK_INTERRUPTS;
            }
            return if run_leader(arena, q, ops_ref, ctx, req, SIFT_COMB_NONE, saved_err) {
                COMB_SUBMIT_OK
            } else {
                COMB_SUBMIT_ERROR
            };
        }
        let (uidx, mut retries) = (idx as u32, 0i32);
        loop {
            let Some(state) = park(ParkArgs {
                a: arena,
                q,
                ops: ops_ref,
                ctx,
                req,
                used,
                idx: uidx,
                saved_err,
            }) else {
                return COMB_SUBMIT_ERROR;
            };
            if state != SIFT_COMB_RETRY {
                break;
            }
            if sift_shm_host_interrupts_pending() {
                pool_release(&mut *(arena.pool), uidx);
                return COMB_SUBMIT_CHECK_INTERRUPTS;
            }
            if retries >= SIFT_COMB_MAX_RETRIES {
                pool_release(&mut *(arena.pool), uidx);
                if !lock_for_lead(&qv) {
                    return COMB_SUBMIT_CHECK_INTERRUPTS;
                }
                return if run_leader(arena, q, ops_ref, ctx, req, SIFT_COMB_NONE, saved_err) {
                    COMB_SUBMIT_OK
                } else {
                    COMB_SUBMIT_ERROR
                };
            }
            sift_shm_host_comb_backoff(retries);
            retries += 1;
        }
        let slot = slot_at(arena, uidx);
        (*req).result = (*slot).result;
        (*req).out = (*slot).out;
        pool_release(&mut *(arena.pool), uidx);
        COMB_SUBMIT_OK
    }
}
