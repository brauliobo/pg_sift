//! Safe Rust state machine and algorithms for the bounded local chunk cache
//! (`src/col/f2/tier/{cache.c, cache_io.c}`).
//!
//! Owns the O(1) chunk map + intrusive-index LRU list, the 64-slot open-FD LRU
//! table, shard adoption sorting, range-read coalescing, prime planning, and
//! slot-generation fingerprinting without any unsafe code.

use std::collections::HashMap;

use crate::cache::{CacheStats, chunk_bytes_of};
use crate::crypto::fmix64;
use crate::wire::SIFT_TIER_MAX_RUN_BYTES;

pub const CACHE_FDS: usize = 64;
pub(crate) const COALESCE_GAP_CHUNKS: u64 = 1;
pub(crate) const FETCH_BATCH_MAX: usize = 16;
pub const CHUNK_TRAILER_LEN: u64 = 8;
pub(crate) const DIR_PATH_MAX_BYTES: usize = 479;
const SLOT_GEN_SEED: u64 = 0x9E37_79B9_7F4A_7C15;

/// Unique key identifying one cached chunk: `(obj_hash_hi, obj_hash_lo, chunk_idx)`.
pub type ChunkKey = (u64, u64, u32);

/// One resident chunk metadata record (mirrors `Chunk` in `cache_int.h`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct CacheEntry {
    pub key: ChunkKey,
    pub bytes: u32,
    pub seg_id: u32,
    pub seg_off: u32,
    pub payload_crc: u32,
    pub slot_gen: u64,
    pub mtime_sec: i64,
    pub fresh: bool,
}

#[derive(Copy, Clone, Debug)]
struct LruNode {
    entry: CacheEntry,
    prev: Option<usize>,
    next: Option<usize>,
}

/// One discovered chunk file during directory adoption (`Found` in `cache.c`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct FoundChunk {
    pub hi: u64,
    pub lo: u64,
    pub idx: u32,
    pub bytes: u32,
    pub mtime_ns: i64,
}

/// One open file-descriptor slot in the 64-slot FD LRU cache (`ChunkFd`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct FdSlot {
    pub key: Option<ChunkKey>,
    pub fd: i32,
    pub used: u64,
}

/// Planned contiguous range GET for coalesced batch reads.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct BatchGetRange {
    pub off: u64,
    pub len: u64,
}

/// Validates `sift_tier_cache_open_ext` arguments.
pub fn validate_cache_open_args(
    dir_len: usize,
    budget_bytes: u64,
    chunk_bytes: u32,
) -> Result<(), &'static str> {
    if chunk_bytes < 4096
        || !chunk_bytes.is_multiple_of(4096)
        || chunk_bytes > SIFT_TIER_MAX_RUN_BYTES
        || budget_bytes < u64::from(chunk_bytes)
        || dir_len >= DIR_PATH_MAX_BYTES
    {
        return Err(
            "the cache needs a chunk of a multiple of 4096 bytes up to 16 MiB, a budget of at least one chunk and a directory name that fits",
        );
    }
    Ok(())
}

/// Pure-Rust bounded local chunk cache index, LRU, and FD slot table.
#[derive(Clone, Debug)]
pub struct TierCacheEngine {
    entries: HashMap<ChunkKey, usize>,
    nodes: Vec<LruNode>,
    free_nodes: Vec<usize>,
    mru: Option<usize>,
    lru: Option<usize>,
    pub budget: u64,
    pub chunk_bytes: u32,
    pub unsynced_bytes: u64,
    pub local_gen: u64,
    pub chunk_gen_seq: u64,
    pub store_errors: u64,
    pub shared_hits: u64,
    pub shard_cursor: u8,
    fd_clock: u64,
    fds: [FdSlot; CACHE_FDS],
    pub stats: CacheStats,
}

impl TierCacheEngine {
    pub fn new(budget: u64, chunk_bytes: u32) -> Self {
        Self {
            entries: HashMap::new(),
            nodes: Vec::new(),
            free_nodes: Vec::new(),
            mru: None,
            lru: None,
            budget,
            chunk_bytes,
            unsynced_bytes: 0,
            local_gen: 1,
            chunk_gen_seq: 0,
            store_errors: 0,
            shared_hits: 0,
            shard_cursor: 0,
            fd_clock: 0,
            fds: [FdSlot::default(); CACHE_FDS],
            stats: CacheStats::default(),
        }
    }

    pub fn find(&self, key: ChunkKey) -> Option<&CacheEntry> {
        let &idx = self.entries.get(&key)?;
        Some(&self.nodes[idx].entry)
    }

    pub fn find_mut(&mut self, key: ChunkKey) -> Option<&mut CacheEntry> {
        let &idx = self.entries.get(&key)?;
        Some(&mut self.nodes[idx].entry)
    }

    fn unlink_node(&mut self, idx: usize) {
        let prev = self.nodes[idx].prev.take();
        let next = self.nodes[idx].next.take();
        match prev {
            Some(p) => self.nodes[p].next = next,
            None => self.mru = next,
        }
        match next {
            Some(nx) => self.nodes[nx].prev = prev,
            None => self.lru = prev,
        }
    }

    fn push_front(&mut self, idx: usize) {
        let old_mru = self.mru;
        self.nodes[idx].prev = None;
        self.nodes[idx].next = old_mru;
        if let Some(m) = old_mru {
            self.nodes[m].prev = Some(idx);
        }
        self.mru = Some(idx);
        if self.lru.is_none() {
            self.lru = Some(idx);
        }
    }

    fn push_back(&mut self, idx: usize) {
        let old_lru = self.lru;
        self.nodes[idx].prev = old_lru;
        self.nodes[idx].next = None;
        if let Some(l) = old_lru {
            self.nodes[l].next = Some(idx);
        } else {
            self.mru = Some(idx);
        }
        self.lru = Some(idx);
    }

    pub fn touch(&mut self, key: ChunkKey) {
        if let Some(&idx) = self.entries.get(&key)
            && self.mru != Some(idx)
        {
            self.unlink_node(idx);
            self.push_front(idx);
        }
    }

    fn insert_node(&mut self, key: ChunkKey, bytes: u32, at_lru: bool) -> usize {
        self.chunk_gen_seq = self.chunk_gen_seq.wrapping_add(1);
        let entry = CacheEntry {
            key,
            bytes,
            seg_id: 0,
            seg_off: 0,
            payload_crc: 0,
            slot_gen: self.chunk_gen_seq,
            mtime_sec: 0,
            fresh: false,
        };
        let node = LruNode {
            entry,
            prev: None,
            next: None,
        };
        let idx = if let Some(slot) = self.free_nodes.pop() {
            self.nodes[slot] = node;
            slot
        } else {
            let slot = self.nodes.len();
            self.nodes.push(node);
            slot
        };
        self.entries.insert(key, idx);
        if at_lru {
            self.push_back(idx);
        } else {
            self.push_front(idx);
        }
        self.local_gen = self.local_gen.wrapping_add(1);
        self.stats.resident_bytes = self
            .stats
            .resident_bytes
            .wrapping_add(u64::from(bytes) + CHUNK_TRAILER_LEN);
        self.stats.resident_chunks = self.stats.resident_chunks.wrapping_add(1);
        idx
    }

    /// Inserts a new chunk at the MRU front and returns a mutable reference to it.
    pub fn add(&mut self, key: ChunkKey, bytes: u32) -> &mut CacheEntry {
        if let Some(&idx) = self.entries.get(&key) {
            self.unlink_node(idx);
            self.push_front(idx);
            return &mut self.nodes[idx].entry;
        }
        let idx = self.insert_node(key, bytes, false);
        &mut self.nodes[idx].entry
    }

    /// Inserts a discovered peer chunk at the LRU tail (for `adopt_shards`).
    pub(crate) fn add_lru(&mut self, key: ChunkKey, bytes: u32) {
        if self.entries.contains_key(&key) {
            return;
        }
        let _ = self.insert_node(key, bytes, true);
    }

    /// Removes `key` from the index, LRU, and FD table, returning the removed
    /// entry and any open file descriptor that the caller must close.
    pub fn remove(&mut self, key: ChunkKey) -> Option<(CacheEntry, Option<i32>)> {
        let idx = self.entries.remove(&key)?;
        self.unlink_node(idx);
        let entry = self.nodes[idx].entry;
        self.free_nodes.push(idx);
        let fd = self.take_fd_for(key);
        self.local_gen = self.local_gen.wrapping_add(1);
        self.stats.resident_bytes = self
            .stats
            .resident_bytes
            .saturating_sub(u64::from(entry.bytes) + CHUNK_TRAILER_LEN);
        self.stats.resident_chunks = self.stats.resident_chunks.saturating_sub(1);
        Some((entry, fd))
    }

    /// Returns the least-recently-used chunk key, if any.
    pub fn lru_key(&self) -> Option<ChunkKey> {
        let idx = self.lru?;
        Some(self.nodes[idx].entry.key)
    }

    /// Returns all entries ordered from LRU to MRU (used by `recover_directory`).
    pub fn entries_lru_to_mru(&self) -> Vec<CacheEntry> {
        let mut out = Vec::with_capacity(self.entries.len());
        let mut cur = self.lru;
        while let Some(idx) = cur {
            out.push(self.nodes[idx].entry);
            cur = self.nodes[idx].prev;
        }
        out
    }

    /// Clears the in-memory index and returns all open FDs to close.
    pub fn forget_index(&mut self) -> Vec<i32> {
        let fds = self.drain_fds();
        self.entries.clear();
        self.nodes.clear();
        self.free_nodes.clear();
        self.mru = None;
        self.lru = None;
        self.stats.resident_bytes = 0;
        self.stats.resident_chunks = 0;
        fds
    }

    /// Returns resident chunk keys covering `[off, off + len)`.
    pub fn forget_range_keys(&self, hi: u64, lo: u64, off: u64, len: u64) -> Vec<ChunkKey> {
        if len == 0 {
            return Vec::new();
        }
        let cb = u64::from(self.chunk_bytes);
        let first = off / cb;
        let last = (off.saturating_add(len - 1)) / cb;
        let mut out = Vec::new();
        for i in first..=last {
            let key = (hi, lo, i as u32);
            if self.entries.contains_key(&key) {
                out.push(key);
            }
        }
        out
    }

    /// Computes `sift_tier_cache_slot_gen` fingerprint for `[off, off + len)`.
    pub fn slot_gen(&self, hi: u64, lo: u64, byte_len: u64, off: u64, len: u64) -> u64 {
        if len == 0 {
            return 0;
        }
        let Some(end_off) = off.checked_add(len) else {
            return 0;
        };
        if end_off > byte_len {
            return 0;
        }
        let cb = u64::from(self.chunk_bytes);
        let first = off / cb;
        let count = (end_off - 1) / cb - first + 1;
        let mut fp = SLOT_GEN_SEED;
        for k in 0..count {
            let i = first + k;
            let Some(e) = self.find((hi, lo, i as u32)) else {
                return 0;
            };
            fp = fmix64(fp ^ e.slot_gen.wrapping_add(i << 32));
        }
        if fp != 0 { fp } else { 1 }
    }

    /// Records `bytes` newly fetched and returns whether non-SHM incremental shard sync is due.
    pub fn record_fetched(&mut self, bytes: u64, use_shm: bool) -> bool {
        self.unsynced_bytes = self.unsynced_bytes.saturating_add(bytes);
        !use_shm && self.unsynced_bytes >= u64::from(self.chunk_bytes).max(self.budget / 4)
    }

    /// Advances the rotating shard cursor (wrapping `0..=255`).
    pub fn next_shard_cursor(&mut self) -> u8 {
        let cur = self.shard_cursor;
        self.shard_cursor = cur.wrapping_add(1);
        cur
    }

    // ---- 64-slot open-FD LRU table ----

    pub fn find_fd(&self, key: ChunkKey) -> Option<(usize, i32)> {
        for (i, slot) in self.fds.iter().enumerate() {
            if slot.key == Some(key) {
                return Some((i, slot.fd));
            }
        }
        None
    }

    pub fn touch_fd(&mut self, slot_idx: usize) {
        self.fd_clock = self.fd_clock.wrapping_add(1);
        self.fds[slot_idx].used = self.fd_clock;
    }

    pub fn pick_oldest_fd_slot(&mut self) -> (usize, Option<i32>) {
        let mut oldest = 0usize;
        for i in 1..CACHE_FDS {
            if self.fds[i].used < self.fds[oldest].used {
                oldest = i;
            }
        }
        let evicted = if self.fds[oldest].key.is_some() {
            let fd = self.fds[oldest].fd;
            self.fds[oldest] = FdSlot::default();
            Some(fd)
        } else {
            None
        };
        (oldest, evicted)
    }

    pub fn install_fd(&mut self, slot_idx: usize, key: ChunkKey, fd: i32) {
        self.fd_clock = self.fd_clock.wrapping_add(1);
        self.fds[slot_idx] = FdSlot {
            key: Some(key),
            fd,
            used: self.fd_clock,
        };
    }

    pub(crate) fn take_fd_for(&mut self, key: ChunkKey) -> Option<i32> {
        for slot in &mut self.fds {
            if slot.key == Some(key) {
                let fd = slot.fd;
                *slot = FdSlot::default();
                return Some(fd);
            }
        }
        None
    }

    pub fn drain_fds(&mut self) -> Vec<i32> {
        let mut out = Vec::new();
        for slot in &mut self.fds {
            if slot.key.is_some() {
                out.push(slot.fd);
                *slot = FdSlot::default();
            }
        }
        out
    }

    /// Sorts discovered chunk files oldest-mtime first and adopts them newest-to-oldest
    /// at the LRU tail so the oldest chunks end up closest to the LRU eviction head.
    pub fn adopt_found_chunks(&mut self, found: &mut [FoundChunk]) {
        sift_host::sort::sort_by_key(&mut found[..], |f| f.mtime_ns);
        for f in found.iter().rev() {
            self.add_lru((f.hi, f.lo, f.idx), f.bytes);
        }
    }
}

/// Copies the intersection of `[off, off + dst.len())` and chunk `idx` into `dst`.
pub fn copy_slice_into(chunk_bytes: u32, off: u64, dst: &mut [u8], idx: u32, chunk: &[u8]) {
    let start = u64::from(idx) * u64::from(chunk_bytes);
    let len = dst.len() as u64;
    let lo = off.max(start);
    let hi = off.saturating_add(len).min(start + u64::from(chunk_bytes));
    if hi > lo {
        let n = (hi - lo) as usize;
        let dst_off = (lo - off) as usize;
        let src_off = (lo - start) as usize;
        if src_off + n <= chunk.len() && dst_off + n <= dst.len() {
            dst[dst_off..dst_off + n].copy_from_slice(&chunk[src_off..src_off + n]);
        }
    }
}

/// Appends one missing chunk `(off, len)` to a coalesced batch `gets` list,
/// returning `Some(added_bytes)` if accepted or `None` if batch limits are reached.
pub fn try_append_batch_get(
    gets: &mut Vec<BatchGetRange>,
    chunk_bytes: u32,
    off: u64,
    len: u32,
    cur_bytes: u64,
) -> Option<u64> {
    let cb64 = u64::from(chunk_bytes);
    let (join, gap) = match gets.last() {
        Some(prev) => {
            let g = off.saturating_sub(prev.off + prev.len);
            (g <= COALESCE_GAP_CHUNKS * cb64, g)
        }
        None => (false, 0),
    };
    let add = u64::from(len) + if join { gap } else { 0 };
    if (!join && gets.len() == FETCH_BATCH_MAX)
        || cur_bytes.saturating_add(add) > u64::from(SIFT_TIER_MAX_RUN_BYTES)
    {
        return None;
    }
    if join {
        if let Some(prev) = gets.last_mut() {
            prev.len += gap + u64::from(len);
        }
    } else {
        gets.push(BatchGetRange {
            off,
            len: u64::from(len),
        });
    }
    Some(add)
}

/// Staged chunks buffered in memory until remote checksum verification succeeds.
#[derive(Clone, Debug, Default)]
pub struct StagedChunks {
    pub chunks: Vec<(u32, Vec<u8>)>,
}

impl StagedChunks {
    pub fn push(&mut self, idx: u32, piece: &[u8]) {
        if self.chunks.iter().any(|(i, _)| *i == idx) {
            return;
        }
        self.chunks.push((idx, piece.to_vec()));
    }
}

/// Computes the chunk index and byte length to prime for one `TierPartRef`.
/// Returns `None` if a v2 root spans multiple chunks.
pub fn prime_target_chunk(
    chunk_bytes: u32,
    is_v2: bool,
    root_off: u64,
    root_len: u32,
    byte_len: u64,
) -> Option<(u32, u32)> {
    let cb = u64::from(chunk_bytes);
    let (first, last) = if is_v2 {
        if root_len == 0 {
            return None;
        }
        (
            (root_off / cb) as u32,
            ((root_off + u64::from(root_len) - 1) / cb) as u32,
        )
    } else {
        (0u32, 0u32)
    };
    if first != last {
        return None;
    }
    let len = chunk_bytes_of(chunk_bytes, byte_len, first);
    Some((first, len))
}
