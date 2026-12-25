//! 40-byte sort-key bounds and ranges matching `src/core/range.h` and `src/core/range.c`.
//!
//! Stored bounds are zero-padded to [`SIFT_BOUND_BYTES`] (40 bytes) so raw
//! lexicographical comparison (`Ord` / `memcmp`) matches key order:
//! - Empty / all-zero `key_lo` is below every key.
//! - All-zero `key_hi` represents `+infinity` (unbounded upper fence).

use core::cmp::Ordering;

/// Stored wire size of a packed key bound (`SIFT_BOUND_BYTES`).
pub use sift_abi::format::SIFT_BOUND_BYTES;
/// Maximum key components encoded in one bound (3 × 9 B + 7 B tid = 34 <= 38 B).
pub use sift_abi::format::SIFT_BOUND_COMPS;
/// Payload bytes inside `SiftBound`.
pub use sift_abi::format::SIFT_BOUND_PAYLOAD;
/// Maximum 48-bit heap address encoded in a bound.
pub const SIFT_BOUND_TID_MAX: u64 = (1u64 << 48) - 1;
/// Maximum number of sort-key columns in `key_order`.
pub use sift_abi::format::SIFT_KEY_ORDER_MAX;

/// Sort-key column direction flags (`SIFT_KEY_*`).
pub use sift_abi::format::{SIFT_KEY_DESC, SIFT_KEY_NULLS_FIRST};

/// Packed 40-byte stored bound (`uint8[SIFT_BOUND_BYTES]`).
pub type BoundBytes = [u8; SIFT_BOUND_BYTES];

/// All-zero bound: minimum lower fence, or `+infinity` when used as `key_hi`.
pub const ZERO_BOUND: BoundBytes = [0u8; SIFT_BOUND_BYTES];

// Encoding tags chosen so tag != 0 and byte order matches key order:
// NULLS FIRST < VALUE < NULLS LAST; TID follows components.
const TAG_NULL_FIRST: u8 = 0x01;
const TAG_VALUE: u8 = 0x02;
const TAG_NULL_LAST: u8 = 0x03;
const TAG_TID: u8 = 0x04;

/// Decoded component kind returned by [`SiftBound::comp`].
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum SiftComp {
    Value(i64),
    Null,
    None,
}

/// Unpacked 40-byte sort-key bound matching `SiftBound` in `src/core/range.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct SiftBound {
    pub len: u8,
    pub ncomp: u8,
    pub bytes: [u8; SIFT_BOUND_PAYLOAD],
}

const _: () = assert!(core::mem::size_of::<SiftBound>() == SIFT_BOUND_BYTES);

impl Default for SiftBound {
    fn default() -> Self {
        Self::empty()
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

    /// Convenience constructor for a single ascending `i64` key component.
    pub fn from_i64(v: i64) -> Self {
        let mut b = Self::empty();
        let _ = b.push_i64(v);
        b
    }

    /// Convenience constructor returning packed 40-byte form for a single `i64`.
    pub fn pack_i64(v: i64) -> BoundBytes {
        Self::from_i64(v).pack()
    }

    /// Returns `true` if a trailing 48-bit TID component has already been pushed.
    pub fn has_tid(&self) -> bool {
        let mut pos = 0usize;
        let len = usize::from(self.len);
        while pos < len {
            match self.bytes[pos] {
                TAG_NULL_FIRST | TAG_NULL_LAST => pos += 1,
                TAG_VALUE => pos += 9,
                TAG_TID => return true,
                _ => return false,
            }
        }
        false
    }

    /// Pushes an ascending, NULLS LAST integer component.
    #[inline]
    pub fn push_i64(&mut self, v: i64) -> bool {
        self.push_key_i64(v, 0)
    }

    /// Pushes an integer component honoring `SIFT_KEY_DESC`.
    pub fn push_key_i64(&mut self, v: i64, flags: u32) -> bool {
        let len = usize::from(self.len);
        if usize::from(self.ncomp) >= SIFT_BOUND_COMPS
            || self.has_tid()
            || len + 9 > SIFT_BOUND_PAYLOAD
        {
            return false;
        }
        let mut enc = (v as u64) ^ (1u64 << 63);
        if (flags & SIFT_KEY_DESC) != 0 {
            enc = !enc;
        }
        self.bytes[len] = TAG_VALUE;
        self.bytes[len + 1..len + 9].copy_from_slice(&enc.to_be_bytes());
        self.len = (len + 9) as u8;
        self.ncomp += 1;
        true
    }

    /// Pushes a NULL component honoring `SIFT_KEY_NULLS_FIRST`.
    pub fn push_key_null(&mut self, flags: u32) -> bool {
        let len = usize::from(self.len);
        if usize::from(self.ncomp) >= SIFT_BOUND_COMPS
            || self.has_tid()
            || len + 1 > SIFT_BOUND_PAYLOAD
        {
            return false;
        }
        self.bytes[len] = if (flags & SIFT_KEY_NULLS_FIRST) != 0 {
            TAG_NULL_FIRST
        } else {
            TAG_NULL_LAST
        };
        self.len = (len + 1) as u8;
        self.ncomp += 1;
        true
    }

    /// Pushes a 48-bit heap address (TID) tie-breaker.
    pub fn push_tid(&mut self, tid: u64) -> bool {
        let len = usize::from(self.len);
        if tid > SIFT_BOUND_TID_MAX || self.has_tid() || len + 7 > SIFT_BOUND_PAYLOAD {
            return false;
        }
        self.bytes[len] = TAG_TID;
        let be = tid.to_be_bytes();
        self.bytes[len + 1..len + 7].copy_from_slice(&be[2..8]);
        self.len = (len + 7) as u8;
        true
    }

    /// Packs into zero-padded 40-byte wire representation whose `memcmp` equals key order.
    pub fn pack(&self) -> BoundBytes {
        let mut out = ZERO_BOUND;
        let len = usize::from(self.len).min(SIFT_BOUND_PAYLOAD);
        out[..len].copy_from_slice(&self.bytes[..len]);
        out
    }

    /// Unpacks a 40-byte stored bound, rejecting malformed tags or non-zero padding.
    pub fn unpack(raw: &BoundBytes) -> Option<Self> {
        let mut out = Self::empty();
        let mut pos = 0usize;
        let mut saw_tid = false;
        while pos < SIFT_BOUND_PAYLOAD {
            let tag = raw[pos];
            if tag == 0 {
                break;
            }
            if saw_tid {
                return None;
            }
            match tag {
                TAG_NULL_FIRST | TAG_NULL_LAST => {
                    if usize::from(out.ncomp) >= SIFT_BOUND_COMPS {
                        return None;
                    }
                    out.ncomp += 1;
                    pos += 1;
                }
                TAG_VALUE => {
                    if usize::from(out.ncomp) >= SIFT_BOUND_COMPS || pos + 9 > SIFT_BOUND_PAYLOAD {
                        return None;
                    }
                    out.ncomp += 1;
                    pos += 9;
                }
                TAG_TID => {
                    if pos + 7 > SIFT_BOUND_PAYLOAD {
                        return None;
                    }
                    saw_tid = true;
                    pos += 7;
                }
                _ => return None,
            }
        }
        if raw[pos..].iter().any(|&b| b != 0) {
            return None;
        }
        out.len = pos as u8;
        out.bytes[..pos].copy_from_slice(&raw[..pos]);
        Some(out)
    }

    /// Reads component `idx` (assuming ASC encoding).
    pub fn comp(&self, idx: usize) -> SiftComp {
        let mut pos = 0usize;
        let len = usize::from(self.len);
        let mut cur = 0usize;
        while pos < len {
            match self.bytes[pos] {
                TAG_NULL_FIRST | TAG_NULL_LAST => {
                    if cur == idx {
                        return SiftComp::Null;
                    }
                    cur += 1;
                    pos += 1;
                }
                TAG_VALUE => {
                    if pos + 9 > len {
                        return SiftComp::None;
                    }
                    if cur == idx {
                        let enc = u64::from_be_bytes([
                            self.bytes[pos + 1],
                            self.bytes[pos + 2],
                            self.bytes[pos + 3],
                            self.bytes[pos + 4],
                            self.bytes[pos + 5],
                            self.bytes[pos + 6],
                            self.bytes[pos + 7],
                            self.bytes[pos + 8],
                        ]);
                        return SiftComp::Value((enc ^ (1u64 << 63)) as i64);
                    }
                    cur += 1;
                    pos += 9;
                }
                _ => return SiftComp::None,
            }
        }
        SiftComp::None
    }

    /// Reads the trailing 48-bit TID if present.
    pub fn tid(&self) -> Option<u64> {
        let mut pos = 0usize;
        let len = usize::from(self.len);
        while pos < len {
            match self.bytes[pos] {
                TAG_NULL_FIRST | TAG_NULL_LAST => pos += 1,
                TAG_VALUE => pos += 9,
                TAG_TID if pos + 7 <= len => {
                    let mut be = [0u8; 8];
                    be[2..8].copy_from_slice(&self.bytes[pos + 1..pos + 7]);
                    return Some(u64::from_be_bytes(be));
                }
                _ => return None,
            }
        }
        None
    }
}

impl Ord for SiftBound {
    fn cmp(&self, other: &Self) -> Ordering {
        self.pack().cmp(&other.pack())
    }
}

impl PartialOrd for SiftBound {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// Returns `true` when `hi` is the unbounded upper fence (`ZERO_BOUND`).
#[inline]
pub fn bound_inf(hi: &BoundBytes) -> bool {
    *hi == ZERO_BOUND
}

/// Raw lexicographical comparison matching `bound_cmp` in `src/core/f2/manifest/int.h`.
#[inline]
pub fn bound_cmp(a: &BoundBytes, b: &BoundBytes) -> Ordering {
    a.cmp(b)
}

/// Returns `true` when `key` lies in `[lo, hi)` (`sift_manifest_contains`).
#[inline]
pub fn bound_contains(lo: &BoundBytes, hi: &BoundBytes, key: &BoundBytes) -> bool {
    bound_cmp(lo, key) != Ordering::Greater
        && (bound_inf(hi) || bound_cmp(key, hi) == Ordering::Less)
}

/// Returns `true` when partition `[lo, hi)` overlaps query `[qlo, qhi)` (`sift_manifest_overlaps`).
#[inline]
pub fn bound_overlaps(
    lo: &BoundBytes,
    hi: &BoundBytes,
    qlo: Option<&BoundBytes>,
    qhi: Option<&BoundBytes>,
) -> bool {
    let below_qhi = match qhi {
        None => true,
        Some(qh) => bound_inf(qh) || bound_cmp(lo, qh) == Ordering::Less,
    };
    let above_qlo = match qlo {
        None => true,
        Some(ql) => bound_inf(hi) || bound_cmp(hi, ql) == Ordering::Greater,
    };
    below_qhi && above_qlo
}

/// Returns `true` when closed interval `[lo, hi]` meets `[tmin, tmax]` (`sift_time_meets`).
#[inline]
pub const fn time_meets(tmin: i64, tmax: i64, lo: i64, hi: i64) -> bool {
    tmin <= tmax && lo <= tmax && hi >= tmin
}
