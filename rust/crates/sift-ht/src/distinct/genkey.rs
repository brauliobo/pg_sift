//! Safe open-addressed datum interner table (`GenKeyTable`) backing `r3_apv_ffi::ht_generic`
//! (`src/agg/ht/generic.h`).

use core::mem::size_of;

const GEN_FIRST_TABLE: u32 = 64;

/// Pure Rust open-addressed datum interner storing dense 1-based codes, opaque datum words,
/// and 32-bit PG hash codes.
#[derive(Debug)]
pub struct GenKeyTable {
    vals: Vec<usize>,
    hashes: Vec<u32>,
    tab: Vec<u32>,
    count: u32,
    cap: u32,
    slots: u32,
    value_bytes: u64,
}

impl Default for GenKeyTable {
    fn default() -> Self {
        Self::new()
    }
}

impl GenKeyTable {
    /// Creates an empty interner with initial table size `GEN_FIRST_TABLE`.
    pub fn new() -> Self {
        Self {
            vals: Vec::new(),
            hashes: Vec::new(),
            tab: vec![0u32; GEN_FIRST_TABLE as usize],
            count: 0,
            cap: 0,
            slots: GEN_FIRST_TABLE,
            value_bytes: 0,
        }
    }

    #[inline]
    pub const fn slot_of(mut hash: u32, slots: u32) -> usize {
        hash ^= hash >> 16;
        hash = hash.wrapping_mul(0x85eb_ca6b);
        hash ^= hash >> 13;
        (hash & (slots - 1)) as usize
    }

    /// Pre-sizes the hash table and backing arrays when empty.
    pub fn presize(&mut self, n: u32) {
        if self.count > 0 {
            return;
        }
        let n = n.min(65_536);
        let mut slots = self.slots;
        while slots < 65_536 && u64::from(n) * 2 > u64::from(slots) {
            slots <<= 1;
        }
        if slots > self.slots {
            self.slots = slots;
            self.tab = vec![0u32; slots as usize];
        }
        if self.cap == 0 && n > GEN_FIRST_TABLE {
            self.cap = n;
            self.vals.reserve_exact(n as usize);
            self.hashes.reserve_exact(n as usize);
        }
    }

    /// Returns the starting slot index for probing `hash`.
    #[inline]
    pub fn probe_start(&self, hash: u32) -> u32 {
        Self::slot_of(hash, self.slots) as u32
    }

    /// Advances linear probing from `*at_io` until an empty slot (returns `None`, leaving
    /// `*at_io` at the empty slot) or a hash-matching candidate `(code, datum)` (advancing
    /// `*at_io` for continuation on inequality).
    pub fn probe_next(&self, hash: u32, at_io: &mut u32) -> Option<(u32, usize)> {
        let mask = (self.slots - 1) as usize;
        let mut at = (*at_io as usize) & mask;
        loop {
            let c = self.tab[at];
            if c == 0 {
                *at_io = at as u32;
                return None;
            }
            let next_at = ((at + 1) & mask) as u32;
            if self.hashes[(c - 1) as usize] == hash {
                *at_io = next_at;
                return Some((c, self.vals[(c - 1) as usize]));
            }
            at = next_at as usize;
        }
    }

    fn grow_table(&mut self) -> bool {
        if self.slots > u32::MAX / 2 {
            return false;
        }
        let slots = self.slots * 2;
        let mask = (slots - 1) as usize;
        let mut tab = vec![0u32; slots as usize];
        for c in 1..=self.count {
            let mut at = Self::slot_of(self.hashes[(c - 1) as usize], slots);
            while tab[at] != 0 {
                at = (at + 1) & mask;
            }
            tab[at] = c;
        }
        self.tab = tab;
        self.slots = slots;
        true
    }

    fn grow_values(&mut self) -> bool {
        if self.cap > u32::MAX / 2 {
            return false;
        }
        let cap = (self.cap * 2).max(GEN_FIRST_TABLE);
        let extra = (cap as usize).saturating_sub(self.vals.len());
        self.vals.reserve(extra);
        self.hashes.reserve(extra);
        self.cap = cap;
        true
    }

    /// Inserts a newly interned datum at empty slot `at`; returns `None` if capacity overflows `u32::MAX`.
    pub fn insert(&mut self, at: u32, hash: u32, datum: usize, val_bytes: u64) -> Option<u32> {
        if self.count == self.cap && !self.grow_values() {
            return None;
        }
        self.vals.push(datum);
        self.hashes.push(hash);
        self.value_bytes = self.value_bytes.wrapping_add(val_bytes);
        self.count += 1;
        let code = self.count;
        self.tab[at as usize] = code;
        if u64::from(self.count) * 2 > u64::from(self.slots) && !self.grow_table() {
            return None;
        }
        Some(code)
    }

    /// Resets the table back to its initial empty state.
    pub fn reset(&mut self) {
        self.vals = Vec::new();
        self.hashes = Vec::new();
        self.tab = vec![0u32; GEN_FIRST_TABLE as usize];
        self.count = 0;
        self.cap = 0;
        self.slots = GEN_FIRST_TABLE;
        self.value_bytes = 0;
    }

    /// Returns the datum for 1-based `code`.
    #[inline]
    pub fn datum(&self, code: u32) -> usize {
        self.vals[(code - 1) as usize]
    }

    /// Returns the hash for 1-based `code`.
    #[inline]
    pub fn code_hash(&self, code: u32) -> u32 {
        self.hashes[(code - 1) as usize]
    }

    /// Returns the number of interned entries.
    #[inline]
    pub const fn count(&self) -> u32 {
        self.count
    }

    /// Returns total tracked bytes (table + arrays + host value bytes).
    #[inline]
    pub fn bytes(&self) -> u64 {
        self.value_bytes
            + u64::from(self.cap) * (size_of::<usize>() as u64 + size_of::<u32>() as u64)
            + u64::from(self.slots) * (size_of::<u32>() as u64)
    }
}
