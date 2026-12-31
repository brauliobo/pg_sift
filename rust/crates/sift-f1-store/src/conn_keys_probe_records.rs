//! Pure-Rust data records and constants extracted from `sift-pg-f1` (`#![forbid(unsafe_code)]`).

pub const KEYS_DENSE_SLOTS: u64 = 64;

pub const PROBE_SEEN_MAX: usize = 1usize << 18;

/// The keys of a parent, and which of them more than one row has: bits for a dense range, else a sorted list.
#[derive(Debug)]
enum KeySetData {
    Dense { lo: i64, slots: u64, bits: Vec<u64>, twice: Vec<u64> },
    Sorted { keys: Vec<i64>, again: Vec<bool> },
}
#[derive(Debug)]
pub struct KeySet(KeySetData);

/// The number of keys and their range, found by a first pass over the rows.
#[derive(Clone, Copy, Debug, Default)]
pub struct KeyStats {
    rows: u64,
    lo: i64,
    hi: i64,
}
impl KeyStats {
    pub fn add(&mut self, key: i64) {
        (self.lo, self.hi) = if self.rows == 0 { (key, key) } else { (self.lo.min(key), self.hi.max(key)) };
        self.rows += 1;
    }
    const fn range(&self) -> u64 {
        (self.hi as u64).wrapping_sub(self.lo as u64)
    }
    const fn is_dense(&self) -> bool {
        self.rows > 0 && self.range() < KEYS_DENSE_SLOTS.saturating_mul(self.rows)
    }
    /// The memory that the set needs.
    #[must_use]
    pub const fn bytes(&self) -> u64 {
        if self.is_dense() { (self.range() + 1).div_ceil(64) * 8 } else { self.rows.saturating_mul(9) }
    }
}

/// Collects the keys in a second pass, over the rows that the first one saw.
#[derive(Debug)]
pub struct KeySetBuilder(KeySetData);
impl KeySetBuilder {
    #[must_use]
    pub fn new(stats: &KeyStats) -> Self {
        Self(if stats.is_dense() {
            let slots = stats.range() + 1;
            let bits = vec![0; slots.div_ceil(64) as usize];
            KeySetData::Dense { lo: stats.lo, slots, bits, twice: Vec::new() }
        } else {
            KeySetData::Sorted { keys: Vec::with_capacity(stats.rows as usize), again: Vec::new() }
        })
    }
    pub fn add(&mut self, key: i64) {
        match &mut self.0 {
            KeySetData::Sorted { keys, .. } => keys.push(key),
            KeySetData::Dense { lo, bits, twice, .. } => {
                let slot = (key as u64).wrapping_sub(*lo as u64);
                let (word, mask) = ((slot / 64) as usize, 1 << (slot % 64));
                if bits[word] & mask != 0 {
                    twice.resize(bits.len(), 0);
                    twice[word] |= mask;
                }
                bits[word] |= mask;
            }
        }
    }
    #[must_use]
    pub fn finish(self) -> KeySet {
        KeySet(match self.0 {
            KeySetData::Sorted { mut keys, .. } => {
                keys.sort_unstable();
                let (keys, again) = keys.chunk_by(|a, b| a == b).map(|run| (run[0], run.len() > 1)).unzip();
                KeySetData::Sorted { keys, again }
            }
            dense @ KeySetData::Dense { .. } => dense,
        })
    }
}
impl KeySet {
    /// Whether exactly one row has `key`.
    #[must_use]
    pub fn has_one(&self, key: i64) -> bool {
        match &self.0 {
            KeySetData::Sorted { keys, again } => keys.binary_search(&key).is_ok_and(|at| !again[at]),
            KeySetData::Dense { lo, slots, bits, twice } => {
                let slot = (key as u64).wrapping_sub(*lo as u64);
                if key < *lo || slot >= *slots {
                    return false;
                }
                let (word, mask) = ((slot / 64) as usize, 1 << (slot % 64));
                bits[word] & mask != 0 && twice.get(word).is_none_or(|twice| twice & mask == 0)
            }
        }
    }
}
