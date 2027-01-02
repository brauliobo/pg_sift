//! The server behind the local cache of tiered parts: the quota that the backends of a directory share, and the index of its chunks.

use crate::f2::storage::abi::{ESRCH, sift_tier_phase_visit};
use crate::f2::storage::tier::core::{SIFT_TIER_OK, SiftTierErrC, map_tier_status, write_tier_err};
use crate::f2::storage::tier::obj::SiftTierPartRefC;
use crate::f2::storage::tier::prefetch::CTierVia;
use crate::f2::storage::tier::store::Store;

use crate::pg::externs::kill;
use core::ffi::{c_char, c_int};
pub use sift_f2_tier::chunk_cache::TierCache;
use sift_f2_tier::chunk_cache::{CacheHost, CachePhase, FetchError, SharedIndex};
use sift_f2_tier::fc_shm::{QUOTA_SLOTS, QuotaSlot};
use sift_host::SiftError;
use sift_pg_base::guard::{cstr_or_empty, opt_slice};
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_sys::pg::{AcquireExternalFD, ReleaseExternalFD};

/// Runs `f` on the quota of a directory; without `create`, only when it has one.
fn with_quota<R>(dir_hash: u64, create: bool, f: impl FnOnce(&mut QuotaSlot) -> R) -> Option<R> {
    // SAFETY: the shared quota lives for the lifetime of the process.
    let quota = unsafe { (crate::host::bindings().crt.sift_tier_quota)().as_ref() }?;
    let mut slots = quota.lock();
    let home = dir_hash as u32 as usize % QUOTA_SLOTS;
    let mut order = (home..QUOTA_SLOTS).chain(0..home);
    let at = order.find(|&i| [dir_hash, 0].contains(&slots[i].dir_hash))?;
    if !create && slots[at].dir_hash != dir_hash {
        return None;
    }
    slots[at].dir_hash = dir_hash;
    Some(f(&mut slots[at]))
}

#[derive(Debug)]
struct CacheServer;

impl CacheHost for CacheServer {
    fn check_interrupts(&self) -> Result<(), SiftError> {
        sift_pg_base::pg::check_interrupts()
    }
    fn process_is_dead(&self, pid: i32) -> bool {
        // SAFETY: signal 0 only asks whether the process exists.
        unsafe { kill(pid, 0) != 0 && std::io::Error::last_os_error().raw_os_error() == Some(ESRCH) }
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
    fn index(&self) -> Result<Option<&'static dyn SharedIndex>, SiftError> {
        Ok((crate::host::bindings().crt.sift_tier_index)()?.map(|index| index as &dyn SharedIndex))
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
    pub(crate) fn open(via: &CTierVia) -> Result<Self, SiftError> {
        // SAFETY: the caller's promise about both is passed on.
        unsafe {
            let cache = via.cache.as_mut().ok_or_else(|| SiftError::invalid("the tier policy has no open cache"))?;
            Ok(Self { store: Store::open(sift_pg_base::pg::borrow::PgRef::from_raw(via.be))?, cache })
        }
    }
}

pub extern "C" fn sift_tier_cache_prime(
    cache: Option<&mut TierCache>,
    be: Option<sift_pg_base::pg::borrow::PgRef<'_, crate::f2::storage::tier::io::CTierBackend>>,
    keys: Option<sift_pg_base::pg::borrow::PgRef<'_, *const c_char>>,
    refs: Option<sift_pg_base::pg::borrow::PgRef<'_, SiftTierPartRefC>>,
    n: c_int,
    err: &mut SiftTierErrC,
) -> c_int {
    use sift_pg_base::pg::borrow::PgRefOpt;
    let cache = cache.map_or(core::ptr::null_mut(), core::ptr::from_mut);
    let (be, keys, refs) = (be.as_ptr(), keys.as_ptr().cast_const(), refs.as_ptr().cast_const());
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
