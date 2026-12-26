//! Thin C-ABI shims bridging `src/col/f2/tier/cache_io.c` to
//! `#![forbid(unsafe_code)]` `sift-f2-tier::cache_engine` and `sift-f2-tier::cache`.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use core::sync::atomic::{AtomicU32, Ordering};
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::os::unix::io::AsRawFd;
use std::time::{SystemTime, UNIX_EPOCH};

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_tier::cache::{chunk_bytes_of, chunk_shard, format_chunk_path};
use sift_f2_tier::cache_engine::{CHUNK_TRAILER_LEN, ChunkKey, StagedChunks, copy_slice_into};
use sift_f2_tier::crypto::crc32c_extend;
use sift_f2_tier::nvmeseg::{CHUNK_MAGIC, ChunkTrailer};
use sift_f2_tier::wire::SIFT_TIER_MAX_RUN_BYTES;
use sift_host::SiftError;

use crate::f2::storage::tier::core::{SIFT_TIER_E_ARG, SIFT_TIER_OK, SiftTierErrC, write_tier_err};
use crate::f2::storage::tier::obj::SiftTierPartRefC;
use crate::ffi_guard;
use crate::guard::opt_slice_mut;

use crate::f2::storage::tier::cache::{
    AcquireExternalFD, CSiftTierCache, ReleaseExternalFD, TierCacheHost, adopt_peer, c_dir_str,
    check_interrupts, drop_entry, evict_down_to, evict_for_quota, fc_shm_unpin_unlink, host_mut,
    publish_entry, record_fetched, sift_fc_shm_pin_loc, sift_fc_shm_remove,
    sift_tier_cache_quota_add, sync_stats,
};
use crate::f2::storage::tier::io::{CTierBackend, CTierRangeGet};
use crate::f2::storage::tier::nvmeseg::{
    CFcLoc, nvme_read_chunk_rs, nvme_store_chunk_rs, pread_exact,
};
use crate::f2::storage::tier::upload::CTierReadStage;

const ENOSPC: i32 = 28;
const EDQUOT: i32 = 122;

static CHK_TMP_SERIAL: AtomicU32 = AtomicU32::new(0);

pub(crate) use crate::f2::storage::tier::policy::op_dispatch::sift_r3_be_has_get_batch;
use crate::f2::storage::tier::policy::op_dispatch::{sift_r3_be_get_batch_try, sift_r3_be_get_try};

unsafe extern "C" {
    fn futimens(fd: c_int, times: *const c_void) -> c_int;
}

struct ShmPinGuard {
    dir_hash: u64,
    key: ChunkKey,
}

impl Drop for ShmPinGuard {
    fn drop(&mut self) {
        fc_shm_unpin_unlink(self.dir_hash, self.key.0, self.key.1, self.key.2);
    }
}

fn now_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

pub(crate) fn ensure_chunk_fd(
    c: &CSiftTierCache,
    host: &mut TierCacheHost,
    key: ChunkKey,
    scratch: &mut Vec<u8>,
) -> Option<usize> {
    if let Some((slot_idx, _)) = host.engine.find_fd(key) {
        return Some(slot_idx);
    }
    let (bytes, fresh) = {
        let e = host.engine.find(key)?;
        (e.bytes, e.fresh)
    };
    let (slot_idx, evicted) = host.engine.pick_oldest_fd_slot();
    if evicted.is_some() {
        host.close_fd_slot(slot_idx);
    }
    let dir = c_dir_str(&c.dir);
    let path = format_chunk_path(&dir, key.0, key.1, key.2);
    // SAFETY: PG external FD budget acquisition.
    if !unsafe { AcquireExternalFD() } {
        return None;
    }
    let Ok(file) = File::open(&path) else {
        // SAFETY: balances `AcquireExternalFD`.
        unsafe { ReleaseExternalFD() };
        return None;
    };
    let Ok(meta) = file.metadata() else {
        drop(file);
        // SAFETY: balances `AcquireExternalFD`.
        unsafe { ReleaseExternalFD() };
        return None;
    };
    if meta.len() != u64::from(bytes) + CHUNK_TRAILER_LEN {
        drop(file);
        // SAFETY: balances `AcquireExternalFD`.
        unsafe { ReleaseExternalFD() };
        return None;
    }
    if !fresh {
        if scratch.len() < c.chunk_bytes as usize {
            scratch.resize(c.chunk_bytes as usize, 0);
        }
        let mut tr_b = [0u8; ChunkTrailer::WIRE_SIZE];
        let payload = &mut scratch[..bytes as usize];
        let valid = pread_exact(&file, payload, 0)
            && pread_exact(&file, &mut tr_b, u64::from(bytes))
            && ChunkTrailer::decode(&tr_b)
                .is_ok_and(|t| t.magic == CHUNK_MAGIC && t.crc32c == crc32c_extend(0, payload));
        if !valid {
            drop(file);
            // SAFETY: balances `AcquireExternalFD`.
            unsafe { ReleaseExternalFD() };
            return None;
        }
    }
    if let Some(e) = host.engine.find_mut(key) {
        e.fresh = false;
        e.mtime_sec = meta.mtime();
    }
    let raw_fd = file.as_raw_fd();
    host.files[slot_idx] = Some(file);
    host.engine.install_fd(slot_idx, key, raw_fd);
    Some(slot_idx)
}

pub(crate) fn serve_hit(
    c: &mut CSiftTierCache,
    host: &mut TierCacheHost,
    key: ChunkKey,
    from: u32,
    dst: &mut [u8],
    scratch: &mut Vec<u8>,
) -> Result<bool, SiftError> {
    let Some(e) = host.engine.find(key).copied() else {
        return Ok(false);
    };
    if c.persistent && e.seg_id > 0 {
        let mut loc = CFcLoc {
            bytes: e.bytes,
            seg_id: e.seg_id,
            seg_off: e.seg_off,
            payload_crc: e.payload_crc,
        };
        let pinned = c.use_shm
            && unsafe {
                // SAFETY: non-throwing SHM pin.
                sift_fc_shm_pin_loc(c.dir_hash, key.0, key.1, key.2, &mut loc)
            };
        let _guard = pinned.then_some(ShmPinGuard {
            dir_hash: c.dir_hash,
            key,
        });
        if pinned {
            check_interrupts()?;
        }
        let ok = nvme_read_chunk_rs(c, &loc, from, dst, scratch)?;
        if !ok {
            return Ok(false);
        }
        host.engine.touch(key);
        host.engine.stats.hits = host.engine.stats.hits.wrapping_add(1);
        sync_stats(c, &host.engine);
        return Ok(true);
    }

    let pinned = c.use_shm
        && unsafe {
            // SAFETY: non-throwing SHM pin.
            sift_fc_shm_pin_loc(c.dir_hash, key.0, key.1, key.2, ptr::null_mut())
        };
    let _guard = pinned.then_some(ShmPinGuard {
        dir_hash: c.dir_hash,
        key,
    });
    if pinned {
        check_interrupts()?;
    }
    let Some(slot_idx) = ensure_chunk_fd(c, host, key, scratch) else {
        return Ok(false);
    };
    let ok = host.files[slot_idx]
        .as_ref()
        .is_some_and(|f| pread_exact(f, dst, u64::from(from)));
    if !ok {
        return Ok(false);
    }
    host.engine.touch_fd(slot_idx);
    host.engine.touch(key);
    let now = now_unix_secs();
    if let Some(ent) = host.engine.find_mut(key)
        && now - ent.mtime_sec > 60
        && let Some(ref f) = host.files[slot_idx]
    {
        // SAFETY: `futimens(fd, NULL)` updates mtime to current time.
        if unsafe { futimens(f.as_raw_fd(), ptr::null()) } == 0 {
            ent.mtime_sec = now;
        }
    }
    host.engine.stats.hits = host.engine.stats.hits.wrapping_add(1);
    sync_stats(c, &host.engine);
    Ok(true)
}

fn write_chunk_file(tmp: &str, path: &str, payload: &[u8], trailer: [u8; 8]) -> Result<(), i32> {
    let mut f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(tmp)
        .map_err(|e| e.raw_os_error().unwrap_or(0))?;
    let write_res = f.write_all(payload).and_then(|()| f.write_all(&trailer));
    drop(f);
    if let Err(e) = write_res {
        let _ = fs::remove_file(tmp);
        return Err(e.raw_os_error().unwrap_or(0));
    }
    if let Err(e) = fs::rename(tmp, path) {
        let _ = fs::remove_file(tmp);
        return Err(e.raw_os_error().unwrap_or(0));
    }
    Ok(())
}

pub(crate) fn store_chunk(
    c: &mut CSiftTierCache,
    host: &mut TierCacheHost,
    key: ChunkKey,
    payload: &[u8],
) -> Result<bool, SiftError> {
    let bytes = payload.len() as u32;
    if c.persistent {
        let mut loc = CFcLoc::default();
        if !nvme_store_chunk_rs(c, key.0, key.1, key.2, payload, &mut loc) {
            host.engine.store_errors = host.engine.store_errors.wrapping_add(1);
            return Ok(false);
        }
        let ent = {
            let e = host.engine.add(key, bytes);
            e.seg_id = loc.seg_id;
            e.seg_off = loc.seg_off;
            e.payload_crc = loc.payload_crc;
            e.fresh = true;
            *e
        };
        sync_stats(c, &host.engine);
        if c.use_shm {
            publish_entry(c, host, ent);
        }
        return Ok(true);
    }

    evict_for_quota(c, host, u64::from(bytes) + CHUNK_TRAILER_LEN, true)?;
    let dir = c_dir_str(&c.dir);
    let sh = chunk_shard(key.0, key.1, key.2);
    let sdir = format!("{dir}/{sh:02x}");
    if DirBuilder::new().mode(0o700).create(&sdir).is_err() && !std::path::Path::new(&sdir).exists()
    {
        host.engine.store_errors = host.engine.store_errors.wrapping_add(1);
        return Ok(false);
    }
    let path = format_chunk_path(&dir, key.0, key.1, key.2);
    let existed = fs::metadata(&path).is_ok();
    let serial = CHK_TMP_SERIAL.fetch_add(1, Ordering::Relaxed);
    let tmp = format!("{path}.tmp.{}.{serial}", std::process::id());
    let trailer = ChunkTrailer::new(payload).encode();
    let mut res = write_chunk_file(&tmp, &path, payload, trailer);
    if let Err(code) = res
        && (code == ENOSPC || code == EDQUOT)
    {
        let half = host.engine.stats.resident_bytes / 2;
        evict_down_to(c, host, half)?;
        res = write_chunk_file(&tmp, &path, payload, trailer);
    }
    if res.is_err() {
        host.engine.store_errors = host.engine.store_errors.wrapping_add(1);
        return Ok(false);
    }
    if !existed && host.engine.find(key).is_none() {
        // SAFETY: non-throwing DSM quota update.
        unsafe { sift_tier_cache_quota_add(c, (u64::from(bytes) + CHUNK_TRAILER_LEN) as i64) };
    }
    let ent = {
        let e = host.engine.add(key, bytes);
        e.fresh = true;
        *e
    };
    sync_stats(c, &host.engine);
    if c.use_shm {
        publish_entry(c, host, ent);
    }
    Ok(true)
}

pub(crate) fn lookup_chunk(
    c: &mut CSiftTierCache,
    host: &mut TierCacheHost,
    hi: u64,
    lo: u64,
    byte_len: u64,
    idx: u32,
) -> Result<bool, SiftError> {
    let key = (hi, lo, idx);
    if host.engine.find(key).is_some() {
        return Ok(true);
    }
    if c.use_shm {
        let mut loc = CFcLoc::default();
        // SAFETY: non-throwing SHM pin.
        if unsafe { sift_fc_shm_pin_loc(c.dir_hash, hi, lo, idx, &mut loc) } {
            let adopted = {
                let _guard = ShmPinGuard {
                    dir_hash: c.dir_hash,
                    key,
                };
                check_interrupts()?;
                if c.persistent && loc.seg_id > 0 {
                    let e = host.engine.add(key, loc.bytes);
                    e.seg_id = loc.seg_id;
                    e.seg_off = loc.seg_off;
                    e.payload_crc = loc.payload_crc;
                    sync_stats(c, &host.engine);
                    true
                } else if !c.persistent {
                    adopt_peer(c, host, hi, lo, idx, loc.bytes)
                } else {
                    false
                }
            };
            if adopted {
                host.engine.shared_hits = host.engine.shared_hits.wrapping_add(1);
                sync_stats(c, &host.engine);
                return Ok(true);
            }
            {
                let _ = sift_fc_shm_remove(c.dir_hash, hi, lo, idx);
            }
            return Ok(false);
        }
    }
    if c.persistent {
        return Ok(false);
    }
    let cb = chunk_bytes_of(c.chunk_bytes, byte_len, idx);
    Ok(adopt_peer(c, host, hi, lo, idx, cb))
}

pub(crate) unsafe fn stage_push(stage: *mut CTierReadStage, idx: u32, piece: &[u8]) {
    if stage.is_null() {
        return;
    }
    // SAFETY: `stage` is valid; `_a` holds an owned `Box<StagedChunks>` (or 0 if uninitialized).
    unsafe {
        let rs_ptr = if (*stage)._a == 0 {
            let b = Box::into_raw(Box::new(StagedChunks::default()));
            (*stage)._a = b as usize as u64;
            b
        } else {
            (*stage)._a as usize as *mut StagedChunks
        };
        (*rs_ptr).push(idx, piece);
        (*stage).had_miss = true;
    }
}

unsafe fn stage_take(stage: *mut CTierReadStage) -> Option<Box<StagedChunks>> {
    if stage.is_null() {
        return None;
    }
    // SAFETY: `stage` is valid; `_a` is either 0 or a `Box<StagedChunks>` created by `stage_push`.
    unsafe {
        let raw = (*stage)._a as usize as *mut StagedChunks;
        *stage = CTierReadStage::default();
        if raw.is_null() {
            None
        } else {
            Some(Box::from_raw(raw))
        }
    }
}

pub(crate) fn be_get(
    be: *mut CTierBackend,
    key: *const c_char,
    off: u64,
    dst: &mut [u8],
    tier_err: *mut SiftTierErrC,
) -> Result<c_int, SiftError> {
    let mut rc: c_int = SIFT_TIER_OK;
    crate::guard::host_try(|eb| {
        // SAFETY: trampoline runs `be->ops->get` inside `SIFT_HOST_TRY`.
        unsafe {
            sift_r3_be_get_try(
                be,
                key,
                off,
                dst.len() as u64,
                dst.as_mut_ptr().cast::<c_void>(),
                tier_err,
                &mut rc,
                eb,
            )
        }
    })?;
    Ok(rc)
}

pub(crate) fn be_get_batch(
    be: *mut CTierBackend,
    gets: &[CTierRangeGet],
    tier_err: *mut SiftTierErrC,
) -> Result<c_int, SiftError> {
    let mut rc: c_int = SIFT_TIER_OK;
    crate::guard::host_try(|eb| {
        // SAFETY: trampoline runs `be->ops->get_batch` inside `SIFT_HOST_TRY`.
        unsafe {
            sift_r3_be_get_batch_try(
                be,
                gets.as_ptr(),
                gets.len() as c_int,
                tier_err,
                &mut rc,
                eb,
            )
        }
    })?;
    Ok(rc)
}

/// Removes all cached chunks overlapping `[off, off + len)` for `ref_p`.
///
/// # Safety
/// `c` and `ref_p` must be valid.
pub(crate) unsafe extern "C" fn sift_rs_tier_cache_forget(
    c: *mut CSiftTierCache,
    ref_p: *const SiftTierPartRefC,
    off: u64,
    len: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `c` and `ref_p` are valid per caller contract.
        let (cache, host, r) = unsafe { (&mut *c, host_mut(c), &*ref_p) };
        let keys = host
            .engine
            .forget_range_keys(r.obj_hash[0], r.obj_hash[1], off, len);
        for k in keys {
            drop_entry(cache, host, k);
        }
        Ok(())
    })
}

/// Commits all staged chunks in `stage` into the cache and releases `stage`.
///
/// # Safety
/// `c`, `ref_p`, and `stage` must be valid.
pub(crate) unsafe extern "C" fn sift_rs_tier_cache_stage_commit(
    c: *mut CSiftTierCache,
    ref_p: *const SiftTierPartRefC,
    stage: *mut CTierReadStage,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `c`, `ref_p`, and `stage` are valid per caller contract.
        let (cache, host, r) = unsafe { (&mut *c, host_mut(c), &*ref_p) };
        // SAFETY: reclaims Rust-owned stage box if present.
        let Some(staged) = (unsafe { stage_take(stage) }) else {
            return Ok(());
        };
        let mut committed = 0u64;
        for (idx, data) in &staged.chunks {
            let key = (r.obj_hash[0], r.obj_hash[1], *idx);
            if host.engine.find(key).is_none() {
                let _ = store_chunk(cache, host, key, data)?;
                committed = committed.saturating_add(data.len() as u64);
            }
        }
        if committed > 0 {
            record_fetched(cache, host, committed)?;
        }
        Ok(())
    })
}

/// Aborts `stage`, frees staged chunks, and forgets `[off, off + len)`.
///
/// # Safety
/// `c`, `ref_p`, and `stage` must be valid.
pub(crate) unsafe extern "C" fn sift_rs_tier_cache_stage_abort(
    c: *mut CSiftTierCache,
    ref_p: *const SiftTierPartRefC,
    stage: *mut CTierReadStage,
    off: u64,
    len: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: frees Rust-owned stage box if present.
        let _ = unsafe { stage_take(stage) };
        if len > 0 {
            // SAFETY: `c` and `ref_p` are valid.
            let (cache, host, r) = unsafe { (&mut *c, host_mut(c), &*ref_p) };
            let keys = host
                .engine
                .forget_range_keys(r.obj_hash[0], r.obj_hash[1], off, len);
            for k in keys {
                drop_entry(cache, host, k);
            }
        }
        Ok(())
    })
}

/// Computes `sift_tier_cache_slot_gen` for `[off, off + len)`.
///
/// # Safety
/// `c`, `ref_p`, and `gen_out` must be valid.
pub(crate) unsafe extern "C" fn sift_rs_tier_cache_slot_gen(
    c: *mut CSiftTierCache,
    ref_p: *const SiftTierPartRefC,
    off: u64,
    len: u64,
    gen_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `c` and `ref_p` are valid.
        let (host, r) = unsafe { (host_mut(c), &*ref_p) };
        let fp = host
            .engine
            .slot_gen(r.obj_hash[0], r.obj_hash[1], r.byte_len, off, len);
        // SAFETY: `gen_out` is writable.
        unsafe { gen_out.write(fp) };
        Ok(())
    })
}

/// Returns whether all chunks covering `[off, off + len)` are present locally.
///
/// # Safety
/// `c`, `ref_p`, and `has_out` must be valid.
pub(crate) unsafe extern "C" fn sift_rs_tier_cache_has_range(
    c: *mut CSiftTierCache,
    ref_p: *const SiftTierPartRefC,
    off: u64,
    len: u64,
    has_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if len == 0 {
            // SAFETY: `has_out` is writable.
            unsafe { has_out.write(true) };
            return Ok(());
        }
        // SAFETY: `c` and `ref_p` are valid.
        let (cache, host, r) = unsafe { (&mut *c, host_mut(c), &*ref_p) };
        let cb = u64::from(cache.chunk_bytes);
        let first = off / cb;
        let count = (off + len - 1) / cb - first + 1;
        let mut all = true;
        for k in 0..count {
            if !lookup_chunk(
                cache,
                host,
                r.obj_hash[0],
                r.obj_hash[1],
                r.byte_len,
                (first + k) as u32,
            )? {
                all = false;
                break;
            }
        }
        // SAFETY: `has_out` is writable.
        unsafe { has_out.write(all) };
        Ok(())
    })
}

/// Reads `[off, off + len)` through the local cache (staged when `stage != NULL`).
///
/// # Safety
/// All pointers must be valid per `sift_tier_cache_read_staged` contract.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe extern "C" fn sift_rs_tier_cache_read(
    c: *mut CSiftTierCache,
    be: *mut CTierBackend,
    key: *const c_char,
    ref_p: *const SiftTierPartRefC,
    off: u64,
    len: u64,
    dst: *mut c_void,
    stage: *mut CTierReadStage,
    tier_err: *mut SiftTierErrC,
    rc_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `rc_out` is writable.
        unsafe { rc_out.write(SIFT_TIER_OK) };
        if len == 0 {
            return Ok(());
        }
        // SAFETY: `c`, `ref_p`, and `dst` (`len` bytes) are valid per caller contract.
        let (cache, host, r) = unsafe { (&mut *c, host_mut(c), &*ref_p) };
        let end_off = match off.checked_add(len) {
            Some(e) if e <= r.byte_len => e,
            _ => {
                // SAFETY: `tier_err` and `rc_out` are writable.
                unsafe {
                    let _ = write_tier_err(
                        tier_err,
                        SIFT_TIER_E_ARG,
                        &format!(
                            "the range [{off}, +{len}) is outside the object of {} bytes",
                            r.byte_len
                        ),
                    );
                    rc_out.write(SIFT_TIER_E_ARG);
                }
                return Ok(());
            }
        };
        // SAFETY: `dst` holds `len` writable bytes.
        let out = unsafe { opt_slice_mut(dst.cast::<u8>(), len as usize) };
        let hi = r.obj_hash[0];
        let lo = r.obj_hash[1];
        let cb64 = u64::from(cache.chunk_bytes);
        let first = (off / cb64) as u32;
        let last = ((end_off - 1) / cb64) as u32;
        let mut scratch = Vec::new();
        let mut run = Vec::new();
        let mut rc = SIFT_TIER_OK;
        let mut i = first;
        while i <= last && rc == SIFT_TIER_OK {
            check_interrupts()?;
            if lookup_chunk(cache, host, hi, lo, r.byte_len, i)? {
                let ckey = (hi, lo, i);
                if let Some(ebytes) = host.engine.find(ckey).map(|e| e.bytes) {
                    let start = u64::from(i) * cb64;
                    let a = off.max(start);
                    let z = end_off.min(start + u64::from(ebytes));
                    let dst_sl = &mut out[(a - off) as usize..(z - off) as usize];
                    if serve_hit(cache, host, ckey, (a - start) as u32, dst_sl, &mut scratch)? {
                        i += 1;
                        continue;
                    }
                    drop_entry(cache, host, ckey);
                }
            }
            let mut end = i;
            while end < last
                && !lookup_chunk(cache, host, hi, lo, r.byte_len, end + 1)?
                && u64::from(end + 1 - i + 1) * cb64 <= u64::from(SIFT_TIER_MAX_RUN_BYTES)
            {
                end += 1;
            }
            let run_from = u64::from(i) * cb64;
            let run_bytes = u64::from(end - i) * cb64
                + u64::from(chunk_bytes_of(cache.chunk_bytes, r.byte_len, end));
            run.resize(run_bytes as usize, 0);
            rc = be_get(be, key, run_from, &mut run, tier_err)?;
            if rc != SIFT_TIER_OK {
                break;
            }
            host.engine.stats.fetches = host.engine.stats.fetches.wrapping_add(1);
            host.engine.stats.fetched_bytes =
                host.engine.stats.fetched_bytes.wrapping_add(run_bytes);
            for j in i..=end {
                let pos = ((j - i) as usize) * (cache.chunk_bytes as usize);
                let cb = chunk_bytes_of(cache.chunk_bytes, r.byte_len, j) as usize;
                let piece = &run[pos..pos + cb];
                host.engine.stats.misses = host.engine.stats.misses.wrapping_add(1);
                copy_slice_into(cache.chunk_bytes, off, out, j, piece);
                if !stage.is_null() {
                    // SAFETY: `stage` is valid.
                    unsafe { stage_push(stage, j, piece) };
                } else {
                    let _ = store_chunk(cache, host, (hi, lo, j), piece)?;
                }
            }
            sync_stats(cache, &host.engine);
            if stage.is_null() {
                record_fetched(cache, host, run_bytes)?;
            }
            i = end + 1;
        }
        // SAFETY: `rc_out` is writable.
        unsafe { rc_out.write(rc) };
        Ok(())
    })
}
