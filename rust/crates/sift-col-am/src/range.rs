//! Pure-Rust portable partition key bounds and ranges (`src/core/range.c`).

use core::cmp::Ordering;
use core::mem::size_of;

pub use sift_abi::format::{SIFT_BOUND_BYTES, SIFT_BOUND_COMPS, SIFT_BOUND_PAYLOAD};

pub const SIFT_BOUND_TID_MAX: u64 = (1u64 << 48) - 1;

pub use sift_abi::format::{SIFT_KEY_DESC, SIFT_KEY_NULLS_FIRST};

const TAG_VALUE: u8 = 1;
const TAG_NULL: u8 = 2;
const TAG_TID: u8 = 3;
const TAG_NULL_FIRST: u8 = 4;
const TAG_VALUE_NF: u8 = 5;

const VALUE_BYTES: usize = 8;
const TID_BYTES: usize = 6;

/// Order-preserving key bound (`src/core/range.h` `SiftBound`).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SiftBound {
    pub len: u8,
    pub ncomp: u8,
    pub bytes: [u8; SIFT_BOUND_PAYLOAD],
}

const _: () = assert!(size_of::<SiftBound>() == SIFT_BOUND_BYTES);

impl Default for SiftBound {
    fn default() -> Self {
        Self::empty()
    }
}

/// Half-open key range `[lo, hi)` (`src/core/range.h` `SiftRange`).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SiftRange {
    pub lo: SiftBound,
    pub hi: SiftBound,
}

/// Reader key confinement (`src/core/range.h` `SiftKeyRange`).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SiftKeyRange {
    pub keys: SiftRange,
    pub shared: bool,
}

/// Component lookup result (`src/core/range.h` `SiftComp`).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SiftComp {
    Value = 0,
    Null = 1,
    None = 2,
}

#[inline]
const fn is_value(tag: u8) -> bool {
    tag == TAG_VALUE || tag == TAG_VALUE_NF
}

#[inline]
const fn is_null(tag: u8) -> bool {
    tag == TAG_NULL || tag == TAG_NULL_FIRST
}

#[inline]
const fn elem_bytes(tag: u8) -> usize {
    if is_value(tag) {
        VALUE_BYTES
    } else if tag == TAG_TID {
        TID_BYTES
    } else {
        0
    }
}

fn put_be(dst: &mut [u8], v: u64, n: usize) {
    for (i, slot) in dst.iter_mut().take(n).enumerate() {
        *slot = (v >> (8 * (n - 1 - i))) as u8;
    }
}

impl SiftBound {
    #[inline]
    pub const fn empty() -> Self {
        Self {
            len: 0,
            ncomp: 0,
            bytes: [0u8; SIFT_BOUND_PAYLOAD],
        }
    }

    #[inline]
    pub fn clear(&mut self) {
        self.len = 0;
        self.ncomp = 0;
    }

    pub fn has_tid(&self) -> bool {
        let mut at = 0usize;
        let len = self.len as usize;
        while at < len {
            let tag = self.bytes[at];
            if tag == TAG_TID {
                return true;
            }
            at += 1 + elem_bytes(tag);
        }
        false
    }

    fn push_tagged(&mut self, tag: u8, payload: Option<(u64, usize)>) -> bool {
        let len = self.len as usize;
        self.bytes[len] = tag;
        let extra = match payload {
            Some((v, n)) => {
                put_be(&mut self.bytes[len + 1..], v, n);
                n
            }
            None => 0,
        };
        self.len = (len + 1 + extra) as u8;
        true
    }

    pub fn push_key_i64(&mut self, v: i64, flags: u32) -> bool {
        if usize::from(self.ncomp) >= SIFT_BOUND_COMPS || self.has_tid() {
            return false;
        }
        let tag = if (flags & SIFT_KEY_NULLS_FIRST) != 0 {
            TAG_VALUE_NF
        } else {
            TAG_VALUE
        };
        let encoded = if (flags & SIFT_KEY_DESC) != 0 {
            (!v) as u64
        } else {
            v as u64
        } ^ (1u64 << 63);
        self.ncomp += 1;
        self.push_tagged(tag, Some((encoded, VALUE_BYTES)))
    }

    pub fn push_key_null(&mut self, flags: u32) -> bool {
        if usize::from(self.ncomp) >= SIFT_BOUND_COMPS || self.has_tid() {
            return false;
        }
        let tag = if (flags & SIFT_KEY_NULLS_FIRST) != 0 {
            TAG_NULL_FIRST
        } else {
            TAG_NULL
        };
        self.ncomp += 1;
        self.push_tagged(tag, None)
    }

    pub fn push_tid(&mut self, tid: u64) -> bool {
        if tid > SIFT_BOUND_TID_MAX || self.has_tid() {
            return false;
        }
        self.push_tagged(TAG_TID, Some((tid, TID_BYTES)))
    }

    pub fn set_tid(&mut self, tid: u64) -> bool {
        if tid > SIFT_BOUND_TID_MAX {
            return false;
        }
        let mut at = 0usize;
        let len = self.len as usize;
        while at < len && self.bytes[at] != TAG_TID {
            at += 1 + elem_bytes(self.bytes[at]);
        }
        if at >= len {
            return false;
        }
        put_be(&mut self.bytes[at + 1..], tid, TID_BYTES);
        true
    }

    pub fn pack(&self, out: &mut [u8]) {
        if out.len() < SIFT_BOUND_BYTES {
            return;
        }
        let len = (self.len as usize).min(SIFT_BOUND_PAYLOAD);
        out[..len].copy_from_slice(&self.bytes[..len]);
        out[len..SIFT_BOUND_BYTES].fill(0);
    }

    pub fn unpack(&mut self, raw: &[u8]) -> bool {
        if raw.len() < SIFT_BOUND_BYTES {
            return false;
        }
        self.clear();
        let mut at = 0usize;
        while at < SIFT_BOUND_PAYLOAD && raw[at] != 0 {
            let tag = raw[at];
            let n = 1 + elem_bytes(tag);
            let bad_slot = if tag == TAG_TID {
                self.has_tid()
            } else {
                usize::from(self.ncomp) >= SIFT_BOUND_COMPS || self.has_tid()
            };
            if tag > TAG_VALUE_NF || at + n > SIFT_BOUND_PAYLOAD || bad_slot {
                return false;
            }
            self.bytes[at..at + n].copy_from_slice(&raw[at..at + n]);
            at += n;
            self.len = at as u8;
            if tag != TAG_TID {
                self.ncomp += 1;
            }
        }
        raw[at..SIFT_BOUND_BYTES].iter().all(|&byte| byte == 0)
    }

    pub fn comp(&self, i: u32) -> (SiftComp, i64) {
        let mut at = 0usize;
        let len = self.len as usize;
        let mut c = 0u32;
        while at < len && self.bytes[at] != TAG_TID {
            let tag = self.bytes[at];
            if c == i {
                if is_null(tag) {
                    return (SiftComp::Null, 0);
                }
                let mut u = 0u64;
                for k in 0..VALUE_BYTES {
                    u = (u << 8) | (self.bytes[at + 1 + k] as u64);
                }
                return (SiftComp::Value, (u ^ (1u64 << 63)) as i64);
            }
            at += 1 + elem_bytes(tag);
            c += 1;
        }
        (SiftComp::None, 0)
    }

    pub fn tid(&self) -> Option<u64> {
        let mut at = 0usize;
        let len = self.len as usize;
        while at < len && self.bytes[at] != TAG_TID {
            at += 1 + elem_bytes(self.bytes[at]);
        }
        if at >= len {
            return None;
        }
        let mut t = 0u64;
        for k in 0..TID_BYTES {
            t = (t << 8) | (self.bytes[at + 1 + k] as u64);
        }
        Some(t)
    }

    pub fn cmp_bytes(&self, other: &Self) -> i32 {
        let la = self.len as usize;
        let lb = other.len as usize;
        let n = la.min(lb);
        for i in 0..n {
            if self.bytes[i] != other.bytes[i] {
                return (self.bytes[i] as i32) - (other.bytes[i] as i32);
            }
        }
        (la as i32) - (lb as i32)
    }

    pub fn common_depth(&self, other: &Self) -> u32 {
        let la = self.len as usize;
        let lb = other.len as usize;
        let mut at = 0usize;
        let mut depth = 0u32;
        while at < la && at < lb && self.bytes[at] != TAG_TID && other.bytes[at] != TAG_TID {
            let n = 1 + elem_bytes(self.bytes[at]);
            if self.bytes[at] != other.bytes[at]
                || at + n > lb
                || self.bytes[at..at + n] != other.bytes[at..at + n]
            {
                break;
            }
            at += n;
            depth += 1;
        }
        depth
    }
}

impl SiftRange {
    #[inline]
    pub(crate) const fn unbounded_hi(&self) -> bool {
        self.hi.len == 0
    }

    #[inline]
    pub(crate) fn starts_below_end(&self, lo: &SiftBound) -> bool {
        self.unbounded_hi() || lo.cmp_bytes(&self.hi) < 0
    }

    pub fn overlaps(&self, other: &Self) -> bool {
        self.starts_below_end(&self.lo)
            && other.starts_below_end(&other.lo)
            && other.starts_below_end(&self.lo)
            && self.starts_below_end(&other.lo)
    }

    pub fn contains(&self, key: &SiftBound) -> bool {
        self.lo.cmp_bytes(key) <= 0 && self.starts_below_end(key)
    }
}

impl SiftKeyRange {
    pub fn equal(&self, other: &Self) -> bool {
        self.shared == other.shared
            && self.keys.lo.cmp_bytes(&other.keys.lo) == 0
            && self.keys.hi.cmp_bytes(&other.keys.hi) == 0
    }
}

/// Binary searches `[0..n)` via `at(i)` for elements below `key`.
pub(crate) fn count_below_fn(
    n: u32,
    key: &SiftBound,
    inclusive: bool,
    mut at: impl FnMut(u32) -> SiftBound,
) -> u32 {
    let mut lo = 0u32;
    let mut hi = n;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let elem = at(mid);
        let c = elem.cmp_bytes(key);
        if c < 0 || (inclusive && c == 0) {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    lo
}

/// Computes the contiguous partition span `[first, last)` overlapping `keys`.
pub fn range_span(
    n: u32,
    keys: &SiftRange,
    shared: bool,
    mut at: impl FnMut(u32) -> SiftBound,
) -> (u32, u32) {
    let upto = count_below_fn(n, &keys.lo, !shared, &mut at);
    let f = upto.saturating_sub(1);
    let l = if keys.unbounded_hi() {
        n
    } else {
        count_below_fn(n, &keys.hi, false, &mut at)
    };
    (f, l.max(f))
}

fn count_hi_below(ranges: &[SiftRange], cand: &[u32], c: usize, lo: &SiftBound) -> usize {
    let mut a = 0usize;
    let mut b = c;
    while a < b {
        let mid = a + (b - a) / 2;
        if ranges[cand[mid] as usize].hi.cmp_bytes(lo) < 0 {
            a = mid + 1;
        } else {
            b = mid;
        }
    }
    a
}

/// Weighted interval scheduling: returns the maximum-weight subset of strictly apart
/// ranges `ranges[0..n]` (with `ranges[a].hi < ranges[b].lo`).
pub fn range_apart(ranges: &[SiftRange], weights: &[u64]) -> Vec<u32> {
    let n = ranges.len().min(weights.len());
    if n == 0 {
        return Vec::new();
    }
    let mut cand: Vec<u32> = (0..n as u32).collect();
    cand.sort_unstable_by(|&x, &y| {
        match ranges[x as usize]
            .hi
            .cmp_bytes(&ranges[y as usize].hi)
            .cmp(&0)
        {
            Ordering::Equal => x.cmp(&y),
            ord => ord,
        }
    });

    let mut before = vec![0usize; n];
    let mut best = vec![0u64; n + 1];
    let mut used = vec![false; n];

    for c in 0..n {
        let idx = cand[c] as usize;
        let b = count_hi_below(ranges, &cand, c, &ranges[idx].lo);
        before[c] = b;
        let take = best[b].wrapping_add(weights[idx]);
        used[c] = take > best[c];
        best[c + 1] = if used[c] { take } else { best[c] };
    }

    let mut chosen = Vec::new();
    let mut c = n;
    while c > 0 {
        if !used[c - 1] {
            c -= 1;
        } else {
            chosen.push(cand[c - 1]);
            c = before[c - 1];
        }
    }
    chosen.reverse();
    chosen
}
