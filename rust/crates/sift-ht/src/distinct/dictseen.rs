//! Per-part dictionary code deduplication bitset (`DictSeen`).
//!
//! Mirrors `src/agg/dictseen.h` and `src/agg/dictseen.c`:
//! - Marks seen dictionary codes in a compact per-part bitset without expanding strings per row.
//! - When switching parts (new `gen`), folds set code bits into a cross-part string hash table
//!   backed by a byte arena.
//! - When resident memory exceeds `cap_bytes`, spills strings to caller `emit` callback and resets.

use core::mem::size_of;
use sift_abi::bits::words_for;

use sift_sketches::last_word_mask;

use crate::hash::hash_bytes;

/// Maximum dictionary codes accepted by `DictSeen` (`1 << 20`).
pub const DICTSEEN_MAX_CODES: usize = 1 << 20;
/// Maximum dictionary payload bytes accepted by `DictSeen` (`32 MiB`).
pub const DICTSEEN_MAX_BYTES: usize = 32 << 20;

const DICTSEEN_MIN_CAP: usize = 16 * 1024;

/// Borrowed dictionary of a part: code `c` maps to `&bytes[offsets[c]..offsets[c + 1]]`.
#[derive(Copy, Clone, Debug)]
pub struct DictSrc<'a> {
    /// Monotonic generation identifying the part (`0` forces fold on every call).
    pub gen_id: u64,
    /// Offset array of length `n + 1`.
    pub offsets: &'a [u32],
    /// Concatenated UTF-8/byte string payload.
    pub bytes: &'a [u8],
}

impl<'a> DictSrc<'a> {
    #[inline]
    pub fn len(&self) -> usize {
        self.offsets.len().saturating_sub(1)
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    #[inline]
    pub fn total_bytes(&self) -> usize {
        self.offsets
            .last()
            .copied()
            .map_or(0, |end| end as usize)
            .min(self.bytes.len())
    }

    #[inline]
    pub fn fits(&self) -> bool {
        self.len() <= DICTSEEN_MAX_CODES && self.total_bytes() <= DICTSEEN_MAX_BYTES
    }

    #[inline]
    pub fn get(&self, code: usize) -> &'a [u8] {
        let start = self.offsets[code] as usize;
        let end = self.offsets[code + 1] as usize;
        &self.bytes[start..end]
    }
}

#[derive(Copy, Clone, Debug, Default)]
struct DictSlot {
    hash: u64, // never 0 when occupied (bit 0 forced to 1)
    off: u32,
    len: u32,
}

/// Per-dictionary bitset + cross-part deduplicating string set with spillover.
#[derive(Clone, Debug)]
pub struct DictSeen {
    cap: usize,
    have_part: bool,
    emitted: bool,
    part_gen: u64,
    part_n: usize,
    part_offsets: Vec<u32>,
    part_bytes: Vec<u8>,
    bits: Vec<u64>,
    ht: Vec<DictSlot>,
    ht_used: usize,
    arena: Vec<u8>,
}

impl DictSeen {
    /// Creates a `DictSeen` with spillover cap `cap_bytes`.
    pub fn new(cap_bytes: usize) -> Self {
        Self {
            cap: cap_bytes.max(DICTSEEN_MIN_CAP),
            have_part: false,
            emitted: false,
            part_gen: 0,
            part_n: 0,
            part_offsets: Vec::new(),
            part_bytes: Vec::new(),
            bits: Vec::new(),
            ht: Vec::new(),
            ht_used: 0,
            arena: Vec::new(),
        }
    }

    /// Creates a `DictSeen` with an exact cap (no minimum clamping, useful for tight budget tests).
    pub fn with_exact_cap(cap_bytes: usize) -> Self {
        Self {
            cap: cap_bytes.max(1),
            ..Self::new(cap_bytes)
        }
    }

    #[inline]
    pub const fn count(&self) -> u64 {
        self.ht_used as u64
    }

    #[inline]
    pub const fn has_emitted(&self) -> bool {
        self.emitted
    }

    /// Total resident heap bytes held by `DictSeen`.
    pub fn memory_bytes(&self) -> usize {
        self.part_offsets
            .capacity()
            .saturating_mul(size_of::<u32>())
            .saturating_add(self.part_bytes.capacity())
            .saturating_add(self.bits.capacity().saturating_mul(size_of::<u64>()))
            .saturating_add(self.ht.capacity().saturating_mul(size_of::<DictSlot>()))
            .saturating_add(self.arena.capacity())
    }

    #[inline]
    fn str_hash(bytes: &[u8]) -> u64 {
        hash_bytes(bytes) | 1
    }

    #[inline]
    fn slot_of(hash: u64, cap: usize) -> usize {
        ((hash >> 32) as usize) & (cap - 1)
    }

    fn ht_grow(&mut self) {
        let new_cap = if self.ht.is_empty() {
            256
        } else {
            self.ht.len().saturating_mul(2)
        };
        let mut next = vec![DictSlot::default(); new_cap];
        for &slot in &self.ht {
            if slot.hash == 0 {
                continue;
            }
            let mut at = Self::slot_of(slot.hash, new_cap);
            while next[at].hash != 0 {
                at = (at + 1) & (new_cap - 1);
            }
            next[at] = slot;
        }
        self.ht = next;
    }

    fn seen_add(&mut self, bytes: &[u8]) {
        let h = Self::str_hash(bytes);
        if self.ht.is_empty() || (self.ht_used + 1) * 10 > self.ht.len() * 7 {
            self.ht_grow();
        }
        let cap = self.ht.len();
        let mut at = Self::slot_of(h, cap);
        while self.ht[at].hash != 0 {
            let s = self.ht[at];
            if s.hash == h && s.len as usize == bytes.len() {
                let start = s.off as usize;
                if &self.arena[start..start + bytes.len()] == bytes {
                    return;
                }
            }
            at = (at + 1) & (cap - 1);
        }
        let off = self.arena.len() as u32;
        let len = bytes.len() as u32;
        self.arena.extend_from_slice(bytes);
        self.ht[at] = DictSlot { hash: h, off, len };
        self.ht_used += 1;
    }

    fn seen_emit<F: FnMut(&[u8])>(&mut self, emit: &mut F) {
        self.emitted = true;
        for s in &self.ht {
            if s.hash != 0 {
                let start = s.off as usize;
                let end = start + s.len as usize;
                emit(&self.arena[start..end]);
            }
        }
        self.ht = Vec::new();
        self.arena = Vec::new();
        self.ht_used = 0;
    }

    fn maybe_emit<F: FnMut(&[u8])>(&mut self, emit: &mut F) {
        let used = self
            .arena
            .len()
            .saturating_add(self.ht.len().saturating_mul(size_of::<DictSlot>()));
        if used > self.cap {
            self.seen_emit(emit);
        }
    }

    fn fold_part<F: FnMut(&[u8])>(&mut self, emit: &mut F) {
        if !self.have_part {
            return;
        }
        self.have_part = false;
        let n_words = words_for(self.part_n);
        let mut ranges: Vec<(usize, usize)> = Vec::new();
        for w in 0..n_words {
            let mut m = self.bits[w];
            while m != 0 {
                let c = w * 64 + m.trailing_zeros() as usize;
                if c < self.part_n {
                    let start = self.part_offsets[c] as usize;
                    let end = self.part_offsets[c + 1] as usize;
                    ranges.push((start, end));
                }
                m &= m - 1;
            }
        }
        let bytes = core::mem::take(&mut self.part_bytes);
        for (start, end) in ranges {
            self.seen_add(&bytes[start..end]);
        }
        self.part_bytes = bytes;
        self.maybe_emit(emit);
    }

    fn start_part(&mut self, src: &DictSrc<'_>) {
        let n = src.len();
        let total = src.total_bytes();
        self.part_offsets.clear();
        self.part_offsets.extend_from_slice(&src.offsets[..=n]);
        self.part_bytes.clear();
        self.part_bytes.extend_from_slice(&src.bytes[..total]);
        let words = words_for(n);
        self.bits.resize(words, 0);
        self.bits[..words].fill(0);
        self.have_part = true;
        self.part_gen = src.gen_id;
        self.part_n = n;
    }

    /// Records dictionary codes for active, valid rows in a batch (`n_raw` rows).
    ///
    /// Returns `false` (leaving state untouched) if `src` exceeds `DICTSEEN_MAX_*` limits.
    pub fn add_batch<F: FnMut(&[u8])>(
        &mut self,
        src: &DictSrc<'_>,
        codes: &[u32],
        take: &[u64],
        valid: Option<&[u64]>,
        n_raw: usize,
        mut emit: F,
    ) -> bool {
        if !src.fits() {
            return false;
        }
        if !self.have_part || src.gen_id == 0 || self.part_gen != src.gen_id {
            self.fold_part(&mut emit);
            self.start_part(src);
        }
        let n_words = words_for(n_raw);
        for w in 0..n_words {
            let tail_mask = if w + 1 == n_words {
                last_word_mask(n_raw)
            } else {
                u64::MAX
            };
            let mut m = match valid {
                Some(v) => (take[w] & v[w]) & tail_mask,
                None => take[w] & tail_mask,
            };
            while m != 0 {
                let row = w * 64 + m.trailing_zeros() as usize;
                let c = codes[row] as usize;
                debug_assert!(c < self.part_n);
                if c < self.part_n {
                    self.bits[c >> 6] |= 1u64 << (c & 63);
                }
                m &= m - 1;
            }
        }
        true
    }

    /// Marks every string in `src` as seen (fast path for unfiltered, undeleted parts).
    pub fn add_whole_part<F: FnMut(&[u8])>(&mut self, src: &DictSrc<'_>, mut emit: F) {
        self.fold_part(&mut emit);
        for c in 0..src.len() {
            self.seen_add(src.get(c));
        }
        self.maybe_emit(&mut emit);
    }

    /// Folds the active part and returns `Some(exact_count)` if no strings ever spilled to `emit`.
    pub fn exact<F: FnMut(&[u8])>(&mut self, mut emit: F) -> Option<u64> {
        self.fold_part(&mut emit);
        if self.emitted {
            None
        } else {
            Some(self.ht_used as u64)
        }
    }

    /// Folds the active part and emits every resident string once, emptying the set.
    pub fn drain<F: FnMut(&[u8])>(&mut self, mut emit: F) {
        self.fold_part(&mut emit);
        self.seen_emit(&mut emit);
    }
}
