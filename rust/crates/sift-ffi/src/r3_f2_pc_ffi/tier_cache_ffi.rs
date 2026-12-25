//! Thin C-ABI shims bridging `src/col/f2/tier/cache.c` to
//! `#![forbid(unsafe_code)]` `sift-f2-tier::cache_engine`.

pub(crate) use crate::r3_f2_pc_ffi::tier_cache_api::sift_tier_cache_quota_add;
pub(crate) use crate::r3_f2_pc_ffi::tier_cache_api::sift_tier_quota_recalibrate;
pub(crate) use crate::r3_f2_pc_ffi::tier_cache_api::sift_tier_quota_total;
pub(crate) use crate::r3_f2_pc_ffi::tier_fc_api::sift_fc_directory_ready;
pub(crate) use crate::r3_f2_pc_ffi::tier_fc_api::sift_fc_shm_insert_loc;
pub(crate) use crate::r3_f2_pc_ffi::tier_fc_api::sift_fc_shm_pin_loc;
pub(crate) use crate::r3_f2_pc_ffi::tier_fc_api::sift_fc_shm_register_dir;
pub(crate) use crate::r3_f2_pc_ffi::tier_fc_api::sift_fc_shm_remove;
pub(crate) use crate::r3_f2_pc_ffi::tier_fc_api::sift_fc_shm_unpin;
pub(crate) use crate::r3_f2_pc_ffi::tier_fc_api::sift_fc_sweep_dead_tmp_files;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use std::fs::{self, DirBuilder, File};
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::os::unix::io::AsRawFd;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_tier::cache::{
    chunk_hash, format_chunk_path, parse_chk_filename, parse_hex_shard, quota_evict_local_cap,
};
use sift_f2_tier::cache_engine::{
    CACHE_FDS, CHUNK_TRAILER_LEN, CacheEntry, ChunkKey, FoundChunk, TierCacheEngine,
    validate_cache_open_args,
};
use sift_f2_tier::crypto::fnv1a_dir_hash;
use sift_f2_tier::nvmeseg::parse_tmp_pid;
use sift_host::SiftError;

use crate::c_host::sift_host_check_interrupts;
pub(crate) use crate::f2_storage::tier::{
    SIFT_TIER_E_ARG, SIFT_TIER_E_IO, SiftTierErrC, write_tier_err,
};
use crate::ffi_guard;

use super::tier_nvmeseg::{CFcLoc, nvme_recover_incremental_rs};

const LOCK_EX: c_int = 2;
const LOCK_NB: c_int = 4;
const ESRCH: c_int = 3;

pub(crate) const PHASE_CACHE_PUBLISH: c_int = 1;
pub(crate) const PHASE_RECOVER_DIR: c_int = 2;
pub(crate) const PHASE_NEXT_CHUNK: c_int = 3;
pub(crate) const PHASE_SCATTER_CHUNK: c_int = 4;
pub(crate) const PHASE_READ_BATCH: c_int = 5;

/// C-ABI mirror of `SiftTierCacheStats` (`src/col/f2/tier/tier.h`, 72 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CTierCacheStats {
    pub hits: u64,
    pub misses: u64,
    pub fetches: u64,
    pub fetched_bytes: u64,
    pub evictions: u64,
    pub resident_bytes: u64,
    pub resident_chunks: u64,
    pub coalesced_batches: u64,
    pub shared_hits: u64,
}

const _: () = assert!(size_of::<CTierCacheStats>() == 72);

/// C-ABI mirror of `struct SiftTierCache` (`src/col/f2/tier/cache_int.h`, 608 bytes).
#[repr(C)]
#[derive(Debug)]
pub struct CSiftTierCache {
    pub cx: *mut c_void,
    pub cleanup: *mut c_void,
    pub engine: *mut c_void,
    pub dir: [c_char; 480],
    pub dir_hash: u64,
    pub budget: u64,
    pub chunk_bytes: u32,
    pub nvme_active_seg: u32,
    pub nvme_next_seg: u32,
    pub use_shm: bool,
    pub persistent: bool,
    pub _pad: [u8; 2],
    pub st: CTierCacheStats,
}

const _: () = assert!(size_of::<CSiftTierCache>() == 608);

/// C-ABI mirror of `SiftFcEvicted` (`src/col/f2/tier/filecache.h`, 512 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CFcEvicted {
    pub dir: [c_char; 480],
    pub hash_hi: u64,
    pub hash_lo: u64,
    pub idx: u32,
    pub bytes: u32,
    pub seg_id: u32,
    pub _pad: u32,
}

const _: () = assert!(size_of::<CFcEvicted>() == 512);

impl Default for CFcEvicted {
    fn default() -> Self {
        Self {
            dir: [0; 480],
            hash_hi: 0,
            hash_lo: 0,
            idx: 0,
            bytes: 0,
            seg_id: 0,
            _pad: 0,
        }
    }
}

/// Rust-owned state attached to `CSiftTierCache.engine`.
pub(crate) struct TierCacheHost {
    pub engine: TierCacheEngine,
    pub files: [Option<File>; CACHE_FDS],
}

impl TierCacheHost {
    fn new(budget: u64, chunk_bytes: u32) -> Self {
        Self {
            engine: TierCacheEngine::new(budget, chunk_bytes),
            files: core::array::from_fn(|_| None),
        }
    }

    pub(crate) fn close_fd_slot(&mut self, slot_idx: usize) {
        if self.files[slot_idx].take().is_some() {
            // SAFETY: balances `AcquireExternalFD` called when installing the file.
            unsafe { ReleaseExternalFD() };
        }
    }

    pub(crate) fn close_all_fds(&mut self) {
        let _ = self.engine.drain_fds();
        for i in 0..CACHE_FDS {
            self.close_fd_slot(i);
        }
    }
}

impl Drop for TierCacheHost {
    fn drop(&mut self) {
        self.close_all_fds();
    }
}

unsafe extern "C" {
    pub(crate) fn flock(fd: c_int, operation: c_int) -> c_int;
    pub(crate) fn kill(pid: c_int, sig: c_int) -> c_int;
    pub(crate) fn AcquireExternalFD() -> bool;
    pub(crate) fn ReleaseExternalFD();
    pub(crate) fn sift_tier_phase_visit(which: c_int);
}

pub(crate) fn c_dir_str(dir: &[c_char; 480]) -> String {
    let bytes: Vec<u8> = dir
        .iter()
        .take_while(|&&b| b != 0)
        .map(|&b| b as u8)
        .collect();
    String::from_utf8_lossy(&bytes).into_owned()
}

pub(crate) fn check_interrupts() -> Result<(), SiftError> {
    crate::guard::host_try(|eb| {
        // SAFETY: checks interrupts under `SIFT_HOST_TRY` without longjmping across Rust.
        unsafe { sift_host_check_interrupts(eb) }
    })?;
    Ok(())
}

/// # Safety
/// `c` must be a valid `CSiftTierCache` with non-null `engine`.
pub(crate) unsafe fn host_mut<'a>(c: *mut CSiftTierCache) -> &'a mut TierCacheHost {
    // SAFETY: `c.engine` is a live `Box<TierCacheHost>` owned by `c`.
    unsafe { &mut *(*c).engine.cast::<TierCacheHost>() }
}

pub(crate) fn sync_stats(c: &mut CSiftTierCache, engine: &TierCacheEngine) {
    c.st.hits = engine.stats.hits;
    c.st.misses = engine.stats.misses;
    c.st.fetches = engine.stats.fetches;
    c.st.fetched_bytes = engine.stats.fetched_bytes;
    c.st.evictions = engine.stats.evictions;
    c.st.resident_bytes = engine.stats.resident_bytes;
    c.st.resident_chunks = engine.stats.resident_chunks;
    c.st.coalesced_batches = engine.stats.coalesced_batches;
    c.st.shared_hits = engine.shared_hits;
}

pub(crate) fn unlink_evicted_victim(v: &CFcEvicted) {
    if v.dir[0] == 0 || v.seg_id > 0 {
        return;
    }
    let dir = c_dir_str(&v.dir);
    let sh = (chunk_hash(v.hash_hi, v.hash_lo, v.idx) >> 24) as u8;
    let path = format!(
        "{dir}/{sh:02x}/{:016x}{:016x}-{:08x}.chk",
        v.hash_hi, v.hash_lo, v.idx
    );
    let _ = fs::remove_file(path);
}

pub(crate) fn fc_shm_unpin_unlink(dir_hash: u64, hi: u64, lo: u64, idx: u32) {
    let mut vic = CFcEvicted::default();
    // SAFETY: non-throwing SHM unpin.
    if unsafe { sift_fc_shm_unpin(dir_hash, hi, lo, idx, &mut vic) } {
        unlink_evicted_victim(&vic);
    }
}

pub(crate) fn drop_entry(c: &mut CSiftTierCache, host: &mut TierCacheHost, key: ChunkKey) {
    let fd_slot = host.engine.find_fd(key).map(|(s, _)| s);
    let Some((e, _)) = host.engine.remove(key) else {
        return;
    };
    if let Some(s) = fd_slot {
        host.close_fd_slot(s);
    }
    let can_unlink = if c.use_shm {
        sift_fc_shm_remove(c.dir_hash, e.key.0, e.key.1, e.key.2)
    } else {
        true
    };
    if can_unlink && e.seg_id == 0 {
        let dir = c_dir_str(&c.dir);
        let path = format_chunk_path(&dir, e.key.0, e.key.1, e.key.2);
        if fs::remove_file(path).is_ok() {
            let delta = -((u64::from(e.bytes) + CHUNK_TRAILER_LEN) as i64);
            // SAFETY: non-throwing DSM quota update.
            unsafe { sift_tier_cache_quota_add(c, delta) };
        }
    }
    sync_stats(c, &host.engine);
}

pub(crate) fn publish_entry(c: &mut CSiftTierCache, host: &mut TierCacheHost, e: CacheEntry) {
    let mut victims = [CFcEvicted::default(); 16];
    let loc = CFcLoc {
        bytes: e.bytes,
        seg_id: e.seg_id,
        seg_off: e.seg_off,
        payload_crc: e.payload_crc,
    };
    // SAFETY: non-throwing SHM insert + phase visit counter.
    let nv = unsafe {
        let n = sift_fc_shm_insert_loc(
            c.dir_hash,
            e.key.0,
            e.key.1,
            e.key.2,
            &loc,
            c.budget,
            victims.as_mut_ptr(),
            victims.len() as c_int,
        );
        sift_tier_phase_visit(PHASE_CACHE_PUBLISH);
        n
    };
    let my_dir = c_dir_str(&c.dir);
    for v in victims.iter().take(nv.max(0) as usize) {
        let vkey = (v.hash_hi, v.hash_lo, v.idx);
        if c_dir_str(&v.dir) == my_dir && host.engine.find(vkey).is_some() {
            drop_entry(c, host, vkey);
        } else {
            unlink_evicted_victim(v);
        }
        host.engine.stats.evictions = host.engine.stats.evictions.wrapping_add(1);
    }
    sync_stats(c, &host.engine);
}

pub(crate) fn adopt_peer(
    c: &mut CSiftTierCache,
    host: &mut TierCacheHost,
    hi: u64,
    lo: u64,
    idx: u32,
    bytes: u32,
) -> bool {
    let dir = c_dir_str(&c.dir);
    let path = format_chunk_path(&dir, hi, lo, idx);
    if let Ok(meta) = fs::metadata(&path)
        && meta.len() == u64::from(bytes) + CHUNK_TRAILER_LEN
    {
        host.engine.add((hi, lo, idx), bytes);
        sync_stats(c, &host.engine);
        return true;
    }
    false
}

pub(crate) fn evict_down_to(
    c: &mut CSiftTierCache,
    host: &mut TierCacheHost,
    bytes: u64,
) -> Result<(), SiftError> {
    while host.engine.stats.resident_bytes > bytes {
        check_interrupts()?;
        let Some(k) = host.engine.lru_key() else {
            break;
        };
        drop_entry(c, host, k);
        host.engine.stats.evictions = host.engine.stats.evictions.wrapping_add(1);
    }
    sync_stats(c, &host.engine);
    Ok(())
}

pub(crate) fn tmp_file_is_dead(name: &str) -> bool {
    match parse_tmp_pid(name) {
        Some(pid) if pid > 0 => {
            // SAFETY: `kill(pid, 0)` probes liveness without sending a signal.
            let rc = unsafe { kill(pid as c_int, 0) };
            rc != 0 && std::io::Error::last_os_error().raw_os_error() == Some(ESRCH)
        }
        _ => true,
    }
}

/// Filters a directory entry: skips overly long paths and unlinks dead `.tmp.` files.
pub(crate) fn next_non_tmp_entry(dir: &str, ent: &fs::DirEntry) -> Option<(String, String)> {
    let name = ent.file_name();
    let name_s = name.to_str()?;
    let path = format!("{dir}/{name_s}");
    if path.len() >= 600 {
        return None;
    }
    if name_s.contains(".tmp.") {
        if tmp_file_is_dead(name_s) {
            let _ = fs::remove_file(&path);
        }
        return None;
    }
    Some((name_s.to_owned(), path))
}

/// Opens `dir` and acquires a blocking `LOCK_EX` flock, recording `SIFT_TIER_E_IO` on failure.
pub(crate) fn lock_cache_dir_ex(dir: &str, tier_err: *mut SiftTierErrC) -> Option<File> {
    let root = match File::open(dir) {
        Ok(f) => f,
        Err(e) => {
            // SAFETY: `tier_err` is null or writable.
            unsafe {
                let _ = write_tier_err(
                    tier_err,
                    SIFT_TIER_E_IO,
                    &format!("locking the cache directory {dir}: {e}"),
                );
            }
            return None;
        }
    };
    // SAFETY: blocking exclusive flock on open directory fd.
    if unsafe { flock(root.as_raw_fd(), LOCK_EX) } != 0 {
        let e = std::io::Error::last_os_error();
        // SAFETY: `tier_err` is null or writable.
        unsafe {
            let _ = write_tier_err(
                tier_err,
                SIFT_TIER_E_IO,
                &format!("locking the cache directory {dir}: {e}"),
            );
        }
        return None;
    }
    Some(root)
}

fn adopt_shard(
    dir: &str,
    chunk_bytes: u32,
    host: &TierCacheHost,
    shard: u8,
    found: &mut Vec<FoundChunk>,
) -> Result<(), SiftError> {
    let sdir = format!("{dir}/{shard:02x}");
    let Ok(rd) = fs::read_dir(&sdir) else {
        return Ok(());
    };
    for ent in rd.flatten() {
        check_interrupts()?;
        let Some((name_s, path)) = next_non_tmp_entry(&sdir, &ent) else {
            continue;
        };
        if let Some((hi, lo, idx)) = parse_chk_filename(&name_s)
            && let Ok(meta) = fs::metadata(&path)
        {
            let sz = meta.len();
            if sz > CHUNK_TRAILER_LEN && sz - CHUNK_TRAILER_LEN <= u64::from(chunk_bytes) {
                if host.engine.find((hi, lo, idx)).is_some() {
                    continue;
                }
                let mtime_ns = meta
                    .mtime()
                    .saturating_mul(1_000_000_000)
                    .saturating_add(meta.mtime_nsec());
                found.push(FoundChunk {
                    hi,
                    lo,
                    idx,
                    bytes: (sz - CHUNK_TRAILER_LEN) as u32,
                    mtime_ns,
                });
            }
        }
    }
    Ok(())
}

fn adopt_shards(
    c: &mut CSiftTierCache,
    host: &mut TierCacheHost,
    initial: bool,
) -> Result<(), SiftError> {
    let dir = c_dir_str(&c.dir);
    let mut found = Vec::new();
    if initial {
        if let Ok(rd) = fs::read_dir(&dir) {
            for ent in rd.flatten() {
                check_interrupts()?;
                let name = ent.file_name();
                if let Some(name_s) = name.to_str()
                    && let Some(sh) = parse_hex_shard(name_s)
                {
                    adopt_shard(&dir, c.chunk_bytes, host, sh, &mut found)?;
                }
            }
        }
    } else {
        let sh = host.engine.next_shard_cursor();
        adopt_shard(&dir, c.chunk_bytes, host, sh, &mut found)?;
    }
    host.engine.adopt_found_chunks(&mut found);
    sync_stats(c, &host.engine);
    if initial {
        // SAFETY: non-throwing DSM quota recalibration.
        unsafe { sift_tier_quota_recalibrate(c, host.engine.stats.resident_bytes) };
    }
    evict_for_quota(c, host, 0, false)
}

pub(crate) fn sync_directory(
    c: &mut CSiftTierCache,
    host: &mut TierCacheHost,
    initial: bool,
) -> Result<(), SiftError> {
    let dir = c_dir_str(&c.dir);
    if let Ok(root) = File::open(&dir) {
        // SAFETY: non-blocking exclusive flock on open directory fd.
        if unsafe { flock(root.as_raw_fd(), LOCK_EX | LOCK_NB) } == 0 {
            adopt_shards(c, host, initial)?;
            host.engine.unsynced_bytes = 0;
        }
    }
    evict_for_quota(c, host, 0, false)
}

pub(crate) fn evict_for_quota(
    c: &mut CSiftTierCache,
    host: &mut TierCacheHost,
    extra_bytes: u64,
    allow_sync: bool,
) -> Result<(), SiftError> {
    // SAFETY: non-throwing DSM quota read.
    let total = unsafe { sift_tier_quota_total(c) };
    let Some(local_cap) = quota_evict_local_cap(
        total,
        host.engine.stats.resident_bytes,
        c.budget,
        extra_bytes,
    ) else {
        return Ok(());
    };
    evict_down_to(c, host, local_cap)?;
    // SAFETY: non-throwing DSM quota read.
    let after = unsafe { sift_tier_quota_total(c) };
    if allow_sync && after.saturating_add(extra_bytes) > c.budget {
        sync_directory(c, host, true)?;
        let cap = c.budget.saturating_sub(extra_bytes);
        evict_down_to(c, host, cap)?;
    }
    Ok(())
}

pub(crate) fn record_fetched(
    c: &mut CSiftTierCache,
    host: &mut TierCacheHost,
    bytes: u64,
) -> Result<(), SiftError> {
    let need_sync = host.engine.record_fetched(bytes, c.use_shm);
    evict_for_quota(c, host, 0, true)?;
    if need_sync {
        sync_directory(c, host, false)?;
    }
    Ok(())
}

fn recover_directory(
    c: &mut CSiftTierCache,
    host: &mut TierCacheHost,
    tier_err: *mut SiftTierErrC,
) -> Result<bool, SiftError> {
    // SAFETY: phase visit counter.
    unsafe { sift_tier_phase_visit(PHASE_RECOVER_DIR) };
    if c.persistent {
        return nvme_recover_incremental_rs(c, tier_err);
    }
    let dir = c_dir_str(&c.dir);
    let Some(_root) = lock_cache_dir_ex(&dir, tier_err) else {
        return Ok(false);
    };
    if !sift_fc_directory_ready(c.dir_hash, false) {
        adopt_shards(c, host, true)?;
        let entries = host.engine.entries_lru_to_mru();
        for e in entries {
            publish_entry(c, host, e);
        }
        host.close_all_fds();
        let _ = host.engine.forget_index();
        sync_stats(c, &host.engine);
        sift_fc_directory_ready(c.dir_hash, true);
    }
    Ok(true)
}

/// Initializes a freshly allocated `CSiftTierCache` and attaches `TierCacheHost`.
///
/// # Safety
/// `c` and `dir` are valid; `tier_err` and `ok_out` are valid writable pointers.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_tier_cache_init(
    c: *mut CSiftTierCache,
    dir: *const c_char,
    budget_bytes: u64,
    chunk_bytes: u32,
    persistent: bool,
    tier_err: *mut SiftTierErrC,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `ok_out` is writable.
        unsafe { ok_out.write(false) };
        let dir_s = if dir.is_null() {
            ""
        } else {
            // SAFETY: `dir` is a valid NUL-terminated C string.
            unsafe { CStr::from_ptr(dir) }.to_str().unwrap_or("")
        };
        if let Err(msg) = validate_cache_open_args(dir_s.len(), budget_bytes, chunk_bytes) {
            // SAFETY: `tier_err` is null or writable.
            unsafe {
                let _ = write_tier_err(tier_err, SIFT_TIER_E_ARG, msg);
            }
            return Ok(());
        }
        if let Err(e) = DirBuilder::new().recursive(true).mode(0o700).create(dir_s) {
            // SAFETY: `tier_err` is null or writable.
            unsafe {
                let _ = write_tier_err(
                    tier_err,
                    SIFT_TIER_E_IO,
                    &format!("the cache directory {dir_s} cannot be made: {e}"),
                );
            }
            return Ok(());
        }
        // SAFETY: `c` is a valid writable `CSiftTierCache`.
        let cache = unsafe { &mut *c };
        let db = dir_s.as_bytes();
        let copy_len = db.len().min(cache.dir.len() - 1);
        for (dst, &src) in cache.dir.iter_mut().zip(db.iter()).take(copy_len) {
            *dst = src as c_char;
        }
        cache.dir[copy_len] = 0;
        cache.dir_hash = fnv1a_dir_hash(dir_s);
        cache.budget = budget_bytes;
        cache.chunk_bytes = chunk_bytes;
        cache.persistent = persistent;
        let mut host = Box::new(TierCacheHost::new(budget_bytes, chunk_bytes));
        // SAFETY: non-throwing SHM directory registration.
        cache.use_shm = unsafe { sift_fc_shm_register_dir(cache.dir.as_ptr(), cache.dir_hash) };
        let ok = if !cache.use_shm {
            if !cache.persistent {
                sync_directory(cache, &mut host, true)?;
            }
            true
        } else {
            let ready = sift_fc_directory_ready(cache.dir_hash, false);
            if ready {
                if !cache.persistent {
                    // SAFETY: non-throwing orphan temp sweep.
                    unsafe { sift_fc_sweep_dead_tmp_files(cache.dir.as_ptr()) };
                }
                true
            } else {
                recover_directory(cache, &mut host, tier_err)?
            }
        };
        if ok {
            host.engine.stats.evictions =
                host.engine.stats.evictions.wrapping_add(cache.st.evictions);
            sync_stats(cache, &host.engine);
            cache.engine = Box::into_raw(host).cast::<c_void>();
            // SAFETY: `ok_out` is writable.
            unsafe { ok_out.write(true) };
        }
        Ok(())
    })
}

/// Destroys the Rust `TierCacheHost` attached to `c`, closing all open FDs.
///
/// # Safety
/// `c` is null or a valid `CSiftTierCache`.
pub(crate) unsafe fn tier_cache_destroy_rs(c: *mut CSiftTierCache) {
    if c.is_null() {
        return;
    }
    // SAFETY: `c` is valid; `engine` is null or a `Box<TierCacheHost>` from `sift_rs_tier_cache_init`.
    unsafe {
        let eng = (*c).engine;
        if !eng.is_null() {
            (*c).engine = ptr::null_mut();
            drop(Box::from_raw(eng.cast::<TierCacheHost>()));
        }
    }
}
