//! The server behind the local cache of tiered parts: the quota that the backends of a directory share, and the index of its chunks.

use crate::f2::storage::abi::{AcquireExternalFD, ESRCH, sift_tier_phase_visit};
use crate::f2::storage::tier::core::{SIFT_TIER_OK, SiftTierErrC, map_tier_status, write_tier_err};
use crate::f2::storage::tier::obj::SiftTierPartRefC;
use crate::f2::storage::tier::prefetch::CTierVia;
use crate::f2::storage::tier::store::Store;
use crate::host::{sift_fc_shm_host_get, sift_tier_quota};
use crate::pg::externs::{
    kill, sift_fc_host_my_pid, sift_shm_host_lwlock_acq, sift_shm_host_lwlock_rel, sift_shm_host_spin_lock,
    sift_shm_host_spin_unlock,
};
use core::ffi::{c_char, c_int, c_void};
use core::sync::atomic::{AtomicU64, Ordering};
pub use sift_f2_tier::chunk_cache::TierCache;
use sift_f2_tier::chunk_cache::{CacheHost, CachePhase, Evicted, FetchError, SharedIndex};
use sift_f2_tier::fc_shm::{
    FC_DIR_COUNT, FC_SHARDS, FcDirState, FcEvictOut, FcLoc, FcSlotState, QUOTA_SLOTS, QuotaSlot, fc_dir_active_seg,
    fc_dir_find, fc_dir_next_seg, fc_dir_ready, fc_dir_recover_advance, fc_dir_recover_begin, fc_dir_recover_end,
    fc_dir_register, fc_dir_set_active_seg, fc_route, fc_shard_insert_loc, fc_shard_pin_loc, fc_shard_remove,
    fc_shard_remove_seg, fc_shard_unpin,
};
use sift_host::SiftError;
use sift_pg_base::guard::{cstr_or_empty, opt_slice, opt_slice_mut};
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::zero::FromZeros;
use sift_pg_sys::pg::ReleaseExternalFD;

type ChunkKey = (u64, u64, u32);
const FC_SLOTS_PER_SHARD: usize = 256;

/// Runs `f` on the quota of a directory; without `create`, only when it has one.
fn with_quota<R>(dir_hash: u64, create: bool, f: impl FnOnce(&mut QuotaSlot) -> R) -> Option<R> {
    let quota = sift_tier_quota();
    if quota.is_null() {
        return None;
    }
    // SAFETY: the block lives as long as the process; its lock is held while the slots are borrowed, and `f` does not raise.
    unsafe {
        sift_shm_host_spin_lock(&raw mut (*quota).lock);
        let slots = &mut (*quota).slots;
        let home = dir_hash as u32 as usize % QUOTA_SLOTS;
        let mut order = (home..QUOTA_SLOTS).chain(0..home);
        let at = order.find(|&i| [dir_hash, 0].contains(&slots[i].dir_hash));
        let out = at.filter(|&i| create || slots[i].dir_hash == dir_hash).map(|i| {
            slots[i].dir_hash = dir_hash;
            f(&mut slots[i])
        });
        sift_shm_host_spin_unlock(&raw mut (*quota).lock);
        out
    }
}

fn process_is_dead(pid: i32) -> bool {
    // SAFETY: signal 0 only asks whether the process exists.
    unsafe { kill(pid, 0) != 0 && std::io::Error::last_os_error().raw_os_error() == Some(ESRCH) }
}

#[derive(Debug)]
struct CacheServer;

impl CacheHost for CacheServer {
    fn check_interrupts(&self) -> Result<(), SiftError> {
        sift_pg_base::pg::check_interrupts()
    }
    fn process_is_dead(&self, pid: i32) -> bool {
        process_is_dead(pid)
    }
    fn reserve_file(&self) -> bool {
        // SAFETY: counts one file; `release_file` gives it back.
        unsafe { AcquireExternalFD() }
    }
    fn release_file(&self) {
        // SAFETY: called once for each file that was reserved.
        unsafe { ReleaseExternalFD() }
    }
    fn visit(&self, phase: CachePhase) {
        // SAFETY: only counts.
        unsafe { sift_tier_phase_visit(phase as c_int) }
    }
    fn quota_total(&self, dir_hash: u64) -> Option<u64> {
        with_quota(dir_hash, false, |s| s.counted.then_some(s.bytes)).flatten()
    }
    fn quota_add(&self, dir_hash: u64, delta: i64) {
        with_quota(dir_hash, true, |s| {
            s.counted = true;
            s.bytes = s.bytes.saturating_add_signed(delta);
        });
    }
    fn quota_set(&self, dir_hash: u64, bytes: u64) {
        with_quota(dir_hash, true, |s| {
            s.counted = true;
            s.bytes = bytes;
        });
    }
    fn index(&self) -> Option<&'static dyn SharedIndex> {
        Index::view().map(|_| &Index as &dyn SharedIndex)
    }
}

/// The addresses that `sift_fc_shm_host_get` fills in; they are valid for the life of the process.
#[repr(C)]
struct IndexView {
    cache_gen: *mut AtomicU64,
    dir_lock: *mut c_void,
    dirs: *mut FcDirState,
    shard_lock: [*mut c_void; FC_SHARDS],
    shard_clock: [*mut u64; FC_SHARDS],
    shard_entries: [*mut u32; FC_SHARDS],
    shard_bytes: [*mut u64; FC_SHARDS],
    shard_slots: [*mut FcSlotState; FC_SHARDS],
}
sift_pg_base::from_zeros!(IndexView);

/// One shard of the index while its lock is held.
struct IndexShard<'a> {
    slots: &'a mut [FcSlotState],
    clock: &'a mut u64,
    entries: &'a mut u32,
    bytes: &'a mut u64,
}

#[derive(Debug)]
struct Index;

impl Index {
    fn view() -> Option<IndexView> {
        let mut v = IndexView::new_zeroed();
        // SAFETY: the callee fills in the struct that it shares with `IndexView`.
        unsafe { sift_fc_shm_host_get((&raw mut v).cast()) }.then_some(v)
    }

    fn read_dirs<R>(f: impl FnOnce(&[FcDirState]) -> R) -> Option<R> {
        let v = Self::view()?;
        // SAFETY: the shared lock keeps writers away while the directories are borrowed, and `f` does not raise.
        unsafe {
            sift_shm_host_lwlock_acq(v.dir_lock.cast(), false);
            let out = f(opt_slice(v.dirs, FC_DIR_COUNT));
            sift_shm_host_lwlock_rel(v.dir_lock.cast());
            Some(out)
        }
    }

    fn write_dirs<R>(f: impl FnOnce(&mut [FcDirState]) -> R) -> Option<R> {
        let v = Self::view()?;
        // SAFETY: the exclusive lock makes this the only borrow of the directories, and `f` does not raise.
        unsafe {
            sift_shm_host_lwlock_acq(v.dir_lock.cast(), true);
            let out = f(opt_slice_mut(v.dirs, FC_DIR_COUNT));
            sift_shm_host_lwlock_rel(v.dir_lock.cast());
            Some(out)
        }
    }

    /// Runs `f` on a shard; it returns by how much the generation of the cache advances.
    fn with_shard<R>(shard: usize, f: impl FnOnce(IndexShard<'_>) -> (R, u64)) -> Option<R> {
        let v = Self::view()?;
        // SAFETY: the exclusive lock makes this the only borrow of the shard, and `f` does not raise.
        unsafe {
            sift_shm_host_lwlock_acq(v.shard_lock[shard].cast(), true);
            let (out, advance) = f(IndexShard {
                slots: opt_slice_mut(v.shard_slots[shard], FC_SLOTS_PER_SHARD),
                clock: &mut *v.shard_clock[shard],
                entries: &mut *v.shard_entries[shard],
                bytes: &mut *v.shard_bytes[shard],
            });
            if advance > 0 {
                (*v.cache_gen).fetch_add(advance, Ordering::SeqCst);
            }
            sift_shm_host_lwlock_rel(v.shard_lock[shard].cast());
            Some(out)
        }
    }

    fn evicted(found: &[FcEvictOut]) -> Vec<Evicted> {
        if found.is_empty() {
            return Vec::new();
        }
        let named = Self::read_dirs(|dirs| {
            let dir_of = |v: &FcEvictOut| {
                let d = dirs.get(usize::from(v.dir_id)).filter(|d| d.in_use);
                d.map(|d| String::from_utf8_lossy(d.path.split(|&b| b == 0).next().unwrap_or_default()).into_owned())
            };
            let name = |v: &FcEvictOut| Evicted {
                dir: dir_of(v).unwrap_or_default(),
                key: (v.hash_hi, v.hash_lo, v.idx),
                seg_id: v.seg_id,
            };
            found.iter().map(name).collect()
        });
        named.unwrap_or_default()
    }
}

impl SharedIndex for Index {
    fn register_dir(&self, dir: &str, dir_hash: u64) -> bool {
        Self::write_dirs(|d| fc_dir_register(d, dir_hash, dir.as_bytes()).is_some()).unwrap_or(false)
    }
    fn directory_ready(&self, dir_hash: u64) -> bool {
        Self::read_dirs(|d| fc_dir_ready(d, dir_hash)).unwrap_or(false)
    }
    fn pin(&self, dir_hash: u64, (hi, lo, idx): ChunkKey) -> Option<FcLoc> {
        let (shard, home) = fc_route(dir_hash, hi, lo, idx);
        Self::with_shard(shard, |s| (fc_shard_pin_loc(s.slots, s.clock, home, dir_hash, hi, lo, idx), 0)).flatten()
    }
    fn unpin(&self, dir_hash: u64, (hi, lo, idx): ChunkKey) -> Option<Evicted> {
        let (shard, home) = fc_route(dir_hash, hi, lo, idx);
        let found = Self::with_shard(shard, |s| (fc_shard_unpin(s.slots, home, dir_hash, hi, lo, idx), 0)).flatten();
        Self::evicted(found.as_slice()).pop()
    }
    fn insert(&self, dir_hash: u64, key: ChunkKey, loc: FcLoc, budget: u64, max_evicted: usize) -> Vec<Evicted> {
        let (hi, lo, idx) = key;
        let (shard, home) = fc_route(dir_hash, hi, lo, idx);
        let dir_id = Self::read_dirs(|d| fc_dir_find(d, dir_hash)).flatten().map_or(u8::MAX, |id| id as u8);
        let found = Self::with_shard(shard, |s| {
            let IndexShard { slots, clock, entries, bytes } = s;
            fc_shard_insert_loc(
                slots,
                clock,
                entries,
                bytes,
                home,
                dir_hash,
                dir_id,
                hi,
                lo,
                idx,
                loc,
                budget,
                max_evicted,
            )
        });
        Self::evicted(&found.unwrap_or_default())
    }
    fn remove(&self, dir_hash: u64, (hi, lo, idx): ChunkKey) -> bool {
        let (shard, home) = fc_route(dir_hash, hi, lo, idx);
        let removed =
            Self::with_shard(shard, |s| fc_shard_remove(s.slots, s.entries, s.bytes, home, dir_hash, hi, lo, idx));
        removed.unwrap_or(true)
    }
    fn remove_segment(&self, dir_hash: u64, seg_id: u32) {
        for shard in 0..FC_SHARDS {
            Self::with_shard(shard, |s| ((), fc_shard_remove_seg(s.slots, s.entries, s.bytes, dir_hash, seg_id)));
        }
    }
    fn recover_begin(&self, dir_hash: u64) -> Option<u32> {
        // SAFETY: reads the process id.
        let pid = unsafe { sift_fc_host_my_pid() };
        Self::write_dirs(|d| fc_dir_recover_begin(d, dir_hash, pid, process_is_dead)).flatten()
    }
    fn recover_advance(&self, dir_hash: u64, seg_id: u32, next_seg_id: u32) {
        Self::write_dirs(|d| fc_dir_recover_advance(d, dir_hash, seg_id, next_seg_id));
    }
    fn recover_end(&self, dir_hash: u64, finished: bool) {
        // SAFETY: reads the process id.
        let pid = unsafe { sift_fc_host_my_pid() };
        Self::write_dirs(|d| fc_dir_recover_end(d, dir_hash, pid, finished));
    }
    fn active_segment(&self, dir_hash: u64) -> u32 {
        Self::read_dirs(|d| fc_dir_active_seg(d, dir_hash)).unwrap_or(0)
    }
    fn set_active_segment(&self, dir_hash: u64, seg_id: u32, next_seg_id: u32) {
        Self::write_dirs(|d| fc_dir_set_active_seg(d, dir_hash, seg_id, next_seg_id));
    }
    fn next_segment(&self, dir_hash: u64) -> u32 {
        Self::write_dirs(|d| fc_dir_next_seg(d, dir_hash)).unwrap_or(1)
    }
}

/// Writes the fault of a store or an object to `err`; the server ends the statement for all else.
pub(crate) fn settle(done: Result<(), FetchError>, err: &mut SiftTierErrC) -> Result<c_int, SiftError> {
    match done {
        Ok(()) => Ok(SIFT_TIER_OK),
        Err(FetchError::Tier(e)) => Ok(write_tier_err(err, map_tier_status(e.status), &e.msg)),
        Err(FetchError::Host(e)) => Err(e),
    }
}

pub(crate) fn open_cache(dir: &str, budget: u64, chunk_bytes: u32, persistent: bool) -> Result<TierCache, FetchError> {
    TierCache::open(dir, budget, chunk_bytes, persistent, &CacheServer)
}

/// Where the parts of a policy are read: its store, behind its cache.
#[derive(Debug)]
pub(crate) struct Via<'a> {
    pub(crate) store: Store<'a>,
    pub(crate) cache: &'a mut TierCache,
}

impl Via<'_> {
    /// # Safety
    /// The store and the cache of `via` stay open for the lifetime of the result, and nothing else uses them meanwhile.
    pub(crate) unsafe fn open(via: &CTierVia) -> Result<Self, SiftError> {
        // SAFETY: the caller's promise about both is passed on.
        unsafe {
            let cache = via.cache.as_mut().ok_or_else(|| SiftError::invalid("the tier policy has no open cache"))?;
            Ok(Self { store: Store::open(via.be)?, cache })
        }
    }
}

pub unsafe extern "C" fn sift_tier_cache_prime(
    cache: *mut TierCache,
    be: *mut crate::f2::storage::tier::io::CTierBackend,
    keys: *const *const c_char,
    refs: *const SiftTierPartRefC,
    n: c_int,
    err: &mut SiftTierErrC,
) -> c_int {
    // SAFETY: the caller passes the open cache and store of one policy, and `n` keys and references.
    unsafe {
        pg_global::result_out(SIFT_TIER_OK, |rc| {
            let mut via = Via::open(&CTierVia { be, cache })?;
            let n = n.max(0) as usize;
            let names: Vec<&str> = opt_slice(keys, n).iter().map(|&k| cstr_or_empty(k)).collect();
            let refs: Vec<_> = opt_slice(refs, n).iter().map(|r| r.to_wire()).collect();
            *rc = settle(via.cache.prime(&mut via.store, &names, &refs), err)?;
            Ok(())
        })
    }
}
