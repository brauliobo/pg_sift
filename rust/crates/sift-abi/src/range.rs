//! Portable 40-byte partition key bounds and ranges (`src/core/range.h`, `src/core/range.c`).

use core::cmp::Ordering;
use core::mem::size_of;

pub use crate::format::{
    SIFT_BOUND_BYTES, SIFT_BOUND_COMPS, SIFT_BOUND_PAYLOAD, SIFT_KEY_DESC, SIFT_KEY_NULLS_FIRST,
};

pub const SIFT_BOUND_TID_MAX: u64 = (1u64 << 48) - 1;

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

impl Ord for SiftBound {
    fn cmp(&self, other: &Self) -> Ordering {
        self.bytes[..self.len as usize].cmp(&other.bytes[..other.len as usize])
    }
}

impl PartialOrd for SiftBound {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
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
        let mut rest = &self.bytes[..self.len as usize];
        while let Some(&tag) = rest.first() {
            if tag == TAG_TID {
                return true;
            }
            rest = rest.get(1 + elem_bytes(tag)..).unwrap_or(&[]);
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

    #[inline]
    pub fn push_i64(&mut self, v: i64) -> bool {
        self.push_key_i64(v, 0)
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

    #[inline]
    pub fn push_null(&mut self) -> bool {
        self.push_key_null(0)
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
        while let Some(&tag) = self.bytes[..len].get(at) {
            if tag == TAG_TID {
                put_be(&mut self.bytes[at + 1..], tid, TID_BYTES);
                return true;
            }
            at += 1 + elem_bytes(tag);
        }
        false
    }

    pub fn pack(&self, out: &mut [u8]) {
        if out.len() < SIFT_BOUND_BYTES {
            return;
        }
        let len = (self.len as usize).min(SIFT_BOUND_PAYLOAD);
        out[..len].copy_from_slice(&self.bytes[..len]);
        out[len..SIFT_BOUND_BYTES].fill(0);
    }

    pub fn pack_bytes(&self) -> [u8; SIFT_BOUND_BYTES] {
        let mut out = [0u8; SIFT_BOUND_BYTES];
        self.pack(&mut out);
        out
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

    pub fn unpack_bytes(raw: &[u8; SIFT_BOUND_BYTES]) -> Option<Self> {
        let mut b = Self::empty();
        b.unpack(raw).then_some(b)
    }

    pub fn comp(&self, i: u32) -> (SiftComp, i64) {
        let mut rest = &self.bytes[..self.len as usize];
        let mut c = 0u32;
        while let Some(&tag) = rest.first() {
            if tag == TAG_TID {
                break;
            }
            if c == i {
                if is_null(tag) {
                    return (SiftComp::Null, 0);
                }
                let mut u = 0u64;
                for &b in &rest[1..1 + VALUE_BYTES] {
                    u = (u << 8) | u64::from(b);
                }
                return (SiftComp::Value, (u ^ (1u64 << 63)) as i64);
            }
            rest = rest.get(1 + elem_bytes(tag)..).unwrap_or(&[]);
            c += 1;
        }
        (SiftComp::None, 0)
    }

    pub fn tid(&self) -> Option<u64> {
        let mut rest = &self.bytes[..self.len as usize];
        while let Some(&tag) = rest.first() {
            if tag == TAG_TID {
                let mut t = 0u64;
                for &b in &rest[1..1 + TID_BYTES] {
                    t = (t << 8) | u64::from(b);
                }
                return Some(t);
            }
            rest = rest.get(1 + elem_bytes(tag)..).unwrap_or(&[]);
        }
        None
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
        let mut ra = &self.bytes[..la];
        let mut rb = &other.bytes[..lb];
        let mut depth = 0u32;
        while let (Some(&ta), Some(&tb)) = (ra.first(), rb.first()) {
            if ta == TAG_TID || tb == TAG_TID || ta != tb {
                break;
            }
            let n = 1 + elem_bytes(ta);
            if rb.len() < n || ra.len() < n || ra[..n] != rb[..n] {
                break;
            }
            ra = &ra[n..];
            rb = &rb[n..];
            depth += 1;
        }
        depth
    }

    pub fn prefix_next(&self) -> Option<Self> {
        let mut out = *self;
        while out.len > 0 {
            let mut at = 0usize;
            let mut last = 0usize;
            let len = out.len as usize;
            while let Some(&tag) = out.bytes[..len].get(at) {
                last = at;
                at += 1 + elem_bytes(tag);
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
            let nb = elem_bytes(tag);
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

impl SiftRange {
    #[inline]
    pub const fn unbounded_hi(&self) -> bool {
        self.hi.len == 0
    }

    #[inline]
    pub fn starts_below_end(&self, lo: &SiftBound) -> bool {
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
