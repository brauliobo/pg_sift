#![forbid(unsafe_code)]

//! Partition key bounds (`SiftBound`, `SiftRange`, `SiftKeyRange`, `range_span`).

use crate::wire::SIFT_BOUND_TID_MAX;
use sift_abi::format::SIFT_BOUND_BYTES;
use sift_abi::format::SIFT_BOUND_COMPS;
use sift_abi::format::SIFT_BOUND_PAYLOAD;
use sift_abi::format::SIFT_KEY_DESC;
use sift_abi::format::SIFT_KEY_NULLS_FIRST;

// ============================================================================
// Partition key bounds (`core/range.c` — exact 40-byte wire encoding)
// ============================================================================

const TAG_VALUE: u8 = 1;
const TAG_NULL: u8 = 2;
const TAG_TID: u8 = 3;
const TAG_NULL_FIRST: u8 = 4;
const TAG_VALUE_NF: u8 = 5;

#[inline]
const fn bound_elem_bytes(tag: u8) -> usize {
    match tag {
        TAG_VALUE | TAG_VALUE_NF => 8,
        TAG_TID => 6,
        _ => 0,
    }
}

/// Component value returned by [`SiftBound::comp`].
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum SiftComp {
    Value(i64),
    Null,
    None,
}

/// Exact 40-byte partition key bound (`SiftBound` in `src/core/range.h`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct SiftBound {
    pub len: u8,
    pub ncomp: u8,
    pub bytes: [u8; SIFT_BOUND_PAYLOAD],
}

impl Default for SiftBound {
    fn default() -> Self {
        Self::empty()
    }
}

impl Ord for SiftBound {
    fn cmp(&self, other: &Self) -> core::cmp::Ordering {
        self.bytes[..self.len as usize].cmp(&other.bytes[..other.len as usize])
    }
}

impl PartialOrd for SiftBound {
    fn partial_cmp(&self, other: &Self) -> Option<core::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl SiftBound {
    pub const fn empty() -> Self {
        Self {
            len: 0,
            ncomp: 0,
            bytes: [0u8; SIFT_BOUND_PAYLOAD],
        }
    }

    pub fn has_tid(&self) -> bool {
        let mut at = 0usize;
        let len = self.len as usize;
        while at < len {
            if self.bytes[at] == TAG_TID {
                return true;
            }
            at += 1 + bound_elem_bytes(self.bytes[at]);
        }
        false
    }

    pub fn push_key_i64(&mut self, v: i64, flags: u32) -> bool {
        if self.ncomp as usize >= SIFT_BOUND_COMPS || self.has_tid() {
            return false;
        }
        let len = self.len as usize;
        self.bytes[len] = if (flags & SIFT_KEY_NULLS_FIRST) != 0 {
            TAG_VALUE_NF
        } else {
            TAG_VALUE
        };
        let encoded_v = if (flags & SIFT_KEY_DESC) != 0 { !v } else { v };
        let ordered = (encoded_v as u64) ^ (1u64 << 63);
        self.bytes[len + 1..len + 9].copy_from_slice(&ordered.to_be_bytes());
        self.len = (len + 9) as u8;
        self.ncomp += 1;
        true
    }

    pub fn push_i64(&mut self, v: i64) -> bool {
        self.push_key_i64(v, 0)
    }

    pub fn push_key_null(&mut self, flags: u32) -> bool {
        if self.ncomp as usize >= SIFT_BOUND_COMPS || self.has_tid() {
            return false;
        }
        let len = self.len as usize;
        self.bytes[len] = if (flags & SIFT_KEY_NULLS_FIRST) != 0 {
            TAG_NULL_FIRST
        } else {
            TAG_NULL
        };
        self.len = (len + 1) as u8;
        self.ncomp += 1;
        true
    }

    pub fn push_null(&mut self) -> bool {
        self.push_key_null(0)
    }

    pub fn push_tid(&mut self, tid: u64) -> bool {
        if tid > SIFT_BOUND_TID_MAX || self.has_tid() {
            return false;
        }
        let len = self.len as usize;
        self.bytes[len] = TAG_TID;
        let be = tid.to_be_bytes();
        self.bytes[len + 1..len + 7].copy_from_slice(&be[2..8]);
        self.len = (len + 7) as u8;
        true
    }

    pub fn pack(&self) -> [u8; SIFT_BOUND_BYTES] {
        let mut out = [0u8; SIFT_BOUND_BYTES];
        let len = self.len as usize;
        out[..len].copy_from_slice(&self.bytes[..len]);
        out
    }

    pub fn unpack(raw: &[u8; SIFT_BOUND_BYTES]) -> Option<Self> {
        let mut b = Self::empty();
        let mut at = 0usize;
        while at < SIFT_BOUND_PAYLOAD && raw[at] != 0 {
            let tag = raw[at];
            if tag > TAG_VALUE_NF {
                return None;
            }
            let n = 1 + bound_elem_bytes(tag);
            if at + n > SIFT_BOUND_PAYLOAD {
                return None;
            }
            if tag == TAG_TID {
                if b.has_tid() {
                    return None;
                }
            } else if b.ncomp as usize >= SIFT_BOUND_COMPS || b.has_tid() {
                return None;
            }
            b.bytes[at..at + n].copy_from_slice(&raw[at..at + n]);
            at += n;
            b.len = at as u8;
            if tag != TAG_TID {
                b.ncomp += 1;
            }
        }
        if raw[at..].iter().any(|&x| x != 0) {
            return None;
        }
        Some(b)
    }

    pub fn comp(&self, idx: u32) -> SiftComp {
        let mut at = 0usize;
        let mut c = 0u32;
        let len = self.len as usize;
        while at < len && self.bytes[at] != TAG_TID {
            let tag = self.bytes[at];
            if c == idx {
                if tag == TAG_NULL || tag == TAG_NULL_FIRST {
                    return SiftComp::Null;
                }
                let mut buf = [0u8; 8];
                buf.copy_from_slice(&self.bytes[at + 1..at + 9]);
                let u = u64::from_be_bytes(buf);
                return SiftComp::Value((u ^ (1u64 << 63)) as i64);
            }
            at += 1 + bound_elem_bytes(tag);
            c += 1;
        }
        SiftComp::None
    }

    pub fn tid(&self) -> Option<u64> {
        let mut at = 0usize;
        let len = self.len as usize;
        while at < len && self.bytes[at] != TAG_TID {
            at += 1 + bound_elem_bytes(self.bytes[at]);
        }
        if at >= len {
            return None;
        }
        let mut buf = [0u8; 8];
        buf[2..8].copy_from_slice(&self.bytes[at + 1..at + 7]);
        Some(u64::from_be_bytes(buf))
    }

    pub fn prefix_next(&self) -> Option<Self> {
        let mut out = *self;
        while out.len > 0 {
            let mut at = 0usize;
            let mut last = 0usize;
            let len = out.len as usize;
            while at < len {
                last = at;
                at += 1 + bound_elem_bytes(out.bytes[at]);
            }
            let tag = out.bytes[last];
            if tag == TAG_NULL_FIRST {
                out.bytes[last] = TAG_VALUE_NF;
                let start = out.len as usize;
                out.bytes[start..start + 8].fill(0);
                out.len = (start + 8) as u8;
                return Some(out);
            }
            if tag == TAG_NULL {
                out.len = last as u8;
                out.ncomp -= 1;
                continue;
            }
            let nb = bound_elem_bytes(tag);
            let mut carry = true;
            for b in out.bytes[last + 1..last + 1 + nb].iter_mut().rev() {
                if *b < 0xFF {
                    *b += 1;
                    carry = false;
                    break;
                }
                *b = 0;
            }
            if !carry {
                return Some(out);
            }
            out.len = last as u8;
            if tag == TAG_TID || tag == TAG_VALUE_NF {
                if tag == TAG_VALUE_NF {
                    out.ncomp -= 1;
                }
                continue;
            }
            let idx = out.len as usize;
            out.bytes[idx] = TAG_NULL;
            out.len = (idx + 1) as u8;
            return Some(out);
        }
        None
    }
}

/// Half-open key range `[lo, hi)` (`hi.len == 0` means unbounded above).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftRange {
    pub lo: SiftBound,
    pub hi: SiftBound,
}

/// Partition range filter (`SiftKeyRange` in `src/core/range.h`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftKeyRange {
    pub keys: SiftRange,
    pub shared: bool,
}

/// Computes the contiguous partition span `[first, last)` overlapping `keys`
/// among ascending partition lower bounds `bounds` (`sift_range_span`).
pub fn range_span(bounds: &[SiftBound], keys: &SiftRange, shared: bool) -> (usize, usize) {
    let count_below = |target: &SiftBound, inclusive: bool| -> usize {
        let mut lo = 0usize;
        let mut hi = bounds.len();
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let ord = bounds[mid].cmp(target);
            if ord.is_lt() || (inclusive && ord.is_eq()) {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        lo
    };
    let upto = count_below(&keys.lo, !shared);
    let first = upto.saturating_sub(1);
    let last = if keys.hi.len == 0 {
        bounds.len()
    } else {
        count_below(&keys.hi, false)
    };
    (first, last.max(first))
}
