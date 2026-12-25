//! Bounded local sharded file cache (`FileCache`) with LRU eviction, atomic
//! temp-file rename, per-chunk CRC32C trailers (`SFCK`), verify-before-publish
//! staged reads (`ReadStage`), 1-chunk gap coalescing batch reads, and hit/miss
//! telemetry matching `src/col/f2/tier/{cache.c,cache_io.c}`.

use std::collections::{HashMap, VecDeque};
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use crate::crypto::{crc32c_extend, fmix64};
use crate::nvmeseg::{CHUNK_MAGIC, ChunkTrailer};
use crate::store::{ObjectStore, RangeGet, atomic_write_file};
use crate::wire::{SIFT_TIER_MAX_RUN_BYTES, TierPartRef};
use crate::{TierError, TierResult};

const COALESCE_GAP_CHUNKS: u64 = 1;
const FETCH_BATCH_MAX: usize = 8;
const CACHE_FD_POOL_CAP: usize = 64;

/// Telemetry matching `SiftTierCacheStats`.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CacheStats {
    pub hits: u64,
    pub misses: u64,
    pub fetches: u64,
    pub fetched_bytes: u64,
    pub evictions: u64,
    pub resident_bytes: u64,
    pub resident_chunks: u64,
    pub coalesced_batches: u64,
}

/// One byte range request into a cached object (`SiftTierReadReq`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct TierReadReq {
    pub off: u64,
    pub len: u64,
}

/// Computes the 32-bit chunk hash (`hash_of` in `src/col/f2/tier/cache.c`).
#[inline]
pub const fn chunk_hash(hi: u64, lo: u64, idx: u32) -> u32 {
    let mixed = hi
        .wrapping_mul(31)
        .wrapping_add(lo)
        .wrapping_add(idx as u64)
        .wrapping_mul(0x9E37_79B9_7F4A_7C15);
    (mixed >> 24) as u32
}

/// Computes the 8-bit directory shard (`sift_tier_cache_chunk_shard` in `cache.c`).
#[inline]
pub const fn chunk_shard(hi: u64, lo: u64, idx: u32) -> u8 {
    (chunk_hash(hi, lo, idx) >> 24) as u8
}

/// Formats `<dir>/<shard:02x>/<hi:016x><lo:016x>-<idx:08x>.chk` (`sift_tier_cache_chunk_path`).
pub fn format_chunk_path(dir: &str, hi: u64, lo: u64, idx: u32) -> String {
    format!(
        "{dir}/{:02x}/{hi:016x}{lo:016x}-{idx:08x}.chk",
        chunk_shard(hi, lo, idx)
    )
}

/// Returns the byte length of chunk `idx` within an object of `byte_len` bytes (`chunk_bytes_of`).
#[inline]
pub const fn chunk_bytes_of(chunk_bytes: u32, byte_len: u64, idx: u32) -> u32 {
    let off = (idx as u64).saturating_mul(chunk_bytes as u64);
    let rem = byte_len.saturating_sub(off);
    if rem < chunk_bytes as u64 {
        rem as u32
    } else {
        chunk_bytes
    }
}

/// Finds the smallest chunk index `>= at` overlapped by any non-empty request in `reqs`
/// (`next_chunk` in `cache_io.c`), or `u64::MAX` when none remains.
pub fn next_covered_chunk(reqs: &[TierReadReq], chunk_bytes: u32, at: u64) -> u64 {
    let cb = u64::from(chunk_bytes.max(1));
    let mut next = u64::MAX;
    for r in reqs {
        if r.len > 0 && (r.off + r.len - 1) / cb >= at {
            let start = r.off / cb;
            let cand = if start > at { start } else { at };
            if cand < next {
                next = cand;
            }
        }
    }
    next
}

/// Parses a two-character lowercase hex shard directory name (`00`..`ff`).
pub fn parse_hex_shard(name: &str) -> Option<u8> {
    if name.len() != 2
        || !name
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return None;
    }
    u8::from_str_radix(name, 16).ok()
}

/// Parses `<hi:16hex><lo:16hex>-<idx:8hex>.chk` into `(hi, lo, idx)` (`adopt_shard` in `cache.c`).
pub fn parse_chk_filename(name: &str) -> Option<(u64, u64, u32)> {
    let stem = name.strip_suffix(".chk")?;
    if stem.len() != 41 || stem.as_bytes()[32] != b'-' {
        return None;
    }
    let hi = u64::from_str_radix(&stem[0..16], 16).ok()?;
    let lo = u64::from_str_radix(&stem[16..32], 16).ok()?;
    let idx = u32::from_str_radix(&stem[33..41], 16).ok()?;
    Some((hi, lo, idx))
}

/// Computes local eviction cap given shared quota `total`, local `resident_bytes`, `budget`,
/// and incoming `extra_bytes` (`sift_tier_cache_evict_for_quota` in `cache.c`).
#[inline]
pub const fn quota_evict_local_cap(
    total: u64,
    resident_bytes: u64,
    budget: u64,
    extra_bytes: u64,
) -> Option<u64> {
    if total.saturating_add(extra_bytes) <= budget {
        return None;
    }
    let peer = total.saturating_sub(resident_bytes);
    Some(budget.saturating_sub(peer.saturating_add(extra_bytes)))
}

/// Computes the 64-bit shared-memory FileCache key hash (`fc_key_hash` in `filecache.c`).
#[inline]
pub const fn fc_key_hash(dir_hash: u64, hi: u64, lo: u64, idx: u32) -> u64 {
    fmix64(dir_hash ^ hi ^ fmix64(lo.wrapping_add(idx as u64)))
}

/// Computes `(shard, home_slot)` for a 32-shard, 256-slot/shard SHM FileCache.
#[inline]
pub const fn fc_shard_and_home(h: u64) -> (u32, u32) {
    (((h >> 32) & 31) as u32, (h & 255) as u32)
}

/// Linearly probes a 256-slot SHM FileCache shard (`shard_find_locked` in `filecache.c`).
/// Returns `(found_pos_or_neg1, first_free_or_neg1)`.
#[allow(clippy::too_many_arguments)]
pub fn fc_shard_probe(
    states: &[u8],
    dir_hashes: &[u64],
    his: &[u64],
    los: &[u64],
    idxs: &[u32],
    home: u32,
    dir_hash: u64,
    hi: u64,
    lo: u64,
    idx: u32,
    match_evicting: bool,
) -> (i32, i32) {
    let mut first_free = -1i32;
    let mask = states.len().saturating_sub(1);
    for probe in 0..states.len() {
        let pos = ((home as usize) + probe) & mask;
        match states[pos] {
            0 => {
                if first_free < 0 {
                    first_free = pos as i32;
                }
                return (-1, first_free);
            }
            2 => {
                if first_free < 0 {
                    first_free = pos as i32;
                }
            }
            st => {
                if dir_hashes[pos] == dir_hash
                    && his[pos] == hi
                    && los[pos] == lo
                    && idxs[pos] == idx
                    && (st == 1 || match_evicting)
                {
                    return (pos as i32, first_free);
                }
            }
        }
    }
    (-1, first_free)
}

/// Sums live bytes belonging to `dir_hash` in one SHM shard and returns `(total_bytes, oldest_slot)`.
pub fn fc_shard_dir_bytes_and_oldest(
    states: &[u8],
    dir_hashes: &[u64],
    bytes: &[u32],
    ticks: &[u64],
    dir_hash: u64,
) -> (u64, i32) {
    let mut total = 0u64;
    let mut min_tick = u64::MAX;
    let mut oldest = -1i32;
    for i in 0..states.len() {
        if states[i] == 1 && dir_hashes[i] == dir_hash {
            total = total.saturating_add(u64::from(bytes[i]) + 8);
            if ticks[i] < min_tick {
                min_tick = ticks[i];
                oldest = i as i32;
            }
        }
    }
    (total, oldest)
}

/// Staged missing chunks kept in memory until caller verifies their checksums
/// and calls `stage_commit` or `stage_abort` (`SiftTierReadStage`).
#[derive(Clone, Debug, Default)]
pub struct ReadStage {
    chunks: Vec<(u32, Vec<u8>)>,
    pub had_miss: bool,
}

impl ReadStage {
    pub fn new() -> Self {
        Self::default()
    }

    fn push(&mut self, idx: u32, piece: &[u8]) {
        self.had_miss = true;
        if self.chunks.iter().any(|(i, _)| *i == idx) {
            return;
        }
        self.chunks.push((idx, piece.to_vec()));
    }

    pub fn is_empty(&self) -> bool {
        self.chunks.is_empty()
    }
}

type ChunkKey = (u64, u64, u32);

#[derive(Clone, Debug)]
struct ChunkEntry {
    bytes: u32,
    generation: u64,
    fresh: bool,
    last_used: u64,
}

#[derive(Debug)]
struct OpenFdSlot {
    key: ChunkKey,
    file: File,
    used: u64,
}

/// Bounded local sharded `.chk` file cache with LRU eviction and FD pooling.
#[derive(Debug)]
pub struct FileCache {
    dir: PathBuf,
    budget_bytes: u64,
    chunk_bytes: u32,
    clock: u64,
    gen_seq: u64,
    entries: HashMap<ChunkKey, ChunkEntry>,
    lru_order: VecDeque<(ChunkKey, u64)>,
    fd_pool: Vec<OpenFdSlot>,
    fd_clock: u64,
    stats: CacheStats,
}

impl FileCache {
    /// Opens a local sharded `FileCache` in `dir`. `chunk_bytes` must be a
    /// multiple of 4096 up to 16 MiB and `budget_bytes >= chunk_bytes`.
    pub fn open(dir: impl AsRef<Path>, budget_bytes: u64, chunk_bytes: u32) -> TierResult<Self> {
        if chunk_bytes < 4096
            || !chunk_bytes.is_multiple_of(4096)
            || chunk_bytes > SIFT_TIER_MAX_RUN_BYTES
            || budget_bytes < u64::from(chunk_bytes)
        {
            return Err(TierError::arg(
                "the cache needs a chunk multiple of 4096 up to 16 MiB and budget >= one chunk",
            ));
        }
        let dir_path = dir.as_ref().to_path_buf();
        fs::create_dir_all(&dir_path)?;
        let mut cache = Self {
            dir: dir_path,
            budget_bytes,
            chunk_bytes,
            clock: 0,
            gen_seq: 0,
            entries: HashMap::new(),
            lru_order: VecDeque::new(),
            fd_pool: Vec::with_capacity(CACHE_FD_POOL_CAP),
            fd_clock: 0,
            stats: CacheStats::default(),
        };
        cache.adopt_existing()?;
        Ok(cache)
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn budget_bytes(&self) -> u64 {
        self.budget_bytes
    }

    pub fn chunk_bytes(&self) -> u32 {
        self.chunk_bytes
    }

    pub fn stats(&self) -> CacheStats {
        self.stats
    }

    #[inline]
    fn chunk_hash(hi: u64, lo: u64, idx: u32) -> u32 {
        (hi.wrapping_mul(31)
            .wrapping_add(lo)
            .wrapping_add(u64::from(idx))
            .wrapping_mul(0x9E37_79B9_7F4A_7C15)
            >> 24) as u32
    }

    #[inline]
    fn chunk_shard(hi: u64, lo: u64, idx: u32) -> u8 {
        (Self::chunk_hash(hi, lo, idx) >> 24) as u8
    }

    /// Returns the on-disk `.chk` path for chunk `(hi, lo, idx)`.
    pub fn chunk_path(&self, hi: u64, lo: u64, idx: u32) -> PathBuf {
        let shard = Self::chunk_shard(hi, lo, idx);
        self.dir
            .join(format!("{shard:02x}"))
            .join(format!("{hi:016x}{lo:016x}-{idx:08x}.chk"))
    }

    fn chunk_bytes_of(&self, obj_len: u64, idx: u32) -> u32 {
        let off = u64::from(idx) * u64::from(self.chunk_bytes);
        u64::from(self.chunk_bytes).min(obj_len.saturating_sub(off)) as u32
    }

    fn adopt_existing(&mut self) -> TierResult<()> {
        let mut found: Vec<(u128, ChunkKey, u32)> = Vec::new();
        for entry in fs::read_dir(&self.dir)? {
            let entry = entry?;
            let Some(shard_name) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            if shard_name.len() != 2 || !shard_name.bytes().all(|b| b.is_ascii_hexdigit()) {
                continue;
            }
            let shard_dir = entry.path();
            if !shard_dir.is_dir() {
                continue;
            }
            for fentry in fs::read_dir(&shard_dir)? {
                let fentry = fentry?;
                let fpath = fentry.path();
                let Some(fname) = fentry.file_name().to_str().map(str::to_owned) else {
                    continue;
                };
                if fname.contains(".tmp.") {
                    let _ = fs::remove_file(&fpath);
                    continue;
                }
                if let Some((hi, lo, idx)) = Self::parse_chk_name(&fname)
                    && let Ok(meta) = fs::metadata(&fpath)
                    && meta.len() > ChunkTrailer::WIRE_SIZE as u64
                {
                    let payload_bytes = meta.len() - ChunkTrailer::WIRE_SIZE as u64;
                    if payload_bytes <= u64::from(self.chunk_bytes) {
                        let mtime_ns = meta
                            .modified()
                            .ok()
                            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                            .map(|d| d.as_nanos())
                            .unwrap_or(0);
                        found.push((mtime_ns, (hi, lo, idx), payload_bytes as u32));
                    }
                }
            }
        }
        found.sort_by_key(|&(mtime, _, _)| mtime);
        for (_, key, bytes) in found {
            self.insert_entry(key, bytes, false);
        }
        self.evict_down_to(self.budget_bytes);
        Ok(())
    }

    fn parse_chk_name(name: &str) -> Option<ChunkKey> {
        let body = name.strip_suffix(".chk")?;
        let (hash_part, idx_part) = body.split_once('-')?;
        if hash_part.len() != 32 || idx_part.len() != 8 {
            return None;
        }
        let hi = u64::from_str_radix(&hash_part[..16], 16).ok()?;
        let lo = u64::from_str_radix(&hash_part[16..], 16).ok()?;
        let idx = u32::from_str_radix(idx_part, 16).ok()?;
        Some((hi, lo, idx))
    }

    fn insert_entry(&mut self, key: ChunkKey, bytes: u32, fresh: bool) {
        if let Some(old) = self.entries.remove(&key) {
            self.stats.resident_bytes = self
                .stats
                .resident_bytes
                .saturating_sub(u64::from(old.bytes) + ChunkTrailer::WIRE_SIZE as u64);
            self.stats.resident_chunks = self.stats.resident_chunks.saturating_sub(1);
        }
        self.clock += 1;
        self.gen_seq += 1;
        let stamp = self.clock;
        self.entries.insert(
            key,
            ChunkEntry {
                bytes,
                generation: self.gen_seq,
                fresh,
                last_used: stamp,
            },
        );
        self.lru_order.push_back((key, stamp));
        self.stats.resident_bytes += u64::from(bytes) + ChunkTrailer::WIRE_SIZE as u64;
        self.stats.resident_chunks += 1;
    }

    fn touch(&mut self, key: ChunkKey) {
        if let Some(e) = self.entries.get_mut(&key) {
            self.clock += 1;
            e.last_used = self.clock;
            self.lru_order.push_back((key, self.clock));
        }
    }

    fn drop_entry(&mut self, key: ChunkKey) -> bool {
        let Some(e) = self.entries.remove(&key) else {
            return false;
        };
        self.fd_pool.retain(|slot| slot.key != key);
        let _ = fs::remove_file(self.chunk_path(key.0, key.1, key.2));
        self.stats.resident_bytes = self
            .stats
            .resident_bytes
            .saturating_sub(u64::from(e.bytes) + ChunkTrailer::WIRE_SIZE as u64);
        self.stats.resident_chunks = self.stats.resident_chunks.saturating_sub(1);
        true
    }

    /// Evicts least-recently-used chunks until `resident_bytes <= target_bytes`.
    pub fn evict_down_to(&mut self, target_bytes: u64) {
        while self.stats.resident_bytes > target_bytes {
            let mut evicted_one = false;
            while let Some((key, stamp)) = self.lru_order.pop_front() {
                if let Some(e) = self.entries.get(&key)
                    && e.last_used == stamp
                {
                    if self.drop_entry(key) {
                        self.stats.evictions += 1;
                    }
                    evicted_one = true;
                    break;
                }
            }
            if !evicted_one {
                let oldest = self
                    .entries
                    .iter()
                    .min_by_key(|(_, e)| e.last_used)
                    .map(|(&k, _)| k);
                match oldest {
                    Some(k) => {
                        if self.drop_entry(k) {
                            self.stats.evictions += 1;
                        }
                    }
                    None => break,
                }
            }
        }
    }

    fn store_chunk(&mut self, key: ChunkKey, payload: &[u8]) -> TierResult<()> {
        let bytes = payload.len() as u32;
        let file_bytes = u64::from(bytes) + ChunkTrailer::WIRE_SIZE as u64;
        if self.stats.resident_bytes + file_bytes > self.budget_bytes {
            self.evict_down_to(self.budget_bytes.saturating_sub(file_bytes));
        }
        let path = self.chunk_path(key.0, key.1, key.2);
        let trailer = ChunkTrailer::new(payload);
        atomic_write_file(&path, false, |f| {
            f.write_all(payload)?;
            f.write_all(&trailer.encode())?;
            Ok(())
        })?;
        self.insert_entry(key, bytes, true);
        Ok(())
    }

    fn open_verified_fd(&mut self, key: ChunkKey) -> Option<usize> {
        if let Some(pos) = self.fd_pool.iter().position(|s| s.key == key) {
            self.fd_clock += 1;
            self.fd_pool[pos].used = self.fd_clock;
            return Some(pos);
        }
        let entry = self.entries.get(&key)?.clone();
        let path = self.chunk_path(key.0, key.1, key.2);
        let mut file = File::open(&path).ok()?;
        let meta = file.metadata().ok()?;
        if meta.len() != u64::from(entry.bytes) + ChunkTrailer::WIRE_SIZE as u64 {
            return None;
        }
        if !entry.fresh {
            let mut full = vec![0u8; entry.bytes as usize];
            let mut tr_buf = [0u8; ChunkTrailer::WIRE_SIZE];
            file.read_exact(&mut full).ok()?;
            file.read_exact(&mut tr_buf).ok()?;
            let tr = ChunkTrailer::decode(&tr_buf).ok()?;
            if tr.magic != CHUNK_MAGIC || tr.crc32c != crc32c_extend(0, &full) {
                return None;
            }
        }
        if let Some(e) = self.entries.get_mut(&key) {
            e.fresh = false;
        }
        self.fd_clock += 1;
        let slot = OpenFdSlot {
            key,
            file,
            used: self.fd_clock,
        };
        if self.fd_pool.len() < CACHE_FD_POOL_CAP {
            self.fd_pool.push(slot);
            Some(self.fd_pool.len() - 1)
        } else {
            let oldest = self
                .fd_pool
                .iter()
                .enumerate()
                .min_by_key(|(_, s)| s.used)
                .map(|(i, _)| i)?;
            self.fd_pool[oldest] = slot;
            Some(oldest)
        }
    }

    fn serve_hit(&mut self, key: ChunkKey, from: u32, dst: &mut [u8]) -> bool {
        let Some(pos) = self.open_verified_fd(key) else {
            return false;
        };
        let ok = self.fd_pool[pos]
            .file
            .seek(SeekFrom::Start(u64::from(from)))
            .and_then(|_| self.fd_pool[pos].file.read_exact(dst))
            .is_ok();
        if !ok {
            self.fd_pool.remove(pos);
            return false;
        }
        self.touch(key);
        self.stats.hits += 1;
        true
    }

    /// Removes chunks covering `[off, off + len)` from the cache (`sift_tier_cache_forget`).
    pub fn forget(&mut self, r: &TierPartRef, off: u64, len: u64) {
        if len == 0 {
            return;
        }
        let first = off / u64::from(self.chunk_bytes);
        let last = (off + len - 1) / u64::from(self.chunk_bytes);
        for idx in first..=last {
            self.drop_entry((r.obj_hash[0], r.obj_hash[1], idx as u32));
        }
    }

    /// Returns `true` if every cache chunk covering `[off, off + len)` is resident.
    pub fn has_range(&self, r: &TierPartRef, off: u64, len: u64) -> bool {
        if len == 0 {
            return true;
        }
        let first = off / u64::from(self.chunk_bytes);
        let last = (off + len - 1) / u64::from(self.chunk_bytes);
        (first..=last).all(|idx| {
            self.entries
                .contains_key(&(r.obj_hash[0], r.obj_hash[1], idx as u32))
        })
    }

    /// Non-zero generation fingerprint across resident slots covering `[off, off + len)`,
    /// or `0` if any covering chunk is not resident (`sift_tier_cache_slot_gen`).
    pub fn slot_gen(&self, r: &TierPartRef, off: u64, len: u64) -> u64 {
        let Some(end) = off.checked_add(len) else {
            return 0;
        };
        if len == 0 || end > r.byte_len {
            return 0;
        }
        let first = off / u64::from(self.chunk_bytes);
        let last = (end - 1) / u64::from(self.chunk_bytes);
        let mut fp = 0x9E37_79B9_7F4A_7C15u64;
        for idx in first..=last {
            let Some(e) = self
                .entries
                .get(&(r.obj_hash[0], r.obj_hash[1], idx as u32))
            else {
                return 0;
            };
            fp = fmix64(fp ^ e.generation.wrapping_add(idx << 32));
        }
        if fp != 0 { fp } else { 1 }
    }

    /// Commits staged chunks into the cache after caller checksum verification.
    pub fn stage_commit(&mut self, r: &TierPartRef, stage: &mut ReadStage) {
        let hi = r.obj_hash[0];
        let lo = r.obj_hash[1];
        let chunks = core::mem::take(&mut stage.chunks);
        for (idx, data) in chunks {
            let key = (hi, lo, idx);
            if !self.entries.contains_key(&key) {
                let _ = self.store_chunk(key, &data);
            }
        }
        stage.had_miss = false;
    }

    /// Aborts staged chunks and forgets any existing entries covering `[off, off + len)`.
    pub fn stage_abort(&mut self, r: &TierPartRef, stage: &mut ReadStage, off: u64, len: u64) {
        stage.chunks.clear();
        stage.had_miss = false;
        if len > 0 {
            self.forget(r, off, len);
        }
    }

    fn copy_slice(&self, off: u64, len: u64, idx: u32, dst: &mut [u8], chunk: &[u8]) {
        let start = u64::from(idx) * u64::from(self.chunk_bytes);
        let lo = off.max(start);
        let hi = (off + len).min(start + u64::from(self.chunk_bytes));
        if hi > lo {
            let dst_off = (lo - off) as usize;
            let src_off = (lo - start) as usize;
            let n = (hi - lo) as usize;
            dst[dst_off..dst_off + n].copy_from_slice(&chunk[src_off..src_off + n]);
        }
    }

    fn read_impl(
        &mut self,
        store: &dyn ObjectStore,
        key: &str,
        r: &TierPartRef,
        off: u64,
        len: u64,
        mut stage: Option<&mut ReadStage>,
    ) -> TierResult<Vec<u8>> {
        if len == 0 {
            return Ok(Vec::new());
        }
        let end_off = off
            .checked_add(len)
            .ok_or_else(|| TierError::arg("read range overflow"))?;
        if end_off > r.byte_len {
            return Err(TierError::arg(format!(
                "the range [{off}, +{len}) is outside the object of {} bytes",
                r.byte_len
            )));
        }
        let hi = r.obj_hash[0];
        let lo = r.obj_hash[1];
        let first = (off / u64::from(self.chunk_bytes)) as u32;
        let last = ((end_off - 1) / u64::from(self.chunk_bytes)) as u32;
        let mut out = vec![0u8; len as usize];

        let mut i = first;
        while i <= last {
            let ckey = (hi, lo, i);
            if let Some(entry_bytes) = self.entries.get(&ckey).map(|e| e.bytes) {
                let start = u64::from(i) * u64::from(self.chunk_bytes);
                let a = off.max(start);
                let z = end_off.min(start + u64::from(entry_bytes));
                let dst_slice = &mut out[(a - off) as usize..(z - off) as usize];
                if self.serve_hit(ckey, (a - start) as u32, dst_slice) {
                    i += 1;
                    continue;
                }
                self.drop_entry(ckey);
            }

            let mut end = i;
            while end < last
                && !self.entries.contains_key(&(hi, lo, end + 1))
                && u64::from(end + 1 - i + 1) * u64::from(self.chunk_bytes)
                    <= u64::from(SIFT_TIER_MAX_RUN_BYTES)
            {
                end += 1;
            }
            let run_from = u64::from(i) * u64::from(self.chunk_bytes);
            let run_bytes = u64::from(end - i) * u64::from(self.chunk_bytes)
                + u64::from(self.chunk_bytes_of(r.byte_len, end));
            let fetched = store.get_range(key, run_from, run_bytes)?;
            self.stats.fetches += 1;
            self.stats.fetched_bytes += run_bytes;

            for j in i..=end {
                let pos = ((j - i) as usize) * (self.chunk_bytes as usize);
                let cb = self.chunk_bytes_of(r.byte_len, j) as usize;
                let piece = &fetched[pos..pos + cb];
                self.stats.misses += 1;
                self.copy_slice(off, len, j, &mut out, piece);
                if let Some(st) = stage.as_deref_mut() {
                    st.push(j, piece);
                } else {
                    let _ = self.store_chunk((hi, lo, j), piece);
                }
            }
            i = end + 1;
        }
        Ok(out)
    }

    /// Reads `[off, off + len)` through the cache, immediately storing fetched chunks.
    pub fn read(
        &mut self,
        store: &dyn ObjectStore,
        key: &str,
        r: &TierPartRef,
        off: u64,
        len: u64,
    ) -> TierResult<Vec<u8>> {
        self.read_impl(store, key, r, off, len, None)
    }

    /// Reads `[off, off + len)` while holding missed chunks in `stage` until verified.
    pub fn read_staged(
        &mut self,
        store: &dyn ObjectStore,
        key: &str,
        r: &TierPartRef,
        off: u64,
        len: u64,
        stage: &mut ReadStage,
    ) -> TierResult<Vec<u8>> {
        self.read_impl(store, key, r, off, len, Some(stage))
    }

    fn next_chunk(reqs: &[TierReadReq], chunk_bytes: u64, at: u64) -> Option<u64> {
        let mut next: Option<u64> = None;
        for req in reqs {
            if req.len > 0 && (req.off + req.len - 1) / chunk_bytes >= at {
                let cand = at.max(req.off / chunk_bytes);
                next = Some(match next {
                    Some(prev) => prev.min(cand),
                    None => cand,
                });
            }
        }
        next
    }

    fn read_batch_impl(
        &mut self,
        store: &dyn ObjectStore,
        key: &str,
        r: &TierPartRef,
        reqs: &[TierReadReq],
        mut stage: Option<&mut ReadStage>,
    ) -> TierResult<Vec<Vec<u8>>> {
        for req in reqs {
            if req.len > 0 && (req.off > r.byte_len || req.len > r.byte_len - req.off) {
                return Err(TierError::arg(format!("a read is outside object {key}")));
            }
        }
        let mut results: Vec<Vec<u8>> =
            reqs.iter().map(|req| vec![0u8; req.len as usize]).collect();
        let hi = r.obj_hash[0];
        let lo = r.obj_hash[1];
        let cb64 = u64::from(self.chunk_bytes);
        let mut at = Self::next_chunk(reqs, cb64, 0);

        while at.is_some() {
            let mut gets: Vec<(u64, u64)> = Vec::new();
            let mut batch_bytes = 0u64;

            while let Some(cidx) = at {
                let ckey = (hi, lo, cidx as u32);
                let chunk_off = cidx * cb64;
                let clen = u64::from(self.chunk_bytes_of(r.byte_len, cidx as u32));
                if self.entries.contains_key(&ckey) {
                    let mut hit_buf = vec![0u8; clen as usize];
                    if self.serve_hit(ckey, 0, &mut hit_buf) {
                        for (ri, req) in reqs.iter().enumerate() {
                            self.copy_slice(
                                req.off,
                                req.len,
                                cidx as u32,
                                &mut results[ri],
                                &hit_buf,
                            );
                        }
                        at = Self::next_chunk(reqs, cb64, cidx + 1);
                        continue;
                    }
                    self.drop_entry(ckey);
                }

                let (join, gap) = match gets.last() {
                    Some(&(prev_off, prev_len)) => {
                        let g = chunk_off - prev_off - prev_len;
                        (g <= COALESCE_GAP_CHUNKS * cb64, g)
                    }
                    None => (false, 0),
                };
                let add = clen + if join { gap } else { 0 };
                if (!join && gets.len() == FETCH_BATCH_MAX)
                    || batch_bytes + add > u64::from(SIFT_TIER_MAX_RUN_BYTES)
                {
                    break;
                }
                if join {
                    if let Some(last) = gets.last_mut() {
                        last.1 += gap + clen;
                    }
                } else {
                    gets.push((chunk_off, clen));
                }
                batch_bytes += add;
                at = Self::next_chunk(reqs, cb64, cidx + 1);
            }

            if gets.is_empty() {
                break;
            }
            let range_gets: Vec<RangeGet<'_>> = gets
                .iter()
                .map(|&(off, len)| RangeGet { key, off, len })
                .collect();
            let payloads = if range_gets.len() > 1 {
                let res = store.get_ranges(&range_gets)?;
                self.stats.coalesced_batches += 1;
                res
            } else {
                vec![store.get_range(key, range_gets[0].off, range_gets[0].len)?]
            };
            self.stats.fetches += range_gets.len() as u64;
            self.stats.fetched_bytes += batch_bytes;

            for (rg, buf) in range_gets.iter().zip(payloads.iter()) {
                let mut pos = 0u64;
                while pos < rg.len {
                    let idx = ((rg.off + pos) / cb64) as u32;
                    let cb = self.chunk_bytes_of(r.byte_len, idx) as usize;
                    let piece = &buf[pos as usize..pos as usize + cb];
                    for (ri, req) in reqs.iter().enumerate() {
                        self.copy_slice(req.off, req.len, idx, &mut results[ri], piece);
                    }
                    self.stats.misses += 1;
                    if let Some(st) = stage.as_deref_mut() {
                        st.push(idx, piece);
                    } else if !self.entries.contains_key(&(hi, lo, idx)) {
                        let _ = self.store_chunk((hi, lo, idx), piece);
                    }
                    pos += cb64;
                }
            }
        }
        Ok(results)
    }

    /// Coalesced batch read of multiple ranges (`sift_tier_cache_read_batch`).
    pub fn read_batch(
        &mut self,
        store: &dyn ObjectStore,
        key: &str,
        r: &TierPartRef,
        reqs: &[TierReadReq],
    ) -> TierResult<Vec<Vec<u8>>> {
        self.read_batch_impl(store, key, r, reqs, None)
    }

    /// Coalesced batch read staging missed chunks until caller verifies checksums.
    pub fn read_batch_staged(
        &mut self,
        store: &dyn ObjectStore,
        key: &str,
        r: &TierPartRef,
        reqs: &[TierReadReq],
        stage: &mut ReadStage,
    ) -> TierResult<Vec<Vec<u8>>> {
        self.read_batch_impl(store, key, r, reqs, Some(stage))
    }
}
