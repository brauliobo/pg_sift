//! Bounded process-local scan-resistant cache for decoded, CRC32C-verified
//! `SFBS` 64 KiB blocks (and small `<= 64 KiB` compressed sections).
//!
//! Uses a two-segment SLRU (probation + protected) with MRU eviction on
//! probation overflow so repeated sequential scans larger than the cache
//! capacity retain `~80%` of the working set instead of thrashing at `0%`,
//! paired with a consecutive-miss escape valve so permanent working-set shifts
//! still adapt to LRU and replace stale entries.

/// Maximum byte budget for the process-local `SFBS` block cache
/// (48 MiB = up to 768 × 64 KiB raw blocks, or ~2–3× more with compressed
/// secondary entries).
pub const SIFT_SFBS_BLK_CACHE_MAX_BYTES: usize = 48 * 1024 * 1024;

const SIFT_SFBS_LARGE_LIMIT_THRESHOLD: usize = 32 * 1024 * 1024;

/// Computes the process-local `SFBS` block cache byte budget from
/// `sift.backend_cache_kb * 1024`:
/// - `0` when disabled;
/// - `min(limit_bytes * 7 / 8, 48 MiB)` when `limit_bytes >= 32 MiB`;
/// - `limit_bytes / 2` for smaller budgets (preserving tight-budget RSS caps).
#[inline]
pub const fn sfbs_blk_cache_budget(limit_bytes: usize) -> usize {
    if limit_bytes == 0 {
        0
    } else if limit_bytes >= SIFT_SFBS_LARGE_LIMIT_THRESHOLD {
        let scaled = (limit_bytes / 8).saturating_mul(7) + ((limit_bytes % 8) * 7) / 8;
        if scaled < SIFT_SFBS_BLK_CACHE_MAX_BYTES {
            scaled
        } else {
            SIFT_SFBS_BLK_CACHE_MAX_BYTES
        }
    } else {
        limit_bytes / 2
    }
}

/// Process-local key uniquely identifying an immutable `SFBS` 64 KiB block
/// (or a whole small compressed section when `blk_idx == u32::MAX`) on disk.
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

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum Segment {
    Probation,
    Protected,
}

#[derive(Copy, Clone, Debug)]
struct LruList {
    head: u32,
    tail: u32,
    bytes: usize,
    len: usize,
}

impl LruList {
    const fn empty() -> Self {
        Self {
            head: SFBS_LRU_NONE,
            tail: SFBS_LRU_NONE,
            bytes: 0,
            len: 0,
        }
    }
}

#[derive(Debug)]
enum SfbsPayload {
    Raw(Box<[u8]>),
    Compressed { raw_len: usize, data: Box<[u8]> },
}

impl SfbsPayload {
    #[inline]
    fn stored_bytes(&self) -> usize {
        match self {
            Self::Raw(data) | Self::Compressed { data, .. } => data.len(),
        }
    }
}

#[derive(Debug)]
struct SfbsLruEntry {
    key: SfbsBlockKey,
    rel_hash: u32,
    tick: u64,
    seg: Segment,
    prev: u32,
    next: u32,
    payload: SfbsPayload,
}

/// Bounded process-local scan-resistant cache for decoded `SFBS` blocks.
#[derive(Debug)]
pub struct SfbsBlockCache {
    index: std::collections::HashMap<SfbsBlockKey, u32>,
    slots: Vec<Option<SfbsLruEntry>>,
    free: Vec<u32>,
    probation: LruList,
    protected: LruList,
    last_touched: u32,
    consecutive_misses: u32,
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
            probation: LruList::empty(),
            protected: LruList::empty(),
            last_touched: SFBS_LRU_NONE,
            consecutive_misses: 0,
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
        self.tail_tick(self.probation)
            .min(self.tail_tick(self.protected))
    }

    #[inline]
    pub fn evict_one(&mut self) -> bool {
        let prob_tick = self.tail_tick(self.probation);
        let prot_tick = self.tail_tick(self.protected);
        if self.probation.tail != SFBS_LRU_NONE
            && (self.protected.tail == SFBS_LRU_NONE || prob_tick <= prot_tick)
        {
            self.remove_slot(self.probation.tail)
        } else if self.protected.tail != SFBS_LRU_NONE {
            self.remove_slot(self.protected.tail)
        } else {
            false
        }
    }

    pub fn clear(&mut self) {
        if self.index.is_empty() {
            return;
        }
        self.index.clear();
        self.slots.clear();
        self.free.clear();
        self.probation = LruList::empty();
        self.protected = LruList::empty();
        self.last_touched = SFBS_LRU_NONE;
        self.consecutive_misses = 0;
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
        if let Some(e) = self.slot_mut(self.last_touched) {
            e.tick = tick;
        }
    }

    fn lookup_slot(&mut self, key: &SfbsBlockKey, max_bytes: usize) -> Option<u32> {
        if max_bytes == 0 {
            self.clear();
            return None;
        }
        if self.total_bytes > max_bytes {
            self.enforce_budget(max_bytes);
        }
        self.index.get(key).copied()
    }

    pub fn get_slice(
        &mut self,
        key: &SfbsBlockKey,
        in_blk: usize,
        dst: &mut [u8],
        max_bytes: usize,
    ) -> bool {
        self.get_slice_with(key, in_blk, dst, max_bytes, |_, _| false)
    }

    pub fn get_slice_with(
        &mut self,
        key: &SfbsBlockKey,
        in_blk: usize,
        dst: &mut [u8],
        max_bytes: usize,
        mut decompress: impl FnMut(&[u8], &mut [u8]) -> bool,
    ) -> bool {
        let Some(slot) = self.lookup_slot(key, max_bytes) else {
            return false;
        };
        let Some(end) = in_blk.checked_add(dst.len()) else {
            return false;
        };
        let ok = {
            let Some(entry) = self.slots.get(slot as usize).and_then(|s| s.as_ref()) else {
                return false;
            };
            match &entry.payload {
                SfbsPayload::Raw(data) => {
                    if end > data.len() {
                        return false;
                    }
                    dst.copy_from_slice(&data[in_blk..end]);
                    true
                }
                SfbsPayload::Compressed { raw_len, data } => {
                    if end > *raw_len {
                        return false;
                    }
                    if in_blk == 0 && dst.len() == *raw_len {
                        decompress(data, dst)
                    } else {
                        let mut tmp = vec![0u8; *raw_len];
                        if decompress(data, &mut tmp) {
                            dst.copy_from_slice(&tmp[in_blk..end]);
                            true
                        } else {
                            false
                        }
                    }
                }
            }
        };
        if !ok {
            self.remove_slot(slot);
            return false;
        }
        self.touch_hit(slot, max_bytes);
        true
    }

    /// Copies the entire cached payload into `dst` on hit, without requiring
    /// the caller to know the decoded length in advance.
    pub fn get_into_vec(
        &mut self,
        key: &SfbsBlockKey,
        dst: &mut Vec<u8>,
        max_bytes: usize,
    ) -> bool {
        self.get_into_vec_with(key, dst, max_bytes, |_, _| false)
    }

    pub fn get_into_vec_with(
        &mut self,
        key: &SfbsBlockKey,
        dst: &mut Vec<u8>,
        max_bytes: usize,
        mut decompress: impl FnMut(&[u8], &mut [u8]) -> bool,
    ) -> bool {
        let Some(slot) = self.lookup_slot(key, max_bytes) else {
            return false;
        };
        let ok = {
            let Some(entry) = self.slots.get(slot as usize).and_then(|s| s.as_ref()) else {
                return false;
            };
            match &entry.payload {
                SfbsPayload::Raw(data) => {
                    dst.clear();
                    dst.extend_from_slice(data);
                    true
                }
                SfbsPayload::Compressed { raw_len, data } => {
                    dst.resize(*raw_len, 0);
                    decompress(data, &mut dst[..*raw_len])
                }
            }
        };
        if !ok {
            dst.clear();
            self.remove_slot(slot);
            return false;
        }
        self.touch_hit(slot, max_bytes);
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
        self.insert_payload_tick(key, rel_hash, SfbsPayload::Raw(data), max_bytes, tick, &mut |_| {
            None
        });
    }

    pub fn insert_compressed_tick_with(
        &mut self,
        key: SfbsBlockKey,
        rel_hash: u32,
        raw_len: usize,
        data: Box<[u8]>,
        max_bytes: usize,
        tick: u64,
        mut compress: impl FnMut(&[u8]) -> Option<Box<[u8]>>,
    ) {
        if raw_len == 0 {
            self.enforce_budget(max_bytes);
            return;
        }
        self.insert_payload_tick(
            key,
            rel_hash,
            SfbsPayload::Compressed { raw_len, data },
            max_bytes,
            tick,
            &mut compress,
        );
    }

    pub fn insert_tick_with(
        &mut self,
        key: SfbsBlockKey,
        rel_hash: u32,
        data: Box<[u8]>,
        max_bytes: usize,
        tick: u64,
        mut compress: impl FnMut(&[u8]) -> Option<Box<[u8]>>,
    ) {
        let payload = if max_bytes > 0 && self.total_bytes >= max_bytes / 2 {
            match compress(&data) {
                Some(comp) if !comp.is_empty() && comp.len() < data.len() => {
                    SfbsPayload::Compressed {
                        raw_len: data.len(),
                        data: comp,
                    }
                }
                _ => SfbsPayload::Raw(data),
            }
        } else {
            SfbsPayload::Raw(data)
        };
        self.insert_payload_tick(key, rel_hash, payload, max_bytes, tick, &mut compress);
    }

    fn insert_payload_tick(
        &mut self,
        key: SfbsBlockKey,
        rel_hash: u32,
        payload: SfbsPayload,
        max_bytes: usize,
        tick: u64,
        compress: &mut impl FnMut(&[u8]) -> Option<Box<[u8]>>,
    ) {
        if max_bytes == 0 {
            self.clear();
            return;
        }
        let entry_bytes = payload.stored_bytes();
        if entry_bytes == 0 || entry_bytes > max_bytes {
            self.enforce_budget(max_bytes);
            return;
        }
        if let Some(&existing) = self.index.get(&key) {
            self.remove_slot(existing);
        }
        if self.total_bytes.saturating_add(entry_bytes) > max_bytes {
            self.consecutive_misses = self.consecutive_misses.saturating_add(1);
            let use_mru = self.consecutive_misses < self.shift_threshold();
            while self.total_bytes.saturating_add(entry_bytes) > max_bytes
                && self.evict_for_insert_with(use_mru, compress)
            {}
        }
        let slot = self.free.pop().unwrap_or_else(|| {
            let idx = self.slots.len() as u32;
            self.slots.push(None);
            idx
        });
        self.slots[slot as usize] = Some(SfbsLruEntry {
            key,
            rel_hash,
            tick,
            seg: Segment::Probation,
            prev: SFBS_LRU_NONE,
            next: SFBS_LRU_NONE,
            payload,
        });
        self.push_front(slot, Segment::Probation);
        self.index.insert(key, slot);
        self.total_bytes = self.total_bytes.saturating_add(entry_bytes);
        self.last_touched = slot;
    }

    pub fn invalidate_rel(&mut self, hashvalue: u32, mut matches: impl FnMut(u32, u32) -> bool) {
        if hashvalue == 0 {
            self.clear();
            return;
        }
        self.invalidate_list(self.probation.head, hashvalue, &mut matches);
        self.invalidate_list(self.protected.head, hashvalue, &mut matches);
    }

    fn invalidate_list(
        &mut self,
        mut cur: u32,
        hashvalue: u32,
        matches: &mut impl FnMut(u32, u32) -> bool,
    ) {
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

    #[inline]
    const fn protected_cap(max_bytes: usize) -> usize {
        max_bytes.saturating_mul(7) / 8
    }

    #[inline]
    fn shift_threshold(&self) -> u32 {
        self.index
            .len()
            .saturating_mul(2)
            .max(32)
            .min(u32::MAX as usize) as u32
    }

    #[inline]
    fn tail_tick(&self, list: LruList) -> u64 {
        if list.tail == SFBS_LRU_NONE {
            return u64::MAX;
        }
        self.slots
            .get(list.tail as usize)
            .and_then(|s| s.as_ref())
            .map_or(u64::MAX, |e| e.tick)
    }

    #[inline]
    fn list_mut(&mut self, seg: Segment) -> &mut LruList {
        match seg {
            Segment::Probation => &mut self.probation,
            Segment::Protected => &mut self.protected,
        }
    }

    fn touch_hit(&mut self, slot: u32, max_bytes: usize) {
        self.consecutive_misses = 0;
        self.last_touched = slot;
        let Some(seg) = self
            .slots
            .get(slot as usize)
            .and_then(|s| s.as_ref())
            .map(|e| e.seg)
        else {
            return;
        };
        match seg {
            Segment::Protected => {
                if self.protected.head != slot {
                    self.unlink(slot);
                    self.push_front(slot, Segment::Protected);
                }
            }
            Segment::Probation => {
                self.unlink(slot);
                self.push_front(slot, Segment::Protected);
                let prot_cap = Self::protected_cap(max_bytes);
                while self.protected.bytes > prot_cap && self.protected.len > 1 {
                    let demote = self.protected.tail;
                    if demote == SFBS_LRU_NONE {
                        break;
                    }
                    self.unlink(demote);
                    // Demote to probation tail so MRU probation eviction during a
                    // sequential scan does not immediately clobber hot entries.
                    self.push_back(demote, Segment::Probation);
                }
            }
        }
    }

    fn slot_mut(&mut self, slot: u32) -> Option<&mut SfbsLruEntry> {
        self.slots.get_mut(slot as usize).and_then(|s| s.as_mut())
    }

    fn unlink(&mut self, slot: u32) {
        let Some((seg, prev, next, bytes)) = self
            .slots
            .get(slot as usize)
            .and_then(|s| s.as_ref())
            .map(|e| (e.seg, e.prev, e.next, e.payload.stored_bytes()))
        else {
            return;
        };
        if prev != SFBS_LRU_NONE {
            if let Some(p) = self.slot_mut(prev) {
                p.next = next;
            }
        } else {
            self.list_mut(seg).head = next;
        }
        if next != SFBS_LRU_NONE {
            if let Some(n) = self.slot_mut(next) {
                n.prev = prev;
            }
        } else {
            self.list_mut(seg).tail = prev;
        }
        let list = self.list_mut(seg);
        list.bytes = list.bytes.saturating_sub(bytes);
        list.len = list.len.saturating_sub(1);
        if let Some(e) = self.slot_mut(slot) {
            e.prev = SFBS_LRU_NONE;
            e.next = SFBS_LRU_NONE;
        }
    }

    fn push_end(&mut self, slot: u32, seg: Segment, front: bool) {
        let Some(bytes) = self
            .slots
            .get(slot as usize)
            .and_then(|s| s.as_ref())
            .map(|e| e.payload.stored_bytes())
        else {
            return;
        };
        let old_end = if front {
            self.list_mut(seg).head
        } else {
            self.list_mut(seg).tail
        };
        if let Some(e) = self.slot_mut(slot) {
            e.seg = seg;
            e.prev = if front { SFBS_LRU_NONE } else { old_end };
            e.next = if front { old_end } else { SFBS_LRU_NONE };
        }
        if old_end != SFBS_LRU_NONE {
            if let Some(neighbor) = self.slot_mut(old_end) {
                if front {
                    neighbor.prev = slot;
                } else {
                    neighbor.next = slot;
                }
            }
        } else if front {
            self.list_mut(seg).tail = slot;
        } else {
            self.list_mut(seg).head = slot;
        }
        let list = self.list_mut(seg);
        if front {
            list.head = slot;
        } else {
            list.tail = slot;
        }
        list.bytes = list.bytes.saturating_add(bytes);
        list.len += 1;
    }

    #[inline]
    fn push_front(&mut self, slot: u32, seg: Segment) {
        self.push_end(slot, seg, true);
    }

    #[inline]
    fn push_back(&mut self, slot: u32, seg: Segment) {
        self.push_end(slot, seg, false);
    }

    fn remove_slot(&mut self, slot: u32) -> bool {
        if self.last_touched == slot {
            self.last_touched = SFBS_LRU_NONE;
        }
        self.unlink(slot);
        let Some(entry) = self.slots.get_mut(slot as usize).and_then(Option::take) else {
            return false;
        };
        self.index.remove(&entry.key);
        self.total_bytes = self
            .total_bytes
            .saturating_sub(entry.payload.stored_bytes());
        self.free.push(slot);
        true
    }

    fn evict_lru(&mut self) -> bool {
        if self.probation.tail != SFBS_LRU_NONE {
            self.remove_slot(self.probation.tail)
        } else if self.protected.tail != SFBS_LRU_NONE {
            self.remove_slot(self.protected.tail)
        } else {
            false
        }
    }

    fn try_compress_slot(
        &mut self,
        slot: u32,
        compress: &mut impl FnMut(&[u8]) -> Option<Box<[u8]>>,
    ) -> bool {
        if slot == SFBS_LRU_NONE {
            return false;
        }
        let Some((seg, raw_len, comp)) = self
            .slots
            .get(slot as usize)
            .and_then(|s| s.as_ref())
            .and_then(|e| match &e.payload {
                SfbsPayload::Raw(raw) => compress(raw).map(|c| (e.seg, raw.len(), c)),
                SfbsPayload::Compressed { .. } => None,
            })
        else {
            return false;
        };
        let saved = raw_len.saturating_sub(comp.len());
        if comp.is_empty() || saved == 0 {
            return false;
        }
        if let Some(e) = self.slot_mut(slot) {
            e.payload = SfbsPayload::Compressed {
                raw_len,
                data: comp,
            };
        }
        let list = self.list_mut(seg);
        list.bytes = list.bytes.saturating_sub(saved);
        self.total_bytes = self.total_bytes.saturating_sub(saved);
        true
    }

    fn evict_for_insert_with(
        &mut self,
        use_mru: bool,
        compress: &mut impl FnMut(&[u8]) -> Option<Box<[u8]>>,
    ) -> bool {
        let victim = if use_mru {
            if self.probation.head != SFBS_LRU_NONE {
                self.probation.head
            } else {
                self.protected.tail
            }
        } else if self.protected.tail != SFBS_LRU_NONE {
            // Working-set shift: drain stale protected entries so the new
            // working set can accumulate in probation and promote on re-access.
            self.protected.tail
        } else {
            self.probation.tail
        };
        if victim == SFBS_LRU_NONE {
            return false;
        }
        if self.try_compress_slot(victim, compress) {
            return true;
        }
        if victim != self.protected.tail && self.try_compress_slot(self.protected.tail, compress) {
            return true;
        }
        self.remove_slot(victim)
    }
}
