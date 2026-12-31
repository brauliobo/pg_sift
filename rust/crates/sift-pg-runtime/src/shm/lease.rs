//! Chunks of generations and virtual blocks, and spare pages, that the backends of a relation share, so that
//! they do not all go to block 0.

use crate::abi::consts::SIFT_LEASE_SLOTS;
use crate::crt::host::cb_sql::lease_fill_exit_cb;
use crate::crt::host::shm::{loc_hash, sift_shm_host_now, track_file};
use crate::crt::host::shm_budget::before_exit;
use crate::pg::externs::sift_shm_host_backoff_no_cfi;
use crate::shm::dhash::DHashCtrl;
use crate::shm::retired::{Retired, RetiredPools, SIFT_LEASE_PAGES};
use crate::shm::segments::lease_table;
use crate::shm::tid::TidLeaseIndex;
use core::cell::Cell;
use core::ffi::{c_int, c_void};
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering, fence};
use sift_host::SiftError;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::shmem::{CacheLine, ShmGuard, ShmLock};
use sift_pg_base::pg::{PgError, check_interrupts, guard};
use sift_shm::slot_math::{LeasePoolWord, lease_claim_shard, lease_probe_slot};
use sift_shm::{AtomicLocator, RelFileLocator};

const SCALE_CAP: u32 = 32768;
const LEASE_PROBES: u32 = 32;
const EVICTING: u32 = u32::MAX;
const CLAIM_SHARDS: usize = crate::abi::consts::SIFT_LEASE_CLAIM_SHARDS;
const GEN_CHUNK: u64 = 1024;
const VBLOCK_CHUNK: u64 = 4096;

/// What a lease hands out. The numbers are those of `SiftLeaseKind` in C.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum LeaseKind {
    Generation,
    VirtualBlock,
}

impl From<u32> for LeaseKind {
    fn from(kind: u32) -> Self {
        if kind == 0 { Self::Generation } else { Self::VirtualBlock }
    }
}

#[repr(C)]
#[derive(Debug)]
struct NumberChunk {
    next: AtomicU64,
    end: AtomicU64,
}

impl NumberChunk {
    fn clear(&self) {
        self.next.store(0, Ordering::Relaxed);
        self.end.store(0, Ordering::Relaxed);
    }

    /// Takes up to `n` numbers, at least `min`: the first one and how many.
    fn take(&self, n: u64, min: u64) -> Option<(u64, u64)> {
        let mut spins = 0;
        loop {
            let end = self.end.load(Ordering::Relaxed);
            fence(Ordering::Acquire);
            let first = self.next.load(Ordering::Relaxed);
            let left = end.checked_sub(first).filter(|&left| left > 0 && left >= min)?;
            let taken = n.min(left);
            if self.next.compare_exchange(first, first + taken, Ordering::AcqRel, Ordering::Relaxed).is_ok() {
                return Some((first, taken));
            }
            backoff(&mut spins);
        }
    }

    fn left(&self) -> u64 {
        let end = self.end.load(Ordering::Relaxed);
        end - self.next.load(Ordering::Relaxed).min(end)
    }

    fn refill(&self, next: u64, end: u64) {
        self.next.store(next, Ordering::Relaxed);
        fence(Ordering::Release);
        self.end.store(end, Ordering::Relaxed);
    }
}

#[repr(C)]
#[derive(Debug)]
struct PagePool {
    /// The claim of the slot, how often the pool was filled since, and which of the pages are in it.
    word: AtomicU64,
    /// The claim of the slot and 1 in the lowest bit while a backend takes pages for the pool.
    filling: AtomicU32,
    pages: [AtomicU32; SIFT_LEASE_PAGES],
}

impl PagePool {
    fn word(&self) -> LeasePoolWord {
        LeasePoolWord(self.word.load(Ordering::Relaxed))
    }

    fn change_filling(&self, from: u32, to: u32) -> bool {
        self.filling.compare_exchange(from, to, Ordering::AcqRel, Ordering::Relaxed).is_ok()
    }
}

/// The lease of one relation. All-zero bytes are valid: a free slot whose lock is not ready yet.
#[repr(C)]
#[derive(Debug)]
pub(crate) struct LeaseSlot {
    /// Even: the slot belongs to `locator`. Odd: it is changing hands.
    seq: AtomicU64,
    locator: AtomicLocator,
    live: AtomicU32,
    lock: ShmLock<()>,
    generations: CacheLine<NumberChunk>,
    virtual_blocks: CacheLine<NumberChunk>,
    pool: CacheLine<PagePool>,
    /// When the slot was last used: of a full probe window the oldest one is given away.
    tick: CacheLine<AtomicU64>,
}

impl LeaseSlot {
    fn chunk(&self, kind: LeaseKind) -> &NumberChunk {
        match kind {
            LeaseKind::Generation => &self.generations,
            LeaseKind::VirtualBlock => &self.virtual_blocks,
        }
    }

    fn is_live(&self) -> bool {
        self.live.load(Ordering::Relaxed) != 0
    }

    /// The sequence number of the slot when it is live and its relation satisfies `wanted`.
    fn owned_by(&self, wanted: impl FnOnce(RelFileLocator) -> bool) -> Option<u64> {
        let seq = self.seq.load(Ordering::Relaxed);
        if seq & 1 != 0 {
            return None;
        }
        fence(Ordering::Acquire);
        let ours = self.is_live() && wanted(self.locator.load());
        fence(Ordering::Acquire);
        (ours && self.seq.load(Ordering::Relaxed) == seq).then_some(seq)
    }

    /// Gives the slot to `loc`, or frees it without one. Needs the lock of the slot.
    fn hand_over(&self, _held: &ShmGuard<'_, ()>, loc: Option<RelFileLocator>, now: i64) -> u64 {
        let seq = self.seq.load(Ordering::Relaxed);
        self.seq.store(seq.wrapping_add(1), Ordering::SeqCst);
        fence(Ordering::Release);
        if let Some(loc) = loc {
            self.locator.store(loc);
        }
        self.live.store(u32::from(loc.is_some()), Ordering::Relaxed);
        self.tick.store(now as u64, Ordering::Relaxed);
        self.generations.clear();
        self.virtual_blocks.clear();
        self.pool.filling.store(0, Ordering::Relaxed);
        let claim = LeasePoolWord::seq_claim(seq.wrapping_add(2));
        self.pool.word.store(LeasePoolWord::pack(u32::from(claim), 0, 0).raw(), Ordering::Relaxed);
        fence(Ordering::Release);
        self.seq.store(seq.wrapping_add(2), Ordering::Relaxed);
        seq.wrapping_add(2)
    }

    /// Takes the pages out of the pool. `None` when it was never filled.
    fn empty_pool(&self) -> Option<Vec<u32>> {
        let word = self.pool.word();
        if word.fills() == 0 {
            return None;
        }
        let empty = LeasePoolWord::pack(word.claim(), word.fills(), 0).raw();
        let mask = LeasePoolWord(self.pool.word.swap(empty, Ordering::AcqRel)).mask();
        Some(bits(mask).map(|bit| self.pool.pages[bit].load(Ordering::Relaxed)).collect())
    }
}

fn bits(mask: u32) -> impl Iterator<Item = usize> {
    (0..SIFT_LEASE_PAGES).filter(move |bit| mask & (1 << bit) != 0)
}

fn backoff(spins: &mut u32) {
    // SAFETY: waits a moment on the backend thread and counts the waits.
    unsafe { sift_shm_host_backoff_no_cfi(spins) };
}

/// The first part of the shared memory of the leases; the slots follow. All-zero bytes are valid.
#[repr(C, align(128))]
#[derive(Debug)]
pub(crate) struct LeaseHead {
    pub(crate) tranche: c_int,
    claims: [CacheLine<ShmLock<()>>; CLAIM_SHARDS],
    retired: RetiredPools,
    pub(crate) tids: TidLeaseIndex,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct LeaseTable {
    pub(crate) head: &'static LeaseHead,
    pub(crate) slots: &'static [LeaseSlot],
    pub(crate) overflow: *mut DHashCtrl,
}

/// A slot and the sequence number that shows whether it still belongs to the relation.
#[derive(Clone, Copy, Debug)]
struct Lease {
    slot: &'static LeaseSlot,
    seq: u64,
}

impl Lease {
    fn is_current(&self) -> bool {
        self.slot.seq.load(Ordering::Relaxed) == self.seq
    }

    fn claim(&self) -> u32 {
        u32::from(LeasePoolWord::seq_claim(self.seq))
    }

    /// The value of `filling` while this backend fills the pool.
    fn filling(&self) -> u32 {
        (self.claim() << 1) | 1
    }

    /// Now and then notes that the slot is in use.
    fn touch(&self) {
        let uses = TICK_USES.with(|uses| uses.replace(uses.get().wrapping_add(1)));
        if uses & 63 == 63 {
            self.slot.tick.store(sift_shm_host_now() as u64, Ordering::Relaxed);
        }
    }

    /// Takes as many pages as `pages` holds, or none.
    fn take_pages(&self, pages: &mut [u32]) -> bool {
        let pool = &self.slot.pool;
        let mut word = pool.word();
        let mut spins = 0;
        loop {
            if (word.mask().count_ones() as usize) < pages.len() || word.claim() != self.claim() {
                return false;
            }
            fence(Ordering::Acquire);
            let mut left = word.mask();
            for (page, bit) in pages.iter_mut().zip(bits(word.mask())) {
                *page = pool.pages[bit].load(Ordering::Relaxed);
                left &= !(1 << bit);
            }
            let next = LeasePoolWord::pack(word.claim(), word.fills(), left).raw();
            match pool.word.compare_exchange_weak(word.raw(), next, Ordering::AcqRel, Ordering::Relaxed) {
                Ok(_) => {
                    self.touch();
                    return true;
                }
                Err(now) => word = LeasePoolWord(now),
            }
            backoff(&mut spins);
        }
    }
}

sift_pg_base::pg_backend_local! {
    static FILLING: Cell<Option<Lease>> = const { Cell::new(None) };
    static TICK_USES: Cell<u32> = const { Cell::new(0) };
}

/// The relation that lost pages for lack of room, or why its pages could not be kept.
type Lost = Result<Option<RelFileLocator>, SiftError>;

impl LeaseTable {
    /// # Safety
    /// `head` and the `nslots` slots at `slots` must be zeroed memory that no other process uses yet.
    pub(crate) unsafe fn init(head: *mut LeaseHead, slots: *mut LeaseSlot, nslots: usize, tranche: c_int) {
        // SAFETY: the caller owns the memory, and zeroed locks and pools are valid.
        unsafe {
            (*head).tranche = tranche;
            for i in 0..CLAIM_SHARDS {
                ShmLock::init(&raw mut (*head).claims[i].0, tranche, |_| ());
            }
            RetiredPools::init(&raw mut (*head).retired, tranche);
            TidLeaseIndex::init(&raw mut (*head).tids, tranche);
            for i in 0..nslots {
                ShmLock::init(&raw mut (*slots.add(i)).lock, tranche, |_| ());
            }
        }
    }

    fn retired(&self) -> Retired {
        Retired { pools: &self.head.retired }
    }

    fn lock_claims(&self, hash: u32) -> ShmGuard<'static, ()> {
        self.head.claims[lease_claim_shard(hash, CLAIM_SHARDS as u32) as usize].lock()
    }

    fn window(&self, hash: u32) -> impl Iterator<Item = &'static LeaseSlot> {
        let slots = self.slots;
        (0..LEASE_PROBES)
            .map(move |p| &slots[lease_probe_slot(hash, slots.len() as u32, CLAIM_SHARDS as u32, p) as usize])
    }

    fn find(&self, loc: &RelFileLocator) -> Option<Lease> {
        self.window(loc_hash(loc)).find_map(|slot| slot.owned_by(|l| l == *loc).map(|seq| Lease { slot, seq }))
    }

    /// Moves the pages of a slot to the retired pools. Returns how many, and the relation that lost pages.
    fn retire(&self, slot: &LeaseSlot) -> (usize, Lost) {
        slot.empty_pool().map_or((0, Ok(None)), |pages| (pages.len(), self.retired().put(slot.locator.load(), &pages)))
    }

    /// Takes a free slot of the window, or the one that was used least recently.
    fn take_slot(&self, loc: &RelFileLocator, now: i64) -> (Option<Lease>, Lost) {
        let (mut best, mut oldest) = (None::<(&LeaseSlot, ShmGuard<'_, ()>)>, u64::MAX);
        for slot in self.window(loc_hash(loc)) {
            let live = slot.is_live();
            let tick = if live { slot.tick.load(Ordering::Relaxed) } else { 0 };
            if tick >= oldest {
                continue;
            }
            let Some(held) = slot.lock.try_lock() else {
                continue;
            };
            if !slot.pool.change_filling(0, EVICTING) {
                continue;
            }
            if let Some((other, _held)) = best.replace((slot, held)) {
                other.pool.filling.store(0, Ordering::Relaxed);
            }
            oldest = tick;
            if !live {
                break;
            }
        }
        let Some((slot, held)) = best else {
            return (None, Ok(None));
        };
        let (_, lost) = self.retire(slot);
        (Some(Lease { slot, seq: slot.hand_over(&held, Some(*loc), now) }), lost)
    }

    fn find_or_claim(&self, loc: &RelFileLocator) -> Result<Option<Lease>, SiftError> {
        if let Some(lease) = self.find(loc) {
            return Ok(Some(lease));
        }
        let now = sift_shm_host_now();
        let (lease, lost) = {
            let _claims = self.lock_claims(loc_hash(loc));
            self.find(loc).map_or_else(|| self.take_slot(loc, now), |lease| (Some(lease), Ok(None)))
        };
        if lease.is_some() {
            track_file(loc);
        }
        note_lost(lost?);
        Ok(lease)
    }

    fn forget(&self, lease: Lease) {
        let held = lease.slot.lock.lock();
        if lease.is_current() {
            lease.slot.hand_over(&held, None, 0);
        }
    }
}

pub fn sift_lease_slot_count(max_backends: i32) -> u32 {
    if max_backends <= 256 {
        SIFT_LEASE_SLOTS as u32
    } else {
        (max_backends as u32).saturating_mul(16).min(SCALE_CAP).next_power_of_two()
    }
}

pub(crate) fn sift_lease_invalidate(loc: &RelFileLocator) -> Result<(), SiftError> {
    let Some(table) = lease_table()? else {
        return Ok(());
    };
    let lease = {
        let _claims = table.lock_claims(loc_hash(loc));
        table.find(loc)
    };
    if let Some(lease) = lease {
        table.forget(lease);
    }
    table.retired().forget(loc)
}

pub(crate) fn sift_lease_invalidate_db(db: u32) -> Result<(), SiftError> {
    let Some(table) = lease_table()? else {
        return Ok(());
    };
    for slot in table.slots {
        if let Some(seq) = slot.owned_by(|loc| loc.db_oid == db) {
            table.forget(Lease { slot, seq });
        }
    }
    table.retired().forget_db(db)
}

/// Takes `n` numbers, at least `min`. `grow` fetches a new chunk from block 0: the first number and how many.
fn take(
    kind: LeaseKind,
    loc: &RelFileLocator,
    (n, min): (u64, u64),
    mut grow: impl FnMut(u64) -> Result<(u64, u64), PgError>,
) -> Result<(u64, u64), PgError> {
    let size = if kind == LeaseKind::Generation { GEN_CHUNK } else { VBLOCK_CHUNK };
    let mut spins = 0;
    loop {
        let Some(lease) = lease_table()?.map_or(Ok(None), |table| table.find_or_claim(loc))? else {
            return grow(n);
        };
        let chunk = lease.slot.chunk(kind);
        if let Some(taken) = chunk.take(n, min) {
            if lease.is_current() {
                lease.touch();
                return Ok(taken);
            }
        } else {
            let _held = lease.slot.lock.lock();
            if lease.is_current() && chunk.left() < min {
                let (first, got) = grow(size.max(n))?;
                let short = got < min;
                chunk.refill(if short { first + got } else { first }, first + got);
                lease.slot.tick.store(sift_shm_host_now() as u64, Ordering::Relaxed);
                if short {
                    return Ok((first, got));
                }
            }
        }
        backoff(&mut spins);
        check_interrupts()?;
    }
}

pub type SiftLeaseGrowFn = unsafe extern "C-unwind" fn(*mut c_void, u64, *mut u64) -> u64;

/// # Safety
/// `loc` and `got` must be valid, and `grow` callable with `arg`.
pub unsafe extern "C" fn sift_lease_take(
    kind: u32,
    loc: *const RelFileLocator,
    n: u64,
    min: u64,
    grow: SiftLeaseGrowFn,
    arg: *mut c_void,
    got: *mut u64,
) -> u64 {
    let taken = |first: &mut u64| {
        // SAFETY: the caller passes a live locator.
        let loc = unsafe { *loc };
        let (number, count) = take(kind.into(), &loc, (n, min), |want| {
            let mut got = 0;
            // SAFETY: the caller passes the function with its argument.
            let first = guard(|| unsafe { grow(arg, want, &raw mut got) })?;
            Ok((first, got))
        })?;
        // SAFETY: the caller passes the place for the count.
        unsafe { *got = count };
        *first = number;
        Ok(())
    };
    // SAFETY: C calls this function, and nothing here needs a destructor when the error is raised.
    unsafe { pg_global::result_out(0, taken) }
}

/// The next number that will be handed out, or `u64::MAX` when there is no chunk.
fn cursor(kind: LeaseKind, loc: &RelFileLocator) -> Result<u64, SiftError> {
    let Some(lease) = lease_table()?.and_then(|table| table.find(loc)) else {
        return Ok(u64::MAX);
    };
    let chunk = lease.slot.chunk(kind);
    let end = chunk.end.load(Ordering::Relaxed);
    fence(Ordering::Acquire);
    let next = if end == 0 { u64::MAX } else { chunk.next.load(Ordering::Relaxed) };
    fence(Ordering::Acquire);
    Ok(if lease.is_current() { next } else { u64::MAX })
}

pub fn sift_lease_vblock_cursor(loc: &RelFileLocator) -> Result<u64, SiftError> {
    cursor(LeaseKind::VirtualBlock, loc)
}

pub fn sift_lease_gen_cursor(loc: &RelFileLocator) -> Result<u64, SiftError> {
    cursor(LeaseKind::Generation, loc)
}

/// The first of `n` numbers in a row, when a chunk has as many left.
fn take_numbers(kind: LeaseKind, loc: &RelFileLocator, n: u64) -> Result<Option<u64>, SiftError> {
    let Some(lease) = lease_table()?.and_then(|table| table.find(loc)) else {
        return Ok(None);
    };
    Ok(lease.slot.chunk(kind).take(n, n).filter(|_| lease.is_current()).map(|(first, _)| first))
}

pub fn lease_generations_take(loc: &RelFileLocator, n: u64) -> Result<Option<u64>, SiftError> {
    take_numbers(LeaseKind::Generation, loc, n)
}

/// # Safety
/// `loc` and `first` must be valid.
pub unsafe extern "C" fn sift_lease_take_try(kind: u32, loc: *const RelFileLocator, n: u64, first: *mut u64) -> bool {
    let take = |found: &mut bool| {
        // SAFETY: the caller passes a live locator.
        if let Some(number) = take_numbers(kind.into(), unsafe { &*loc }, n)? {
            // SAFETY: the caller passes the place for the number.
            unsafe { *first = number };
            *found = true;
        }
        Ok(())
    };
    // SAFETY: C calls this function, and nothing here needs a destructor when the error is raised.
    unsafe { pg_global::result_out(false, take) }
}

#[cfg(feature = "testing")]
pub fn sift_lease_vblock_forget(loc: &RelFileLocator) -> Result<(), SiftError> {
    if let Some(lease) = lease_table()?.and_then(|table| table.find(loc)) {
        let chunk = &lease.slot.virtual_blocks;
        chunk.next.store(chunk.end.load(Ordering::Relaxed), Ordering::Relaxed);
    }
    Ok(())
}

/// Gives the slot of `loc` away. Returns how many pages went to the retired pools, or -1.
#[cfg(feature = "testing")]
pub fn sift_lease_test_evict(loc: &RelFileLocator) -> Result<i32, SiftError> {
    let Some(table) = lease_table()? else {
        return Ok(-1);
    };
    let (mut evicted, mut lost) = (-1, Ok(None));
    {
        let _claims = table.lock_claims(loc_hash(loc));
        if let Some(lease) = table.find(loc) {
            let held = lease.slot.lock.lock();
            if lease.is_current() && lease.slot.pool.change_filling(0, EVICTING) {
                let (pages, loser) = table.retire(lease.slot);
                (evicted, lost) = (pages as i32, loser);
                lease.slot.hand_over(&held, None, 0);
            }
        }
    }
    note_lost(lost?);
    Ok(evicted)
}

/// # Safety
/// `loc` must be valid and `blks` must have room for `n` blocks.
pub unsafe extern "C" fn sift_lease_page_take(loc: *const RelFileLocator, blks: *mut u32, n: i32) -> bool {
    let take = |taken: &mut bool| {
        // SAFETY: as the caller promises.
        let (loc, pages) = unsafe { (&*loc, sift_pg_base::guard::opt_slice_mut(blks, n.max(0) as usize)) };
        *taken = lease_pages_take(loc, pages)?;
        Ok(())
    };
    // SAFETY: C calls this function, and nothing here needs a destructor when the error is raised.
    unsafe { pg_global::result_out(false, take) }
}

/// Fills `pages` from the pool of `loc`, or takes none.
pub fn lease_pages_take(loc: &RelFileLocator, pages: &mut [u32]) -> Result<bool, SiftError> {
    Ok(lease_table()?.and_then(|table| table.find(loc)).is_some_and(|lease| lease.take_pages(pages)))
}

pub(crate) fn sift_rs_lease_fill_exit() {
    if let Some(lease) = FILLING.with(Cell::take) {
        lease.slot.pool.change_filling(lease.filling(), 0);
    }
}

/// Reserves the empty pool of `loc` for this backend to fill. Returns whether pages were lost before.
pub fn sift_lease_page_room(loc: &RelFileLocator) -> Result<Option<bool>, SiftError> {
    let Some(lease) = lease_table()?.map_or(Ok(None), |table| table.find_or_claim(loc))? else {
        return Ok(None);
    };
    // SAFETY: the callback ignores its arguments.
    unsafe { before_exit(lease_fill_exit_cb, 0)? };
    let pool = &lease.slot.pool;
    if pool.word().mask() != 0 || !pool.change_filling(0, lease.filling()) {
        return Ok(None);
    }
    let word = pool.word();
    if word.mask() != 0 || !lease.is_current() {
        pool.change_filling(lease.filling(), 0);
        return Ok(None);
    }
    FILLING.with(|filling| filling.set(Some(lease)));
    Ok(Some(word.fills() == 0))
}

pub fn sift_lease_page_recovered() {
    if let Some(lease) = FILLING.with(Cell::get) {
        let pool = &lease.slot.pool;
        pool.word.store(LeasePoolWord::pack(pool.word().claim(), 1, 0).raw(), Ordering::Relaxed);
    }
}

/// Puts pages into the pool that this backend reserved and ends the reservation. Returns how many it kept.
pub fn sift_lease_page_fill(pages: &[u32]) -> usize {
    let Some(lease) = FILLING.with(Cell::take) else {
        return 0;
    };
    let pool = &lease.slot.pool;
    let _held = lease.slot.lock.lock();
    let mut kept = 0;
    if !pages.is_empty() && lease.is_current() {
        let mut word = pool.word();
        let mut fresh = 0;
        for (&page, bit) in pages.iter().zip(bits(!word.mask())) {
            pool.pages[bit].store(page, Ordering::Relaxed);
            fresh |= 1 << bit;
            kept += 1;
        }
        let mut spins = 0;
        while fresh != 0 {
            let next = LeasePoolWord::pack(word.claim(), word.fills_next(), word.mask() | fresh).raw();
            match pool.word.compare_exchange_weak(word.raw(), next, Ordering::AcqRel, Ordering::Relaxed) {
                Ok(_) => break,
                Err(now) => word = LeasePoolWord(now),
            }
            backoff(&mut spins);
        }
        lease.slot.tick.store(sift_shm_host_now() as u64, Ordering::Relaxed);
    }
    pool.change_filling(lease.filling(), 0);
    kept
}

/// Takes all pages of the pool of `loc`, one by one, while no backend can claim its slot.
pub fn sift_lease_page_drain(loc: &RelFileLocator, pages: &mut [u32; SIFT_LEASE_PAGES]) -> Result<usize, SiftError> {
    let Some(table) = lease_table()? else {
        return Ok(0);
    };
    let _claims = table.lock_claims(loc_hash(loc));
    let taken = |page: &mut u32| table.find(loc).is_some_and(|lease| lease.take_pages(core::slice::from_mut(page)));
    Ok(pages.iter_mut().map(taken).take_while(|&taken| taken).count())
}

/// Takes the pages that an evicted slot of `loc` left behind. `None` when there are none.
pub fn sift_lease_retired_drain(
    loc: &RelFileLocator,
    pages: &mut [u32; SIFT_LEASE_PAGES],
) -> Result<Option<usize>, SiftError> {
    lease_table()?.map_or(Ok(None), |table| table.retired().take(loc, pages))
}

/// The free space map finds the pages again that a pool lost.
fn note_lost(loc: Option<RelFileLocator>) {
    if let Some(at) = loc {
        sift_pg_f2_storage::manifest::fsm::rt_sweep::sift_fsm_note_orphans(&crate::crt::CRelFileLocator {
            spc_oid: at.spc_oid,
            db_oid: at.db_oid,
            rel_number: at.rel_number,
        });
    }
}
