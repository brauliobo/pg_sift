//! Safe Rust caches for `src/col/f2/lookup/{cache.c, probe.c, impact.c}`:
//! - 4-way set-associative entity cache (`EntitySetAssocCache`)
//! - String pool index (`StrPoolIndex`)
//! - Bounded LRU lookup cache index (`LookupLruCache`)
//! - Impact payload summary cache (`PlanPayloadCache`)

use std::collections::HashMap;

pub const ENTITY_CACHE_INIT: usize = 256;
pub const ENTITY_CACHE_MAX: usize = 262_144;
pub const LOOKUP_CACHE_MAX_ENTRIES: usize = 262_144;

use sift_abi::hash::fmix64;

/// One slot in the 4-way set-associative entity cache (`attr == 0` means empty).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
struct EntitySlot {
    key: i64,
    attr: usize,
}

/// 4-way set-associative entity cache (`entity_cache_*` in `src/col/f2/lookup/cache.c`).
#[derive(Clone, Debug, Default)]
pub struct EntitySetAssocCache {
    slots: Vec<EntitySlot>,
    clock: u32,
}

impl EntitySetAssocCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn capacity(&self) -> usize {
        self.slots.len()
    }

    pub fn find(&self, key: i64) -> usize {
        let cap = self.slots.len();
        if cap == 0 {
            return 0;
        }
        let base = ((fmix64(key as u64) as usize) & (cap - 1)) & !3usize;
        for i in 0..4 {
            let s = self.slots[base + i];
            if s.attr != 0 && s.key == key {
                return s.attr;
            }
        }
        0
    }

    fn grow(&mut self) {
        let old_cap = self.slots.len();
        let new_cap = if old_cap == 0 {
            ENTITY_CACHE_INIT
        } else {
            old_cap * 2
        };
        let mut next = vec![EntitySlot::default(); new_cap];
        for s in &self.slots {
            if s.attr == 0 {
                continue;
            }
            let base = ((fmix64(s.key as u64) as usize) & (new_cap - 1)) & !3usize;
            let mut placed = 4usize;
            for j in 0..4 {
                if next[base + j].attr == 0 {
                    placed = j;
                    break;
                }
            }
            let way = if placed < 4 {
                placed
            } else {
                let w = (self.clock & 3) as usize;
                self.clock = self.clock.wrapping_add(1);
                w
            };
            next[base + way] = *s;
        }
        self.slots = next;
    }

    /// Inserts `(key, attr)` where `can_grow(new_cap_bytes)` checks validation budget.
    pub fn put(&mut self, key: i64, attr: usize, mut can_grow: impl FnMut(usize) -> bool) {
        if self.slots.is_empty() {
            if !can_grow(ENTITY_CACHE_INIT * 16) {
                return;
            }
            self.grow();
        }
        for _ in 0..4 {
            let cap = self.slots.len();
            let base = ((fmix64(key as u64) as usize) & (cap - 1)) & !3usize;
            let mut first_empty = None;
            for i in 0..4 {
                let s = &mut self.slots[base + i];
                if s.attr == 0 {
                    if first_empty.is_none() {
                        first_empty = Some(i);
                    }
                } else if s.key == key {
                    s.attr = attr;
                    return;
                }
            }
            if let Some(ei) = first_empty {
                self.slots[base + ei] = EntitySlot { key, attr };
                return;
            }
            if cap < ENTITY_CACHE_MAX && can_grow(2 * cap * 16) {
                self.grow();
                continue;
            }
            let way = (self.clock & 3) as usize;
            self.clock = self.clock.wrapping_add(1);
            self.slots[base + way] = EntitySlot { key, attr };
            return;
        }
    }

    pub fn erase(&mut self, key: i64) {
        let cap = self.slots.len();
        if cap == 0 {
            return;
        }
        let base = ((fmix64(key as u64) as usize) & (cap - 1)) & !3usize;
        for i in 0..4 {
            if self.slots[base + i].attr != 0 && self.slots[base + i].key == key {
                self.slots[base + i].attr = 0;
                return;
            }
        }
    }

    /// Filters `fks` to uncached keys (excluding `last_fk`), sorts, and deduplicates in place.
    pub fn filter_missing_fks(&self, fks: &mut [i64], last_fk: Option<i64>) -> usize {
        let mut nmiss = 0usize;
        for i in 0..fks.len() {
            let key = fks[i];
            if last_fk == Some(key) || self.find(key) != 0 {
                continue;
            }
            fks[nmiss] = key;
            nmiss += 1;
        }
        if nmiss < 2 {
            return nmiss;
        }
        fks[..nmiss].sort_unstable();
        let mut m = 0usize;
        for i in 0..nmiss {
            if m == 0 || fks[i] != fks[m - 1] {
                fks[m] = fks[i];
                m += 1;
            }
        }
        m
    }
}

/// Interned string map storing opaque PG `SiftDerivedStr *` handles (`str_pool` in `cache.c`).
#[derive(Clone, Debug, Default)]
pub struct StrPoolIndex {
    map: HashMap<Vec<u8>, usize>,
}

impl StrPoolIndex {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn find(&self, bytes: &[u8]) -> usize {
        self.map.get(bytes).copied().unwrap_or(0)
    }

    pub fn insert(&mut self, bytes: &[u8], atom: usize) {
        self.map.insert(bytes.to_vec(), atom);
    }

    pub fn len(&self) -> usize {
        self.map.len()
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }
}

/// Composite 2- or 3-string lookup cache key (`SiftDerivedLookupKey`).
#[derive(Clone, Debug, Eq, PartialEq, Hash)]
pub struct LookupCacheKey {
    pub parts: [Option<Vec<u8>>; 3],
}

impl LookupCacheKey {
    pub fn from_slices(p0: Option<&[u8]>, p1: Option<&[u8]>, p2: Option<&[u8]>) -> Self {
        Self {
            parts: [
                p0.map(<[u8]>::to_vec),
                p1.map(<[u8]>::to_vec),
                p2.map(<[u8]>::to_vec),
            ],
        }
    }
}

#[derive(Clone, Debug)]
struct LruEntry {
    key: LookupCacheKey,
    handle: usize,
    charge: usize,
    prev: Option<usize>,
    next: Option<usize>,
}

/// Bounded O(1) LRU index mapping composite lookup keys to PG-allocated `SiftDerivedLookupEntry *`
/// handles (`lookup_table` + `lookup_lru` in `probe.c`).
#[derive(Clone, Debug, Default)]
pub struct LookupLruCache {
    map: HashMap<LookupCacheKey, usize>,
    nodes: Vec<LruEntry>,
    free: Vec<usize>,
    head: Option<usize>,
    tail: Option<usize>,
    pub total_bytes: usize,
}

impl LookupLruCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.map.len()
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    fn unlink(&mut self, idx: usize) {
        let (p, nx) = (self.nodes[idx].prev.take(), self.nodes[idx].next.take());
        match p {
            Some(pi) => self.nodes[pi].next = nx,
            None => self.head = nx,
        }
        match nx {
            Some(ni) => self.nodes[ni].prev = p,
            None => self.tail = p,
        }
    }

    fn push_head(&mut self, idx: usize) {
        let old_head = self.head;
        self.nodes[idx].prev = None;
        self.nodes[idx].next = old_head;
        if let Some(h) = old_head {
            self.nodes[h].prev = Some(idx);
        } else {
            self.tail = Some(idx);
        }
        self.head = Some(idx);
    }

    /// Finds `key` and promotes it to MRU when `touch_lru` is true.
    pub fn find(&mut self, key: &LookupCacheKey, touch_lru: bool) -> usize {
        let Some(&idx) = self.map.get(key) else {
            return 0;
        };
        if touch_lru && self.head != Some(idx) {
            self.unlink(idx);
            self.push_head(idx);
        }
        self.nodes[idx].handle
    }

    /// Evicts the least-recently-used entry and returns its handle for `pfree`.
    pub fn evict_lru(&mut self) -> Option<usize> {
        let idx = self.tail?;
        self.unlink(idx);
        let key = self.nodes[idx].key.clone();
        self.map.remove(&key);
        let handle = self.nodes[idx].handle;
        self.total_bytes = self.total_bytes.saturating_sub(self.nodes[idx].charge);
        self.nodes[idx].handle = 0;
        self.free.push(idx);
        Some(handle)
    }

    /// Inserts `(key, handle, charge)` at MRU head.
    pub fn insert(&mut self, key: LookupCacheKey, handle: usize, charge: usize, track_lru: bool) {
        let node = LruEntry {
            key: key.clone(),
            handle,
            charge,
            prev: None,
            next: None,
        };
        let idx = match self.free.pop() {
            Some(slot) => {
                self.nodes[slot] = node;
                slot
            }
            None => {
                self.nodes.push(node);
                self.nodes.len() - 1
            }
        };
        self.map.insert(key, idx);
        if track_lru {
            self.push_head(idx);
            self.total_bytes = self.total_bytes.saturating_add(charge);
        }
    }
}

/// Checks whether any bit in `[phys_start, phys_start + check_len)` is set in `bm`
/// (`range_has_rdep_hit` in `impact.c`).
pub fn rdep_range_has_hit(bm: &[u8], phys_start: u32, check_len: u32) -> bool {
    for k in 0..check_len {
        let pslot = (phys_start + k) as usize;
        if (pslot >> 3) < bm.len() && (bm[pslot >> 3] & (1u8 << (pslot & 7))) != 0 {
            return true;
        }
    }
    false
}

/// Sets bits `[start, start + count)` in `bits` (`mark_range` in `impact.c`).
pub fn mark_bit_range(bits: &mut [u64], start: u32, count: u32) {
    for g in start..start.saturating_add(count) {
        let w = (g / 64) as usize;
        if w < bits.len() {
            bits[w] |= 1u64 << (g % 64);
        }
    }
}

/// Deduplicates and packs `SiftDerivedListRef` wire records for one granule (`remember_ref` in `build.c`).
#[derive(Clone, Debug, Default)]
pub struct GranuleRefDeduper {
    seen: std::collections::HashSet<Vec<u8>>,
    pub buf: Vec<u8>,
    pub complete: bool,
}

impl GranuleRefDeduper {
    pub fn new() -> Self {
        Self {
            seen: std::collections::HashSet::new(),
            buf: Vec::new(),
            complete: true,
        }
    }

    /// Attempts to record `(fk, k1, k2, o0, o1)` within `avail_bytes`.
    /// Returns `true` if the ref was newly added (caller should add FK/map to deps/rdep).
    #[allow(clippy::too_many_arguments)]
    pub fn record(
        &mut self,
        fk: i64,
        k1: Option<&[u8]>,
        k2: Option<&[u8]>,
        o0: Option<&[u8]>,
        o1: Option<&[u8]>,
        used_bytes: u64,
        max_bytes: u64,
    ) -> bool {
        if !self.complete {
            return false;
        }
        let len_or_max = |opt: Option<&[u8]>| opt.map_or(u32::MAX, |s| s.len() as u32);
        let bytes = 24u64
            + k1.map_or(0, |s| s.len() as u64)
            + k2.map_or(0, |s| s.len() as u64)
            + o0.map_or(0, |s| s.len() as u64)
            + o1.map_or(0, |s| s.len() as u64);
        if bytes > max_bytes {
            self.complete = false;
            return false;
        }
        let mut rec = Vec::with_capacity(bytes as usize);
        rec.extend_from_slice(&fk.to_le_bytes());
        rec.extend_from_slice(&len_or_max(k1).to_le_bytes());
        rec.extend_from_slice(&len_or_max(k2).to_le_bytes());
        rec.extend_from_slice(&len_or_max(o0).to_le_bytes());
        rec.extend_from_slice(&len_or_max(o1).to_le_bytes());
        if let Some(s) = k1 {
            rec.extend_from_slice(s);
        }
        if let Some(s) = k2 {
            rec.extend_from_slice(s);
        }
        if let Some(s) = o0 {
            rec.extend_from_slice(s);
        }
        if let Some(s) = o1 {
            rec.extend_from_slice(s);
        }
        if self.seen.contains(&rec) {
            return false;
        }
        if used_bytes
            .saturating_add(self.buf.len() as u64)
            .saturating_add(bytes)
            > max_bytes
        {
            self.complete = false;
            return false;
        }
        self.buf.extend_from_slice(&rec);
        self.seen.insert(rec);
        true
    }
}

/// Assembles `SEC_DERIVED_LIST` from header bytes, optional WHERE SQL, serialized dicts,
/// optional dependent bitmap, and embedded PAG2 bytes (`sift_derived_list_finish` in `build.c`).
pub fn assemble_derived_list_section(
    hdr_in: &[u8; 168],
    where_sql: Option<&[u8]>,
    dicts: &[&[u8]],
    dependent: Option<&[u8]>,
    pa_bytes: &[u8],
) -> Vec<u8> {
    let mut out = Vec::with_capacity(168 + pa_bytes.len() + 256);
    out.extend_from_slice(hdr_in);
    let mut where_off = 0u32;
    let mut where_len = 0u32;
    if let Some(w) = where_sql
        && !w.is_empty()
    {
        where_off = out.len() as u32;
        where_len = w.len() as u32;
        out.extend_from_slice(w);
    }
    let mut dict_off = [0u32; 2];
    let mut dict_len = [0u32; 2];
    for (i, d) in dicts.iter().enumerate().take(2) {
        let pad = crate::rup8(out.len());
        out.resize(pad, 0);
        dict_off[i] = out.len() as u32;
        out.extend_from_slice(d);
        dict_len[i] = d.len() as u32;
    }
    let pad = crate::rup8(out.len());
    out.resize(pad, 0);
    if let Some(dep) = dependent
        && !dep.is_empty()
    {
        out.extend_from_slice(dep);
        let pad2 = crate::rup8(out.len());
        out.resize(pad2, 0);
    }
    let preagg_off = out.len() as u32;
    let preagg_len = pa_bytes.len() as u32;
    out.extend_from_slice(pa_bytes);

    crate::le::put_u32_at(&mut out, 132, where_off);
    crate::le::put_u32_at(&mut out, 136, where_len);
    crate::le::put_u32_at(&mut out, 140, dict_off[0]);
    crate::le::put_u32_at(&mut out, 144, dict_off[1]);
    crate::le::put_u32_at(&mut out, 148, dict_len[0]);
    crate::le::put_u32_at(&mut out, 152, dict_len[1]);
    crate::le::put_u32_at(&mut out, 156, preagg_off);
    crate::le::put_u32_at(&mut out, 160, preagg_len);
    out
}

/// Checks whether a granule's input tags are clean enough for derivation (`derive_granule_ok`).
/// `leaf_tags`: 5 optional tag slices corresponding to `(fk, group, bypass, raw0, raw1)`.
pub fn derive_granule_tags_ok(
    nrows: usize,
    selected: Option<&[bool]>,
    eoff: &[u32],
    leaf_tags: [Option<&[u8]>; 5],
) -> bool {
    const TAG_JNULL: u8 = 7;
    const TAG_UNSURE: u8 = 8;
    let base = eoff.first().copied().unwrap_or(0);
    for (i, opt_tags) in leaf_tags.iter().enumerate() {
        let Some(tags) = opt_tags else {
            continue;
        };
        for row in 0..nrows {
            if let Some(sel) = selected
                && !sel[row]
            {
                continue;
            }
            let (first, end) = if i < 3 {
                (row, row + 1)
            } else {
                ((eoff[row] - base) as usize, (eoff[row + 1] - base) as usize)
            };
            for &t in &tags[first..end] {
                let bad = if i == 2 {
                    t == TAG_UNSURE
                } else {
                    t != 0 && t != TAG_JNULL
                };
                if bad {
                    return false;
                }
            }
        }
    }
    true
}

/// Computes the 64-bit 2-hash bloom mask matching `sift_lookup_bloom_mask`.
#[inline]
pub fn lookup_bloom_mask_u64(val: u64) -> u64 {
    let h = fmix64(val);
    let b1 = (h & 63) as u32;
    let b2 = ((h >> 6) & 63) as u32;
    (1u64 << b1) | (1u64 << b2)
}

/// Computes the union of `lookup_bloom_mask_u64` across `keys` (`fill_dirty_view` in `read.c`).
pub fn lookup_bloom_union(keys: &[i64]) -> u64 {
    let mut u = 0u64;
    for &k in keys {
        u |= lookup_bloom_mask_u64(k as u64);
        if u == u64::MAX {
            break;
        }
    }
    u
}

/// Checks whether two `SiftDerivedListHdr` (168 bytes each) + optional WHERE strings match
/// (`sift_derived_list_matches_view` in `read.c`).
pub fn derived_hdr_matches_view(
    a: &[u8; 168],
    b: &[u8; 168],
    where_a: Option<&[u8]>,
    where_b: Option<&[u8]>,
) -> bool {
    a[8..16] == b[8..16]
        && a[56..64] == b[56..64]
        && a[104..130] == b[104..130]
        && where_a == where_b
}

/// Decodes a batch of refs (pooled or unpooled) to extract FK list for `sift_derived_cache_prefetch_fks`
/// (`read.c`). Returns `None` on corrupt/truncated stream.
#[allow(clippy::too_many_arguments)]
pub fn collect_ref_prefetch_fks(
    refs_data: &[u8],
    pooled: bool,
    n_out: u16,
    skip_unlisted_fk: bool,
    unkeyed_add: bool,
    dirty_entity_ids: &[i64],
) -> Option<Vec<i64>> {
    let mut fks = Vec::new();
    let mut pos = 0usize;
    let mut prev_fk = 0i64;
    while pos < refs_data.len() {
        let (fk, o0_null) = if pooled {
            let zz = crate::rdep::varint_get(refs_data, &mut pos)?;
            let delta = ((zz >> 1) ^ (0u64.wrapping_sub(zz & 1))) as i64;
            let fk = (prev_fk as u64).wrapping_add(delta as u64) as i64;
            prev_fk = fk;
            let _c0 = crate::rdep::varint_get(refs_data, &mut pos)?;
            let _c1 = crate::rdep::varint_get(refs_data, &mut pos)?;
            let c2 = crate::rdep::varint_get(refs_data, &mut pos)?;
            let _c3 = crate::rdep::varint_get(refs_data, &mut pos)?;
            (fk, c2 == 0)
        } else {
            if pos + 24 > refs_data.len() {
                return None;
            }
            let fk = crate::le::i64_at(refs_data, pos);
            let kl0 = crate::le::u32_at(refs_data, pos + 8);
            let kl1 = crate::le::u32_at(refs_data, pos + 12);
            let ol0 = crate::le::u32_at(refs_data, pos + 16);
            let ol1 = crate::le::u32_at(refs_data, pos + 20);
            pos += 24;
            for l in [kl0, kl1] {
                if l != u32::MAX {
                    pos = pos.checked_add(l as usize)?;
                    if pos > refs_data.len() {
                        return None;
                    }
                }
            }
            if n_out >= 1 && ol0 != u32::MAX {
                pos = pos.checked_add(ol0 as usize)?;
                if pos > refs_data.len() {
                    return None;
                }
            }
            if n_out >= 2 && ol1 != u32::MAX {
                pos = pos.checked_add(ol1 as usize)?;
                if pos > refs_data.len() {
                    return None;
                }
            }
            (fk, ol0 == u32::MAX)
        };
        if skip_unlisted_fk
            && (!unkeyed_add || !o0_null)
            && dirty_entity_ids.binary_search(&fk).is_err()
        {
            continue;
        }
        fks.push(fk);
    }
    Some(fks)
}

/// Bounded 16-entry dirty-view pointer cache (`dirty_views` in `read.c`).
#[derive(Clone, Debug, Default)]
pub struct DirtyViewCache {
    map: HashMap<[u8; 32], usize>,
    bytes: usize,
}

impl DirtyViewCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn find(&self, key: &[u8; 32]) -> usize {
        self.map.get(key).copied().unwrap_or(0)
    }

    pub fn needs_reset(&self, budget: usize) -> bool {
        !self.map.is_empty() && (self.map.len() >= 16 || self.bytes >= budget)
    }

    pub fn clear(&mut self) {
        self.map.clear();
        self.bytes = 0;
    }

    pub fn insert(&mut self, key: [u8; 32], handle: usize, entry_bytes: usize) {
        self.map.insert(key, handle);
        self.bytes = self.bytes.saturating_add(entry_bytes);
    }
}

/// One cached payload summary in `sift_lookup_plan_part` (`PlanPayloadSummary` in `impact.c`).
#[derive(Clone, Debug, Default)]
pub struct PlanPayloadEntry {
    pub phys_ng: u32,
    pub view_ok: bool,
    pub bypass_only: bool,
    pub rdep_ready: bool,
    pub rdep_ok: bool,
    pub base_entity_stamp: [u8; 16],
    pub base_lookup_stamp: [u8; 16],
    pub rdep_entity_stamp: [u8; 16],
    pub rdep_lookup_stamp: [u8; 16],
    pub rdep_dirty_bm: Vec<u8>,
    pub rdep_nchanged: u32,
}

/// Payload summary cache for `sift_lookup_plan_part` (`impact.c`).
#[derive(Clone, Debug, Default)]
pub struct PlanPayloadCache {
    entries: HashMap<u64, PlanPayloadEntry>,
}

impl PlanPayloadCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn get(&self, payload_id: u64) -> Option<&PlanPayloadEntry> {
        self.entries.get(&payload_id)
    }

    pub fn get_or_insert(&mut self, payload_id: u64) -> (&mut PlanPayloadEntry, bool) {
        let existed = self.entries.contains_key(&payload_id);
        let entry = self.entries.entry(payload_id).or_default();
        (entry, existed)
    }

    /// Checks if `payload_id` is already cached with matching certified stamps and provably clean
    /// for `[phys_start, phys_start + check_len)`.
    pub fn fast_range_clean(
        &self,
        payload_id: u64,
        cert_entity: &[u8; 16],
        cert_lookup: &[u8; 16],
        phys_start: u32,
        range_len: u32,
    ) -> Option<u32> {
        let e = self.entries.get(&payload_id)?;
        if !e.view_ok || !e.rdep_ready {
            return None;
        }
        if &e.rdep_entity_stamp != cert_entity || &e.rdep_lookup_stamp != cert_lookup {
            return None;
        }
        let check_len = if range_len > 0 { range_len } else { e.phys_ng };
        if u64::from(phys_start) + u64::from(check_len) > u64::from(e.phys_ng) {
            return None;
        }
        if e.bypass_only
            || (e.rdep_ok
                && (e.rdep_nchanged == 0
                    || !rdep_range_has_hit(&e.rdep_dirty_bm, phys_start, check_len)))
        {
            Some(check_len)
        } else {
            None
        }
    }
}
