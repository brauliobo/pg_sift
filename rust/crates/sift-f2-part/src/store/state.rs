//! Safe Rust state machines for `src/col/f2/store/{store.c, jsonb_member.c, scan_filter.c}`:
//! - Transaction-local F2 store handle cache (`StoreXactTable`) with subtransaction
//!   commit/abort and invalidation semantics.
//! - FNV-1a attribute & index signature hashing.
//! - 64-slot ring cache (`JpathLocalCache`) for JSONB path coverage summaries.
//! - Whole-granule compressed-chunk load planner (`plan_whole_granule_chunks`).

pub const STORE_XACT_MAX: usize = 8;
pub const JPATH_CACHE_SLOTS: usize = 64;
pub(crate) const FNV1A_OFFSET_BASIS: u64 = 14_695_981_039_346_656_037;
pub(crate) const FNV1A_PRIME: u64 = 1_099_511_628_211;
pub(crate) const SIFT_PAGE_PAYLOAD_BYTES: u64 = 8152;

/// One step of FNV-1a 64-bit mixing (`fnv_u64` in `store.c`).
#[inline]
pub(crate) const fn fnv_u64(h: u64, v: u64) -> u64 {
    (h ^ v).wrapping_mul(FNV1A_PRIME)
}

/// Returns true when a syscache invalidation `hashvalue` matches `relhash` (`0` = flush all).
#[inline]
pub const fn inval_hits(relhash: u32, hashvalue: u32) -> bool {
    hashvalue == 0 || relhash == hashvalue
}

/// Computes the relation index-list fingerprint (`store_idx_sig` in `store.c`).
pub fn compute_idx_sig(is_index: bool, idx_oids: &[u32], pkindex: u32, replidindex: u32) -> u64 {
    if is_index {
        return 0;
    }
    let mut h = fnv_u64(FNV1A_OFFSET_BASIS, idx_oids.len() as u64);
    for &oid in idx_oids {
        h = fnv_u64(h, u64::from(oid));
    }
    h = fnv_u64(h, u64::from(pkindex));
    fnv_u64(h, u64::from(replidindex))
}

/// Descriptor of one tuple-descriptor attribute hashed into `store_att_sig`.
#[derive(Copy, Clone, Debug)]
pub struct StoreAttField<'a> {
    pub atttypid: u32,
    pub atttypmod: i32,
    pub attcollation: u32,
    pub attisdropped: bool,
    pub attgenerated: u8,
    pub name: &'a [u8],
}

/// Computes the `TupleDesc` attribute fingerprint (`store_att_sig` in `store.c`).
pub fn compute_att_sig(atts: &[StoreAttField<'_>]) -> u64 {
    let mut h = fnv_u64(FNV1A_OFFSET_BASIS, atts.len() as u64);
    for a in atts {
        let type_word = (u64::from(a.atttypid) << 32) | u64::from(a.atttypmod as u32);
        let meta_word = (u64::from(a.attcollation) << 16)
            | (u64::from(u8::from(a.attisdropped)) << 8)
            | u64::from(a.attgenerated);
        h = fnv_u64(h, type_word);
        h = fnv_u64(h, meta_word);
        for &b in a.name {
            h = fnv_u64(h, u64::from(b));
        }
    }
    h
}

/// One transaction-pinned F2 store entry (`StoreXact` in `store.c`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct StoreXactSlot {
    pub relid: u32,
    pub relhash: u32,
    pub subid: u32,
    pub att_gen: u64,
    pub idx_gen: u64,
    pub att_sig: u64,
    pub idx_sig: u64,
    pub is_index: bool,
    /// Opaque non-zero store handle (`0` = empty slot).
    pub handle: usize,
}

/// Result of looking up a relation in [`StoreXactTable`].
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum StoreXactLookup {
    Miss,
    Hit(usize),
    NeedsVerify {
        slot: usize,
        handle: usize,
        need_att: bool,
        need_idx: bool,
        att_sig: u64,
        idx_sig: u64,
    },
}

/// Fixed 8-slot transaction-local F2 store cache (`store_xact` in `store.c`).
#[derive(Clone, Debug)]
pub struct StoreXactTable {
    slots: [StoreXactSlot; STORE_XACT_MAX],
    next: usize,
}

impl Default for StoreXactTable {
    fn default() -> Self {
        Self::new()
    }
}

impl StoreXactTable {
    pub const fn new() -> Self {
        Self {
            slots: [StoreXactSlot {
                relid: 0,
                relhash: 0,
                subid: 0,
                att_gen: 0,
                idx_gen: 0,
                att_sig: 0,
                idx_sig: 0,
                is_index: false,
                handle: 0,
            }; STORE_XACT_MAX],
            next: 0,
        }
    }

    /// Probes from `start_slot` for `relid`.
    pub fn find_from(
        &self,
        relid: u32,
        att_gen: u64,
        idx_gen: u64,
        start_slot: usize,
    ) -> StoreXactLookup {
        for i in start_slot..STORE_XACT_MAX {
            let x = &self.slots[i];
            if x.handle == 0 || x.relid != relid {
                continue;
            }
            let need_att = x.att_gen != att_gen;
            let need_idx = !x.is_index && x.idx_gen != idx_gen;
            if need_att || need_idx {
                return StoreXactLookup::NeedsVerify {
                    slot: i,
                    handle: x.handle,
                    need_att,
                    need_idx,
                    att_sig: x.att_sig,
                    idx_sig: x.idx_sig,
                };
            }
            return StoreXactLookup::Hit(x.handle);
        }
        StoreXactLookup::Miss
    }

    /// Completes signature verification after `NeedsVerify`, updating generations or clearing stale slots.
    pub fn finish_verify(
        &mut self,
        slot: usize,
        expected_handle: usize,
        att_gen: u64,
        idx_gen: u64,
        stale: bool,
    ) -> Option<usize> {
        let x = self.slots.get_mut(slot)?;
        if x.handle == 0 || x.handle != expected_handle {
            return None;
        }
        if stale {
            x.handle = 0;
            return None;
        }
        x.att_gen = att_gen;
        x.idx_gen = idx_gen;
        Some(x.handle)
    }

    /// Inserts `slot` at the ring cursor and advances the cursor.
    pub fn keep(&mut self, slot: StoreXactSlot) {
        self.slots[self.next] = slot;
        self.next = (self.next + 1) % STORE_XACT_MAX;
    }

    /// Invalidates all entries matching `hashvalue` (`0` invalidates every entry).
    pub fn invalidate(&mut self, hashvalue: u32) {
        for x in &mut self.slots {
            if x.handle != 0 && inval_hits(x.relhash, hashvalue) {
                x.handle = 0;
            }
        }
    }

    /// Clears all slots on top-level transaction end.
    pub fn clear(&mut self) {
        self.slots = [StoreXactSlot::default(); STORE_XACT_MAX];
    }

    /// Reassigns or drops slots belonging to subtransaction `my_subid` on commit/abort.
    pub fn on_subxact_end(&mut self, is_commit: bool, my_subid: u32, parent_subid: u32) {
        for x in &mut self.slots {
            if x.handle != 0 && x.subid >= my_subid {
                if is_commit {
                    x.subid = parent_subid;
                } else {
                    x.handle = 0;
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// 64-slot JSONB path coverage local ring cache (`src/col/f2/store/jsonb_member.c`)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Default)]
struct JpathSlot {
    valid: bool,
    covered: bool,
    key: Vec<u8>,
}

/// 64-slot process-local ring cache for JSONB path coverage (`jpath_local` in `jsonb_member.c`).
#[derive(Clone, Debug)]
pub struct JpathLocalCache {
    slots: Vec<JpathSlot>,
    victim: usize,
}

impl Default for JpathLocalCache {
    fn default() -> Self {
        Self::new()
    }
}

impl JpathLocalCache {
    pub fn new() -> Self {
        Self {
            slots: vec![JpathSlot::default(); JPATH_CACHE_SLOTS],
            victim: 0,
        }
    }

    pub fn lookup(&self, key: &[u8]) -> Option<bool> {
        self.slots
            .iter()
            .find(|s| s.valid && s.key.as_slice() == key)
            .map(|s| s.covered)
    }

    pub fn store(&mut self, key: &[u8], covered: bool) {
        let mut free_slot = None;
        for (i, s) in self.slots.iter_mut().enumerate() {
            if s.valid && s.key.as_slice() == key {
                s.covered = covered;
                return;
            }
            if !s.valid && free_slot.is_none() {
                free_slot = Some(i);
            }
        }
        let idx = free_slot.unwrap_or_else(|| {
            let v = self.victim;
            self.victim = (self.victim + 1) % JPATH_CACHE_SLOTS;
            v
        });
        let slot = &mut self.slots[idx];
        slot.key.clear();
        slot.key.extend_from_slice(key);
        slot.covered = covered;
        slot.valid = true;
    }
}

// ---------------------------------------------------------------------------
// Whole-granule compressed-chunk load planner (`src/col/f2/store/scan_filter.c`)
// ---------------------------------------------------------------------------

/// One candidate predicate chunk considered by `store_gf_load_whole`.
#[derive(Copy, Clone, Debug, Default)]
pub struct PredChunkCand {
    pub chunk_idx: i32,
    pub off: u32,
    pub len: u32,
    pub eligible: bool,
}

/// Selects chunks to load together when `> 1` predicate chunks are needed and either
/// `dense` is true or they span at most 2 adjacent payload pages.
pub fn plan_whole_granule_chunks(
    cands: &[PredChunkCand],
    gran_base: u64,
    prefix_len: u32,
    dense: bool,
) -> Option<Vec<i32>> {
    let mut first = u64::MAX;
    let mut last = 0u64;
    let mut want = Vec::with_capacity(cands.len());
    for c in cands {
        if !c.eligible {
            continue;
        }
        want.push(c.chunk_idx);
        let end = u64::from(c.off) + u64::from(c.len);
        let from = u64::from(c.off.max(prefix_len));
        if from < end {
            let p0 = gran_base.saturating_add(from) / SIFT_PAGE_PAYLOAD_BYTES;
            let p1 = gran_base.saturating_add(end - 1) / SIFT_PAGE_PAYLOAD_BYTES;
            first = first.min(p0);
            last = last.max(p1);
        }
    }
    if want.len() <= 1 || (!dense && first != u64::MAX && last - first > 1) {
        return None;
    }
    Some(want)
}
