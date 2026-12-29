//! Backend-local 32-slot 2-way set-associative cache for immutable scope
//! section headers and footers (`dayblocks`, `l2_year`, `entity_month`).
//!
//! Scope sections are immutable once published. Including `meta_epoch` and
//! `tag` alongside `(sec_p, sec_arg, sec_off, sec_len)` guarantees that even
//! reused buffer or reader addresses can never alias across epochs or section
//! interpretations.

const NUM_SETS: usize = 16;
const WAYS: usize = 2;

/// Total slot capacity of [`SecHdrCache`].
pub const SEC_HDR_CACHE_CAP: usize = NUM_SETS * WAYS;

/// Cache key uniquely identifying an immutable section header/footer view.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SecHdrKey {
    pub sec_p: usize,
    pub sec_arg: usize,
    pub sec_off: u64,
    pub sec_len: u64,
    pub meta_epoch: u64,
    pub tag: u64,
}

impl SecHdrKey {
    pub const ZERO: Self = Self {
        sec_p: 0,
        sec_arg: 0,
        sec_off: 0,
        sec_len: 0,
        meta_epoch: 0,
        tag: 0,
    };

    #[inline]
    pub const fn new(
        sec_p: usize,
        sec_arg: usize,
        sec_off: u64,
        sec_len: u64,
        meta_epoch: u64,
        tag: u64,
    ) -> Self {
        Self {
            sec_p,
            sec_arg,
            sec_off,
            sec_len,
            meta_epoch,
            tag,
        }
    }

    #[inline]
    const fn set_index(&self) -> usize {
        let mut h = (self.sec_p as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        h ^= (self.sec_arg as u64).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        h ^= self.sec_off.wrapping_mul(0x94D0_49BB_1331_11EB);
        h ^= self.sec_len.wrapping_mul(0xD6E8_FEB8_6659_FD93);
        h ^= self.meta_epoch.wrapping_mul(0xA076_1D64_78BD_642F);
        h ^= self.tag.wrapping_mul(0xE703_7ED1_A0B4_28DB);
        h ^= h >> 33;
        h = h.wrapping_mul(0xFF51_AFD7_ED55_8CCD);
        h ^= h >> 33;
        (h as usize) & (NUM_SETS - 1)
    }
}

#[derive(Copy, Clone, Debug)]
struct Slot<V: Copy> {
    key: SecHdrKey,
    val: Option<V>,
}

#[derive(Copy, Clone, Debug)]
struct CacheSet<V: Copy> {
    slots: [Slot<V>; WAYS],
    next_victim: u8,
}

/// Fixed-capacity 32-slot (16 sets x 2 ways) cache with zero heap allocation
/// and `const fn new()` for use in `pg_backend_local!`.
#[derive(Clone, Debug)]
pub struct SecHdrCache<V: Copy> {
    sets: [CacheSet<V>; NUM_SETS],
    hits: u64,
    misses: u64,
}

impl<V: Copy> Default for SecHdrCache<V> {
    fn default() -> Self {
        Self::new()
    }
}

impl<V: Copy> SecHdrCache<V> {
    pub const fn new() -> Self {
        let empty_slot = Slot {
            key: SecHdrKey::ZERO,
            val: None,
        };
        let empty_set = CacheSet {
            slots: [empty_slot; WAYS],
            next_victim: 0,
        };
        Self {
            sets: [empty_set; NUM_SETS],
            hits: 0,
            misses: 0,
        }
    }

    /// Looks up `key`, returning the cached value on hit.
    #[inline]
    pub fn get(&mut self, key: SecHdrKey) -> Option<V> {
        let set = &mut self.sets[key.set_index()];
        if let Some(v) = set.slots[0].val
            && set.slots[0].key == key
        {
            set.next_victim = 1;
            self.hits = self.hits.saturating_add(1);
            return Some(v);
        }
        if let Some(v) = set.slots[1].val
            && set.slots[1].key == key
        {
            set.next_victim = 0;
            self.hits = self.hits.saturating_add(1);
            return Some(v);
        }
        self.misses = self.misses.saturating_add(1);
        None
    }

    /// Inserts or updates `(key, val)`, evicting the LRU/clock way on conflict.
    #[inline]
    pub fn insert(&mut self, key: SecHdrKey, val: V) {
        let set = &mut self.sets[key.set_index()];
        if set.slots[0].val.is_none() || set.slots[0].key == key {
            set.slots[0] = Slot {
                key,
                val: Some(val),
            };
            set.next_victim = 1;
            return;
        }
        if set.slots[1].val.is_none() || set.slots[1].key == key {
            set.slots[1] = Slot {
                key,
                val: Some(val),
            };
            set.next_victim = 0;
            return;
        }
        let victim = (set.next_victim as usize) & 1;
        set.slots[victim] = Slot {
            key,
            val: Some(val),
        };
        set.next_victim = (victim ^ 1) as u8;
    }

    /// Returns the cached value on hit, or invokes `load` on miss and caches
    /// `Ok(Some(v))` results.
    #[inline]
    pub fn get_or_try_insert<E>(
        &mut self,
        key: SecHdrKey,
        load: impl FnOnce() -> Result<Option<V>, E>,
    ) -> Result<Option<V>, E> {
        if let Some(v) = self.get(key) {
            return Ok(Some(v));
        }
        match load()? {
            Some(v) => {
                self.insert(key, v);
                Ok(Some(v))
            }
            None => Ok(None),
        }
    }

    /// Clears all cached entries and resets counters.
    pub fn clear(&mut self) {
        *self = Self::new();
    }

    #[inline]
    pub const fn hits(&self) -> u64 {
        self.hits
    }

    #[inline]
    pub const fn misses(&self) -> u64 {
        self.misses
    }

    pub fn len(&self) -> usize {
        self.sets
            .iter()
            .flat_map(|s| s.slots.iter())
            .filter(|slot| slot.val.is_some())
            .count()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}
