//! Pure-Rust open-addressed distinct-`u64` engine and shared pair/stats ABI types
//! (`src/agg/distinct/u64.h`).

use core::mem::size_of;

pub const DU64_FIRST_CAP: usize = 64;
const DU64_WIDE_FROM: usize = 1 << 17;
const DU64_MIX_MUL: u64 = 0xD6E8_FEB8_6659_FD93;
const FIB64: u64 = 0x9E37_79B9_7F4A_7C15;

/// Distinct-u64 mixer matching `sift_du64_mix`.
#[inline]
pub const fn du64_mix(mut x: u64) -> u64 {
    x ^= x >> 32;
    x = x.wrapping_mul(DU64_MIX_MUL);
    x ^= x >> 32;
    x = x.wrapping_mul(DU64_MIX_MUL);
    x ^ (x >> 32)
}

/// Distinct `(gid, val)` pair hash matching `sift_du64_pair_hash`.
#[inline]
pub const fn du64_pair_hash(val: u64, gid: u32) -> u64 {
    du64_mix(val ^ ((gid as u64).wrapping_add(1).wrapping_mul(FIB64)))
}

/// C-ABI mirror of `SiftDuPair` (`src/agg/distinct/u64.h`, 16 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct SiftDuPair {
    pub val: u64,
    pub gid1: u32,
    pub h32: u32,
}

const _: () = assert!(size_of::<SiftDuPair>() == 16);

/// C-ABI mirror of `SiftDuStats` (`src/agg/distinct/u64.h`).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct SiftDuStats {
    pub fused: u64,
    pub converted: u64,
    pub finished: u64,
    pub accepted: u64,
    pub buckets: u64,
    pub largest: u64,
    pub retained: u64,
    pub allocated: u64,
    pub used: u64,
    pub peak: u64,
    pub visits: u64,
    pub probes: u64,
    pub comparisons: u64,
    pub sort_bound: u64,
    pub sorted: u64,
    pub emitted: u64,
}

/// Shared open-addressing rehash for any entry type `T` with empty predicate and hash function.
pub fn rehash_entries<T: Copy>(
    dst: &mut [T],
    src: &[T],
    is_empty: impl Fn(&T) -> bool,
    hash_of: impl Fn(&T) -> u64,
) {
    if dst.is_empty() {
        return;
    }
    let mask = dst.len() - 1;
    for &entry in src {
        if is_empty(&entry) {
            continue;
        }
        let mut j = (hash_of(&entry) as usize) & mask;
        while !is_empty(&dst[j]) {
            j = (j + 1) & mask;
        }
        dst[j] = entry;
    }
}

/// Shared open-addressing dedup into `tab`, returning count of newly inserted items.
pub fn dedup_into<T: Copy>(
    tab: &mut [T],
    items: &[T],
    skip: impl Fn(&T) -> bool,
    is_empty: impl Fn(&T) -> bool,
    eq: impl Fn(&T, &T) -> bool,
    hash_of: impl Fn(&T) -> usize,
    mut on_new: impl FnMut(&T),
) -> u32 {
    if tab.is_empty() {
        return 0;
    }
    let mask = tab.len() - 1;
    let mut fresh = 0u32;
    for entry in items {
        if skip(entry) {
            continue;
        }
        let mut j = hash_of(entry) & mask;
        loop {
            if is_empty(&tab[j]) {
                tab[j] = *entry;
                on_new(entry);
                fresh += 1;
                break;
            }
            if eq(&tab[j], entry) {
                break;
            }
            j = (j + 1) & mask;
        }
    }
    fresh
}

/// Pure-Rust ungrouped distinct-`u64` open-addressing set (`SiftDistinctU64`).
#[derive(Debug)]
pub struct DistinctU64Core {
    key: Vec<u64>,
    count: u64,
    budget: u64,
    has_zero: bool,
}

impl DistinctU64Core {
    pub fn new(budget: u64) -> Self {
        Self {
            key: vec![0u64; DU64_FIRST_CAP],
            count: 0,
            budget,
            has_zero: false,
        }
    }

    #[inline]
    fn next_cap(&self) -> usize {
        let cap = self.key.len();
        let mult = if cap >= DU64_WIDE_FROM
            && (cap as u64)
                .saturating_mul(5)
                .saturating_mul(size_of::<u64>() as u64)
                <= self.budget
        {
            4
        } else {
            2
        };
        cap.saturating_mul(mult)
    }

    fn grow(&mut self) -> bool {
        let ocap = self.key.len();
        let ncap = self.next_cap();
        let total = ((ocap + ncap) as u64).saturating_mul(size_of::<u64>() as u64);
        if total > self.budget {
            return false;
        }
        let mut next = vec![0u64; ncap];
        rehash_entries(&mut next, &self.key, |&v| v == 0, |&v| du64_mix(v));
        self.key = next;
        true
    }

    fn probe(&mut self, v: u64, h: u64) -> i32 {
        let mask = self.key.len() - 1;
        let mut i = (h as usize) & mask;
        loop {
            if self.key[i] == v {
                return 0;
            }
            if self.key[i] == 0 {
                if (self.count + 1) * 10 > (self.key.len() as u64) * 7 {
                    return -1;
                }
                self.key[i] = v;
                return 1;
            }
            i = (i + 1) & mask;
        }
    }

    pub fn add_batch(&mut self, vals: &[u64]) -> u32 {
        for (i, &v) in vals.iter().enumerate() {
            if v == 0 {
                if !self.has_zero {
                    self.count += 1;
                    self.has_zero = true;
                }
                continue;
            }
            let h = du64_mix(v);
            loop {
                let got = self.probe(v, h);
                if got >= 0 {
                    self.count += got as u64;
                    break;
                }
                if !self.grow() {
                    return i as u32;
                }
            }
        }
        vals.len() as u32
    }

    #[inline]
    pub fn count(&self) -> u64 {
        self.count
    }

    #[inline]
    pub fn bytes(&self) -> u64 {
        (self.key.len() * size_of::<u64>()) as u64
    }

    pub fn bytes_after(&self, more: u32) -> u64 {
        if (self.count + u64::from(more)) * 10 <= (self.key.len() as u64) * 7 {
            self.bytes()
        } else {
            ((self.key.len() + self.next_cap()) * size_of::<u64>()) as u64
        }
    }

    pub fn iter_next(&self, cursor: &mut u64) -> Option<u64> {
        if *cursor == 0 {
            *cursor = 1;
            if self.has_zero {
                return Some(0);
            }
        }
        let mut idx = (*cursor - 1) as usize;
        while idx < self.key.len() {
            let v = self.key[idx];
            idx += 1;
            if v != 0 {
                *cursor = (idx + 1) as u64;
                return Some(v);
            }
        }
        *cursor = (self.key.len() + 1) as u64;
        None
    }
}
