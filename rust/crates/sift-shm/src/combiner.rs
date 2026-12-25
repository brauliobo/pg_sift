//! Lock-free Treiber wait-list combiner (`src/core/shm/combiner.c`).
//!
//! Writers that find the queue lock busy park their request in a sharded pool
//! (`16 × 64 = 1024` slots) and push onto the queue's Treiber stack. The first
//! writer to push onto an empty stack becomes leader, detaches the stack in one
//! atomic swap, selects a matching group batch (oldest-first up to `max_batch`),
//! requeues remaining waiters with single-wakeup leader handoff, applies the batch
//! (optionally with the queue lock released via `apply_unlocked`), and resolves
//! followers with full panic and cancel safety.

use core::cell::UnsafeCell;
use core::fmt;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering, fence};

use crate::host::{LwMode, RawLwLock, ShmHost};

pub const COMB_NONE: u32 = u32::MAX;
pub const COMB_POOL_SLOTS: usize = 64;
pub const COMB_SHARDS: usize = 16;
pub const COMB_MAX_SLOTS: usize = COMB_POOL_SLOTS * COMB_SHARDS;
pub const COMB_BATCH_MAX: usize = 32;
pub const COMB_HOT_EPOCHS: u32 = 4;
pub const COMB_HOT_STREAK: u32 = 2;
pub const COMB_MAX_RETRIES: u32 = 64;

/// State of a request slot in the combiner protocol.
#[repr(u32)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum CombState {
    Free = 0,
    Waiting = 1,
    Done = 2,
    Retry = 3,
    Lead = 4,
    Applying = 5,
    Cancelled = 6,
    Applied = 7,
}

impl CombState {
    #[inline]
    pub const fn from_u32(v: u32) -> Self {
        match v {
            1 => Self::Waiting,
            2 => Self::Done,
            3 => Self::Retry,
            4 => Self::Lead,
            5 => Self::Applying,
            6 => Self::Cancelled,
            7 => Self::Applied,
            _ => Self::Free,
        }
    }
}

/// Request metadata header matching `SiftCombHdr`.
#[derive(Debug)]
pub struct CombHeader {
    state: AtomicU32,
    next: AtomicU32,
    procno: AtomicU32,
    result: AtomicU32,
    out: AtomicU64,
}

impl CombHeader {
    const fn new() -> Self {
        Self {
            state: AtomicU32::new(CombState::Free as u32),
            next: AtomicU32::new(COMB_NONE),
            procno: AtomicU32::new(0),
            result: AtomicU32::new(0),
            out: AtomicU64::new(0),
        }
    }

    #[inline]
    pub fn state(&self) -> CombState {
        CombState::from_u32(self.state.load(Ordering::Acquire))
    }

    #[inline]
    pub fn result(&self) -> u32 {
        self.result.load(Ordering::Acquire)
    }

    #[inline]
    pub fn out(&self) -> u64 {
        self.out.load(Ordering::Acquire)
    }

    #[inline]
    pub fn set_outcome(&self, result: u32, out: u64) {
        self.result.store(result, Ordering::Release);
        self.out.store(out, Ordering::Release);
    }

    /// Mark a slot as already committed on disk before batch completion so that
    /// even if a later item in the batch fails, this slot resolves to `Done`.
    #[inline]
    pub fn mark_applied(&self) {
        self.state
            .store(CombState::Applied as u32, Ordering::Release);
    }
}

/// Result returned from [`WaitListCombiner::submit`].
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum CombOutcome {
    /// Request was applied; carries `(result, out)`.
    Completed { result: u32, out: u64 },
    /// Follower was cancelled before `apply()` started on its batch.
    Cancelled,
}

/// Cache-line-aligned free-slot bitmap shard of [`CombPool`].
#[repr(C, align(64))]
#[derive(Debug)]
struct CombShard {
    free_mask: AtomicU64,
}

impl CombShard {
    const fn new() -> Self {
        Self {
            free_mask: AtomicU64::new(u64::MAX),
        }
    }
}

/// 16-shard × 64-slot lock-free pool allocator (`COMB_MAX_SLOTS = 1024`).
#[derive(Debug)]
pub struct CombPool {
    shards: [CombShard; COMB_SHARDS],
}

impl CombPool {
    pub fn new() -> Self {
        Self {
            shards: core::array::from_fn(|_| CombShard::new()),
        }
    }

    /// Claim a free slot index (`0..COMB_MAX_SLOTS`), probing `procno`'s home shard first.
    pub fn claim(&self, procno: u32) -> Option<u32> {
        let home = (procno as usize) % COMB_SHARDS;
        for i in 0..COMB_SHARDS {
            let shard = (home + i) % COMB_SHARDS;
            let word = &self.shards[shard].free_mask;
            let mut mask = word.load(Ordering::Acquire);
            while mask != 0 {
                let pos = mask.trailing_zeros();
                let next = mask & !(1u64 << pos);
                match word.compare_exchange_weak(mask, next, Ordering::AcqRel, Ordering::Acquire) {
                    Ok(_) => return Some((shard * COMB_POOL_SLOTS) as u32 + pos),
                    Err(actual) => mask = actual,
                }
            }
        }
        None
    }

    /// Return slot index `idx` to its shard's free bitmap.
    pub fn release(&self, idx: u32) {
        let idx = idx as usize;
        let shard = idx / COMB_POOL_SLOTS;
        let bit = idx % COMB_POOL_SLOTS;
        self.shards[shard]
            .free_mask
            .fetch_or(1u64 << bit, Ordering::Release);
    }

    /// Count of currently free slots across all 16 shards (for leak verification).
    pub fn free_count(&self) -> usize {
        self.shards
            .iter()
            .map(|s| s.free_mask.load(Ordering::Acquire).count_ones() as usize)
            .sum()
    }
}

impl Default for CombPool {
    fn default() -> Self {
        Self::new()
    }
}

/// Cache-line-aligned combiner wait-list queue head (`SiftCombQueue`).
#[repr(C, align(64))]
#[derive(Debug)]
pub struct CombQueue {
    lock: RawLwLock,
    wait_head: AtomicU32,
    contend_streak: AtomicU32,
    hot_epoch: AtomicU32,
    appliers: AtomicU32,
}

impl CombQueue {
    pub const fn new(tranche: u32) -> Self {
        Self {
            lock: RawLwLock::new(tranche),
            wait_head: AtomicU32::new(COMB_NONE),
            contend_streak: AtomicU32::new(0),
            hot_epoch: AtomicU32::new(0),
            appliers: AtomicU32::new(0),
        }
    }

    /// True if recent contention warrants batch gathering.
    #[inline]
    pub fn is_hot(&self) -> bool {
        self.contend_streak.load(Ordering::Relaxed) >= COMB_HOT_STREAK
            || self.hot_epoch.load(Ordering::Relaxed) > 0
    }

    /// Cool down a quiet queue by one epoch.
    #[inline]
    pub fn cool(&self) {
        let epoch = self.hot_epoch.load(Ordering::Relaxed);
        if self.contend_streak.load(Ordering::Relaxed) < COMB_HOT_STREAK && epoch > 0 {
            self.hot_epoch.store(epoch - 1, Ordering::Relaxed);
        }
    }

    #[inline]
    fn note_contention(&self) {
        let streak = self.contend_streak.fetch_add(1, Ordering::Relaxed) + 1;
        if streak >= COMB_HOT_STREAK {
            self.hot_epoch.store(COMB_HOT_EPOCHS, Ordering::Relaxed);
        }
    }

    #[inline]
    fn note_uncontended(&self) {
        self.contend_streak.store(0, Ordering::Relaxed);
    }
}

impl Default for CombQueue {
    fn default() -> Self {
        Self::new(0)
    }
}

struct CombSlot<Req> {
    hdr: CombHeader,
    payload: UnsafeCell<Option<Req>>,
}

// SAFETY: Access to `payload` is strictly serialized by the combiner slot state machine:
// owner initializes `payload` before publishing into the Treiber stack, leader reads
// `&Req` only during `Applying`, and owner clears `payload` only after `Done`/`Retry`/`Cancelled`.
unsafe impl<Req: Send> Send for CombSlot<Req> {}
// SAFETY: Shared references to `CombSlot<Req>` only expose `&Req` under state machine ownership.
unsafe impl<Req: Send + Sync> Sync for CombSlot<Req> {}

impl<Req> CombSlot<Req> {
    const fn new() -> Self {
        Self {
            hdr: CombHeader::new(),
            payload: UnsafeCell::new(None),
        }
    }
}

/// View of one request inside a leader's batch passed to [`CombOps::apply`].
pub struct CombBatchItem<'a, Req> {
    pub req: &'a Req,
    pub hdr: &'a CombHeader,
}

impl<Req: fmt::Debug> fmt::Debug for CombBatchItem<'_, Req> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CombBatchItem")
            .field("req", self.req)
            .field("hdr", self.hdr)
            .finish()
    }
}

/// Batch slice passed to [`CombOps::apply`].
pub type CombBatch<'a, Req> = &'a [CombBatchItem<'a, Req>];

/// Operations supplied by a combiner client (e.g. L0 group commit, manifest commit).
pub trait CombOps<Req> {
    /// True if `other` belongs to the same batch group as `lead`.
    fn same_group(&self, lead: &Req, other: &Req) -> bool;

    /// Apply a batch of `1..=max_batch` requests, writing `item.hdr.set_outcome(result, out)`
    /// for each request.
    fn apply(&self, batch: CombBatch<'_, Req>);

    /// Maximum requests per combined batch (`1..=COMB_BATCH_MAX`).
    fn max_batch(&self) -> usize {
        COMB_BATCH_MAX
    }

    /// If `true`, the queue lock is released before calling [`Self::apply`] so I/O does
    /// not block unrelated groups from queueing.
    fn apply_unlocked(&self) -> bool {
        false
    }
}

/// Complete wait-list combiner combining a [`CombPool`], slot arena, and [`CombQueue`].
pub struct WaitListCombiner<Req> {
    pool: CombPool,
    slots: Box<[CombSlot<Req>]>,
    queue: CombQueue,
}

impl<Req> fmt::Debug for WaitListCombiner<Req> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WaitListCombiner")
            .field("free_slots", &self.pool.free_count())
            .field("queue", &self.queue)
            .finish()
    }
}

impl<Req: Send + Sync> WaitListCombiner<Req> {
    /// Allocate a combiner with `COMB_MAX_SLOTS` (1024) pooled request slots.
    pub fn new(tranche: u32) -> Self {
        let mut slots = Vec::with_capacity(COMB_MAX_SLOTS);
        for _ in 0..COMB_MAX_SLOTS {
            slots.push(CombSlot::new());
        }
        Self {
            pool: CombPool::new(),
            slots: slots.into_boxed_slice(),
            queue: CombQueue::new(tranche),
        }
    }

    #[inline]
    pub fn pool(&self) -> &CombPool {
        &self.pool
    }

    #[inline]
    pub fn queue(&self) -> &CombQueue {
        &self.queue
    }

    /// Push `idx` onto the Treiber stack; returns the previous head (`COMB_NONE` if empty).
    fn push(&self, idx: u32) -> u32 {
        let slot = &self.slots[idx as usize];
        let mut head = self.queue.wait_head.load(Ordering::Acquire);
        loop {
            slot.hdr.next.store(head, Ordering::Relaxed);
            match self.queue.wait_head.compare_exchange_weak(
                head,
                idx,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return head,
                Err(actual) => head = actual,
            }
        }
    }

    /// Detach the entire wait-list stack in one atomic swap, returning indices oldest-first.
    fn detach_oldest_first(&self) -> Vec<u32> {
        if self.queue.wait_head.load(Ordering::Acquire) == COMB_NONE {
            return Vec::new();
        }
        let mut cur = self.queue.wait_head.swap(COMB_NONE, Ordering::AcqRel);
        let mut list = Vec::new();
        while cur != COMB_NONE {
            list.push(cur);
            cur = self.slots[cur as usize].hdr.next.load(Ordering::Relaxed);
        }
        list.reverse();
        list
    }

    /// Requeue indices back onto `wait_head` oldest-at-bottom.
    ///
    /// If the stack was empty and `appliers == 0`, marks the oldest requeued waiter
    /// `CombState::Lead` and returns its `procno` to wake after releasing `q.lock`.
    fn requeue_list(&self, items: &[u32], cancelled_out: &mut Vec<u32>) -> Option<u32> {
        let mut handoff: Option<u32> = None;
        let mut bottom = true;
        let appliers = self.queue.appliers.load(Ordering::Acquire);
        for &idx in items {
            let slot = &self.slots[idx as usize];
            if slot.hdr.state() == CombState::Cancelled {
                cancelled_out.push(idx);
                continue;
            }
            let prev = self.push(idx);
            if prev == COMB_NONE && bottom && appliers == 0 {
                fence(Ordering::Release);
                slot.hdr
                    .state
                    .store(CombState::Lead as u32, Ordering::Release);
                handoff = Some(slot.hdr.procno.load(Ordering::Relaxed));
            }
            bottom = false;
        }
        handoff
    }

    /// Resolve a slice of detached slots to `final_state` (respecting `Applied` -> `Done`)
    /// and wake every non-self waiter.
    fn resolve_slots(
        &self,
        host: &dyn ShmHost,
        entries: &[(u32, CombState)],
        own_idx: Option<u32>,
        handoff: Option<u32>,
    ) {
        for &(idx, fin) in entries {
            let hdr = &self.slots[idx as usize].hdr;
            let procno = hdr.procno.load(Ordering::Relaxed);
            let st = hdr.state();
            let out = if fin == CombState::Done || st == CombState::Applied {
                CombState::Done
            } else if fin == CombState::Waiting || fin == CombState::Cancelled {
                CombState::Retry
            } else {
                fin
            };
            hdr.state.store(out as u32, Ordering::SeqCst);
            if own_idx != Some(idx) {
                host.wake(procno);
            }
        }
        if let Some(p) = handoff {
            host.wake(p);
        }
    }

    /// Execute one leader round while holding `q.lock` (releases `q.lock` before returning).
    ///
    /// Panic-safe: if `ops.apply` unwinds, all unresolved batch followers are transitioned
    /// to `Retry` (or `Done` if `Applied`), `appliers` is decremented, and `q.lock` is released.
    fn leader_round<O: CombOps<Req>>(
        &self,
        host: &dyn ShmHost,
        ops: &O,
        key_req: &Req,
        own_idx: Option<u32>,
    ) -> Option<(u32, u64)> {
        // Cooling check when uncontended.
        if self.queue.is_hot() && self.queue.wait_head.load(Ordering::Acquire) == COMB_NONE {
            self.queue.cool();
        }

        let max_batch = ops.max_batch().clamp(1, COMB_BATCH_MAX);
        let detached = self.detach_oldest_first();

        // If we parked our own slot and another leader already detached/applied it,
        // requeue EVERY detached waiter before touching any follower's state!
        if let Some(oi) = own_idx
            && !detached.contains(&oi)
        {
            let mut cancelled = Vec::new();
            let handoff = self.requeue_list(&detached, &mut cancelled);
            self.queue.lock.release(LwMode::Exclusive);
            let to_resolve: Vec<(u32, CombState)> = cancelled
                .into_iter()
                .map(|i| (i, CombState::Retry))
                .collect();
            self.resolve_slots(host, &to_resolve, own_idx, handoff);
            return None;
        }

        let mut selected: Vec<u32> = Vec::with_capacity(max_batch);
        let mut rest: Vec<u32> = Vec::new();
        let mut cancelled: Vec<u32> = Vec::new();

        // Reserve our own slot (or local request) first so a leader never applies a batch
        // that omits its own request even when > max_batch same-group waiters precede it.
        if let Some(oi) = own_idx {
            selected.push(oi);
        }
        let local_count = usize::from(own_idx.is_none());

        for idx in detached {
            if own_idx == Some(idx) {
                continue;
            }
            let slot = &self.slots[idx as usize];
            if slot.hdr.state() == CombState::Cancelled {
                cancelled.push(idx);
                continue;
            }
            // SAFETY: `idx` is detached from the Treiber stack and owned by this leader
            // until we requeue or resolve it; its payload was written before push.
            let payload_ref = unsafe { (*slot.payload.get()).as_ref() };
            let matches = payload_ref.is_some_and(|r| ops.same_group(key_req, r));
            if matches && selected.len() + local_count < max_batch {
                if slot
                    .hdr
                    .state
                    .compare_exchange(
                        CombState::Waiting as u32,
                        CombState::Applying as u32,
                        Ordering::AcqRel,
                        Ordering::Acquire,
                    )
                    .is_ok()
                {
                    selected.push(idx);
                } else {
                    cancelled.push(idx);
                }
            } else {
                rest.push(idx);
            }
        }

        let apply_unlocked = ops.apply_unlocked();
        if apply_unlocked {
            self.queue.appliers.fetch_add(1, Ordering::AcqRel);
        }

        let mut handoff = self.requeue_list(&rest, &mut cancelled);

        // Guard ensuring panic/unwind resolves followers, decrements `appliers`, and unlocks.
        struct RoundGuard<'a, Req: Send + Sync> {
            comb: &'a WaitListCombiner<Req>,
            host: &'a dyn ShmHost,
            selected: Vec<u32>,
            cancelled: Vec<u32>,
            own_idx: Option<u32>,
            lock_held: bool,
            apply_unlocked: bool,
            succeeded: bool,
            handoff: Option<u32>,
        }

        impl<Req: Send + Sync> Drop for RoundGuard<'_, Req> {
            fn drop(&mut self) {
                if self.apply_unlocked {
                    if !self.lock_held {
                        self.comb.queue.lock.acquire(LwMode::Exclusive);
                        self.lock_held = true;
                    }
                    let remaining = self.comb.queue.appliers.fetch_sub(1, Ordering::AcqRel) - 1;
                    if remaining == 0
                        && self.comb.queue.wait_head.load(Ordering::Acquire) != COMB_NONE
                    {
                        let pending = self.comb.detach_oldest_first();
                        let mut extra_cancel = Vec::new();
                        let h = self.comb.requeue_list(&pending, &mut extra_cancel);
                        if self.handoff.is_none() {
                            self.handoff = h;
                        }
                        self.cancelled.extend(extra_cancel);
                    }
                }
                if self.lock_held {
                    self.comb.queue.lock.release(LwMode::Exclusive);
                    self.lock_held = false;
                }
                let fin_state = if self.succeeded {
                    CombState::Done
                } else {
                    CombState::Retry
                };
                let mut entries: Vec<(u32, CombState)> =
                    Vec::with_capacity(self.selected.len() + self.cancelled.len());
                for &idx in &self.selected {
                    entries.push((idx, fin_state));
                }
                for &idx in &self.cancelled {
                    entries.push((idx, CombState::Retry));
                }
                self.comb
                    .resolve_slots(self.host, &entries, self.own_idx, self.handoff.take());
            }
        }

        let mut guard = RoundGuard {
            comb: self,
            host,
            selected,
            cancelled,
            own_idx,
            lock_held: true,
            apply_unlocked,
            succeeded: false,
            handoff: None,
        };

        if apply_unlocked {
            self.queue.lock.release(LwMode::Exclusive);
            guard.lock_held = false;
            if let Some(p) = handoff.take() {
                host.wake(p);
            }
        } else {
            guard.handoff = handoff.take();
        }

        // Build batch view and invoke `ops.apply`.
        let local_hdr = CombHeader::new();
        let mut batch: Vec<CombBatchItem<'_, Req>> =
            Vec::with_capacity(guard.selected.len() + local_count);
        if own_idx.is_none() {
            batch.push(CombBatchItem {
                req: key_req,
                hdr: &local_hdr,
            });
        }
        for &idx in &guard.selected {
            let slot = &self.slots[idx as usize];
            // SAFETY: Every `idx` in `guard.selected` is detached and either `own_idx` or
            // transitioned to `Applying`; its payload remains immutable until resolved in Drop.
            if let Some(req_ref) = unsafe { (*slot.payload.get()).as_ref() } {
                batch.push(CombBatchItem {
                    req: req_ref,
                    hdr: &slot.hdr,
                });
            }
        }

        ops.apply(&batch);
        guard.succeeded = true;

        let local_result = if own_idx.is_none() {
            Some((local_hdr.result(), local_hdr.out()))
        } else {
            None
        };
        drop(guard);
        local_result
    }

    /// Acquire `q.lock` only if free AND `appliers == 0` (`lead_now`).
    fn try_lead_now(&self) -> bool {
        if !self.queue.lock.try_acquire(LwMode::Exclusive) {
            return false;
        }
        if self.queue.appliers.load(Ordering::Acquire) == 0 {
            return true;
        }
        self.queue.lock.release(LwMode::Exclusive);
        false
    }

    /// Acquire `q.lock` once no `apply_unlocked` batch is running (`lock_for_lead`).
    fn lock_for_lead(&self) {
        let mut spins: u32 = 0;
        loop {
            self.queue.lock.acquire(LwMode::Exclusive);
            if self.queue.appliers.load(Ordering::Acquire) == 0 {
                return;
            }
            self.queue.lock.release(LwMode::Exclusive);
            spins = spins.wrapping_add(1);
            if spins < 32 {
                core::hint::spin_loop();
            } else {
                std::thread::yield_now();
            }
        }
    }

    /// Wait until `slot` transitions out of `Waiting | Applying | Cancelled | Applied`
    /// into `Done`, `Retry`, or `Lead` (`wait_slot`).
    fn wait_slot(&self, host: &dyn ShmHost, slot_idx: u32, procno: u32, interruptible: bool) {
        let hdr = &self.slots[slot_idx as usize].hdr;
        loop {
            let st = hdr.state();
            match st {
                CombState::Waiting => {
                    if interruptible && host.is_cancelled() {
                        let _ = hdr.state.compare_exchange(
                            CombState::Waiting as u32,
                            CombState::Cancelled as u32,
                            Ordering::AcqRel,
                            Ordering::Acquire,
                        );
                    }
                    host.wait(procno, 500);
                }
                CombState::Applying | CombState::Cancelled | CombState::Applied => {
                    host.wait(procno, 500);
                }
                CombState::Done | CombState::Retry | CombState::Lead | CombState::Free => {
                    fence(Ordering::Acquire);
                    return;
                }
            }
        }
    }

    /// Attempt to lead from a parked slot (`leader_parked`), then wait until resolved.
    fn leader_parked<O: CombOps<Req>>(
        &self,
        host: &dyn ShmHost,
        ops: &O,
        slot_idx: u32,
        procno: u32,
    ) {
        let slot = &self.slots[slot_idx as usize];
        self.queue.lock.acquire(LwMode::Exclusive);
        let st = slot.hdr.state();
        let appliers = self.queue.appliers.load(Ordering::Acquire);
        if st == CombState::Waiting && appliers == 0 {
            // SAFETY: Payload was initialized before push and remains valid until `SlotReleaser` drops.
            if let Some(req_ref) = unsafe { (*slot.payload.get()).as_ref() } {
                let _ = self.leader_round(host, ops, req_ref, Some(slot_idx));
            } else {
                self.queue.lock.release(LwMode::Exclusive);
            }
        } else if st == CombState::Cancelled && appliers == 0 {
            let pending = self.detach_oldest_first();
            let mut cancel_list = Vec::new();
            let handoff = self.requeue_list(&pending, &mut cancel_list);
            self.queue.lock.release(LwMode::Exclusive);
            let entries: Vec<(u32, CombState)> = cancel_list
                .into_iter()
                .map(|i| (i, CombState::Retry))
                .collect();
            self.resolve_slots(host, &entries, Some(slot_idx), handoff);
        } else {
            self.queue.lock.release(LwMode::Exclusive);
        }
        self.wait_slot(host, slot_idx, procno, true);
    }

    /// Hand off remaining waiters when an interrupted writer was told to lead (`cancel_lead`).
    fn cancel_lead(&self, host: &dyn ShmHost, slot_idx: u32, procno: u32) {
        let slot = &self.slots[slot_idx as usize];
        self.queue.lock.acquire(LwMode::Exclusive);
        if slot.hdr.state() == CombState::Waiting
            && self.queue.appliers.load(Ordering::Acquire) == 0
        {
            let pending = self.detach_oldest_first();
            let mut cancel_list = Vec::new();
            let rest: Vec<u32> = pending
                .into_iter()
                .filter(|&i| {
                    if i == slot_idx {
                        cancel_list.push(i);
                        false
                    } else {
                        true
                    }
                })
                .collect();
            let handoff = self.requeue_list(&rest, &mut cancel_list);
            self.queue.lock.release(LwMode::Exclusive);
            let entries: Vec<(u32, CombState)> = cancel_list
                .into_iter()
                .map(|i| (i, CombState::Retry))
                .collect();
            self.resolve_slots(host, &entries, Some(slot_idx), handoff);
        } else {
            let _ = slot.hdr.state.compare_exchange(
                CombState::Waiting as u32,
                CombState::Cancelled as u32,
                Ordering::AcqRel,
                Ordering::Acquire,
            );
            self.queue.lock.release(LwMode::Exclusive);
            self.wait_slot(host, slot_idx, procno, false);
        }
    }

    /// CAS `Lead -> Waiting` so a woken follower can lead (`take_lead`).
    #[inline]
    fn take_lead(&self, slot_idx: u32) -> bool {
        let hdr = &self.slots[slot_idx as usize].hdr;
        hdr.state() == CombState::Lead
            && hdr
                .state
                .compare_exchange(
                    CombState::Lead as u32,
                    CombState::Waiting as u32,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                )
                .is_ok()
    }

    /// Park `slot_idx` on the Treiber stack and drive it until `Done` or `Retry` (`park`).
    fn park<O: CombOps<Req>>(
        &self,
        host: &dyn ShmHost,
        ops: &O,
        slot_idx: u32,
        procno: u32,
    ) -> CombState {
        let slot = &self.slots[slot_idx as usize];
        slot.hdr.set_outcome(0, 0);
        slot.hdr
            .state
            .store(CombState::Waiting as u32, Ordering::Release);
        fence(Ordering::Release);
        let mut lead = self.push(slot_idx) == COMB_NONE;
        loop {
            if lead {
                self.leader_parked(host, ops, slot_idx, procno);
            } else {
                self.wait_slot(host, slot_idx, procno, true);
            }
            lead = true;
            if !self.take_lead(slot_idx) {
                break;
            }
            if host.is_cancelled() {
                self.cancel_lead(host, slot_idx, procno);
                break;
            }
        }
        slot.hdr.state()
    }

    /// Submit `req` to the combiner and run it to completion (or cancellation).
    pub fn submit<O: CombOps<Req>>(&self, host: &dyn ShmHost, ops: &O, req: Req) -> CombOutcome {
        let procno = host.my_procno();

        // Fast path: uncontended lock acquisition with no active `apply_unlocked` applier.
        if self.try_lead_now() {
            self.queue.note_uncontended();
            if let Some((result, out)) = self.leader_round(host, ops, &req, None) {
                return CombOutcome::Completed { result, out };
            }
        }

        self.queue.note_contention();

        // Claim a pool slot; if pool is temporarily full, fall back to direct lock acquisition.
        let Some(slot_idx) = self.pool.claim(procno) else {
            self.lock_for_lead();
            let (result, out) = self.leader_round(host, ops, &req, None).unwrap_or((0, 0));
            return CombOutcome::Completed { result, out };
        };

        let slot = &self.slots[slot_idx as usize];
        // SAFETY: We exclusively own `slot_idx` from `CombPool::claim`.
        unsafe {
            *slot.payload.get() = Some(req);
        }
        slot.hdr.procno.store(procno, Ordering::Relaxed);

        struct SlotReleaser<'a, Req: Send + Sync> {
            comb: &'a WaitListCombiner<Req>,
            idx: u32,
        }

        impl<Req: Send + Sync> Drop for SlotReleaser<'_, Req> {
            fn drop(&mut self) {
                let slot = &self.comb.slots[self.idx as usize];
                // SAFETY: Caller only drops `SlotReleaser` once slot is detached/resolved.
                unsafe {
                    *slot.payload.get() = None;
                }
                slot.hdr
                    .state
                    .store(CombState::Free as u32, Ordering::Release);
                self.comb.pool.release(self.idx);
            }
        }

        let slot_guard = SlotReleaser {
            comb: self,
            idx: slot_idx,
        };

        let mut retries = 0u32;
        loop {
            let state = self.park(host, ops, slot_idx, procno);
            if state == CombState::Done {
                let result = slot.hdr.result();
                let out = slot.hdr.out();
                drop(slot_guard);
                return CombOutcome::Completed { result, out };
            }
            if host.is_cancelled() {
                drop(slot_guard);
                return CombOutcome::Cancelled;
            }
            retries = retries.saturating_add(1);
            if retries >= COMB_MAX_RETRIES {
                // SAFETY: `park` returned `Retry`, so the slot is no longer on the stack.
                let req_owned = unsafe { (*slot.payload.get()).take() };
                drop(slot_guard);
                if let Some(r) = req_owned {
                    self.lock_for_lead();
                    let (result, out) = self.leader_round(host, ops, &r, None).unwrap_or((0, 0));
                    return CombOutcome::Completed { result, out };
                }
                return CombOutcome::Cancelled;
            }
            std::thread::yield_now();
        }
    }
}
