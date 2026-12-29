//! Bounded query-scoped memo for `entity_month_day_presence` lookups.
//!
//! High-fanout `COUNT(DISTINCT)` mid-month queries probe the same candidate
//! entity IDs across hundreds of scope keys for an identical `(meta, window,
//! excl, meas_mask)` context. This fixed-capacity open-addressed table caches
//! up to [`EmDayPresenceMemo::MAX_ENTRIES`] entity results and resets in O(1)
//! via a generation counter whenever the scope identity or window changes.

/// Context key that uniquely identifies the immutable `entity_month` snapshot
/// and query window. Any change invalidates all cached entries in O(1).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct EmDayPresenceScope {
    pub meta_ptr: usize,
    pub meta_epoch: u64,
    pub max_part_gen: u64,
    pub em_ptr: usize,
    pub em_arg: usize,
    pub em_off: u64,
    pub em_len: u64,
    pub delta_overlay: usize,
    pub delta_base_gen: u64,
    pub w_dlo: i32,
    pub w_dhi: i32,
    pub ue: bool,
    pub meas_mask: [u64; 2],
}

/// Cached result of `entity_month_day_presence` for one `entity_id`.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct EmDayPresenceVal {
    pub any_row: bool,
    pub unknown: bool,
    pub present: [u64; 2],
    pub skip: [u64; 2],
}

#[derive(Copy, Clone, Debug, Default)]
struct Slot {
    epoch: u32,
    ent_id: i64,
    val: EmDayPresenceVal,
}

/// Bounded open-addressed memo table (8,192 max entries, 16,384 slots, <= 50% load).
#[derive(Debug)]
pub struct EmDayPresenceMemo {
    scope: Option<EmDayPresenceScope>,
    epoch: u32,
    len: usize,
    hits: u64,
    misses: u64,
    slots: Vec<Slot>,
}

impl EmDayPresenceMemo {
    /// Maximum distinct entity entries cached per query scope.
    pub const MAX_ENTRIES: usize = 8_192;
    const SLOTS: usize = 16_384;
    const MASK: usize = Self::SLOTS - 1;

    /// Creates an empty memo without allocating until the first insert.
    pub const fn new() -> Self {
        Self {
            scope: None,
            epoch: 1,
            len: 0,
            hits: 0,
            misses: 0,
            slots: Vec::new(),
        }
    }

    #[inline]
    fn slot_index(ent_id: i64) -> usize {
        // Fibonacci / SplitMix-style multiplicative hash for 14-bit table index.
        let h = (ent_id as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        ((h ^ (h >> 32)) as usize) & Self::MASK
    }

    /// Ensures the memo is bound to `scope`. Returns `true` if `scope` matched
    /// the current context, or `false` if the memo was reset for a new context.
    #[inline]
    pub fn ensure_scope(&mut self, scope: EmDayPresenceScope) -> bool {
        if self.scope == Some(scope) {
            return true;
        }
        self.clear();
        self.scope = Some(scope);
        false
    }

    /// Clears all entries in O(1) via generation bump (zeroing only on wrap).
    #[inline]
    pub fn clear(&mut self) {
        self.len = 0;
        self.epoch = self.epoch.wrapping_add(1);
        if self.epoch == 0 {
            self.epoch = 1;
            for s in &mut self.slots {
                s.epoch = 0;
            }
        }
    }

    /// Looks up `ent_id` in the current scope.
    #[inline]
    pub fn get(&mut self, ent_id: i64) -> Option<EmDayPresenceVal> {
        if self.len == 0 || self.slots.is_empty() {
            self.misses += 1;
            return None;
        }
        let epoch = self.epoch;
        let mut idx = Self::slot_index(ent_id);
        loop {
            let s = &self.slots[idx];
            if s.epoch != epoch {
                self.misses += 1;
                return None;
            }
            if s.ent_id == ent_id {
                self.hits += 1;
                return Some(s.val);
            }
            idx = (idx + 1) & Self::MASK;
        }
    }

    /// Inserts `(ent_id, val)` into the current scope if below [`Self::MAX_ENTRIES`].
    /// Returns `true` if stored or updated, `false` if dropped because the table is full.
    #[inline]
    pub fn insert(&mut self, ent_id: i64, val: EmDayPresenceVal) -> bool {
        if self.slots.is_empty() {
            self.slots.resize(Self::SLOTS, Slot::default());
        }
        let epoch = self.epoch;
        let mut idx = Self::slot_index(ent_id);
        loop {
            let s = &mut self.slots[idx];
            if s.epoch != epoch {
                if self.len >= Self::MAX_ENTRIES {
                    return false;
                }
                s.epoch = epoch;
                s.ent_id = ent_id;
                s.val = val;
                self.len += 1;
                return true;
            }
            if s.ent_id == ent_id {
                s.val = val;
                return true;
            }
            idx = (idx + 1) & Self::MASK;
        }
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.len
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    #[inline]
    pub fn hits(&self) -> u64 {
        self.hits
    }

    #[inline]
    pub fn misses(&self) -> u64 {
        self.misses
    }

    #[inline]
    pub fn reset_stats(&mut self) {
        self.hits = 0;
        self.misses = 0;
    }
}

impl Default for EmDayPresenceMemo {
    fn default() -> Self {
        Self::new()
    }
}
