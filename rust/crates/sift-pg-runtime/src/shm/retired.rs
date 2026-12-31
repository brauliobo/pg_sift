//! Pages of the meta pool of a relation whose lease slot was given away, kept until somebody takes them back.

use crate::crt::host::shm::loc_hash;
use crate::shm::dhash::{sift_shm_dhash_delete, sift_shm_dhash_delete_if, sift_shm_dhash_mutate, sift_shm_dhash_take};
use crate::shm::segments::retired_overflow;
use core::ffi::{c_int, c_void};
use core::ptr;
use core::sync::atomic::{AtomicU32, Ordering};
use sift_pg_base::pg::shmem::{CacheLine, ShmLock};
use sift_pg_base::zero::FromZeros;
use sift_shm::RelFileLocator;
use sift_shm::slot_math::{RETIRED_LEASE_PAGES, RETIRED_SLOTS, retired_hash64, retired_shard_of, retired_slot_index};

pub const SIFT_LEASE_PAGES: usize = RETIRED_LEASE_PAGES;
const POOL_SHARDS: usize = crate::abi::consts::SIFT_RETIRED_SHARDS;
const POOL_PER_SHARD: usize = RETIRED_SLOTS / POOL_SHARDS;
const POOL_PROBES: usize = 32;

#[repr(C)]
#[derive(Clone, Copy, Debug)]
struct Pool {
    locator: RelFileLocator,
    /// Below 0: the pool is free.
    n: i32,
    stamp: u32,
    pages: [u32; SIFT_LEASE_PAGES],
}

impl Pool {
    fn of(&self, loc: &RelFileLocator) -> bool {
        self.n >= 0 && self.locator == *loc
    }

    fn held(&self) -> &[u32] {
        &self.pages[..self.n.max(0) as usize]
    }

    fn put(&mut self, loc: RelFileLocator, pages: &[u32], stamp: u32) {
        (self.locator, self.n, self.stamp) = (loc, 0, stamp);
        append(&mut self.n, &mut self.pages, pages);
    }
}

/// Adds the pages that fit. False when some did not.
fn append(n: &mut i32, held: &mut [u32; SIFT_LEASE_PAGES], pages: &[u32]) -> bool {
    let from = *n as usize;
    let keep = pages.len().min(SIFT_LEASE_PAGES - from);
    held[from..from + keep].copy_from_slice(&pages[..keep]);
    *n += keep as i32;
    keep == pages.len()
}

#[repr(C)]
#[derive(Debug)]
struct Shard {
    seq: u32,
    pools: [Pool; POOL_PER_SHARD],
}

/// All-zero bytes are valid; [`init`](Self::init) marks the pools as free.
#[repr(C)]
#[derive(Debug)]
pub(crate) struct RetiredPools {
    shards: [CacheLine<ShmLock<Shard>>; POOL_SHARDS],
    count: AtomicU32,
    overflow_count: AtomicU32,
}

/// The pools together with the hash table for relations that found no free pool.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Retired {
    pub(crate) pools: &'static RetiredPools,
    pub(crate) overflow: *mut u8,
}

#[repr(C)]
pub(crate) struct Overflow {
    n: i32,
    pages: [u32; SIFT_LEASE_PAGES],
}
sift_pg_base::from_zeros!(Overflow);

struct OverflowPut<'a> {
    count: &'a AtomicU32,
    pages: &'a [u32],
    fits: bool,
}

unsafe extern "C" fn overflow_put_cb(value: *mut c_void, created: bool, arg: *mut c_void) {
    // SAFETY: the table holds `Overflow` values and passes the argument of `Retired::put` through.
    let (value, put) = unsafe { (&mut *value.cast::<Overflow>(), &mut *arg.cast::<OverflowPut<'_>>()) };
    if created {
        value.n = 0;
        put.count.fetch_add(1, Ordering::Relaxed);
    }
    put.fits = append(&mut value.n, &mut value.pages, put.pages);
}

unsafe extern "C" fn overflow_of_db(key: *const c_void, _value: *const c_void, arg: *mut c_void) -> bool {
    // SAFETY: the keys are locators, and the argument is the database of `Retired::forget_db`.
    unsafe { (*key.cast::<RelFileLocator>()).db_oid == arg.cast::<u32>().read() }
}

impl RetiredPools {
    /// # Safety
    /// `at` must point to zeroed memory that no other process uses yet.
    pub(crate) unsafe fn init(at: *mut Self, tranche: c_int) {
        for i in 0..POOL_SHARDS {
            // SAFETY: the shard is part of the memory of the caller.
            unsafe {
                ShmLock::init(&raw mut (*at).shards[i].0, tranche, |shard| {
                    shard.pools.iter_mut().for_each(|pool| pool.n = -1);
                });
            }
        }
    }
}

impl Retired {
    fn shard(&self, hash: u32) -> &'static ShmLock<Shard> {
        &self.pools.shards[retired_shard_of(hash, POOL_SHARDS)].0
    }

    fn has_overflow(&self) -> bool {
        self.pools.overflow_count.load(Ordering::Relaxed) > 0
    }

    /// Keeps `pages` of `loc`. Returns the relation that lost pages for lack of room.
    pub(crate) fn put(&self, loc: RelFileLocator, pages: &[u32]) -> Option<RelFileLocator> {
        let hash = loc_hash(&loc);
        {
            let mut shard = self.shard(hash).lock();
            let shard = &mut *shard;
            let slots = (0..POOL_PROBES).map(|p| retired_slot_index(hash, POOL_SHARDS, p) % POOL_PER_SHARD);
            let (mut same, mut free, mut empty) = (None, None, None::<usize>);
            for i in slots {
                let pool = &shard.pools[i];
                if pool.of(&loc) {
                    same = Some(i);
                    break;
                }
                if pool.n < 0 {
                    free = free.or(Some(i));
                } else if pool.n == 0
                    && empty.is_none_or(|e| (pool.stamp.wrapping_sub(shard.pools[e].stamp) as i32) < 0)
                {
                    empty = Some(i);
                }
            }
            if same.or(free).or(empty).is_some() {
                shard.seq = shard.seq.wrapping_add(1);
            }
            if let Some(i) = same {
                let pool = &mut shard.pools[i];
                pool.stamp = shard.seq;
                return (!append(&mut pool.n, &mut pool.pages, pages)).then_some(loc);
            }
            if let Some(i) = free {
                shard.pools[i].put(loc, pages, shard.seq);
                self.pools.count.fetch_add(1, Ordering::Relaxed);
                return None;
            }
            if let Some(i) = empty {
                let lost = shard.pools[i].locator;
                shard.pools[i].put(loc, pages, shard.seq);
                return Some(lost);
            }
        }
        let table = retired_overflow(self.overflow, true);
        if table.is_null() {
            return Some(loc);
        }
        let mut put = OverflowPut { count: &self.pools.overflow_count, pages, fits: false };
        // SAFETY: the table is attached, the key is a locator, and the callback gets `put` back.
        let stored = unsafe {
            sift_shm_dhash_mutate(
                table,
                (&raw const loc).cast(),
                retired_hash64(&loc),
                true,
                Some(overflow_put_cb),
                (&raw mut put).cast(),
                ptr::null_mut(),
            )
        };
        (!stored || !put.fits).then_some(loc)
    }

    /// Takes the pages of `loc` into `out` and returns how many. `None` when nothing is kept for it.
    pub(crate) fn take(&self, loc: &RelFileLocator, out: &mut [u32; SIFT_LEASE_PAGES]) -> Option<usize> {
        if let Some(pool) = self.take_pool(loc) {
            out[..pool.held().len()].copy_from_slice(pool.held());
            return Some(pool.held().len());
        }
        let table = if self.has_overflow() { retired_overflow(self.overflow, false) } else { ptr::null_mut() };
        if table.is_null() {
            return None;
        }
        let mut value: Overflow = FromZeros::new_zeroed();
        // SAFETY: the table is attached, the key is a locator and its values are `Overflow`.
        let found = unsafe {
            sift_shm_dhash_take(table, ptr::from_ref(loc).cast(), retired_hash64(loc), (&raw mut value).cast())
        };
        if !found {
            return None;
        }
        self.pools.overflow_count.fetch_sub(1, Ordering::Relaxed);
        *out = value.pages;
        Some(value.n.max(0) as usize)
    }

    fn take_pool(&self, loc: &RelFileLocator) -> Option<Pool> {
        if self.pools.count.load(Ordering::Relaxed) == 0 {
            return None;
        }
        let hash = loc_hash(loc);
        let mut shard = self.shard(hash).lock();
        let at = (0..POOL_PROBES)
            .map(|p| retired_slot_index(hash, POOL_SHARDS, p) % POOL_PER_SHARD)
            .find(|&i| shard.pools[i].of(loc))?;
        let pool = shard.pools[at];
        shard.pools[at].n = -1;
        self.pools.count.fetch_sub(1, Ordering::Relaxed);
        Some(pool)
    }

    pub(crate) fn forget(&self, loc: &RelFileLocator) {
        let _ = self.take_pool(loc);
        let table = if self.has_overflow() { retired_overflow(self.overflow, false) } else { ptr::null_mut() };
        // SAFETY: an attached table with locators as keys.
        if !table.is_null() && unsafe { sift_shm_dhash_delete(table, ptr::from_ref(loc).cast(), retired_hash64(loc)) } {
            self.pools.overflow_count.fetch_sub(1, Ordering::Relaxed);
        }
    }

    pub(crate) fn forget_db(&self, db: u32) {
        if self.pools.count.load(Ordering::Relaxed) > 0 {
            for shard in &self.pools.shards {
                for pool in shard.lock().pools.iter_mut().filter(|pool| pool.n >= 0 && pool.locator.db_oid == db) {
                    pool.n = -1;
                    self.pools.count.fetch_sub(1, Ordering::Relaxed);
                }
            }
        }
        let table = if self.has_overflow() { retired_overflow(self.overflow, false) } else { ptr::null_mut() };
        if !table.is_null() {
            let mut db = db;
            // SAFETY: an attached table with locators as keys; the callback gets `db` back.
            let removed = unsafe { sift_shm_dhash_delete_if(table, overflow_of_db, (&raw mut db).cast()) };
            self.pools.overflow_count.fetch_sub(removed as u32, Ordering::Relaxed);
        }
    }
}
