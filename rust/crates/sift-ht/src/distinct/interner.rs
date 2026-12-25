//! Generic key interner (`GenericInterner`) mapping arbitrary keys to dense 1-based `u32` codes.
//!
//! Mirrors `src/agg/ht/generic.h` and `src/agg/ht/generic.c`:
//! - Codes are `1, 2, ...` (`0` = empty / absent).
//! - Default `BytesKeyOps` interns arbitrary `&[u8]` / `&str` keys using `hash_bytes` and exact byte
//!   equality, storing payload bytes in a compact arena.
//! - Pluggable `KeyOps` trait supports custom equality/hashing (e.g., canonical float8 `-0.0 == 0.0`
//!   and `NaN == NaN`, case-insensitive/ICU collations, or PG `Datum` callbacks).

use core::mem::size_of;

use sift_host::SiftError;

use crate::hash::{canon_f64_bits, hash_bytes, hash1};

const GEN_FIRST_TABLE: usize = 64;

/// Hashing and equality operations for a `GenericInterner`.
pub trait KeyOps: core::fmt::Debug {
    type Key<'a>: ?Sized;
    type Owned: core::fmt::Debug;

    fn hash_key(&self, key: &Self::Key<'_>) -> u32;
    fn eq_owned(&self, owned: &Self::Owned, key: &Self::Key<'_>) -> bool;
    fn to_owned(&self, key: &Self::Key<'_>) -> Self::Owned;
    fn owned_bytes(&self, owned: &Self::Owned) -> usize;
}

/// Default `KeyOps` for arbitrary byte slices (`&[u8]`) using deterministic `hash_bytes`.
#[derive(Copy, Clone, Debug, Default)]
pub struct BytesKeyOps;

impl KeyOps for BytesKeyOps {
    type Key<'a> = [u8];
    type Owned = Box<[u8]>;

    #[inline]
    fn hash_key(&self, key: &[u8]) -> u32 {
        let h = hash_bytes(key);
        (h ^ (h >> 32)) as u32
    }

    #[inline]
    fn eq_owned(&self, owned: &Box<[u8]>, key: &[u8]) -> bool {
        owned.as_ref() == key
    }

    #[inline]
    fn to_owned(&self, key: &[u8]) -> Box<[u8]> {
        Box::from(key)
    }

    #[inline]
    fn owned_bytes(&self, owned: &Box<[u8]>) -> usize {
        owned.len()
    }
}

/// Canonical `f64` `KeyOps` where `-0.0 == +0.0` and all `NaN`s intern to the same code.
#[derive(Copy, Clone, Debug, Default)]
pub struct CanonF64KeyOps;

impl KeyOps for CanonF64KeyOps {
    type Key<'a> = f64;
    type Owned = u64;

    #[inline]
    fn hash_key(&self, key: &f64) -> u32 {
        let h = hash1(canon_f64_bits(*key));
        (h ^ (h >> 32)) as u32
    }

    #[inline]
    fn eq_owned(&self, owned: &u64, key: &f64) -> bool {
        *owned == canon_f64_bits(*key)
    }

    #[inline]
    fn to_owned(&self, key: &f64) -> u64 {
        canon_f64_bits(*key)
    }

    #[inline]
    fn owned_bytes(&self, _owned: &u64) -> usize {
        size_of::<u64>()
    }
}

#[inline]
fn slot_of(mut hash: u32, slots: usize) -> usize {
    hash ^= hash >> 16;
    hash = hash.wrapping_mul(0x85EB_CA6B);
    hash ^= hash >> 13;
    (hash as usize) & (slots - 1)
}

/// Maps arbitrary byte/string/custom keys to dense 1-based `u32` codes (`1..=len()`).
#[derive(Debug)]
pub struct GenericInterner<O: KeyOps = BytesKeyOps> {
    ops: O,
    vals: Vec<O::Owned>,
    hashes: Vec<u32>,
    tab: Vec<u32>, // 1-based code; 0 = empty
    value_bytes: usize,
    max_bytes: Option<usize>,
}

impl GenericInterner<BytesKeyOps> {
    /// Creates an empty byte/string interner.
    pub fn new() -> Self {
        Self::with_ops(BytesKeyOps)
    }

    /// Interns a UTF-8 string slice and returns its 1-based code.
    #[inline]
    pub fn intern_str(&mut self, s: &str) -> Result<u32, SiftError> {
        self.intern(s.as_bytes())
    }

    /// Looks up an existing UTF-8 string slice without allocating.
    #[inline]
    pub fn find_str(&self, s: &str) -> Option<u32> {
        self.find(s.as_bytes())
    }

    /// Returns the byte slice for a 1-based `code`.
    #[inline]
    pub fn get_bytes(&self, code: u32) -> Option<&[u8]> {
        self.get(code).map(Box::as_ref)
    }
}

impl Default for GenericInterner<BytesKeyOps> {
    fn default() -> Self {
        Self::new()
    }
}

impl<O: KeyOps> GenericInterner<O> {
    /// Creates an empty interner with custom `KeyOps`.
    pub fn with_ops(ops: O) -> Self {
        Self {
            ops,
            vals: Vec::new(),
            hashes: Vec::new(),
            tab: vec![0; GEN_FIRST_TABLE],
            value_bytes: 0,
            max_bytes: None,
        }
    }

    /// Sets an optional strict memory cap on the interner.
    pub fn with_max_bytes(mut self, max_bytes: usize) -> Self {
        self.max_bytes = Some(max_bytes);
        self
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.vals.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.vals.is_empty()
    }

    /// Total heap bytes used by stored values, hash array, and slot table.
    #[inline]
    pub fn memory_bytes(&self) -> usize {
        self.value_bytes
            .saturating_add(self.vals.capacity().saturating_mul(size_of::<O::Owned>()))
            .saturating_add(self.hashes.capacity().saturating_mul(size_of::<u32>()))
            .saturating_add(self.tab.capacity().saturating_mul(size_of::<u32>()))
    }

    /// Pre-sizes an empty interner to hold `n` keys at <= 50% load (capped at 65,536 slots).
    pub fn presize(&mut self, n: usize) {
        if !self.vals.is_empty() {
            return;
        }
        let clamped = n.min(65_536);
        let mut slots = self.tab.len();
        while slots < 65_536 && clamped.saturating_mul(2) > slots {
            slots <<= 1;
        }
        if slots > self.tab.len() {
            self.tab = vec![0; slots];
        }
        if clamped > GEN_FIRST_TABLE {
            self.vals.reserve(clamped);
            self.hashes.reserve(clamped);
        }
    }

    fn grow_table(&mut self) -> Result<(), SiftError> {
        let old_slots = self.tab.len();
        if old_slots >= (1usize << 31) {
            return Err(SiftError::limit(
                "an aggregate key column has more distinct values than one interner holds",
                "Group by fewer keys, or spill to disk.",
            ));
        }
        let new_slots = old_slots << 1;
        let mut next = vec![0u32; new_slots];
        for (i, &h) in self.hashes.iter().enumerate() {
            let code = (i + 1) as u32;
            let mut at = slot_of(h, new_slots);
            while next[at] != 0 {
                at = (at + 1) & (new_slots - 1);
            }
            next[at] = code;
        }
        self.tab = next;
        Ok(())
    }

    fn find_slot(&self, key: &O::Key<'_>, hash: u32) -> (Option<u32>, usize) {
        let slots = self.tab.len();
        let mut at = slot_of(hash, slots);
        loop {
            let c = self.tab[at];
            if c == 0 {
                return (None, at);
            }
            let idx = (c - 1) as usize;
            if self.hashes[idx] == hash && self.ops.eq_owned(&self.vals[idx], key) {
                return (Some(c), at);
            }
            at = (at + 1) & (slots - 1);
        }
    }

    /// Looks up the existing 1-based code of `key`, or `None` if not present.
    #[inline]
    pub fn find(&self, key: &O::Key<'_>) -> Option<u32> {
        let hash = self.ops.hash_key(key);
        self.find_slot(key, hash).0
    }

    /// Returns the hash computed by `KeyOps` for `key`.
    #[inline]
    pub fn value_hash(&self, key: &O::Key<'_>) -> u32 {
        self.ops.hash_key(key)
    }

    /// Interns `key`, returning its existing 1-based code or assigning a new dense code.
    pub fn intern(&mut self, key: &O::Key<'_>) -> Result<u32, SiftError> {
        let hash = self.ops.hash_key(key);
        let (found, at) = self.find_slot(key, hash);
        if let Some(code) = found {
            return Ok(code);
        }
        let owned = self.ops.to_owned(key);
        let add_bytes = self.ops.owned_bytes(&owned);
        if let Some(limit) = self.max_bytes {
            let projected = self.memory_bytes().saturating_add(add_bytes);
            if projected > limit {
                return Err(SiftError::WorkMem {
                    msg: format!(
                        "GenericInterner memory ({projected} B) exceeds work_mem ({limit} B)"
                    ),
                });
            }
        }
        let code = u32::try_from(self.vals.len().saturating_add(1)).map_err(|_| {
            SiftError::limit(
                "interner code space exhausted",
                "Group by fewer keys, or spill to disk.",
            )
        })?;
        self.vals.push(owned);
        self.hashes.push(hash);
        self.value_bytes = self.value_bytes.saturating_add(add_bytes);
        self.tab[at] = code;
        if self.vals.len().saturating_mul(2) > self.tab.len() {
            self.grow_table()?;
        }
        Ok(code)
    }

    /// Returns the interned value for a 1-based `code`.
    #[inline]
    pub fn get(&self, code: u32) -> Option<&O::Owned> {
        if code == 0 {
            return None;
        }
        self.vals.get((code - 1) as usize)
    }

    /// Returns the stored 32-bit hash for a 1-based `code`.
    #[inline]
    pub fn code_hash(&self, code: u32) -> Option<u32> {
        if code == 0 {
            return None;
        }
        self.hashes.get((code - 1) as usize).copied()
    }

    /// Empties the interner and resets its hash table to initial size.
    pub fn reset(&mut self) {
        self.vals.clear();
        self.hashes.clear();
        self.value_bytes = 0;
        self.tab = vec![0; GEN_FIRST_TABLE];
    }
}
