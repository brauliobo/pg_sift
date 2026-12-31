//! Safe Rust state machine and algorithms for the bounded local chunk cache
//! (`src/col/f2/tier/{cache.c, cache_io.c}`).
//!
//! Owns the O(1) chunk map + intrusive-index LRU list, shard adoption sorting, range-read coalescing, prime planning, and
//! slot-generation fingerprinting without any unsafe code.

use std::collections::HashMap;

use crate::cache::{CacheStats, chunk_bytes_of};
use crate::crypto::fmix64;
use crate::fc_shm::FcLoc;
use crate::wire::SIFT_TIER_MAX_RUN_BYTES;

pub(crate) const CACHE_FDS: usize = 64;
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

impl CacheEntry {
    pub(crate) fn loc(&self) -> FcLoc {
        FcLoc { bytes: self.bytes, seg_id: self.seg_id, seg_off: self.seg_off, payload_crc: self.payload_crc }
    }

    pub(crate) fn set_loc(&mut self, loc: FcLoc) {
        self.seg_id = loc.seg_id;
        self.seg_off = loc.seg_off;
        self.payload_crc = loc.payload_crc;
    }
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

/// Planned contiguous range GET for coalesced batch reads.
pub use sift_abi::ffi::CSiftSectionRef as BatchGetRange;

/// Validates what a cache is opened with.
pub fn validate_cache_open_args(dir_len: usize, budget_bytes: u64, chunk_bytes: u32) -> Result<(), &'static str> {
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

/// Pure-Rust bounded local chunk cache index and LRU.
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
    pub shard_cursor: u8,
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
            shard_cursor: 0,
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
        let node = LruNode { entry, prev: None, next: None };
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
        self.stats.resident_bytes = self.stats.resident_bytes.wrapping_add(u64::from(bytes) + CHUNK_TRAILER_LEN);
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

    /// Removes `key` from the index and the LRU list.
    pub fn remove(&mut self, key: ChunkKey) -> Option<CacheEntry> {
        let idx = self.entries.remove(&key)?;
        self.unlink_node(idx);
        let entry = self.nodes[idx].entry;
        self.free_nodes.push(idx);
        self.local_gen = self.local_gen.wrapping_add(1);
        self.stats.resident_bytes =
            self.stats.resident_bytes.saturating_sub(u64::from(entry.bytes) + CHUNK_TRAILER_LEN);
        self.stats.resident_chunks = self.stats.resident_chunks.saturating_sub(1);
        Some(entry)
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

    /// Clears the in-memory index.
    pub fn forget_index(&mut self) {
        self.entries.clear();
        self.nodes.clear();
        self.free_nodes.clear();
        self.mru = None;
        self.lru = None;
        self.stats.resident_bytes = 0;
        self.stats.resident_chunks = 0;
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
    if (!join && gets.len() == FETCH_BATCH_MAX) || cur_bytes.saturating_add(add) > u64::from(SIFT_TIER_MAX_RUN_BYTES) {
        return None;
    }
    if join {
        if let Some(prev) = gets.last_mut() {
            prev.len += gap + u64::from(len);
        }
    } else {
        gets.push(BatchGetRange { off, len: u64::from(len) });
    }
    Some(add)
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
        ((root_off / cb) as u32, ((root_off + u64::from(root_len) - 1) / cb) as u32)
    } else {
        (0u32, 0u32)
    };
    if first != last {
        return None;
    }
    let len = chunk_bytes_of(chunk_bytes, byte_len, first);
    Some((first, len))
}
