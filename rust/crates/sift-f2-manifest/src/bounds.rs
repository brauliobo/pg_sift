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
/// Maximum number of sort-key columns in `key_order`.
pub use sift_abi::format::SIFT_KEY_ORDER_MAX;

/// Sort-key column direction flags (`SIFT_KEY_*`).
pub use sift_abi::format::{SIFT_KEY_DESC, SIFT_KEY_NULLS_FIRST};

/// Packed 40-byte stored bound (`uint8[SIFT_BOUND_BYTES]`).
pub type BoundBytes = [u8; SIFT_BOUND_BYTES];

/// All-zero bound: minimum lower fence, or `+infinity` when used as `key_hi`.
pub(crate) const ZERO_BOUND: BoundBytes = [0u8; SIFT_BOUND_BYTES];

// Encoding tags chosen so tag != 0 and byte order matches key order:
// NULLS FIRST < VALUE < NULLS LAST; TID follows components.

/// Unpacked 40-byte sort-key bound matching `SiftBound` in `src/core/range.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) struct SiftBound {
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

    /// Packs into zero-padded 40-byte wire representation whose `memcmp` equals key order.
    pub fn pack(&self) -> BoundBytes {
        let mut out = ZERO_BOUND;
        let len = usize::from(self.len).min(SIFT_BOUND_PAYLOAD);
        out[..len].copy_from_slice(&self.bytes[..len]);
        out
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
pub(crate) fn bound_inf(hi: &BoundBytes) -> bool {
    *hi == ZERO_BOUND
}

/// Raw lexicographical comparison matching `bound_cmp` in `src/core/f2/manifest/ffi.h`.
#[inline]
pub(crate) fn bound_cmp(a: &BoundBytes, b: &BoundBytes) -> Ordering {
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
