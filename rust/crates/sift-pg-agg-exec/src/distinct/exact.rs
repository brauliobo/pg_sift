pub use crate::abi::par::SIFT_DIST_CACHE_SLOTS;
use crate::abi::vec::PG_MAX_ALLOC_SIZE;
pub use crate::consts::SIFT_DIST_CACHE_BYTES;
use crate::distinct::group_keys::GroupKeys;
use crate::distinct::sorted::{GroupedOrder, SortedRecords};
use crate::par::distinct::CSiftDistCache;
use crate::shared::plan::spill::SIFT_SPILL_MAX_PARTS;
use crate::spill::set::SpillPartitions;
use core::cell::Cell;
use core::mem::size_of;
use core::num::NonZeroU32;
use sift_abi::hash::{SIFT_FIB64, fmix64};
pub use sift_agg_exec::distinct_pack::{
    DIST_ARENA_LIMIT, DIST_MIN_BUDGET, DIST_MIN_CAP, DIST_NO_PART, DIST_PACK_MAX, DIST_RESET_CAP, DIST_SORT_EXTRA,
    DistinctFullStats, SIFT_DISTINCT_MAX_LEVEL, dist_arena_place, dist_group_bytes, dist_pack, dist_unpack,
    plan_distinct_nparts, slot_is_valued_bits, spill_part_of,
};
use sift_host::SiftError;
use sift_pg_base::hash::hash_bytes_seeded;
use sift_pg_base::pg::McxtRef;
const EMPTY_CACHE: CSiftDistCache = CSiftDistCache { hash: 0, tag: 0, len1: 0, bytes: [0; SIFT_DIST_CACHE_BYTES] };
#[derive(Copy, Clone, Debug)]
pub struct DistEntry {
    hash: u64,
    slot: u32,
    off: u32,
    len1: NonZeroU32,
}
const _: () = assert!(size_of::<Option<DistEntry>>() == 24);
#[derive(Debug)]
pub struct RsDistinct {
    cx: McxtRef<'static>,
    level: u32,
    budget: u64,
    tab: Vec<Option<DistEntry>>,
    nent: u64,
    arena: Vec<u8>,
    count: Vec<u64>,
    spill: Option<SpillPartitions>,
    cache: Vec<CSiftDistCache>,
    resident: u32,
    by_group: bool,
    has_emit: bool,
    keys: GroupKeys,
    value_slots: Vec<u64>,
    has_value_visit: bool,
    finished: bool,
    st: DistinctFullStats,
    pack_tmp: Vec<u8>,
    rec_tmp: Vec<u8>,
}
pub(crate) enum DistinctOutput<'a> {
    Group(&'a [u8], u64),
    Value(&'a [u8]),
}

impl RsDistinct {
    /// Counts per slot, or per group and slot when the keys start with a group.
    pub fn new(cx: McxtRef<'static>, keys: GroupKeys, budget: u64, has_emit: bool) -> Self {
        Self::at_level(cx, keys, 0, budget, has_emit)
    }
    fn at_level(cx: McxtRef<'static>, keys: GroupKeys, level: u32, budget: u64, has_emit: bool) -> Self {
        Self {
            cx,
            level,
            budget: budget.max(DIST_MIN_BUDGET),
            tab: Vec::new(),
            nent: 0,
            arena: Vec::new(),
            count: Vec::new(),
            spill: None,
            cache: Vec::new(),
            resident: DIST_NO_PART,
            by_group: false,
            has_emit,
            keys,
            value_slots: Vec::new(),
            has_value_visit: false,
            finished: false,
            st: DistinctFullStats::default(),
            pack_tmp: Vec::new(),
            rec_tmp: Vec::new(),
        }
    }
    pub fn set_budget(&mut self, budget: u64) {
        self.budget = budget.max(DIST_MIN_BUDGET);
    }
    /// Visits each value of `slots`, a bitmap, when the counts are finished.
    pub fn visit_values(&mut self, slots: &[u64]) {
        self.value_slots = slots.to_vec();
        self.has_value_visit = true;
    }
    pub fn count_of(&self, slot: u32) -> u64 {
        self.count.get(slot as usize).copied().unwrap_or(0)
    }
    pub const fn stats(&self) -> &DistinctFullStats {
        &self.st
    }
    pub fn reset(&mut self) {
        self.spill = None;
        self.resident = DIST_NO_PART;
        self.cache.fill(EMPTY_CACHE);
        self.finished = false;
        if self.tab.len() > DIST_RESET_CAP {
            self.tab = Vec::new();
        } else {
            self.tab.fill(None);
        }
        self.nent = 0;
        if self.arena.capacity() > DIST_RESET_CAP * 32 {
            self.arena = Vec::new();
        } else {
            self.arena.clear();
        }
        self.count.fill(0);
        self.st = DistinctFullStats::default();
    }
    #[inline]
    fn entry_key(&self, e: &DistEntry) -> &[u8] {
        let off = e.off as usize;
        let len = (e.len1.get() - 1) as usize;
        &self.arena[off..off + len]
    }
    pub fn bytes_used(&self) -> u64 {
        let spill_b = self.spill.as_ref().map_or(0, |spill| {
            let np = u64::from(spill.nparts());
            spill.memory().max(np * 8192 + np.min(4) * 8200)
        });
        (self.tab.len() as u64) * 24
            + (self.arena.capacity() as u64)
            + (self.count.len() as u64) * 8
            + spill_b
            + if self.cache.is_empty() { 0 } else { (SIFT_DIST_CACHE_SLOTS * size_of::<CSiftDistCache>()) as u64 }
            + (self.rec_tmp.capacity() as u64)
    }
    #[inline]
    fn note_peak(&mut self) {
        let b = self.bytes_used();
        if b > self.st.peak_bytes {
            self.st.peak_bytes = b;
        }
    }
    #[inline]
    fn slot_is_valued(&self, slot: u32) -> bool {
        slot_is_valued_bits(&self.value_slots, slot)
    }
    fn hash_key(&self, slot: u32, key: &[u8]) -> u64 {
        let mut seed = u64::from(self.level);
        let mut prefix = 0usize;
        if let Some(group) = self.keys.stored_hash(key) {
            prefix = dist_group_bytes(key);
            seed ^= group;
        }
        let tail = &key[prefix..];
        let mut h = hash_bytes_seeded(tail, seed);
        h ^= (u64::from(slot) + 1).wrapping_mul(SIFT_FIB64);
        h = h.wrapping_mul(0xd6e8_feb8_6659_fd93);
        h ^ (h >> 32)
    }
    fn group_part(&self, key: &[u8], nparts: u32) -> u32 {
        let level = u64::from(self.level);
        let h = match self.keys.stored_hash(key) {
            Some(group) => fmix64(group.wrapping_add(level.wrapping_mul(SIFT_FIB64))),
            None => hash_bytes_seeded(&key[..dist_group_bytes(key)], level),
        };
        spill_part_of(h, nparts)
    }
    #[inline]
    fn part_of(&self, h: u64, key: &[u8], nparts: u32) -> u32 {
        if self.by_group { self.group_part(key, nparts) } else { spill_part_of(h, nparts) }
    }
    /// The partition a key goes to, unless its partition is in memory.
    #[inline]
    fn spilled_part(&self, h: u64, key: &[u8]) -> Option<u32> {
        let spill = self.spill.as_ref()?;
        Some(self.part_of(h, key, spill.nparts())).filter(|&part| part != self.resident)
    }
    fn nparts_plan(&self) -> u32 {
        plan_distinct_nparts(self.budget, SIFT_SPILL_MAX_PARTS)
    }
    fn groups_spread(&self, nparts: u32) -> bool {
        let mut keys = [0u64; SIFT_SPILL_MAX_PARTS as usize];
        let mut fullest = 0u64;
        for e in self.tab.iter().flatten() {
            let p = self.group_part(self.entry_key(e), nparts) as usize;
            keys[p] += 1;
            fullest = fullest.max(keys[p]);
        }
        fullest.saturating_mul(u64::from(nparts)) < 2 * self.nent
    }
    fn cache_seen(&mut self, hash: u64, slot: u32, key: &[u8]) -> bool {
        if key.len() > SIFT_DIST_CACHE_BYTES || self.cache.is_empty() {
            return false;
        }
        let e = &mut self.cache[(hash as usize) & (SIFT_DIST_CACHE_SLOTS - 1)];
        if e.len1 == (key.len() as u32) + 1
            && e.hash == hash
            && e.tag == slot
            && (key.is_empty() || &e.bytes[..key.len()] == key)
        {
            return true;
        }
        e.hash = hash;
        e.tag = slot;
        e.len1 = (key.len() as u32) + 1;
        if !key.is_empty() {
            e.bytes[..key.len()].copy_from_slice(key);
        }
        false
    }
    fn put_spill(&mut self, part: u32, hash: u64, slot: u32, key: &[u8]) -> Result<(), SiftError> {
        if self.cache_seen(hash, slot, key) {
            return Ok(());
        }
        if (key.len() as u64) + 4 + DIST_SORT_EXTRA > PG_MAX_ALLOC_SIZE as u64 {
            return Err(SiftError::limit("a COUNT(DISTINCT) value is over 1 GB", "Count shorter values.")
                .with_detail("A spilled value is written as one record."));
        }
        let n = 4 + key.len();
        self.rec_tmp.clear();
        if n > DIST_PACK_MAX {
            self.rec_tmp.reserve(n + 1);
            self.rec_tmp.push(u8::MAX);
        }
        self.rec_tmp.extend_from_slice(&slot.to_ne_bytes());
        self.rec_tmp.extend_from_slice(key);
        let record = if n > DIST_PACK_MAX {
            &self.rec_tmp
        } else {
            dist_pack(&mut self.pack_tmp, &self.rec_tmp);
            &self.pack_tmp
        };
        let spill = self.spill.as_mut().ok_or_else(|| SiftError::invariant("distinct: spills without a spill set"))?;
        spill.put(part, 0, record)
    }
    fn evict(&mut self) -> Result<(), SiftError> {
        let nparts = self.spill.as_ref().map_or_else(|| self.nparts_plan(), SpillPartitions::nparts);
        if self.spill.is_none() {
            self.spill = Some(SpillPartitions::new(nparts)?);
            if self.cache.is_empty() {
                self.cache = vec![EMPTY_CACHE; SIFT_DIST_CACHE_SLOTS];
            }
            self.by_group = self.has_emit && self.groups_spread(nparts);
            self.resident = 0;
        } else {
            self.resident = DIST_NO_PART;
        }
        let mut keep = self.resident;
        self.st.max_level = self.st.max_level.max(self.level + 1);
        let mut kept = 0u64;
        let mut kept_bytes = 0u64;
        for e in self.tab.iter().flatten() {
            let k = self.entry_key(e);
            if self.part_of(e.hash, k, nparts) == keep {
                kept += 1;
                kept_bytes += k.len() as u64;
            }
        }
        if kept > 0 && (kept == self.nent || kept_bytes + kept * 48 > self.budget / 2) {
            keep = DIST_NO_PART;
            self.resident = DIST_NO_PART;
        }
        let old_tab = core::mem::take(&mut self.tab);
        let old_arena = core::mem::take(&mut self.arena);
        self.nent = 0;
        let mut survivors: Vec<DistEntry> = Vec::new();
        for e in old_tab.into_iter().flatten() {
            let off = e.off as usize;
            let len = (e.len1.get() - 1) as usize;
            let k = &old_arena[off..off + len];
            let p = self.part_of(e.hash, k, nparts);
            if p == keep {
                survivors.push(e);
            } else {
                self.put_spill(p, e.hash, e.slot, k)?;
                if !self.has_emit {
                    self.count[e.slot as usize] -= 1;
                }
            }
        }
        if !survivors.is_empty() {
            let mut ncap = DIST_MIN_CAP;
            let n_surv = survivors.len() as u64;
            while (ncap as u64) * 7 < n_surv * 10 + 10 {
                ncap <<= 1;
            }
            self.tab = vec![None; ncap];
            self.arena = Vec::with_capacity(kept_bytes as usize);
            for mut e in survivors {
                let off = e.off as usize;
                let len = (e.len1.get() - 1) as usize;
                let (new_off, _) = dist_arena_place(self.arena.len(), len, DIST_ARENA_LIMIT)
                    .ok_or_else(|| SiftError::invariant("distinct survivor arena offset overflow"))?;
                self.arena.extend_from_slice(&old_arena[off..off + len]);
                e.off = new_off;
                let mut i = (e.hash as usize) & (ncap - 1);
                while self.tab[i].is_some() {
                    i = (i + 1) & (ncap - 1);
                }
                self.tab[i] = Some(e);
                self.nent += 1;
            }
        }
        self.note_peak();
        Ok(())
    }
    fn same_key(&self, a: &[u8], b: &[u8]) -> Result<bool, SiftError> {
        // SAFETY: the callers of `add_key` promise it for each key.
        unsafe { self.keys.equal(a, b) }
    }
    /// Counts `key` in `slot`, unless it is there.
    ///
    /// # Safety
    /// Unless the groups are bytes, the set of groups wrote the group that `key` starts with.
    pub unsafe fn add_key(&mut self, slot: u32, key: &[u8]) -> Result<(), SiftError> {
        let h = self.hash_key(slot, key);
        self.st.adds += 1;
        if let Some(part) = self.spilled_part(h, key) {
            return self.put_spill(part, h, slot, key);
        }
        if !self.tab.is_empty() {
            let mask = self.tab.len() - 1;
            let mut i = (h as usize) & mask;
            while let Some(e) = &self.tab[i] {
                if e.hash == h && e.slot == slot {
                    if self.same_key(self.entry_key(e), key)? {
                        return Ok(());
                    }
                }
                i = (i + 1) & mask;
            }
        }
        loop {
            let grow = self.tab.is_empty() || (self.nent + 1) * 10 > (self.tab.len() as u64) * 7;
            let extra = if grow { ((self.tab.len() * 2).max(DIST_MIN_CAP) as u64) * 24 } else { 0 }
                + if self.arena.len() + key.len() > self.arena.capacity() {
                    (self.arena.capacity().max(key.len()).max(256)) as u64
                } else {
                    0
                };
            let over_arena = dist_arena_place(self.arena.len(), key.len(), DIST_ARENA_LIMIT).is_none();
            if self.level < SIFT_DISTINCT_MAX_LEVEL
                && self.nent > 0
                && (self.bytes_used() + extra > self.budget || over_arena)
            {
                self.evict()?;
                if let Some(part) = self.spilled_part(h, key) {
                    return self.put_spill(part, h, slot, key);
                }
                continue;
            }
            if grow {
                let ncap = (self.tab.len() * 2).max(DIST_MIN_CAP);
                let old = core::mem::replace(&mut self.tab, vec![None; ncap]);
                for e in old.into_iter().flatten() {
                    let mut i = (e.hash as usize) & (ncap - 1);
                    while self.tab[i].is_some() {
                        i = (i + 1) & (ncap - 1);
                    }
                    self.tab[i] = Some(e);
                }
            }
            break;
        }
        let mask = self.tab.len() - 1;
        let mut i = (h as usize) & mask;
        while self.tab[i].is_some() {
            i = (i + 1) & mask;
        }
        let (off, len1) = dist_arena_place(self.arena.len(), key.len(), DIST_ARENA_LIMIT).ok_or_else(|| {
            SiftError::limit(
                "COUNT(DISTINCT) in-memory key arena exceeded 4 GiB",
                "Lower hash memory limit or count shorter values.",
            )
        })?;
        self.arena.extend_from_slice(key);
        self.tab[i] = Some(DistEntry { hash: h, slot, off, len1 });
        self.nent += 1;
        self.note_peak();
        if !self.has_emit {
            let su = slot as usize;
            if su >= self.count.len() {
                self.count.resize((self.count.len() * 2).max(su + 1).max(64), 0);
            }
            self.count[su] += 1;
        }
        Ok(())
    }
    fn emit_in_memory<F>(&mut self, emit: &mut F) -> Result<(), SiftError>
    where
        F: FnMut(u32, DistinctOutput<'_>) -> Result<(), SiftError>,
    {
        if self.has_emit && self.nent > 0 {
            // (gh, slot, pfx_off, pfx_len, count) referencing self.arena directly.
            let mut gmap: Vec<(u64, u32, usize, usize, u64)> = Vec::new();
            let mut cap = 512usize;
            let mut idx_tab: Vec<usize> = vec![usize::MAX; cap];
            for e in self.tab.iter().flatten() {
                let k = self.entry_key(e);
                let plen = u32::from_ne_bytes([k[0], k[1], k[2], k[3]]) as usize;
                let poff = (e.off as usize) + 4;
                let pfx = &self.arena[poff..poff + plen];
                let gh = hash_bytes_seeded(pfx, u64::from(e.slot));
                if (gmap.len() + 1) * 10 > cap * 7 {
                    cap *= 2;
                    idx_tab = vec![usize::MAX; cap];
                    for (gi, item) in gmap.iter().enumerate() {
                        let mut s = (item.0 as usize) & (cap - 1);
                        while idx_tab[s] != usize::MAX {
                            s = (s + 1) & (cap - 1);
                        }
                        idx_tab[s] = gi;
                    }
                }
                let mut s = (gh as usize) & (cap - 1);
                let mut hit = None;
                while idx_tab[s] != usize::MAX {
                    let gi = idx_tab[s];
                    let item = &gmap[gi];
                    if item.0 == gh && item.1 == e.slot && &self.arena[item.2..item.2 + item.3] == pfx {
                        hit = Some(gi);
                        break;
                    }
                    s = (s + 1) & (cap - 1);
                }
                if let Some(gi) = hit {
                    gmap[gi].4 += 1;
                } else {
                    idx_tab[s] = gmap.len();
                    gmap.push((gh, e.slot, poff, plen, 1));
                }
            }
            for (_, slot, poff, plen, count) in gmap {
                emit(slot, DistinctOutput::Group(&self.arena[poff..poff + plen], count))?;
            }
        }
        if self.has_value_visit && !self.value_slots.is_empty() {
            for e in self.tab.iter().flatten() {
                if self.slot_is_valued(e.slot) {
                    emit(e.slot, DistinctOutput::Value(self.entry_key(e)))?;
                }
            }
        }
        Ok(())
    }
    fn flush_sorted_block<F>(
        &mut self,
        slot0: u32,
        block_groups: &mut Vec<(Vec<u8>, u64, u64)>,
        emit: &mut F,
    ) -> Result<(), SiftError>
    where
        F: FnMut(u32, DistinctOutput<'_>) -> Result<(), SiftError>,
    {
        for (g_bytes, cnt, _) in block_groups.drain(..) {
            if self.has_emit {
                emit(slot0, DistinctOutput::Group(&g_bytes[4..], cnt))?;
            } else {
                let su = slot0 as usize;
                if su >= self.count.len() {
                    self.count.resize((self.count.len() * 2).max(su + 1).max(64), 0);
                }
                self.count[su] += cnt;
            }
        }
        Ok(())
    }
    fn finish_sorted_partition<F>(
        &mut self,
        spill: &mut SpillPartitions,
        p: u32,
        child_budget: u64,
        emit: &mut F,
    ) -> Result<(), SiftError>
    where
        F: FnMut(u32, DistinctOutput<'_>) -> Result<(), SiftError>,
    {
        let order = GroupedOrder { keys: self.keys, has_group: self.has_emit };
        let mut sort = SortedRecords::begin(self.cx, child_budget.max(DIST_MIN_BUDGET), Some(&order))?;
        while let Some((_, rec)) = spill.next()? {
            sort.put(rec)?;
        }
        spill.drop_part(p);
        sort.finish()?;
        let mut scratch = [0u8; DIST_PACK_MAX];
        let mut cur_head: Option<(u32, u64)> = None;
        let mut block_groups: Vec<(Vec<u8>, u64, u64)> = Vec::new();
        let mut run = 0u64;
        let mut prev_val: Vec<u8> = Vec::new();
        let mut val_tmp: Vec<u8> = Vec::new();
        let mut has_val = false;
        while let Some(raw) = sort.next_record()? {
            let k = dist_unpack(raw, &mut scratch);
            let slot = u32::from_ne_bytes([k[0], k[1], k[2], k[3]]);
            let body = &k[4..];
            let glen = if self.has_emit { dist_group_bytes(body) } else { 0 };
            let g_bytes = &body[..glen];
            let v_bytes = &body[glen..];
            let gh = self.keys.hash(g_bytes);
            if cur_head != Some((slot, gh)) {
                if let Some((slot0, _)) = cur_head {
                    self.flush_sorted_block(slot0, &mut block_groups, emit)?;
                }
                cur_head = Some((slot, gh));
                has_val = false;
            }
            if !has_val || prev_val.as_slice() != v_bytes {
                run += 1;
                prev_val.clear();
                prev_val.extend_from_slice(v_bytes);
                has_val = true;
            }
            let mut g_idx = None;
            for (gi, bg) in block_groups.iter().enumerate() {
                if self.same_key(&bg.0, g_bytes)? {
                    g_idx = Some(gi);
                    break;
                }
            }
            let gi = match g_idx {
                Some(idx) => idx,
                None => {
                    block_groups.push((g_bytes.to_vec(), 0, 0));
                    block_groups.len() - 1
                }
            };
            if block_groups[gi].2 != run {
                block_groups[gi].2 = run;
                block_groups[gi].1 += 1;
                if self.has_value_visit && self.slot_is_valued(slot) {
                    val_tmp.clear();
                    val_tmp.extend_from_slice(&block_groups[gi].0);
                    val_tmp.extend_from_slice(v_bytes);
                    emit(slot, DistinctOutput::Value(&val_tmp))?;
                }
            }
        }
        if let Some((slot0, _)) = cur_head {
            self.flush_sorted_block(slot0, &mut block_groups, emit)?;
        }
        self.st.spilled_bytes += sort.spilled_bytes();
        self.st.passes += 1;
        Ok(())
    }
    pub(crate) fn finish_all<F>(&mut self, charge: &Cell<Option<u64>>, emit: &mut F) -> Result<(), SiftError>
    where
        F: FnMut(u32, DistinctOutput<'_>) -> Result<(), SiftError>,
    {
        if self.finished {
            return Ok(());
        }
        self.finished = true;
        charge.set(Some(self.bytes_used()));
        self.emit_in_memory(emit)?;
        let Some(mut spill) = self.spill.take() else { return Ok(()) };
        self.tab = Vec::new();
        self.nent = 0;
        self.arena = Vec::new();
        self.cache = Vec::new();
        spill.flush()?;
        let nparts = spill.nparts();
        let total = spill.total_records();
        self.st.spilled_records = total;
        self.st.spilled_bytes = spill.total_bytes();
        let mut scratch = [0u8; DIST_PACK_MAX];
        for p in 0..nparts {
            let records = spill.records(p);
            if records == 0 {
                continue;
            }
            let pbytes = spill.bytes(p);
            let open_bufs = u64::from(nparts - p) * 8192;
            let child_budget =
                if self.budget > open_bufs + DIST_MIN_BUDGET { self.budget - open_bufs } else { DIST_MIN_BUDGET };
            let part_need = records.saturating_mul(24).saturating_add(pbytes);
            charge.set(Some(self.bytes_used()));
            spill.read(p)?;
            if self.level >= SIFT_DISTINCT_MAX_LEVEL - 1
                || part_need > child_budget
                || (self.by_group && records >= total - total / 4 && pbytes > self.budget)
            {
                self.finish_sorted_partition(&mut spill, p, child_budget, emit)?;
                continue;
            }
            let mut child = Self::at_level(self.cx, self.keys, self.level + 1, child_budget, self.has_emit);
            child.value_slots = self.value_slots.clone();
            child.has_value_visit = self.has_value_visit;
            while let Some((_, raw)) = spill.next()? {
                let k = dist_unpack(raw, &mut scratch);
                let slot = u32::from_ne_bytes([k[0], k[1], k[2], k[3]]);
                // SAFETY: a caller of `add_key` gave the key.
                unsafe { child.add_key(slot, &k[4..]) }?;
            }
            spill.drop_part(p);
            child.finish_all(&Cell::new(None), emit)?;
            for (s, &c_val) in child.count.iter().enumerate() {
                if c_val == 0 {
                    continue;
                }
                if s >= self.count.len() {
                    self.count.resize((self.count.len() * 2).max(s + 1).max(64), 0);
                }
                self.count[s] += c_val;
            }
            self.st.passes += child.st.passes + 1;
            self.st.max_level = self.st.max_level.max(child.st.max_level);
            self.st.spilled_records += child.st.spilled_records;
            self.st.spilled_bytes += child.st.spilled_bytes;
            self.st.peak_bytes = self.st.peak_bytes.max(child.st.peak_bytes);
        }
        Ok(())
    }
}
