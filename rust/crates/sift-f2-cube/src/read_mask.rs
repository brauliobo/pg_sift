//! Safe granule read-mask bitset algebra and string-dictionary hash-probing /
//! offset validation helpers for Format 2.5 scope cubes.

use crate::shape::scope_month_of;

/// Time span predicate mirroring `SiftScopeSpan`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct ScopeTimeSpan {
    pub all: bool,
    pub hi_open: bool,
    pub lo: i64,
    pub hi: i64,
}

impl ScopeTimeSpan {
    pub const ALL: Self = Self {
        all: true,
        hi_open: false,
        lo: 0,
        hi: 0,
    };

    #[inline]
    pub const fn is_empty(&self) -> bool {
        !self.all && !self.hi_open && self.lo >= self.hi
    }

    #[inline]
    pub const fn union(self, other: Self) -> Self {
        if self.all || other.all {
            return Self::ALL;
        }
        if self.is_empty() {
            return other;
        }
        if other.is_empty() {
            return self;
        }
        Self {
            all: false,
            hi_open: self.hi_open || other.hi_open,
            lo: if self.lo < other.lo {
                self.lo
            } else {
                other.lo
            },
            hi: if self.hi > other.hi {
                self.hi
            } else {
                other.hi
            },
        }
    }

    #[inline]
    pub const fn meets(&self, lo: i64, hi: i64) -> bool {
        if self.all {
            return true;
        }
        if hi < self.lo {
            return false;
        }
        self.hi_open || lo < self.hi
    }

    /// Computes inclusive `(lo_month, hi_month)` bounds over descending month buckets.
    #[inline]
    pub fn month_bounds(&self, newest_month: i32, oldest_month: i32) -> (i32, i32) {
        let lo = if self.lo == i64::MIN {
            oldest_month
        } else {
            scope_month_of(self.lo)
        };
        let hi = if self.hi_open {
            newest_month
        } else {
            scope_month_of(self.hi - 1)
        };
        (lo, hi)
    }
}

/// Number of `u64` words required to hold `total_granules` bits (at least 1).
#[inline]
pub const fn rmask_words(total_granules: u64) -> usize {
    let w = total_granules.div_ceil(64) as usize;
    if w == 0 { 1 } else { w }
}

/// Sets bit `g` in `words`.
#[inline]
pub fn rmask_set_bit(words: &mut [u64], g: u32) {
    words[(g >> 6) as usize] |= 1u64 << (g & 63);
}

/// Counts total set bits across `words[..n.div_ceil(64)]`.
#[inline]
pub fn rmask_count_ones(words: &[u64], n: u32) -> u64 {
    let nw = (n as usize).div_ceil(64).min(words.len());
    let mut sum = 0u64;
    for &w in &words[..nw] {
        sum += u64::from(w.count_ones());
    }
    sum
}

/// Returns whether any granule in `[first, first + n)` is marked in `words`
/// (returns `true` conservatively if the span extends past `total_granules`).
pub fn rmask_want_span(words: &[u64], total_granules: u32, first: u32, n: u32) -> bool {
    let end = u64::from(first) + u64::from(n);
    if end > u64::from(total_granules) {
        return true;
    }
    let mut word = (first >> 6) as usize;
    let mut offset = first & 63;
    while (word as u64) * 64 + u64::from(offset) < end {
        let bits =
            (end - (word as u64) * 64 - u64::from(offset)).min(u64::from(64 - offset)) as u32;
        let w = words[word];
        if ((w >> offset) << (64 - bits)) != 0 {
            return true;
        }
        word += 1;
        offset = 0;
    }
    false
}

/// Returns whether sorted `members` contains at least one element in `[lo, hi]`.
#[inline]
pub fn sorted_members_hit(members: &[i64], lo: i64, hi: i64) -> bool {
    let idx = members.partition_point(|&x| x < lo);
    idx < members.len() && members[idx] <= hi
}

/// Outcome of probing an open-addressed string dictionary hash table.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum DictProbeResult {
    Found(u32),
    EmptySlot(usize),
}

/// Linearly probes `slots` starting at `hash & (slots.len() - 1)` using `eq_entry(code)`.
pub fn sdict_probe_slots(
    slots: &[u32],
    hash: u32,
    mut eq_entry: impl FnMut(u32) -> bool,
) -> DictProbeResult {
    let mask = (slots.len() - 1) as u32;
    let mut h = hash & mask;
    loop {
        let entry = slots[h as usize];
        if entry == 0 {
            return DictProbeResult::EmptySlot(h as usize);
        }
        let code = entry - 1;
        if eq_entry(code) {
            return DictProbeResult::Found(code);
        }
        h = (h + 1) & mask;
    }
}

/// Finds the first empty slot in `slots` starting at `hash & (slots.len() - 1)`.
#[inline]
pub fn sdict_find_empty_slot(slots: &[u32], hash: u32) -> usize {
    let mask = (slots.len() - 1) as u32;
    let mut h = hash & mask;
    while slots[h as usize] != 0 {
        h = (h + 1) & mask;
    }
    h as usize
}

/// Rebuilds `new_slots` (must be zeroed power-of-two length) for `0..n` entries
/// using `hash_entry(code)`.
pub fn sdict_rehash_into(new_slots: &mut [u32], n: u32, mut hash_entry: impl FnMut(u32) -> u32) {
    for c in 0..n {
        let h = hash_entry(c);
        let idx = sdict_find_empty_slot(new_slots, h);
        new_slots[idx] = c + 1;
    }
}

/// Validates dictionary section header size and entry offset pair `(a, b)`,
/// returning `(byte_offset_in_section, byte_len)` for `code`.
pub fn sdict_validate_entry(
    slen: u64,
    n: u32,
    wide: bool,
    a: u64,
    b: u64,
) -> Result<(u64, u32), &'static str> {
    let off_sz: u64 = if wide { 8 } else { 4 };
    let data_base = 4u64 + (u64::from(n) + 1) * off_sz;
    if data_base > slen {
        return Err("scope object: invalid dictionary size");
    }
    if b < a || (b - a) > u64::from(u32::MAX) {
        return Err("scope object: invalid dictionary offsets");
    }
    Ok((data_base + a, (b - a) as u32))
}
