//! The lowest virtual block that each backend may still insert into, so that VACUUM knows how far it can go.
//!
//! A relation has a home shard of leases. When that is full, a lease comes from a chunk that is allocated on
//! demand, or from the shard of another relation, which the index then notes.

pub(crate) use crate::abi::consts::SIFT_SHM_TID_LEASES;
use crate::abi::consts::{
    SIFT_SHM_MANIFEST_SLOTS, SIFT_SHM_TID_UNLEASED, SIFT_TID_DYN_MAX_CHUNKS, SIFT_TID_DYN_SHARDS,
    SIFT_TID_LEASE_CLAIMING,
};
use crate::crt::host::shm::{
    loc_hash, sift_shm_host_interrupts_pending, sift_shm_host_my_procno, sift_shm_host_usleep_10,
};
use crate::pg::externs::sift_shm_host_backoff_no_cfi;
use crate::shm::lease::sift_lease_vblock_cursor;
use crate::shm::quar_qset::INVALID_DSA_POINTER;
use crate::shm::segments::{TidArea, lease_table, mapped_lease_table, mapped_tid_table, tid_table};
use core::cell::Cell;
use core::ffi::c_int;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering, fence};
use sift_host::SiftError;
use sift_pg_base::pg::shmem::{CacheLine, ShmGuard, ShmLock};
use sift_shm::{AtomicLocator, RelFileLocator};

const IDLE: u32 = 1 << 30;
const TID_SHARDS: usize = 128;
const TID_PER_SHARD: usize = SIFT_SHM_TID_LEASES / TID_SHARDS;
const UNLEASED_CAP: usize = 1024;
pub(crate) const CHUNK_SLOTS: usize = 64;

/// One backend that may insert into one relation. C reads `lo`.
#[repr(C, align(128))]
#[derive(Debug)]
pub struct CShmTidLease {
    /// 0: free. Else the number of the backend, or `SIFT_TID_LEASE_CLAIMING` while the lease changes hands.
    owner: AtomicU32,
    locator: AtomicLocator,
    lo: AtomicU64,
    seq: AtomicU64,
}
const _: () = assert!(size_of::<CShmTidLease>() == 128);

#[derive(Eq, PartialEq)]
enum Seen {
    Done,
    Retry,
    IdleClaimed,
}

fn this_backend() -> u32 {
    (sift_shm_host_my_procno() as u32).wrapping_add(1)
}

const fn is_idle(owner: u32) -> bool {
    owner != SIFT_TID_LEASE_CLAIMING && owner & IDLE != 0
}

impl CShmTidLease {
    fn change_owner(&self, from: u32, to: u32) -> bool {
        self.owner.compare_exchange(from, to, Ordering::AcqRel, Ordering::Relaxed).is_ok()
    }

    /// Reserves the lease if it is free or idle.
    fn reserve(&self) -> bool {
        let owner = self.owner.load(Ordering::Relaxed);
        (owner == 0 || is_idle(owner)) && self.change_owner(owner, SIFT_TID_LEASE_CLAIMING)
    }

    /// Gives a reserved lease to this backend. Returns its new sequence number.
    fn publish(&self, loc: &RelFileLocator) -> u64 {
        let seq = self.seq.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
        self.locator.store(*loc);
        self.lo.store(0, Ordering::Relaxed);
        fence(Ordering::Release);
        self.owner.store(this_backend(), Ordering::Relaxed);
        seq
    }

    fn retire(&self) {
        fence(Ordering::Release);
        self.owner.store(0, Ordering::Relaxed);
    }

    /// Lowers `floor` to the lowest block of an active lease of `loc`. An idle one is reserved to be retired.
    fn observe(&self, loc: &RelFileLocator, floor: &mut u64) -> Seen {
        let seq = self.seq.load(Ordering::Relaxed);
        fence(Ordering::Acquire);
        let owner = self.owner.load(Ordering::Relaxed);
        if owner == 0 {
            return Seen::Done;
        }
        fence(Ordering::Acquire);
        let mine = self.locator.load() == *loc;
        let lo = self.lo.load(Ordering::Relaxed);
        fence(Ordering::Acquire);
        if owner == SIFT_TID_LEASE_CLAIMING || self.seq.load(Ordering::Relaxed) != seq {
            return Seen::Retry;
        }
        if !mine {
            return Seen::Done;
        }
        if is_idle(owner) {
            return if self.change_owner(owner, SIFT_TID_LEASE_CLAIMING) { Seen::IdleClaimed } else { Seen::Retry };
        }
        *floor = (*floor).min(lo);
        Seen::Done
    }
}

/// Shared memory of its own, all zero at the start.
#[repr(C)]
#[derive(Debug)]
pub(crate) struct TidTable {
    vm_changes: [CacheLine<AtomicU64>; SIFT_SHM_MANIFEST_SLOTS],
    unleased: [AtomicU32; SIFT_SHM_TID_UNLEASED],
    leases: [CShmTidLease; SIFT_SHM_TID_LEASES],
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct UnleasedEntry {
    locator: RelFileLocator,
    count: u32,
}

/// How many backends insert into a relation without a lease: a hash table with open addressing.
#[repr(C)]
#[derive(Debug)]
struct Unleased {
    used: u32,
    entries: [UnleasedEntry; UNLEASED_CAP],
}

impl Unleased {
    fn home(loc: &RelFileLocator) -> usize {
        loc_hash(loc) as usize % UNLEASED_CAP
    }

    /// The entry of `loc`, or the empty one where it belongs.
    fn probe(&self, loc: &RelFileLocator) -> Option<usize> {
        let home = Self::home(loc);
        (0..UNLEASED_CAP)
            .map(|i| (home + i) % UNLEASED_CAP)
            .find(|&at| self.entries[at].count == 0 || self.entries[at].locator == *loc)
    }

    fn has(&self, loc: &RelFileLocator) -> bool {
        self.probe(loc).is_some_and(|at| self.entries[at].count > 0)
    }

    /// False when the table is full. One entry stays empty, so that a search always ends.
    fn add(&mut self, loc: &RelFileLocator, n: u32) -> bool {
        let Some(at) = self.probe(loc) else {
            return false;
        };
        if self.entries[at].count == 0 {
            if self.used as usize >= UNLEASED_CAP - 1 {
                return false;
            }
            self.used += 1;
        }
        self.entries[at] = UnleasedEntry { locator: *loc, count: self.entries[at].count + n };
        true
    }

    /// False when `loc` has no entry.
    fn remove(&mut self, loc: &RelFileLocator, n: u32) -> bool {
        let Some(at) = self.probe(loc).filter(|&at| self.entries[at].count > 0) else {
            return false;
        };
        self.entries[at].count = self.entries[at].count.saturating_sub(n);
        if self.entries[at].count == 0 {
            self.close_gap(at);
            self.used -= 1;
        }
        true
    }

    fn close_gap(&mut self, mut gap: usize) {
        let distance = |from: usize, to: usize| to.wrapping_sub(from) % UNLEASED_CAP;
        let removed = gap;
        for at in (1..UNLEASED_CAP).map(|i| (removed + i) % UNLEASED_CAP) {
            let entry = self.entries[at];
            if entry.count == 0 {
                break;
            }
            if distance(Self::home(&entry.locator), at) >= distance(gap, at) {
                self.entries[gap] = entry;
                self.entries[at].count = 0;
                gap = at;
            }
        }
        self.entries[gap] = UnleasedEntry::default();
    }
}

/// Which leases are not in the home shard of their relation, and who has none. All-zero bytes are valid.
#[repr(C)]
#[derive(Debug)]
pub(crate) struct TidLeaseIndex {
    overflow: [AtomicU32; TID_SHARDS],
    /// 0: the lease is in the home shard of its relation. Else that shard plus 1.
    home_shard: [AtomicU32; SIFT_SHM_TID_LEASES],
    unleased: ShmLock<Unleased>,
    unleased_total: AtomicU32,
    unleased_overflow: AtomicU32,
}

impl TidLeaseIndex {
    /// # Safety
    /// `at` must point to zeroed memory that no other process uses yet.
    pub(crate) unsafe fn init(at: *mut Self, tranche: c_int) {
        // SAFETY: as the caller promises.
        unsafe { ShmLock::init(&raw mut (*at).unleased, tranche, |_| ()) };
    }

    fn clear_home(&self, at: usize) {
        let home = self.home_shard[at].swap(0, Ordering::AcqRel);
        if home > 0 {
            self.overflow[home as usize - 1].fetch_sub(1, Ordering::Relaxed);
        }
    }

    fn count_unleased(&self, loc: &RelFileLocator, delta: i32) {
        let n = delta.unsigned_abs();
        let mut unleased = self.unleased.lock();
        if delta > 0 {
            if !unleased.add(loc, n) {
                self.unleased_overflow.fetch_add(n, Ordering::Relaxed);
            }
            self.unleased_total.fetch_add(n, Ordering::Relaxed);
        } else if delta < 0 {
            if !unleased.remove(loc, n) && self.unleased_overflow.load(Ordering::Relaxed) >= n {
                self.unleased_overflow.fetch_sub(n, Ordering::Relaxed);
            }
            self.unleased_total.fetch_sub(n, Ordering::Relaxed);
        }
    }

    fn has_unleased(&self, loc: &RelFileLocator) -> bool {
        self.unleased_total.load(Ordering::Relaxed) > 0
            && (self.unleased_overflow.load(Ordering::Relaxed) > 0 || self.unleased.lock().has(loc))
    }
}

/// The chunks of leases that one shard allocated.
#[repr(C, align(128))]
#[derive(Debug)]
pub(crate) struct TidChunks {
    grow: ShmLock<()>,
    count: AtomicU32,
    pointers: [AtomicU64; SIFT_TID_DYN_MAX_CHUNKS],
}

impl TidChunks {
    /// # Safety
    /// `at` must point to zeroed memory that no other process uses yet.
    pub(crate) unsafe fn init(at: *mut Self, tranche: c_int) {
        // SAFETY: as the caller promises.
        unsafe { ShmLock::init(&raw mut (*at).grow, tranche, |_| ()) };
    }

    fn get(&self, area: &TidArea, chunk: usize) -> Option<&'static [CShmTidLease; CHUNK_SLOTS]> {
        let pointer = self.pointers[chunk].load(Ordering::Relaxed);
        (pointer != INVALID_DSA_POINTER).then(|| area.chunk(pointer))
    }

    /// No shard gets a new chunk while the result is alive.
    pub(crate) fn stop_growing(&self) -> ShmGuard<'_, ()> {
        self.grow.lock()
    }

    /// Forgets all chunks and returns their pointers.
    pub(crate) fn take_all(&self) -> impl Iterator<Item = u64> {
        let count = self.count.swap(0, Ordering::AcqRel) as usize;
        let taken = self.pointers.iter().take(count).map(|pointer| pointer.swap(INVALID_DSA_POINTER, Ordering::AcqRel));
        taken.filter(|&pointer| pointer != INVALID_DSA_POINTER)
    }
}

/// A lease that this backend holds: where it is, and the sequence number that shows whether it still is.
pub type TidLeaseId = (i32, u64);

const fn chunk_slot(shard: usize, chunk: usize, at: usize) -> i32 {
    (SIFT_SHM_TID_LEASES + (shard * SIFT_TID_DYN_MAX_CHUNKS + chunk) * CHUNK_SLOTS + at) as i32
}

sift_pg_base::pg_backend_local! {
    static CHUNKS_DISABLED: Cell<bool> = const { Cell::new(false) };
}

#[cfg(feature = "testing")]
pub fn sift_tid_dyn_test_disable(disable: bool) {
    CHUNKS_DISABLED.with(|disabled| disabled.set(disable));
}

/// Takes the last free lease and leaves it half claimed, as a backend that dies there would.
#[cfg(feature = "testing")]
pub(crate) fn test_claim_lease() -> Result<Option<usize>, SiftError> {
    let claim = |lease: &CShmTidLease| lease.change_owner(0, SIFT_TID_LEASE_CLAIMING);
    Ok(tid_table()?.and_then(|table| table.leases.iter().rposition(claim)))
}

#[cfg(feature = "testing")]
pub(crate) fn test_free_lease(at: usize) {
    if let Some(table) = mapped_tid_table() {
        table.leases[at].owner.store(0, Ordering::Release);
    }
}

#[cfg(feature = "testing")]
pub(crate) fn test_claimed_leases() -> Result<usize, SiftError> {
    let claimed = |lease: &&CShmTidLease| lease.owner.load(Ordering::Relaxed) == SIFT_TID_LEASE_CLAIMING;
    Ok(tid_table()?.map_or(0, |table| table.leases.iter().filter(claimed).count()))
}

fn acquire_in_chunk(
    leases: &[CShmTidLease; CHUNK_SLOTS],
    shard: usize,
    chunk: usize,
    loc: &RelFileLocator,
) -> Option<TidLeaseId> {
    let from = sift_shm_host_my_procno() as usize * 7;
    let at = (0..CHUNK_SLOTS).map(|i| (from + i) % CHUNK_SLOTS).find(|&at| leases[at].reserve())?;
    Some((chunk_slot(shard, chunk, at), leases[at].publish(loc)))
}

fn acquire_dynamic(area: &TidArea, shard: usize, loc: &RelFileLocator) -> Option<TidLeaseId> {
    let chunks = area.shard(shard);
    let count = chunks.count.load(Ordering::Relaxed) as usize;
    fence(Ordering::Acquire);
    let try_chunk = |i| acquire_in_chunk(chunks.get(area, i)?, shard, i, loc);
    if let Some(lease) = (0..count).find_map(try_chunk) {
        return Some(lease);
    }
    let held = chunks.grow.lock();
    let count = chunks.count.load(Ordering::Relaxed) as usize;
    if let Some(lease) = count.checked_sub(1).and_then(try_chunk) {
        return Some(lease);
    }
    if count >= SIFT_TID_DYN_MAX_CHUNKS {
        return None;
    }
    let (pointer, leases) = area.new_chunk()?;
    let lease = (chunk_slot(shard, count, 0), leases[0].publish(loc));
    chunks.pointers[count].store(pointer, Ordering::Relaxed);
    fence(Ordering::Release);
    chunks.count.store(count as u32 + 1, Ordering::Relaxed);
    drop(held);
    area.note_size();
    Some(lease)
}

pub fn sift_shm_tid_lease_acquire(loc: &RelFileLocator) -> Result<Option<TidLeaseId>, SiftError> {
    let Some(TidTable { leases, .. }) = tid_table()? else { return Ok(None) };
    let index = lease_table()?.map(|table| &table.head.tids);
    let claim = |at: usize, home: u32| {
        if !leases[at].reserve() {
            return None;
        }
        if let Some(index) = index {
            index.clear_home(at);
            if home > 0 {
                index.home_shard[at].store(home, Ordering::Relaxed);
            }
        }
        Some((at as i32, leases[at].publish(loc)))
    };
    let shard = loc_hash(loc) as usize % TID_SHARDS;
    let base = shard * TID_PER_SHARD;
    let from = sift_shm_host_my_procno() as usize * 7 % TID_PER_SHARD;
    if let Some(lease) = (0..TID_PER_SHARD).find_map(|i| claim(base + (from + i) % TID_PER_SHARD, 0)) {
        return Ok(Some(lease));
    }
    let grows = !CHUNKS_DISABLED.with(Cell::get) && shard < SIFT_TID_DYN_SHARDS;
    let area = if grows { TidArea::attach(true)? } else { None };
    if let Some(lease) = area.and_then(|area| acquire_dynamic(&area, shard, loc)) {
        return Ok(Some(lease));
    }
    if let Some(index) = index {
        index.overflow[shard].fetch_add(1, Ordering::Relaxed);
    }
    let (lease, at_home) = (TID_PER_SHARD..SIFT_SHM_TID_LEASES)
        .find_map(|i| {
            let at = (base + from + i) % SIFT_SHM_TID_LEASES;
            let at_home = at / TID_PER_SHARD == shard;
            claim(at, if at_home { 0 } else { shard as u32 + 1 }).map(|lease| (Some(lease), at_home))
        })
        .unwrap_or((None, true));
    if at_home && let Some(index) = index {
        index.overflow[shard].fetch_sub(1, Ordering::Relaxed);
    }
    Ok(lease)
}

/// A lease of this process, which mapped the memory when it took the lease.
fn lease_at(slot: i32) -> Option<&'static CShmTidLease> {
    let slot = usize::try_from(slot).ok()?;
    let Some(rest) = slot.checked_sub(SIFT_SHM_TID_LEASES) else {
        return Some(&mapped_tid_table()?.leases[slot]);
    };
    let (chunk, at) = (rest / CHUNK_SLOTS, rest % CHUNK_SLOTS);
    let shard = chunk / SIFT_TID_DYN_MAX_CHUNKS;
    if shard >= SIFT_TID_DYN_SHARDS {
        return None;
    }
    let area = TidArea::mapped()?;
    Some(&area.shard(shard).get(&area, chunk % SIFT_TID_DYN_MAX_CHUNKS)?[at])
}

pub(crate) fn sift_shm_tid_lease_set(slot: i32, lo: u64) {
    if let Some(lease) = lease_at(slot) {
        lease.lo.store(lo, Ordering::Relaxed);
    }
}

pub(crate) fn sift_shm_tid_lease_idle(slot: i32) {
    if let Some(lease) = lease_at(slot) {
        lease.owner.store(this_backend() | IDLE, Ordering::Relaxed);
    }
}

fn current_lease((slot, seq): TidLeaseId) -> Option<&'static CShmTidLease> {
    lease_at(slot).filter(|lease| lease.seq.load(Ordering::Relaxed) == seq)
}

pub(crate) fn sift_shm_tid_lease_wake(id: TidLeaseId) -> bool {
    current_lease(id).is_some_and(|lease| lease.change_owner(this_backend() | IDLE, this_backend()))
}

pub fn sift_shm_tid_lease_release(id: TidLeaseId) {
    let Some(lease) = current_lease(id) else {
        return;
    };
    let me = this_backend();
    if !lease.change_owner(me, SIFT_TID_LEASE_CLAIMING) && !lease.change_owner(me | IDLE, SIFT_TID_LEASE_CLAIMING) {
        return;
    }
    if (id.0 as usize) < SIFT_SHM_TID_LEASES
        && let Some(table) = mapped_lease_table()
    {
        table.head.tids.clear_home(id.0 as usize);
    }
    lease.retire();
}

/// Counts a backend that found no lease and inserts without one, or one that stopped. False without shared memory.
pub(crate) fn sift_shm_tid_unleased(loc: &RelFileLocator, delta: i32) -> bool {
    let Some(table) = mapped_tid_table() else {
        return false;
    };
    match mapped_lease_table() {
        Some(leases) => leases.head.tids.count_unleased(loc, delta),
        None => {
            table.unleased[loc_hash(loc) as usize % SIFT_SHM_TID_UNLEASED].fetch_add(delta as u32, Ordering::Relaxed);
        }
    }
    true
}

/// Waits until the lease can be read. False when the query was cancelled meanwhile.
fn scan(lease: &CShmTidLease, loc: &RelFileLocator, floor: &mut u64, clear_home: impl FnOnce()) -> bool {
    let mut spins = 0;
    loop {
        match lease.observe(loc, floor) {
            Seen::Done => return true,
            Seen::IdleClaimed => {
                clear_home();
                lease.retire();
                return true;
            }
            Seen::Retry => {}
        }
        if sift_shm_host_interrupts_pending() {
            return false;
        }
        // SAFETY: waits a moment on the backend thread and counts the waits.
        unsafe { sift_shm_host_backoff_no_cfi(&mut spins) };
        if spins >= 10 {
            sift_shm_host_usleep_10();
        }
    }
}

/// The leases in the chunks of a shard. A floor of 0 when they cannot be read. False when cancelled.
fn scan_dynamic(shard: usize, loc: &RelFileLocator, floor: &mut u64) -> Result<bool, SiftError> {
    let Some(chunks) = TidArea::chunks(shard)? else {
        *floor = 0;
        return Ok(true);
    };
    let count = chunks.count.load(Ordering::Relaxed) as usize;
    if count == 0 {
        return Ok(true);
    }
    fence(Ordering::Acquire);
    let area = TidArea::attach(false)?.filter(|_| count <= SIFT_TID_DYN_MAX_CHUNKS);
    for i in 0..count {
        let Some(leases) = area.as_ref().and_then(|area| chunks.get(area, i)) else {
            *floor = 0;
            return Ok(true);
        };
        if !leases.iter().all(|lease| scan(lease, loc, floor, || {})) {
            return Ok(false);
        }
    }
    Ok(true)
}

/// The first virtual block at or above which a backend may still insert, at most `next_vblock`.
/// `None` when it is not known, or when the query was cancelled.
pub fn sift_rs_shm_tid_lease_floor(loc: &RelFileLocator, next_vblock: u64) -> Result<Option<u64>, SiftError> {
    let Some(table) = tid_table()? else { return Ok(None) };
    let index = lease_table()?.map(|table| &table.head.tids);
    let mut floor = next_vblock.min(sift_lease_vblock_cursor(loc)?);
    fence(Ordering::Acquire);
    let hash = loc_hash(loc) as usize;
    if index.is_none_or(|index| index.has_unleased(loc))
        || table.unleased[hash % SIFT_SHM_TID_UNLEASED].load(Ordering::Relaxed) > 0
    {
        floor = 0;
    }
    let shard = hash % TID_SHARDS;
    let home = shard * TID_PER_SHARD..(shard + 1) * TID_PER_SHARD;
    let spilled = index.is_none_or(|index| index.overflow[shard].load(Ordering::Relaxed) != 0);
    let elsewhere = |at: &usize| {
        spilled
            && !home.contains(at)
            && index.is_none_or(|index| index.home_shard[*at].load(Ordering::Relaxed) == shard as u32 + 1)
    };
    let mut read = |at: usize| {
        scan(&table.leases[at], loc, &mut floor, || {
            if let Some(index) = index {
                index.clear_home(at);
            }
        })
    };
    if !home.clone().all(&mut read) || !(0..SIFT_SHM_TID_LEASES).filter(elsewhere).all(&mut read) {
        return Ok(None);
    }
    #[cfg(feature = "testing")]
    {
        let last = SIFT_SHM_TID_LEASES - 1;
        let claiming = table.leases[last].owner.load(Ordering::Relaxed) == SIFT_TID_LEASE_CLAIMING;
        if claiming && !home.contains(&last) && !read(last) {
            return Ok(None);
        }
    }
    Ok(scan_dynamic(shard, loc, &mut floor)?.then_some(floor))
}

/// The number of changes to one stripe of the visibility map, after adding one if `record` is set.
pub fn sift_shm_tid_vm_changes(loc: &RelFileLocator, stripe: u32, record: bool) -> Result<u64, SiftError> {
    let Some(table) = tid_table()? else {
        return Ok(u64::MAX);
    };
    let counter = &table.vm_changes[loc_hash(loc).wrapping_add(stripe) as usize % SIFT_SHM_MANIFEST_SLOTS].0;
    Ok(if record { counter.fetch_add(1, Ordering::Relaxed).wrapping_add(1) } else { counter.load(Ordering::Relaxed) })
}
