//! SwissTable-style 16-way salted open-addressing hash table (`SaltedHt`).
//!
//! Mirrors `src/agg/ht/ffi.h` and `src/agg/ht/ht.c`:
//! - Control bytes (`capacity + 16` with mirrored tail) queried via `sift_simd::agg::ht_match16`
//!   and iterated via `sift_simd::agg::ht_next_occupied`, automatically honoring `sift.simd = 'scalar'`.
//! - Control byte encoding: `0x00` = empty, `0x7F` = tombstone (deleted), `0x80..=0xFF` = occupied salt.
//! - Cache-line aligned 64-byte slots (`AggSlot64`) storing the full 64-bit hash, 16-byte inline key
//!   (or wide-key arena reference), flags, extended-state index, and 32-byte inline aggregate state.
//! - Power-of-2 growth at `7/8` load factor with strict optional `work_mem` byte-cap enforcement.

use core::mem::size_of;

use sift_host::SiftError;
use sift_simd::agg::{ht_match16, ht_next_occupied};

use crate::hash::hash_salt;
pub use crate::slot::{
    AggSlot64, CTRL_DELETED, CTRL_EMPTY, HT_GROUP_WIDTH, HT_MAX_LOAD_DEN, HT_MAX_LOAD_NUM,
    HT_MIN_SLOTS, HT_NO_EXT, HtConfig, InlineKey16, SlotAgg, UpsertOutcome, WideArena,
};

#[inline(always)]
fn ctrl_group16(ctrl: &[u8], pos: usize) -> [u8; 16] {
    let s = &ctrl[pos..pos + HT_GROUP_WIDTH];
    [
        s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7], s[8], s[9], s[10], s[11], s[12], s[13],
        s[14], s[15],
    ]
}

#[inline]
fn round_up_16(v: usize) -> usize {
    (v + 15) & !15
}

#[inline]
fn cap_for_min_slots(min_slots: usize) -> usize {
    let mut cap = HT_MIN_SLOTS;
    let clamped = min_slots.min(1usize << 31);
    while cap < clamped {
        cap <<= 1;
    }
    cap
}

#[inline]
fn load_limit(cap: usize) -> usize {
    (cap / HT_MAX_LOAD_DEN) * HT_MAX_LOAD_NUM
}

#[inline]
fn capacity_for_count(cur_cap: usize, needed: usize) -> Result<usize, SiftError> {
    let mut cap = cur_cap.max(HT_MIN_SLOTS);
    while needed > load_limit(cap) {
        if cap >= (1usize << 31) {
            return Err(SiftError::limit(
                "an aggregate has more groups than one group table holds",
                "Group by fewer keys, or spill to disk.",
            ));
        }
        cap <<= 1;
    }
    Ok(cap)
}

#[inline]
fn table_bytes_for(cap: usize) -> usize {
    cap.saturating_mul(size_of::<AggSlot64>() + 1)
        .saturating_add(HT_GROUP_WIDTH)
}

/// SwissTable-style 16-way salted open-addressing hash table.
#[derive(Clone, Debug)]
pub struct SaltedHt {
    ctrl: Vec<u8>,
    slots: Vec<AggSlot64>,
    capacity: usize,
    mask: usize,
    count: usize,
    tombstones: usize,
    grow_at: usize,
    lock_at: Option<usize>,
    max_bytes: Option<usize>,
    gen_id: u32,
    wide_key: bool,
    ext_stride: usize,
    inline_ext: bool,
    ext_used: usize,
    ext_cap: usize,
    ext_slab: Vec<u8>,
    arena: WideArena,
}

impl SaltedHt {
    /// Creates an empty inline-key table with at least `min_slots` slots.
    pub fn new(min_slots: usize) -> Self {
        Self::from_config_unchecked(HtConfig::inline(min_slots))
    }

    /// Creates a table with full configuration, enforcing `max_bytes` if configured.
    pub fn with_config(cfg: HtConfig) -> Result<Self, SiftError> {
        let cap = cap_for_min_slots(cfg.min_slots);
        let init_bytes = table_bytes_for(cap);
        if let Some(limit) = cfg.max_bytes
            && init_bytes > limit
        {
            return Err(SiftError::WorkMem {
                msg: format!(
                    "SaltedHt initial allocation ({init_bytes} B) exceeds work_mem ({limit} B)"
                ),
            });
        }
        Ok(Self::from_config_unchecked(cfg))
    }

    fn from_config_unchecked(cfg: HtConfig) -> Self {
        let cap = cap_for_min_slots(cfg.min_slots);
        let ext_stride = round_up_16(cfg.ext_stride);
        Self {
            ctrl: vec![CTRL_EMPTY; cap + HT_GROUP_WIDTH],
            slots: vec![AggSlot64::default(); cap],
            capacity: cap,
            mask: cap - 1,
            count: 0,
            tombstones: 0,
            grow_at: load_limit(cap),
            lock_at: cfg.lock_at,
            max_bytes: cfg.max_bytes,
            gen_id: 1,
            wide_key: cfg.wide_key,
            ext_stride,
            inline_ext: cfg.inline_ext && ext_stride <= 32,
            ext_used: 0,
            ext_cap: 0,
            ext_slab: Vec::new(),
            arena: WideArena::default(),
        }
    }

    /// Returns the configuration of this table.
    #[inline]
    pub fn config(&self) -> HtConfig {
        HtConfig {
            min_slots: HT_MIN_SLOTS,
            wide_key: self.wide_key,
            ext_stride: self.ext_stride,
            inline_ext: self.inline_ext,
            max_bytes: self.max_bytes,
            lock_at: self.lock_at,
        }
    }

    #[inline]
    pub const fn capacity(&self) -> usize {
        self.capacity
    }

    #[inline]
    pub const fn len(&self) -> usize {
        self.count
    }

    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.count == 0
    }

    #[inline]
    pub const fn tombstones(&self) -> usize {
        self.tombstones
    }

    #[inline]
    pub const fn grow_at(&self) -> usize {
        self.grow_at
    }

    #[inline]
    pub const fn gen_id(&self) -> u32 {
        self.gen_id
    }

    #[inline]
    pub const fn is_wide(&self) -> bool {
        self.wide_key
    }

    #[inline]
    pub const fn ext_stride(&self) -> usize {
        self.ext_stride
    }

    #[inline]
    pub const fn inline_ext(&self) -> bool {
        self.inline_ext
    }

    #[inline]
    pub const fn max_bytes(&self) -> Option<usize> {
        self.max_bytes
    }

    #[inline]
    pub fn set_max_bytes(&mut self, max_bytes: Option<usize>) {
        self.max_bytes = max_bytes;
    }

    /// Total bytes held by slots, control bytes, extended slab, and wide-key arena.
    #[inline]
    pub fn memory_bytes(&self) -> usize {
        table_bytes_for(self.capacity)
            .saturating_add(self.ext_slab.len())
            .saturating_add(self.arena.capacity())
    }

    /// Control byte slice (length `capacity + 16` with mirrored tail).
    #[inline]
    pub fn ctrl_bytes(&self) -> &[u8] {
        &self.ctrl
    }

    /// Accesses a slot by index.
    #[inline]
    pub fn slot(&self, idx: usize) -> &AggSlot64 {
        &self.slots[idx]
    }

    /// Mutably accesses a slot by index.
    #[inline]
    pub fn slot_mut(&mut self, idx: usize) -> &mut AggSlot64 {
        &mut self.slots[idx]
    }

    /// Returns the wide-key byte slice for a wide-key slot.
    #[inline]
    pub fn wide_key_bytes(&self, slot_idx: usize) -> &[u8] {
        let (off, len) = self.slots[slot_idx].wide_ref();
        self.arena.slice(off, len)
    }

    /// Returns the extended state slice for a slot (inline or out-of-line slab).
    #[inline]
    pub fn ext_bytes(&self, slot_idx: usize) -> &[u8] {
        if self.ext_stride == 0 {
            return &[];
        }
        if self.inline_ext {
            return &self.slots[slot_idx].agg.raw[..self.ext_stride];
        }
        let ext_idx = self.slots[slot_idx].ext_idx as usize;
        let start = ext_idx * self.ext_stride;
        &self.ext_slab[start..start + self.ext_stride]
    }

    /// Returns a mutable extended state slice for a slot.
    #[inline]
    pub fn ext_bytes_mut(&mut self, slot_idx: usize) -> &mut [u8] {
        if self.ext_stride == 0 {
            return &mut [];
        }
        if self.inline_ext {
            return &mut self.slots[slot_idx].agg.raw[..self.ext_stride];
        }
        let ext_idx = self.slots[slot_idx].ext_idx as usize;
        let start = ext_idx * self.ext_stride;
        &mut self.ext_slab[start..start + self.ext_stride]
    }

    #[inline]
    fn bump_gen(&mut self) {
        self.gen_id = self.gen_id.wrapping_add(1);
        if self.gen_id == 0 {
            self.gen_id = 1;
        }
    }

    #[inline]
    fn check_budget(&self, projected_bytes: usize) -> Result<(), SiftError> {
        if let Some(limit) = self.max_bytes
            && projected_bytes > limit
        {
            return Err(SiftError::WorkMem {
                msg: format!(
                    "SaltedHt memory ({projected_bytes} B) would exceed work_mem ({limit} B)"
                ),
            });
        }
        Ok(())
    }

    #[inline]
    fn set_ctrl(&mut self, idx: usize, byte: u8) {
        self.ctrl[idx] = byte;
        if idx < HT_GROUP_WIDTH {
            self.ctrl[self.capacity + idx] = byte;
        }
    }

    /// Clears all entries while retaining slot capacity.
    pub fn clear(&mut self) {
        self.bump_gen();
        self.ctrl.fill(CTRL_EMPTY);
        self.count = 0;
        self.tombstones = 0;
        self.ext_used = 0;
        self.arena.clear();
    }

    /// Shrinks an empty table down to `min_slots`, releasing extended slab and key arena memory.
    pub fn shrink_to(&mut self, min_slots: usize) {
        debug_assert_eq!(self.count, 0, "shrink_to requires an empty table");
        let cap = cap_for_min_slots(min_slots);
        self.ext_slab = Vec::new();
        self.ext_cap = 0;
        self.ext_used = 0;
        self.arena.shrink_clear();
        if self.capacity <= cap {
            return;
        }
        self.capacity = cap;
        self.mask = cap - 1;
        self.grow_at = load_limit(cap);
        self.ctrl = vec![CTRL_EMPTY; cap + HT_GROUP_WIDTH];
        self.slots = vec![AggSlot64::default(); cap];
        self.tombstones = 0;
        self.bump_gen();
    }

    /// Reserves room for `additional` more groups without exceeding `max_bytes`.
    pub fn reserve(&mut self, additional: usize) -> Result<(), SiftError> {
        let needed = self.count.saturating_add(additional);
        let cap = capacity_for_count(self.capacity, needed)?;
        if cap != self.capacity {
            self.rehash(cap)?;
        } else if self
            .count
            .saturating_add(self.tombstones)
            .saturating_add(additional)
            > self.grow_at
        {
            self.rehash(self.capacity)?;
        }
        Ok(())
    }

    fn rehash(&mut self, new_cap: usize) -> Result<(), SiftError> {
        let projected = table_bytes_for(new_cap)
            .saturating_add(self.ext_slab.len())
            .saturating_add(self.arena.capacity());
        self.check_budget(projected)?;

        let old_ctrl =
            core::mem::replace(&mut self.ctrl, vec![CTRL_EMPTY; new_cap + HT_GROUP_WIDTH]);
        let old_slots = core::mem::replace(&mut self.slots, vec![AggSlot64::default(); new_cap]);
        let old_cap = self.capacity;

        self.capacity = new_cap;
        self.mask = new_cap - 1;
        self.grow_at = load_limit(new_cap);
        self.count = 0;
        self.tombstones = 0;
        self.bump_gen();

        let mut pos = ht_next_occupied(&old_ctrl[..old_cap], 0);
        while pos < old_cap {
            let slot = old_slots[pos];
            let at = self.find_empty_for_rehash(slot.hash64);
            self.slots[at] = slot;
            self.set_ctrl(at, hash_salt(slot.hash64));
            self.count += 1;
            pos = ht_next_occupied(&old_ctrl[..old_cap], pos + 1);
        }
        Ok(())
    }

    #[inline]
    fn find_empty_for_rehash(&self, hash: u64) -> usize {
        let mut pos = (hash as usize) & self.mask;
        let mut step = HT_GROUP_WIDTH;
        loop {
            let g = ctrl_group16(&self.ctrl, pos);
            let empty = ht_match16(&g, CTRL_EMPTY);
            if empty != 0 {
                return (pos + empty.trailing_zeros() as usize) & self.mask;
            }
            pos = (pos + step) & self.mask;
            step += HT_GROUP_WIDTH;
        }
    }

    fn alloc_ext_block(&mut self) -> Result<u32, SiftError> {
        if self.ext_stride == 0 {
            return Ok(HT_NO_EXT);
        }
        if self.inline_ext {
            let idx = u32::try_from(self.ext_used).map_err(|_| {
                SiftError::limit("extended state index overflow", "Reduce group count.")
            })?;
            self.ext_used += 1;
            return Ok(idx);
        }
        if self.ext_used == self.ext_cap {
            let new_cap = if self.ext_cap == 0 {
                HT_MIN_SLOTS
            } else {
                self.ext_cap.checked_mul(2).ok_or_else(|| {
                    SiftError::limit("extended slab overflow", "Reduce group count.")
                })?
            };
            let new_len = new_cap.checked_mul(self.ext_stride).ok_or_else(|| {
                SiftError::limit("extended slab byte overflow", "Reduce group count.")
            })?;
            let projected = table_bytes_for(self.capacity)
                .saturating_add(new_len)
                .saturating_add(self.arena.capacity());
            self.check_budget(projected)?;
            self.ext_slab.resize(new_len, 0);
            self.ext_cap = new_cap;
        }
        let idx = u32::try_from(self.ext_used).map_err(|_| {
            SiftError::limit("extended state index overflow", "Reduce group count.")
        })?;
        let start = self.ext_used * self.ext_stride;
        self.ext_slab[start..start + self.ext_stride].fill(0);
        self.ext_used += 1;
        Ok(idx)
    }

    fn ensure_room_for_one(&mut self) -> Result<(), SiftError> {
        if self.count.saturating_add(self.tombstones) >= self.grow_at {
            let target_cap = if self.count >= self.grow_at {
                capacity_for_count(self.capacity, self.count + 1)?
            } else {
                // Rehash in place to clear tombstones without doubling capacity.
                self.capacity
            };
            self.rehash(target_cap)?;
        }
        Ok(())
    }

    #[inline]
    fn probe_with(
        &self,
        hash: u64,
        track_deleted: bool,
        mut matches: impl FnMut(&AggSlot64) -> bool,
    ) -> ProbeResult {
        let salt = hash_salt(hash);
        let mut pos = (hash as usize) & self.mask;
        let mut step = HT_GROUP_WIDTH;
        let mut first_deleted: Option<usize> = None;
        loop {
            let g = ctrl_group16(&self.ctrl, pos);
            let mut m = ht_match16(&g, salt);
            while m != 0 {
                let idx = (pos + m.trailing_zeros() as usize) & self.mask;
                if matches(&self.slots[idx]) {
                    return ProbeResult::Found(idx);
                }
                m &= m - 1;
            }
            if track_deleted && first_deleted.is_none() {
                let d = ht_match16(&g, CTRL_DELETED);
                if d != 0 {
                    first_deleted = Some((pos + d.trailing_zeros() as usize) & self.mask);
                }
            }
            let e = ht_match16(&g, CTRL_EMPTY);
            if e != 0 {
                return ProbeResult::Empty {
                    first_deleted,
                    empty_idx: (pos + e.trailing_zeros() as usize) & self.mask,
                };
            }
            pos = (pos + step) & self.mask;
            step += HT_GROUP_WIDTH;
        }
    }

    fn insert_at_miss(
        &mut self,
        hash: u64,
        first_deleted: Option<usize>,
        empty_idx: usize,
        make_slot: impl FnOnce(&mut Self, u32) -> Result<AggSlot64, SiftError>,
    ) -> Result<Option<usize>, SiftError> {
        let at = if let Some(del_idx) = first_deleted {
            // Reusing a tombstone keeps occupied + tombstones constant.
            self.tombstones -= 1;
            del_idx
        } else {
            if self.count.saturating_add(self.tombstones) >= self.grow_at {
                self.ensure_room_for_one()?;
                return Ok(None);
            }
            empty_idx
        };
        let ext_idx = self.alloc_ext_block()?;
        let slot = make_slot(self, ext_idx)?;
        self.slots[at] = slot;
        self.set_ctrl(at, hash_salt(hash));
        self.count += 1;
        Ok(Some(at))
    }

    /// Probes for an inline 16-byte key without mutating the table.
    #[inline]
    pub fn find(&self, hash: u64, key: InlineKey16) -> Option<usize> {
        debug_assert!(!self.wide_key, "find(InlineKey16) called on wide-key table");
        match self.probe_with(hash, false, |s| s.hash64 == hash && s.key == key) {
            ProbeResult::Found(idx) => Some(idx),
            ProbeResult::Empty { .. } => None,
        }
    }

    /// Probes for a wide key `(bytes, nulls)` without mutating the table.
    pub fn find_wide(&self, hash: u64, bytes: &[u8], nulls: u64) -> Option<usize> {
        debug_assert!(self.wide_key, "find_wide called on inline-key table");
        match self.probe_with(hash, false, |s| {
            if s.hash64 == hash && s.wide_nulls() == nulls {
                let (off, len) = s.wide_ref();
                len == bytes.len() && self.arena.slice(off, len) == bytes
            } else {
                false
            }
        }) {
            ProbeResult::Found(idx) => Some(idx),
            ProbeResult::Empty { .. } => None,
        }
    }

    #[inline(always)]
    fn upsert_with(
        &mut self,
        hash: u64,
        mut matches: impl FnMut(&Self, &AggSlot64) -> bool,
        mut check_miss: impl FnMut(&Self) -> Result<(), SiftError>,
        mut make_slot: impl FnMut(&mut Self, u32) -> Result<AggSlot64, SiftError>,
    ) -> Result<UpsertOutcome, SiftError> {
        loop {
            let this: &Self = self;
            match this.probe_with(hash, true, |s| matches(this, s)) {
                ProbeResult::Found(idx) => return Ok(UpsertOutcome::Found(idx)),
                ProbeResult::Empty {
                    first_deleted,
                    empty_idx,
                } => {
                    if let Some(lock) = self.lock_at
                        && self.count >= lock
                    {
                        return Ok(UpsertOutcome::Locked);
                    }
                    check_miss(self)?;
                    if let Some(at) =
                        self.insert_at_miss(hash, first_deleted, empty_idx, |this, ext_idx| {
                            make_slot(this, ext_idx)
                        })?
                    {
                        return Ok(UpsertOutcome::Inserted(at));
                    }
                }
            }
        }
    }

    /// Upserts an inline 16-byte key, growing on miss only if needed and within `max_bytes`.
    pub fn upsert(&mut self, hash: u64, key: InlineKey16) -> Result<UpsertOutcome, SiftError> {
        debug_assert!(
            !self.wide_key,
            "upsert(InlineKey16) called on wide-key table"
        );
        self.upsert_with(
            hash,
            |_, s| s.hash64 == hash && s.key == key,
            |_| Ok(()),
            |_, ext_idx| {
                Ok(AggSlot64 {
                    hash64: hash,
                    key,
                    flags: 0,
                    ext_idx,
                    agg: SlotAgg::default(),
                })
            },
        )
    }

    /// Upserts a wide key `(head, tail, nulls)` copying bytes into the arena only on miss.
    pub fn upsert_wide_parts(
        &mut self,
        hash: u64,
        head: &[u8],
        tail: &[u8],
        nulls: u64,
    ) -> Result<UpsertOutcome, SiftError> {
        debug_assert!(self.wide_key, "upsert_wide called on inline-key table");
        let total_len = head.len().saturating_add(tail.len());
        self.upsert_with(
            hash,
            |this, s| {
                if s.hash64 == hash && s.wide_nulls() == nulls {
                    let (off, len) = s.wide_ref();
                    if len == total_len {
                        let stored = this.arena.slice(off, len);
                        return stored[..head.len()] == *head && stored[head.len()..] == *tail;
                    }
                }
                false
            },
            |this| {
                let projected_arena = this
                    .arena
                    .len()
                    .saturating_add(total_len)
                    .max(this.arena.capacity());
                let projected = table_bytes_for(this.capacity)
                    .saturating_add(this.ext_slab.len())
                    .saturating_add(projected_arena);
                this.check_budget(projected)
            },
            |this, ext_idx| {
                let (off, len_u32) = this.arena.append_parts(head, tail)?;
                let mut slot = AggSlot64 {
                    hash64: hash,
                    key: InlineKey16::default(),
                    flags: 0,
                    ext_idx,
                    agg: SlotAgg::default(),
                };
                slot.set_wide_ref(off, len_u32, nulls);
                Ok(slot)
            },
        )
    }

    /// Upserts a wide key `(bytes, nulls)`.
    #[inline]
    pub fn upsert_wide(
        &mut self,
        hash: u64,
        bytes: &[u8],
        nulls: u64,
    ) -> Result<UpsertOutcome, SiftError> {
        self.upsert_wide_parts(hash, bytes, &[], nulls)
    }

    /// Removes an inline 16-byte key, leaving a `CTRL_DELETED` tombstone (or `CTRL_EMPTY` if safe).
    pub fn remove(&mut self, hash: u64, key: InlineKey16) -> Option<AggSlot64> {
        let idx = self.find(hash, key)?;
        Some(self.remove_slot_at(idx))
    }

    fn remove_slot_at(&mut self, idx: usize) -> AggSlot64 {
        let removed = self.slots[idx];
        // SwissTable tombstone optimization: if the surrounding 16-byte group already has an empty
        // byte before wrapping, we could set CTRL_EMPTY, but because probe groups can start at any
        // index mod capacity, marking CTRL_DELETED is always sound and reclaimed on rehash.
        self.set_ctrl(idx, CTRL_DELETED);
        self.count -= 1;
        self.tombstones += 1;
        removed
    }

    /// Batch lookup of inline keys: writes `Some(slot_idx)` or `None` for each input.
    pub fn find_batch(&self, hashes: &[u64], keys: &[InlineKey16], out: &mut [Option<usize>]) {
        let n = hashes.len().min(keys.len()).min(out.len());
        for i in 0..n {
            out[i] = self.find(hashes[i], keys[i]);
        }
    }

    /// Batch upsert of inline keys.
    ///
    /// Returns the number of newly inserted groups. All returned indices in `out[..n]` are valid
    /// after the call completes (if a rehash occurs mid-batch, earlier indices are refreshed).
    pub fn upsert_batch(
        &mut self,
        hashes: &[u64],
        keys: &[InlineKey16],
        out: &mut [Option<usize>],
    ) -> Result<usize, SiftError> {
        debug_assert!(!self.wide_key, "upsert_batch called on wide-key table");
        let n = hashes.len().min(keys.len()).min(out.len());
        let before = self.count;

        for i in 0..n {
            let gen_before = self.gen_id;
            let outcome = self.upsert(hashes[i], keys[i])?;
            out[i] = outcome.index();
            if self.gen_id != gen_before {
                // Rehash invalidated earlier slot indices; refresh out[..i].
                for j in 0..i {
                    if out[j].is_some() {
                        out[j] = self.find(hashes[j], keys[j]);
                    }
                }
            }
        }
        Ok(self.count - before)
    }

    /// Iterates over all occupied `(slot_index, &AggSlot64)` pairs using `ht_next_occupied`.
    #[inline]
    pub fn iter(&self) -> SaltedIter<'_> {
        SaltedIter { ht: self, pos: 0 }
    }

    /// Copies a slot (including wide key and extended state) from `src` into `self`.
    ///
    /// If the key already exists in `self`, invokes `on_merge(dst_slot, dst_ext, src_slot, src_ext)`.
    pub fn absorb_slot<F>(
        &mut self,
        src: &SaltedHt,
        src_idx: usize,
        mut on_merge: F,
    ) -> Result<usize, SiftError>
    where
        F: FnMut(&mut AggSlot64, &mut [u8], &AggSlot64, &[u8]),
    {
        let src_slot = *src.slot(src_idx);
        let outcome = if self.wide_key {
            let kb = src.wide_key_bytes(src_idx);
            self.upsert_wide(src_slot.hash64, kb, src_slot.wide_nulls())?
        } else {
            self.upsert(src_slot.hash64, src_slot.key)?
        };
        let dst_idx = outcome.index().ok_or_else(|| SiftError::Invariant {
            msg: "SaltedHt::absorb_slot hit locked table".to_owned(),
        })?;
        if outcome.is_inserted() {
            self.slots[dst_idx].flags = src_slot.flags;
            if self.inline_ext || self.ext_stride == 0 {
                self.slots[dst_idx].agg = src_slot.agg;
            } else {
                self.slots[dst_idx].agg = src_slot.agg;
                let src_ext = src.ext_bytes(src_idx);
                self.ext_bytes_mut(dst_idx).copy_from_slice(src_ext);
            }
        } else {
            let src_ext = src.ext_bytes(src_idx);
            if self.ext_stride == 0 {
                let mut empty_ext = [];
                on_merge(&mut self.slots[dst_idx], &mut empty_ext, &src_slot, src_ext);
            } else if self.inline_ext {
                let stride = self.ext_stride;
                let mut tmp = self.slots[dst_idx].agg;
                let mut dst_slot = self.slots[dst_idx];
                on_merge(&mut dst_slot, &mut tmp.raw[..stride], &src_slot, src_ext);
                dst_slot.agg = tmp;
                self.slots[dst_idx] = dst_slot;
            } else {
                let ext_idx = self.slots[dst_idx].ext_idx as usize;
                let start = ext_idx * self.ext_stride;
                let end = start + self.ext_stride;
                on_merge(
                    &mut self.slots[dst_idx],
                    &mut self.ext_slab[start..end],
                    &src_slot,
                    src_ext,
                );
            }
        }
        Ok(dst_idx)
    }
}

/// Iterator over occupied `(slot_idx, &AggSlot64)` entries of a `SaltedHt`.
#[derive(Debug)]
pub struct SaltedIter<'a> {
    ht: &'a SaltedHt,
    pos: usize,
}

impl<'a> Iterator for SaltedIter<'a> {
    type Item = (usize, &'a AggSlot64);

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        let cap = self.ht.capacity;
        if self.pos >= cap {
            return None;
        }
        let next = ht_next_occupied(&self.ht.ctrl[..cap], self.pos);
        if next >= cap {
            self.pos = cap;
            return None;
        }
        self.pos = next + 1;
        Some((next, &self.ht.slots[next]))
    }
}

enum ProbeResult {
    Found(usize),
    Empty {
        first_deleted: Option<usize>,
        empty_idx: usize,
    },
}
