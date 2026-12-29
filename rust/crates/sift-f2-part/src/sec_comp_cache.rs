//! Bounded process-local LRU cache for decoded, CRC32C-verified `SFBS` 64 KiB
//! blocks.

/// Maximum byte budget for the process-local decoded `SFBS` block LRU cache
/// (16 MiB = up to 256 × 64 KiB blocks).
pub const SIFT_SFBS_BLK_CACHE_MAX_BYTES: usize = 16 * 1024 * 1024;

/// Computes the process-local decoded `SFBS` block cache byte budget from
/// `sift.backend_cache_kb * 1024`: 0 when disabled, otherwise
/// `min(limit_bytes / 2, 16 MiB)`.
#[inline]
pub const fn sfbs_blk_cache_budget(limit_bytes: usize) -> usize {
    if limit_bytes == 0 {
        0
    } else {
        let half = limit_bytes / 2;
        if half < SIFT_SFBS_BLK_CACHE_MAX_BYTES {
            half
        } else {
            SIFT_SFBS_BLK_CACHE_MAX_BYTES
        }
    }
}

/// Process-local key uniquely identifying an immutable `SFBS` 64 KiB block on disk.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub struct SfbsBlockKey {
    pub spc_oid: u32,
    pub db_oid: u32,
    pub rel_number: u32,
    pub header_blk: u32,
    pub part_id: u32,
    pub part_gen: u64,
    pub sec_off: u64,
    pub sec_tag: u16,
    pub blk_idx: u32,
}

const SFBS_LRU_NONE: u32 = u32::MAX;

#[derive(Debug)]
struct SfbsLruEntry {
    key: SfbsBlockKey,
    rel_hash: u32,
    tick: u64,
    prev: u32,
    next: u32,
    data: Box<[u8]>,
}

/// Bounded process-local LRU cache for decoded, CRC32C-verified `SFBS` blocks.
#[derive(Debug)]
pub struct SfbsBlockCache {
    index: std::collections::HashMap<SfbsBlockKey, u32>,
    slots: Vec<Option<SfbsLruEntry>>,
    free: Vec<u32>,
    head: u32,
    tail: u32,
    total_bytes: usize,
}

impl Default for SfbsBlockCache {
    fn default() -> Self {
        Self::new()
    }
}

impl SfbsBlockCache {
    pub fn new() -> Self {
        Self {
            index: std::collections::HashMap::new(),
            slots: Vec::new(),
            free: Vec::new(),
            head: SFBS_LRU_NONE,
            tail: SFBS_LRU_NONE,
            total_bytes: 0,
        }
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.index.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.index.is_empty()
    }

    #[inline]
    pub fn total_bytes(&self) -> usize {
        self.total_bytes
    }

    #[inline]
    pub fn oldest_tick(&self) -> u64 {
        if self.tail == SFBS_LRU_NONE {
            return u64::MAX;
        }
        self.slots
            .get(self.tail as usize)
            .and_then(|s| s.as_ref())
            .map_or(u64::MAX, |e| e.tick)
    }

    #[inline]
    pub fn evict_one(&mut self) -> bool {
        self.evict_lru()
    }

    pub fn clear(&mut self) {
        if self.index.is_empty() {
            return;
        }
        self.index.clear();
        self.slots.clear();
        self.free.clear();
        self.head = SFBS_LRU_NONE;
        self.tail = SFBS_LRU_NONE;
        self.total_bytes = 0;
    }

    pub fn enforce_budget(&mut self, max_bytes: usize) {
        if max_bytes == 0 {
            self.clear();
            return;
        }
        while self.total_bytes > max_bytes && self.evict_lru() {}
    }

    #[inline]
    pub fn set_head_tick(&mut self, tick: u64) {
        if let Some(e) = self.slot_mut(self.head) {
            e.tick = tick;
        }
    }

    pub fn get_slice(
        &mut self,
        key: &SfbsBlockKey,
        in_blk: usize,
        dst: &mut [u8],
        max_bytes: usize,
    ) -> bool {
        if max_bytes == 0 {
            self.clear();
            return false;
        }
        if self.total_bytes > max_bytes {
            self.enforce_budget(max_bytes);
        }
        let Some(&slot) = self.index.get(key) else {
            return false;
        };
        let Some(entry) = self.slots.get(slot as usize).and_then(|s| s.as_ref()) else {
            return false;
        };
        let Some(end) = in_blk.checked_add(dst.len()) else {
            return false;
        };
        if end > entry.data.len() {
            return false;
        }
        dst.copy_from_slice(&entry.data[in_blk..end]);
        if self.head != slot {
            self.unlink(slot);
            self.push_front(slot);
        }
        true
    }

    pub fn insert(
        &mut self,
        key: SfbsBlockKey,
        rel_hash: u32,
        data: Box<[u8]>,
        max_bytes: usize,
    ) {
        self.insert_tick(key, rel_hash, data, max_bytes, 0);
    }

    pub fn insert_tick(
        &mut self,
        key: SfbsBlockKey,
        rel_hash: u32,
        data: Box<[u8]>,
        max_bytes: usize,
        tick: u64,
    ) {
        if max_bytes == 0 {
            self.clear();
            return;
        }
        let entry_bytes = data.len();
        if entry_bytes == 0 || entry_bytes > max_bytes {
            self.enforce_budget(max_bytes);
            return;
        }
        if let Some(&existing) = self.index.get(&key) {
            self.remove_slot(existing);
        }
        while self.total_bytes.saturating_add(entry_bytes) > max_bytes && self.evict_lru() {}
        let slot = self.free.pop().unwrap_or_else(|| {
            let idx = self.slots.len() as u32;
            self.slots.push(None);
            idx
        });
        self.slots[slot as usize] = Some(SfbsLruEntry {
            key,
            rel_hash,
            tick,
            prev: SFBS_LRU_NONE,
            next: SFBS_LRU_NONE,
            data,
        });
        self.push_front(slot);
        self.index.insert(key, slot);
        self.total_bytes = self.total_bytes.saturating_add(entry_bytes);
    }

    pub fn invalidate_rel(&mut self, hashvalue: u32, mut matches: impl FnMut(u32, u32) -> bool) {
        if hashvalue == 0 {
            self.clear();
            return;
        }
        let mut cur = self.head;
        while cur != SFBS_LRU_NONE {
            let Some((next, rel_hash)) = self
                .slots
                .get(cur as usize)
                .and_then(|s| s.as_ref())
                .map(|e| (e.next, e.rel_hash))
            else {
                break;
            };
            if matches(rel_hash, hashvalue) {
                self.remove_slot(cur);
            }
            cur = next;
        }
    }

    fn slot_mut(&mut self, slot: u32) -> Option<&mut SfbsLruEntry> {
        self.slots.get_mut(slot as usize).and_then(|s| s.as_mut())
    }

    fn unlink(&mut self, slot: u32) {
        let Some((prev, next)) = self
            .slots
            .get(slot as usize)
            .and_then(|s| s.as_ref())
            .map(|e| (e.prev, e.next))
        else {
            return;
        };
        if prev != SFBS_LRU_NONE {
            if let Some(p) = self.slot_mut(prev) {
                p.next = next;
            }
        } else {
            self.head = next;
        }
        if next != SFBS_LRU_NONE {
            if let Some(n) = self.slot_mut(next) {
                n.prev = prev;
            }
        } else {
            self.tail = prev;
        }
        if let Some(e) = self.slot_mut(slot) {
            e.prev = SFBS_LRU_NONE;
            e.next = SFBS_LRU_NONE;
        }
    }

    fn push_front(&mut self, slot: u32) {
        let old_head = self.head;
        if let Some(e) = self.slot_mut(slot) {
            e.prev = SFBS_LRU_NONE;
            e.next = old_head;
        }
        if old_head != SFBS_LRU_NONE {
            if let Some(h) = self.slot_mut(old_head) {
                h.prev = slot;
            }
        } else {
            self.tail = slot;
        }
        self.head = slot;
    }

    fn remove_slot(&mut self, slot: u32) -> bool {
        self.unlink(slot);
        let Some(entry) = self.slots.get_mut(slot as usize).and_then(Option::take) else {
            return false;
        };
        self.index.remove(&entry.key);
        self.total_bytes = self.total_bytes.saturating_sub(entry.data.len());
        self.free.push(slot);
        true
    }

    fn evict_lru(&mut self) -> bool {
        self.tail != SFBS_LRU_NONE && self.remove_slot(self.tail)
    }
}
