//! The table in shared memory of the partitions whose writers share a slab.

use core::cell::RefCell;
use core::ffi::c_int;
use core::ops::Deref;
use core::ptr::NonNull;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering, fence};

use sift_abi::HostRel;
use sift_abi::ffi::CRelFileLocator;
use sift_abi::handles::SiftL0HotTable;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_f2_l0::l0_wire::{L0ShardDirData, SIFT_L0_FLUSH_RUNNING, SIFT_L0_SHARD_ABS_MAX, shard_dir_flush_want};
use sift_host::SiftError;
use sift_pg_base::pg::lwlock::{LwLock, Tranche};
use sift_shm::{AtomicLocator, RelFileLocator};

use crate::f2::manifest::fsm::lease;
use crate::f2::storage::abi::consts::SIFT_L0_TABLE_HOT_OFF;
use crate::f2::storage::common::corrupt_err;
use crate::f2::storage::l0::ops::pg::calls;
use crate::f2::storage::l0::ops::pg::pages::SlabPages;
use crate::f2::storage::l0::ops::{
    SIFT_L0_FLUSH_ASYNC, SIFT_L0_FLUSH_NONE, SIFT_L0_FLUSH_NOW, SIFT_L0_FLUSH_QUEUED, slab_flush_rows,
};
use crate::f2::storage::root::stor::{sift_f2d_part_stripe_lock, sift_f2d_part_stripe_unlock};

const HOT_SLOTS: usize = 2048;
const HOT_PROBES: usize = 32;
const SLABS_OFF: usize = 128;
const HELD_MAX: usize = 8;

sift_pg_base::pg_backend_local! {
    static HELD: RefCell<Vec<&'static HotSlab>> = const { RefCell::new(Vec::new()) };
}

/// The slab of a partition whose writers share it; `SiftL0ShardShm` in C.
#[repr(C, align(128))]
#[derive(Debug)]
pub struct HotSlab {
    locator: AtomicLocator,
    part_id: AtomicU64,
    write_epoch: AtomicU64,
    dir_blk: AtomicU32,
    nshards: AtomicU32,
    tail: [AtomicU32; SIFT_L0_SHARD_ABS_MAX],
    flush_wanted: AtomicU32,
    claimed: AtomicU32,
    heapref: AtomicU32,
    active: AtomicU32,
}
const _: () = assert!(size_of::<HotSlab>() == 128);

fn key_hash(at: &RelFileLocator, part_id: u64) -> usize {
    let file = (u64::from(at.rel_number) << 32) | u64::from(at.db_oid);
    let mut hash = file ^ part_id.wrapping_mul(0x9e37_79b9_7f4a_7c15);
    hash ^= hash >> 33;
    hash = hash.wrapping_mul(0xff51_afd7_ed55_8ccd);
    hash ^= hash >> 33;
    hash as u32 as usize
}

impl HotSlab {
    fn init(&self) {
        for (field, value) in [
            (&self.dir_blk, INVALID_BLOCK_NUMBER),
            (&self.nshards, 0),
            (&self.flush_wanted, SIFT_L0_FLUSH_NONE),
            (&self.claimed, 0),
            (&self.heapref, 0),
            (&self.active, 0),
        ] {
            field.store(value, Ordering::Relaxed);
        }
        self.tail.iter().for_each(|tail| tail.store(INVALID_BLOCK_NUMBER, Ordering::Relaxed));
        self.write_epoch.store(0, Ordering::Relaxed);
    }

    fn is_of(&self, at: &RelFileLocator, part_id: u64) -> bool {
        self.part_id.load(Ordering::Relaxed) == part_id && self.locator.load() == *at
    }

    /// Pins the entry while it is still the claim `claim`.
    fn pin(&self, claim: u32) -> bool {
        self.active.fetch_add(1, Ordering::SeqCst);
        let same = self.claimed.load(Ordering::SeqCst) == claim;
        if !same {
            self.unpin();
        }
        same
    }

    fn unpin(&self) {
        self.active.fetch_sub(1, Ordering::SeqCst);
    }

    /// Gives an entry that nobody has pinned to another partition. An odd claim keeps others from pinning it.
    fn give_to(&self, at: &RelFileLocator, part_id: u64) -> bool {
        let claim = self.claimed.load(Ordering::Relaxed);
        self.claimed.store(claim | 1, Ordering::SeqCst);
        if self.active.load(Ordering::SeqCst) != 0 {
            self.claimed.store(claim, Ordering::Release);
            return false;
        }
        self.dir_blk.store(INVALID_BLOCK_NUMBER, Ordering::Relaxed);
        self.flush_wanted.store(SIFT_L0_FLUSH_NONE, Ordering::Relaxed);
        self.locator.store(*at);
        self.part_id.store(part_id, Ordering::Relaxed);
        fence(Ordering::Release);
        self.claimed.store(claim.wrapping_add(2).max(2), Ordering::Release);
        true
    }

    /// The directory that writers use, or the invalid block while they cannot.
    pub(crate) fn dir_blk(&self) -> u32 {
        self.dir_blk.load(Ordering::Relaxed)
    }

    pub(crate) fn is_open(&self) -> bool {
        self.dir_blk() != INVALID_BLOCK_NUMBER
    }

    pub(crate) fn holds_refs(&self) -> bool {
        self.heapref.load(Ordering::Relaxed) != 0
    }

    pub(crate) fn holders(&self) -> u32 {
        self.active.load(Ordering::Relaxed)
    }

    pub(crate) fn tail(&self, shard: usize) -> u32 {
        self.tail[shard].load(Ordering::Relaxed)
    }

    pub(crate) fn set_tail(&self, shard: usize, blk: u32) {
        self.tail[shard].store(blk, Ordering::Release);
    }

    pub(crate) fn note_write(&self) {
        self.write_epoch.fetch_add(1, Ordering::AcqRel);
    }

    /// Lets writers use the directory `dir` at `dir_blk`.
    pub(crate) fn install(&self, dir_blk: u32, dir: &L0ShardDirData) {
        for (tail, &blk) in self.tail.iter().zip(&dir.slab_tail) {
            tail.store(blk, Ordering::Relaxed);
        }
        self.nshards.store(u32::from(dir.nshards), Ordering::Relaxed);
        self.heapref.store(u32::from(dir.is_heapref()), Ordering::Relaxed);
        fence(Ordering::SeqCst);
        self.dir_blk.store(dir_blk, Ordering::Release);
    }

    pub(crate) fn lock_shards(&self) -> ShardLocks {
        let nshards = self.nshards.load(Ordering::Relaxed);
        ShardLocks::take(&self.locator.load(), self.part_id.load(Ordering::Relaxed), nshards)
    }

    /// How often writers changed the slab.
    pub(crate) fn epoch(&self) -> u64 {
        let _locks = self.lock_shards();
        self.write_epoch.load(Ordering::Relaxed)
    }

    /// Keeps writers from the slab, unless they changed it since `epoch`. Returns whether it did.
    pub(crate) fn pause(&self, epoch: Option<u64>) -> bool {
        let _locks = self.lock_shards();
        let same = epoch.is_none_or(|epoch| epoch == self.write_epoch.load(Ordering::Relaxed));
        if same {
            self.resume(INVALID_BLOCK_NUMBER);
        }
        same
    }

    /// Lets writers use the directory at `dir_blk` again.
    pub(crate) fn resume(&self, dir_blk: u32) {
        fence(Ordering::SeqCst);
        self.dir_blk.store(dir_blk, Ordering::SeqCst);
    }

    /// Lets writers use the directory at `dir_blk` as it is on disk, unless they use it already.
    pub(crate) fn sync(&self, pages: &SlabPages<'_>, dir_blk: u32) -> Result<(), SiftError> {
        if self.dir_blk() == dir_blk {
            return Ok(());
        }
        let _locks = self.is_open().then(|| {
            fence(Ordering::Acquire);
            self.lock_shards()
        });
        if self.dir_blk() != dir_blk {
            self.install(dir_blk, &pages.read(dir_blk)?.directory()?);
        }
        Ok(())
    }

    pub(crate) fn flush_wanted(&self) -> u32 {
        self.flush_wanted.load(Ordering::Relaxed)
    }

    pub(crate) fn want_no_flush(&self) {
        self.flush_wanted.store(SIFT_L0_FLUSH_NONE, Ordering::Relaxed);
    }

    /// Takes the wish for a flush from `from` to `to`, unless somebody else has changed it.
    pub(crate) fn change_flush(&self, from: u32, to: u32) -> bool {
        self.flush_wanted.compare_exchange(from, to, Ordering::SeqCst, Ordering::Relaxed).is_ok()
    }

    fn raise_flush(&self, want: u32) -> u32 {
        let raised = self.flush_wanted.try_update(Ordering::AcqRel, Ordering::Relaxed, |now| {
            (now < SIFT_L0_FLUSH_RUNNING && want > now).then_some(want)
        });
        raised.unwrap_or_else(|now| now)
    }

    /// Asks for a flush when the shards of `dir` hold enough; `limit` is the number of pages which cannot wait.
    pub(crate) fn note_flush(&self, dir: &L0ShardDirData, limit: u32) {
        let nshards = usize::from(dir.nshards);
        self.raise_flush(shard_dir_flush_want(nshards, &dir.slab_rows, &dir.slab_pages, limit, slab_flush_rows()));
    }

    /// Asks for a flush again, also when one is queued already.
    pub(crate) fn queue_flush_again(&self) {
        if self.raise_flush(SIFT_L0_FLUSH_ASYNC) == SIFT_L0_FLUSH_QUEUED {
            self.change_flush(SIFT_L0_FLUSH_QUEUED, SIFT_L0_FLUSH_ASYNC);
        }
    }

    /// Takes over the flush that a writer has to do now.
    pub(crate) fn start_flush(&self) -> bool {
        self.change_flush(SIFT_L0_FLUSH_NOW, SIFT_L0_FLUSH_RUNNING)
    }
}

/// The locks of the shards of a slab: nobody writes to them until this is dropped.
#[derive(Debug)]
pub(crate) struct ShardLocks(Vec<u32>);

impl ShardLocks {
    fn take(at: &RelFileLocator, part_id: u64, nshards: u32) -> Self {
        let at = CRelFileLocator { spc_oid: at.spc_oid, db_oid: at.db_oid, rel_number: at.rel_number };
        let shards = 0..nshards.min(SIFT_L0_SHARD_ABS_MAX as u32);
        // SAFETY: the function reads the locator.
        let stripe =
            |shard| unsafe { (crate::host::bindings().crt.sift_part_shard_stripe)(&raw const at, part_id, shard) };
        let mut stripes: Vec<_> = shards.map(stripe).collect();
        stripes.sort_unstable();
        stripes.dedup();
        // SAFETY: these are stripes of the table of partitions.
        stripes.iter().for_each(|&stripe| unsafe { sift_f2d_part_stripe_lock(stripe) });
        Self(stripes)
    }
}

impl Drop for ShardLocks {
    fn drop(&mut self) {
        // SAFETY: this value has the locks.
        self.0.iter().rev().for_each(|&stripe| unsafe { sift_f2d_part_stripe_unlock(stripe) });
    }
}

/// An entry of the table that stays with its partition until this is dropped.
#[derive(Debug)]
pub(crate) struct HeldHotSlab(&'static HotSlab);

impl HeldHotSlab {
    /// Takes over a pin of the entry.
    fn keep(slab: &'static HotSlab) -> Result<Self, SiftError> {
        HELD.with_borrow_mut(|held| {
            if held.len() >= HELD_MAX {
                slab.unpin();
                return Err(corrupt_err(format!(
                    "sift: a backend holds at most {HELD_MAX} entries of the hot partitions"
                )));
            }
            held.push(slab);
            Ok(Self(slab))
        })
    }
}

impl Deref for HeldHotSlab {
    type Target = HotSlab;

    fn deref(&self) -> &HotSlab {
        self.0
    }
}

impl Drop for HeldHotSlab {
    fn drop(&mut self) {
        let found = HELD.with_borrow_mut(|held| {
            let at = held.iter().rposition(|&slab| core::ptr::eq(slab, self.0));
            at.map(|at| held.swap_remove(at))
        });
        if let Some(slab) = found {
            slab.unpin();
        }
    }
}

pub extern "C" fn sift_r3_l0_hot_release_held_on_exit() {
    HELD.with_borrow_mut(|held| held.drain(..).for_each(HotSlab::unpin));
}

/// The table, with what the group commit of its shards needs.
#[derive(Copy, Clone, Debug)]
pub(crate) struct HotTable(NonNull<SiftL0HotTable>);

impl HotTable {
    /// `None` without shared memory.
    pub(crate) fn get() -> Result<Option<Self>, SiftError> {
        Ok(calls::hot_table()?.map(Self))
    }

    pub(crate) const fn group_commit(self) -> NonNull<SiftL0HotTable> {
        self.0
    }

    const fn head(self) -> NonNull<SiftL0HotTable> {
        // SAFETY: the table is behind the group commit in the same piece of shared memory.
        unsafe { self.0.byte_add(SIFT_L0_TABLE_HOT_OFF) }
    }

    fn probes(self, at: &RelFileLocator, part_id: u64) -> impl Iterator<Item = &'static HotSlab> {
        // SAFETY: the table stays as long as the server runs, and all fields of an entry are atomic.
        let slabs = unsafe { &*self.head().as_ptr().byte_add(SLABS_OFF).cast::<[HotSlab; HOT_SLOTS]>() };
        let first = key_hash(at, part_id);
        (first..first + HOT_PROBES).map(move |slot| &slabs[slot % HOT_SLOTS])
    }

    /// The entry of the partition when it has one.
    pub(crate) fn find(self, rel: &HostRel, part_id: u64) -> Result<Option<HeldHotSlab>, SiftError> {
        let at = lease::locator(rel);
        for slab in self.probes(&at, part_id) {
            let claim = slab.claimed.load(Ordering::Acquire);
            if claim == 0 {
                break;
            }
            fence(Ordering::Acquire);
            if claim & 1 == 0 && slab.is_of(&at, part_id) {
                return if slab.pin(claim) { HeldHotSlab::keep(slab).map(Some) } else { Ok(None) };
            }
        }
        Ok(None)
    }

    /// The entry of the partition, or one that it gets now. `None` when others need all those it could have.
    pub(crate) fn claim(self, rel: &HostRel, part_id: u64) -> Result<Option<HeldHotSlab>, SiftError> {
        self.claim_slab(rel, part_id).map(HeldHotSlab::keep).transpose()
    }

    fn claim_slab(self, rel: &HostRel, part_id: u64) -> Option<&'static HotSlab> {
        let at = lease::locator(rel);
        // SAFETY: the table begins with its lock.
        let _claims = unsafe { LwLock::from_ptr(self.head().as_ptr().cast()) }.map(LwLock::lock);
        let (mut cold, mut idle) = (None, None);
        let mut own = None;
        for slab in self.probes(&at, part_id) {
            if slab.claimed.load(Ordering::Relaxed) == 0 {
                cold = cold.or(Some(slab));
                break;
            }
            if slab.is_of(&at, part_id) {
                own = Some(slab);
                break;
            }
            if slab.holders() == 0 {
                let free = if slab.is_open() { &mut idle } else { &mut cold };
                *free = free.or(Some(slab));
            }
        }
        let slab = own.or_else(|| [cold, idle].into_iter().flatten().find(|slab| slab.give_to(&at, part_id)))?;
        slab.active.fetch_add(1, Ordering::SeqCst);
        Some(slab)
    }
}

/// # Safety
/// `table` has room for the table, which nobody else uses yet.
pub extern "C" fn sift_l0_hot_init(table: &mut SiftL0HotTable, tranche: c_int) {
    let table = core::ptr::from_mut(table);
    // SAFETY: as the caller promises; shared memory begins as zeros.
    let (lock, slabs) =
        unsafe { (LwLock::from_ptr(table.cast()), &*table.byte_add(SLABS_OFF).cast::<[HotSlab; HOT_SLOTS]>()) };
    if let Some(lock) = lock {
        lock.init(Tranche::from_id(tranche));
    }
    slabs.iter().for_each(HotSlab::init);
}
