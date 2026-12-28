#![forbid(unsafe_code)]

//! Safe LRU and budget-accounting cores for Format 2 granule/frame/block caches
//! and the per-page pending-delete LRU.

use std::collections::{HashMap, VecDeque};
use std::hash::{BuildHasher, Hasher};

use crate::chain_cache::CacheRelLocator;

const FX_K: u64 = 0x517c_c1b7_2722_0a95;

#[derive(Copy, Clone, Debug, Default)]
struct FxHasher(u64);

impl FxHasher {
    #[inline]
    fn add(&mut self, word: u64) {
        self.0 = (self.0.rotate_left(5) ^ word).wrapping_mul(FX_K);
    }
}

impl Hasher for FxHasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }

    #[inline]
    fn write(&mut self, mut bytes: &[u8]) {
        while bytes.len() >= 8 {
            let w = u64::from_ne_bytes(bytes[..8].try_into().unwrap());
            self.add(w);
            bytes = &bytes[8..];
        }
        if bytes.len() >= 4 {
            let w = u32::from_ne_bytes(bytes[..4].try_into().unwrap());
            self.add(u64::from(w));
            bytes = &bytes[4..];
        }
        for &b in bytes {
            self.add(u64::from(b));
        }
    }

    #[inline]
    fn write_u32(&mut self, i: u32) {
        self.add(u64::from(i));
    }

    #[inline]
    fn write_u64(&mut self, i: u64) {
        self.add(i);
    }
}

#[derive(Copy, Clone, Debug, Default)]
struct FxBuildHasher;

impl BuildHasher for FxBuildHasher {
    type Hasher = FxHasher;

    #[inline]
    fn build_hasher(&self) -> FxHasher {
        FxHasher(0)
    }
}

/// Key for a cached lazy granule buffer (`GKey`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub struct GranuleCacheKey {
    pub locator: CacheRelLocator,
    pub part_gen: u64,
    pub header_blk: u32,
    pub granule_id: u32,
    pub schema_hash: u32,
}

/// Key for a cached decoded frame (`FKey`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub struct FrameCacheKey {
    pub granule: GranuleCacheKey,
    pub col: u32,
    pub frame: u32,
}

/// Key for a cached row-pack block (`BKey`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub struct BlockCacheKey {
    pub locator: CacheRelLocator,
    pub part_gen: u64,
    pub header_blk: u32,
    pub blk: u32,
}

/// Cached granule metadata holding opaque host handles.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct GranuleSlot<Gb, Pin, Entry> {
    pub relhash: u32,
    pub gb: Gb,
    pub pin: Pin,
    pub bytes: usize,
    pub c_entry: Entry,
}

/// Cached frame metadata holding opaque host buffer handles.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct FrameSlot<Off, Bytes, F8> {
    pub key: FrameCacheKey,
    pub relhash: u32,
    pub tick: u64,
    pub bytes: usize,
    pub off: Off,
    pub bytes_buf: Bytes,
    pub nstr: u32,
    pub f8: F8,
}

/// Cached row-pack block metadata holding an opaque host block handle.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct BlockSlot<Blk> {
    pub relhash: u32,
    pub tick: u64,
    pub block: Blk,
}

/// Moves `key` to the back (MRU) of `lru`.
pub(crate) fn touch_lru<K: PartialEq>(lru: &mut VecDeque<K>, key: K) {
    if lru.back() != Some(&key) {
        lru.retain(|k| k != &key);
        lru.push_back(key);
    }
}

/// Safe data-structure core for `GCacheState` (`gcache` + `fcache` + `bcache`).
#[derive(Clone, Debug)]
pub struct GCacheCore<Gb, Pin, Entry, Off, Bytes, F8, Blk> {
    pub g_inited: bool,
    g_map: HashMap<GranuleCacheKey, GranuleSlot<Gb, Pin, Entry>, FxBuildHasher>,
    pub g_cached_bytes: usize,

    pub f_inited: bool,
    f_map: HashMap<FrameCacheKey, FrameSlot<Off, Bytes, F8>, FxBuildHasher>,
    f_lru: VecDeque<FrameCacheKey>,
    pub f_cached_bytes: usize,
    pub f_unkept: Option<FrameSlot<Off, Bytes, F8>>,

    pub b_inited: bool,
    b_map: HashMap<BlockCacheKey, BlockSlot<Blk>, FxBuildHasher>,
    b_lru: VecDeque<BlockCacheKey>,
}

impl<Gb, Pin, Entry, Off, Bytes, F8, Blk> Default
    for GCacheCore<Gb, Pin, Entry, Off, Bytes, F8, Blk>
{
    fn default() -> Self {
        Self::new()
    }
}

impl<Gb, Pin, Entry, Off, Bytes, F8, Blk> GCacheCore<Gb, Pin, Entry, Off, Bytes, F8, Blk> {
    #[must_use]
    pub fn new() -> Self {
        Self {
            g_inited: false,
            g_map: HashMap::with_hasher(FxBuildHasher),
            g_cached_bytes: 0,
            f_inited: false,
            f_map: HashMap::with_hasher(FxBuildHasher),
            f_lru: VecDeque::new(),
            f_cached_bytes: 0,
            f_unkept: None,
            b_inited: false,
            b_map: HashMap::with_hasher(FxBuildHasher),
            b_lru: VecDeque::new(),
        }
    }

    // ---- Granule cache ----

    #[must_use]
    pub fn g_get(&self, key: &GranuleCacheKey) -> Option<&GranuleSlot<Gb, Pin, Entry>> {
        self.g_map.get(key)
    }

    pub fn g_values(&self) -> impl Iterator<Item = &GranuleSlot<Gb, Pin, Entry>> {
        self.g_map.values()
    }

    pub fn g_remove(&mut self, key: &GranuleCacheKey) -> Option<GranuleSlot<Gb, Pin, Entry>> {
        let slot = self.g_map.remove(key)?;
        self.g_cached_bytes = self.g_cached_bytes.saturating_sub(slot.bytes);
        Some(slot)
    }

    pub fn g_insert(
        &mut self,
        key: GranuleCacheKey,
        slot: GranuleSlot<Gb, Pin, Entry>,
    ) -> Option<GranuleSlot<Gb, Pin, Entry>> {
        let prev = self.g_remove(&key);
        self.g_cached_bytes += slot.bytes;
        self.g_map.insert(key, slot);
        prev
    }

    pub fn g_update_bytes(&mut self, key: &GranuleCacheKey, now_bytes: usize) -> bool {
        let Some(s) = self.g_map.get_mut(key) else {
            return false;
        };
        let old = s.bytes;
        s.bytes = now_bytes;
        self.g_cached_bytes = self.g_cached_bytes.saturating_sub(old) + now_bytes;
        true
    }

    pub fn g_drain_matching(
        &mut self,
        pred: impl Fn(&GranuleCacheKey, &GranuleSlot<Gb, Pin, Entry>) -> bool,
    ) -> Vec<GranuleSlot<Gb, Pin, Entry>> {
        let keys: Vec<GranuleCacheKey> = self
            .g_map
            .iter()
            .filter_map(|(k, v)| pred(k, v).then_some(*k))
            .collect();
        keys.into_iter().filter_map(|k| self.g_remove(&k)).collect()
    }

    // ---- Frame cache ----

    #[must_use]
    pub fn f_oldest_tick(&self) -> u64 {
        self.f_lru
            .front()
            .and_then(|k| self.f_map.get(k))
            .map_or(u64::MAX, |s| s.tick)
    }

    pub fn f_touch_get(
        &mut self,
        key: &FrameCacheKey,
        tick: u64,
    ) -> Option<FrameSlot<Off, Bytes, F8>>
    where
        Off: Copy,
        Bytes: Copy,
        F8: Copy,
    {
        let out = {
            let s = self.f_map.get_mut(key)?;
            s.tick = tick;
            *s
        };
        touch_lru(&mut self.f_lru, *key);
        Some(out)
    }

    pub fn f_remove(&mut self, key: &FrameCacheKey) -> Option<FrameSlot<Off, Bytes, F8>> {
        let slot = self.f_map.remove(key)?;
        self.f_cached_bytes = self.f_cached_bytes.saturating_sub(slot.bytes);
        self.f_lru.retain(|k| k != key);
        Some(slot)
    }

    pub fn f_evict_one(&mut self) -> Option<FrameSlot<Off, Bytes, F8>> {
        let k = self.f_lru.front().copied()?;
        self.f_remove(&k)
    }

    pub fn f_evict_to(&mut self, limit: usize, extra: usize) -> Vec<FrameSlot<Off, Bytes, F8>> {
        let mut evicted = Vec::new();
        while self.f_cached_bytes.saturating_add(extra) > limit {
            let Some(s) = self.f_evict_one() else {
                break;
            };
            evicted.push(s);
        }
        evicted
    }

    pub fn f_insert(
        &mut self,
        slot: FrameSlot<Off, Bytes, F8>,
    ) -> Option<FrameSlot<Off, Bytes, F8>> {
        let key = slot.key;
        let prev = self.f_remove(&key);
        self.f_cached_bytes += slot.bytes;
        self.f_map.insert(key, slot);
        self.f_lru.push_back(key);
        prev
    }

    pub fn f_drain_all(&mut self) -> Vec<FrameSlot<Off, Bytes, F8>> {
        let mut out = Vec::with_capacity(self.f_map.len());
        while let Some(s) = self.f_evict_one() {
            out.push(s);
        }
        self.f_unkept = None;
        out
    }

    pub fn f_drain_matching(
        &mut self,
        pred: impl Fn(&FrameCacheKey, &FrameSlot<Off, Bytes, F8>) -> bool,
    ) -> Vec<FrameSlot<Off, Bytes, F8>> {
        let keys: Vec<FrameCacheKey> = self
            .f_map
            .iter()
            .filter_map(|(k, v)| pred(k, v).then_some(*k))
            .collect();
        keys.into_iter().filter_map(|k| self.f_remove(&k)).collect()
    }

    // ---- Row-pack block cache ----

    #[must_use]
    pub fn b_oldest_tick(&self) -> u64 {
        self.b_lru
            .front()
            .and_then(|k| self.b_map.get(k))
            .map_or(u64::MAX, |s| s.tick)
    }

    pub fn b_touch_get(&mut self, key: &BlockCacheKey, tick: u64) -> Option<Blk>
    where
        Blk: Copy,
    {
        let blk = {
            let s = self.b_map.get_mut(key)?;
            s.tick = tick;
            s.block
        };
        touch_lru(&mut self.b_lru, *key);
        Some(blk)
    }

    pub fn b_remove(&mut self, key: &BlockCacheKey) -> Option<BlockSlot<Blk>> {
        let slot = self.b_map.remove(key)?;
        self.b_lru.retain(|k| k != key);
        Some(slot)
    }

    pub fn b_evict_one(&mut self) -> Option<BlockSlot<Blk>> {
        let k = self.b_lru.front().copied()?;
        self.b_remove(&k)
    }

    pub fn b_insert(&mut self, key: BlockCacheKey, slot: BlockSlot<Blk>) -> Option<BlockSlot<Blk>> {
        let prev = self.b_remove(&key);
        self.b_map.insert(key, slot);
        self.b_lru.push_back(key);
        prev
    }

    pub fn b_drain_all(&mut self) -> Vec<BlockSlot<Blk>> {
        let mut out = Vec::with_capacity(self.b_map.len());
        while let Some(s) = self.b_evict_one() {
            out.push(s);
        }
        out
    }

    pub fn b_drain_matching(
        &mut self,
        pred: impl Fn(&BlockCacheKey, &BlockSlot<Blk>) -> bool,
    ) -> Vec<BlockSlot<Blk>> {
        let keys: Vec<BlockCacheKey> = self
            .b_map
            .iter()
            .filter_map(|(k, v)| pred(k, v).then_some(*k))
            .collect();
        keys.into_iter().filter_map(|k| self.b_remove(&k)).collect()
    }
}

/// Budgeted per-page pending-delete index LRU cache.
#[derive(Clone, Debug)]
pub struct PagePdelLru<H> {
    entries: HashMap<(u64, u32), (H, usize)>,
    lru: VecDeque<(u64, u32)>,
    bytes: usize,
}

impl<H> Default for PagePdelLru<H> {
    fn default() -> Self {
        Self::new()
    }
}

impl<H> PagePdelLru<H> {
    #[must_use]
    pub fn new() -> Self {
        Self {
            entries: HashMap::new(),
            lru: VecDeque::new(),
            bytes: 0,
        }
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn touch_get(&mut self, key: (u64, u32)) -> Option<H>
    where
        H: Copy,
    {
        let &(h, _) = self.entries.get(&key)?;
        touch_lru(&mut self.lru, key);
        Some(h)
    }

    /// Inserts `(key, handle, entry_bytes)`, then evicts oldest entries while
    /// `self.bytes > limit && self.lru.len() > 1`. Returns evicted handles.
    pub fn insert_within_budget(
        &mut self,
        key: (u64, u32),
        handle: H,
        entry_bytes: usize,
        limit: usize,
    ) -> Vec<H> {
        let mut evicted = Vec::new();
        if let Some((old_h, old_b)) = self.entries.remove(&key) {
            self.bytes = self.bytes.saturating_sub(old_b);
            self.lru.retain(|k| k != &key);
            evicted.push(old_h);
        }
        self.bytes += entry_bytes;
        self.entries.insert(key, (handle, entry_bytes));
        self.lru.push_back(key);
        while self.bytes > limit && self.lru.len() > 1 {
            let Some(old_k) = self.lru.pop_front() else {
                break;
            };
            if let Some((old_h, old_b)) = self.entries.remove(&old_k) {
                self.bytes = self.bytes.saturating_sub(old_b);
                evicted.push(old_h);
            }
        }
        evicted
    }
}
