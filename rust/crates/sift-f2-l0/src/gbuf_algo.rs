//! Safe helper algorithms for `GranuleBuf` TID lookup/hashing, `PartPin`
//! deletion-vector freshness & coverage checks, 4-bucket `PinCacheTable` LRU
//! management, and single-row granule record encoding (`src/col/f2/gbuf/pg.c`).

use std::collections::HashMap;

use crate::wire::{INVALID_BLOCK_NO, fmix64};

/// Returns `true` when `tids` is non-decreasing.
#[inline]
pub fn tids_are_sorted(tids: &[u64]) -> bool {
    tids.windows(2).all(|w| w[0] <= w[1])
}

/// Computes open-addressing TID hash-table capacity (power of two >= 16 and >= 2*nrows).
#[inline]
pub fn tid_ht_cap(nrows: usize) -> usize {
    (2 * nrows).max(16).next_power_of_two()
}

/// Populates an open-addressing `u16` hash table (`1`-based row indices) from `tids`.
pub fn tid_ht_build(tids: &[u64], ht: &mut [u16]) {
    if ht.is_empty() {
        return;
    }
    let mask = (ht.len() - 1) as u32;
    for (r, &tid) in tids.iter().enumerate() {
        let mut h = (fmix64(tid) as u32) & mask;
        while ht[h as usize] != 0 {
            h = (h + 1) & mask;
        }
        ht[h as usize] = (r + 1) as u16;
    }
}

/// Finds the next row index `> after` whose TID equals `tid` in a sorted `tids` slice.
#[inline]
pub fn tid_row_next_sorted(tids: &[u64], tid: u64, after: i32) -> i32 {
    let r = if after < 0 {
        tids.partition_point(|&x| x < tid)
    } else {
        (after + 1) as usize
    };
    if r < tids.len() && tids[r] == tid {
        r as i32
    } else {
        -1
    }
}

/// Finds the next row index `> after` whose TID equals `tid` via linear-probing hash table `ht`.
#[inline]
pub fn tid_row_next_hashed(tids: &[u64], ht: &[u16], mask: u32, tid: u64, after: i32) -> i32 {
    if ht.is_empty() {
        return -1;
    }
    let mut h = (fmix64(tid) as u32) & mask;
    while ht[h as usize] != 0 {
        let r = (ht[h as usize] as i32) - 1;
        if r > after && tids[r as usize] == tid {
            return r;
        }
        h = (h + 1) & mask;
    }
    -1
}

/// Snapshot of DV descriptor fields for pure staleness & delta-eligibility checks.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct DvDescSnap {
    pub dv_gen: u64,
    pub dv_blk: u32,
    pub dv_nblocks: u32,
    pub ndead: u64,
    pub flags: u16,
}

/// Returns `true` when a part descriptor can take in-place DV delta appends.
#[inline]
pub const fn dv_part_takes_delta(d: &DvDescSnap, settled_flag: u16) -> bool {
    d.dv_blk != INVALID_BLOCK_NO && (d.flags & settled_flag) == 0 && d.ndead > 0
}

/// Returns `true` when descriptor `d` has an older deletion vector than `cur`
/// (`desc_dv_older` in `gbuf_ffi/dv.rs`).
#[inline]
pub const fn dv_desc_is_older(d: &DvDescSnap, cur: &DvDescSnap) -> bool {
    if d.dv_gen != cur.dv_gen {
        return d.dv_gen < cur.dv_gen;
    }
    if d.dv_blk != cur.dv_blk {
        return d.dv_blk == INVALID_BLOCK_NO || cur.dv_blk != INVALID_BLOCK_NO;
    }
    d.dv_nblocks < cur.dv_nblocks || d.ndead < cur.ndead
}

/// Returns `true` when DV v2 coverage bitmap proves granule `g` has zero deletions.
#[inline]
pub fn dv_cov_granule_clean(bits: &[u64], g: u32) -> bool {
    let w = (g >> 6) as usize;
    bits.get(w)
        .is_some_and(|&word| ((word >> (g & 63)) & 1) == 0)
}

#[derive(Debug)]
pub struct DvCovMatchesArgs {
    pub valid: bool,
    pub cov_gen: u64,
    pub cov_blk: u32,
    pub cov_len: u32,
    pub d_gen: u64,
    pub d_blk: u32,
    pub cur_len: u32,
    pub check_len: bool,
}
/// Returns `true` when cached DV coverage matches `(d_gen, d_blk)` and optional `cur_len`.
#[inline]
pub const fn dv_cov_matches(
    DvCovMatchesArgs {
        valid,
        cov_gen,
        cov_blk,
        cov_len,
        d_gen,
        d_blk,
        cur_len,
        check_len,
    }: DvCovMatchesArgs,
) -> bool {
    valid && cov_gen == d_gen && cov_blk == d_blk && (!check_len || cov_len == cur_len)
}

/// Number of LRU idle buckets in the part-pin cache.
pub(crate) const PIN_LRU_COUNT: usize = 4;
/// Byte threshold above which a pin enters a heavy idle bucket.
pub const PIN_META_THRESHOLD: usize = 64 * 1024;
/// Granule magic (`"GRN2"`).
pub const SINGLE_ROW_GRANULE_MAGIC: u32 = 0x4752_4E32;
/// Chunk flags for single-row overflow exception block (`SIFT_CHUNK_HAS_OVERFLOW | SIFT_CHUNK_ALL_NULL`).
pub const SINGLE_ROW_EXC_CHUNK_FLAGS: u16 = (1 << 4) | (1 << 1);

/// Lookup key for a cached `SiftF2PartPin`.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub struct PinCacheKey {
    pub spc_oid: u32,
    pub db_oid: u32,
    pub rel_number: u32,
    pub part_gen: u64,
    pub header_blk: u32,
    pub schema_hash: u32,
}

#[derive(Copy, Clone, Debug)]
struct IdleRec {
    bucket: usize,
    bytes: usize,
    tick: u64,
    prev: Option<usize>,
    next: Option<usize>,
}

#[derive(Copy, Clone, Debug)]
struct PinSlot<P: Copy> {
    key: PinCacheKey,
    relid: u32,
    pin: P,
    scan_touched: bool,
    idle: Option<IdleRec>,
}

/// Safe 4-bucket LRU + per-relation indexed part-pin cache (`src/col/f2/gbuf/pg.c`).
#[derive(Debug)]
pub struct PinCacheTable<P: Copy> {
    slots: Vec<Option<PinSlot<P>>>,
    free_list: Vec<usize>,
    by_key: HashMap<PinCacheKey, usize>,
    by_rel: HashMap<u32, (u32, Vec<usize>)>,
    lru_head: [Option<usize>; PIN_LRU_COUNT],
    lru_tail: [Option<usize>; PIN_LRU_COUNT],
    lru_bytes: [usize; PIN_LRU_COUNT],
    pub cache_off: bool,
}

impl<P: Copy> Default for PinCacheTable<P> {
    fn default() -> Self {
        Self::new()
    }
}

impl<P: Copy> PinCacheTable<P> {
    pub fn new() -> Self {
        Self {
            slots: Vec::new(),
            free_list: Vec::new(),
            by_key: HashMap::new(),
            by_rel: HashMap::new(),
            lru_head: [None; PIN_LRU_COUNT],
            lru_tail: [None; PIN_LRU_COUNT],
            lru_bytes: [0; PIN_LRU_COUNT],
            cache_off: false,
        }
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.by_key.is_empty()
    }

    #[inline]
    pub fn contains_key(&self, key: &PinCacheKey) -> bool {
        self.by_key.contains_key(key)
    }

    #[inline]
    pub fn lookup(&self, key: &PinCacheKey) -> Option<(usize, P)> {
        let &id = self.by_key.get(key)?;
        let slot = self.slots.get(id)?.as_ref()?;
        Some((id, slot.pin))
    }

    /// Inserts a newly built pin and returns its 0-based slot ID.
    pub fn insert(&mut self, key: PinCacheKey, relid: u32, relhash: u32, pin: P) -> usize {
        let slot = PinSlot {
            key,
            relid,
            pin,
            scan_touched: false,
            idle: None,
        };
        let id = if let Some(idx) = self.free_list.pop() {
            self.slots[idx] = Some(slot);
            idx
        } else {
            let idx = self.slots.len();
            self.slots.push(Some(slot));
            idx
        };
        self.by_key.insert(key, id);
        self.by_rel
            .entry(relid)
            .or_insert_with(|| (relhash, Vec::new()))
            .1
            .push(id);
        id
    }

    #[inline]
    pub fn mark_scan(&mut self, id: usize) {
        if let Some(Some(slot)) = self.slots.get_mut(id) {
            slot.scan_touched = true;
        }
    }

    #[inline]
    pub fn total_idle_bytes(&self) -> usize {
        self.lru_bytes.iter().sum()
    }

    fn idle_mut(&mut self, id: usize) -> Option<&mut IdleRec> {
        self.slots.get_mut(id)?.as_mut()?.idle.as_mut()
    }

    pub fn leave_idle(&mut self, id: usize) {
        let Some(idle) = self
            .slots
            .get_mut(id)
            .and_then(|s| s.as_mut())
            .and_then(|s| s.idle.take())
        else {
            return;
        };
        let b = idle.bucket;
        match idle.prev {
            Some(p) => {
                if let Some(pi) = self.idle_mut(p) {
                    pi.next = idle.next;
                }
            }
            None => self.lru_head[b] = idle.next,
        }
        match idle.next {
            Some(n) => {
                if let Some(ni) = self.idle_mut(n) {
                    ni.prev = idle.prev;
                }
            }
            None => self.lru_tail[b] = idle.prev,
        }
        self.lru_bytes[b] = self.lru_bytes[b].saturating_sub(idle.bytes);
    }

    pub fn enter_idle(&mut self, id: usize, bytes: usize, tick: u64, heavy: bool) {
        self.leave_idle(id);
        let Some(scan_touched) = self
            .slots
            .get(id)
            .and_then(|s| s.as_ref())
            .map(|s| s.scan_touched)
        else {
            return;
        };
        let bucket = (if heavy || bytes > PIN_META_THRESHOLD {
            2
        } else {
            0
        }) + usize::from(scan_touched);
        let old_tail = self.lru_tail[bucket];
        if let Some(ti) = old_tail.and_then(|t| self.idle_mut(t)) {
            ti.next = Some(id);
        } else {
            self.lru_head[bucket] = Some(id);
        }
        self.lru_tail[bucket] = Some(id);
        if let Some(Some(slot)) = self.slots.get_mut(id) {
            slot.idle = Some(IdleRec {
                bucket,
                bytes,
                tick,
                prev: old_tail,
                next: None,
            });
        }
        self.lru_bytes[bucket] = self.lru_bytes[bucket].saturating_add(bytes);
    }

    fn peek_bucket(&self, b: usize) -> Option<(usize, u64)> {
        let id = self.lru_head[b]?;
        let ir = self.slots.get(id)?.as_ref()?.idle?;
        Some((id, ir.tick))
    }

    /// Returns the oldest idle tick across all 4 buckets, or `u64::MAX` when empty.
    pub fn oldest_tick(&mut self) -> u64 {
        let mut best = u64::MAX;
        for b in 0..PIN_LRU_COUNT {
            if let Some((_, tick)) = self.peek_bucket(b)
                && tick < best
            {
                best = tick;
            }
        }
        best
    }

    fn unlink_rel(&mut self, relid: u32, id: usize) {
        if let Some(entry) = self.by_rel.get_mut(&relid) {
            if let Some(pos) = entry.1.iter().position(|&x| x == id) {
                entry.1.swap_remove(pos);
            }
            if entry.1.is_empty() {
                self.by_rel.remove(&relid);
            }
        }
    }

    /// Removes slot `id` from key map, rel list, and idle queue, returning its pin.
    pub fn remove_slot(&mut self, id: usize) -> Option<P> {
        self.leave_idle(id);
        let slot = self.slots.get_mut(id)?.take()?;
        self.free_list.push(id);
        self.by_key.remove(&slot.key);
        self.unlink_rel(slot.relid, id);
        Some(slot.pin)
    }

    /// Evicts the single oldest idle pin across all 4 buckets.
    pub fn evict_one(&mut self) -> Option<P> {
        let mut best: Option<(usize, u64)> = None;
        for b in 0..PIN_LRU_COUNT {
            if let Some((id, tick)) = self.peek_bucket(b)
                && best.is_none_or(|(_, bt)| tick < bt)
            {
                best = Some((id, tick));
            }
        }
        let (id, _) = best?;
        self.remove_slot(id)
    }

    /// Trims idle buckets to `(cache_limit, scan_limit)`, returning evicted pins
    /// and total idle bytes released.
    pub fn trim(&mut self, cache_limit: usize, scan_limit: usize) -> (Vec<P>, usize) {
        let cap = [
            (cache_limit * 7) / 8,
            scan_limit / 2,
            cache_limit / 8,
            scan_limit / 8,
        ];
        let before = self.total_idle_bytes();
        let mut evicted = Vec::new();
        for b in (1..PIN_LRU_COUNT).rev() {
            while self.lru_bytes[b] > cap[b] {
                let Some((id, _)) = self.peek_bucket(b) else {
                    break;
                };
                if let Some(p) = self.remove_slot(id) {
                    evicted.push(p);
                }
            }
        }
        while self.total_idle_bytes() > cap[0] {
            let Some(p) = self.evict_one() else {
                break;
            };
            evicted.push(p);
        }
        let freed = before.saturating_sub(self.total_idle_bytes());
        (evicted, freed)
    }

    /// Collects all relation IDs whose `relhash` satisfies `hits(relhash)`.
    pub fn matching_rels(&self, mut hits: impl FnMut(u32) -> bool) -> Vec<u32> {
        self.by_rel
            .iter()
            .filter_map(|(&relid, &(relhash, _))| hits(relhash).then_some(relid))
            .collect()
    }

    /// Invalidates all pins for `relid` (or all pins when `relid == 0`):
    /// returns `(pins_to_free, pins_to_mark_stale)` using `is_idle(pin)`.
    pub fn invalidate(
        &mut self,
        relid: u32,
        mut is_idle: impl FnMut(P) -> bool,
    ) -> (Vec<P>, Vec<P>) {
        let ids: Vec<usize> = if relid == 0 {
            self.by_key.values().copied().collect()
        } else {
            self.by_rel
                .get(&relid)
                .map(|(_, v)| v.clone())
                .unwrap_or_default()
        };
        let mut to_free = Vec::new();
        let mut to_stale = Vec::new();
        for id in ids {
            let Some(Some(slot)) = self.slots.get(id) else {
                continue;
            };
            let pin = slot.pin;
            if is_idle(pin) {
                if let Some(p) = self.remove_slot(id) {
                    to_free.push(p);
                }
            } else {
                to_stale.push(pin);
            }
        }
        (to_free, to_stale)
    }

    /// Forgets all pins of `relid`, returning `(pins_to_free, active_pins_to_detach)`.
    pub fn forget_rel(
        &mut self,
        relid: u32,
        mut is_idle: impl FnMut(P) -> bool,
    ) -> (Vec<P>, Vec<P>) {
        let ids = self
            .by_rel
            .remove(&relid)
            .map(|(_, v)| v)
            .unwrap_or_default();
        let mut to_free = Vec::new();
        let mut to_detach = Vec::new();
        for id in ids {
            self.leave_idle(id);
            let Some(slot) = self.slots.get_mut(id).and_then(Option::take) else {
                continue;
            };
            self.free_list.push(id);
            self.by_key.remove(&slot.key);
            if is_idle(slot.pin) {
                to_free.push(slot.pin);
            } else {
                to_detach.push(slot.pin);
            }
        }
        (to_free, to_detach)
    }

    /// Removes `id` from the cache on explicit `uncache`, returning `(pin, was_idle)`.
    pub fn uncache_slot(&mut self, id: usize, is_idle: bool) -> Option<(P, bool)> {
        let pin = self.remove_slot(id)?;
        Some((pin, is_idle))
    }
}

/// Encodes the synthetic 1-row `SiftGranuleHeader` + overflow exception blocks
/// used by `sift_f2_gbuf_single_row`.
pub fn encode_single_row_granule_rec(ncols: usize, exc_payloads: &[Option<&[u8]>]) -> Vec<u8> {
    let hdr_len = 16 + (ncols + 1) * 16;
    let mut exc_bytes = 0usize;
    for bytes in exc_payloads.iter().take(ncols).flatten() {
        let aligned = (bytes.len() + 7) & !7;
        exc_bytes += 8 + 2 * 8 + aligned;
    }
    let mut rec = vec![0u8; hdr_len + exc_bytes];
    // SiftGranuleHeader: magic (0..4), nrows (4..6), nchunks (6..8)
    rec[0..4].copy_from_slice(&SINGLE_ROW_GRANULE_MAGIC.to_le_bytes());
    rec[4..6].copy_from_slice(&1u16.to_le_bytes());
    rec[6..8].copy_from_slice(&((ncols + 1) as u16).to_le_bytes());

    let mut off = hdr_len;
    for (c, payload) in exc_payloads.iter().take(ncols).enumerate() {
        let Some(bytes) = payload else {
            continue;
        };
        let xlen = bytes.len();
        let aligned = (xlen + 7) & !7;
        let block_len = 8 + 2 * 8 + aligned;
        // SiftExcHeader: n_entries (u16), flags (u16=0), payload_bytes (u32)
        rec[off..off + 2].copy_from_slice(&1u16.to_le_bytes());
        rec[off + 4..off + 8].copy_from_slice(&(xlen as u32).to_le_bytes());
        // SiftVariantExcEntry[1]: row_idx (u16=0), kind/reserved (u16=0), payload_off (u32=xlen)
        rec[off + 16..off + 20].copy_from_slice(&0u32.to_le_bytes());
        rec[off + 20..off + 24].copy_from_slice(&(xlen as u32).to_le_bytes());
        if xlen > 0 {
            rec[off + 24..off + 24 + xlen].copy_from_slice(bytes);
        }
        // SiftChunkRef at chunks[c + 1]: off (0..4), len (4..8), enc (8..10), flags (10..12), nnonnull (12..16)
        let cref = 16 + (c + 1) * 16;
        rec[cref..cref + 4].copy_from_slice(&(off as u32).to_le_bytes());
        rec[cref + 4..cref + 8].copy_from_slice(&(block_len as u32).to_le_bytes());
        rec[cref + 10..cref + 12].copy_from_slice(&SINGLE_ROW_EXC_CHUNK_FLAGS.to_le_bytes());
        off += block_len;
    }
    rec
}
