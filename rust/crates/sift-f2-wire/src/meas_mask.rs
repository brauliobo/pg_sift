//! Fixed-width 128-bit measure bitmask (`SiftMeasMask`), LEB128 varint/zigzag
//! primitives, and Format 2.0–2.5 backward-compatible measure-mask wire codec
//! matching `src/core/store/meas_mask.h`, `src/core/varint.h`.

use core::ops::{BitAnd, BitAndAssign, BitOr, BitOrAssign, Not};

use sift_host::SiftError;

/// Maximum measures supported by `sift_scope` (`SIFT_SCOPE_MEAS_CAP`).
pub const SIFT_SCOPE_MEAS_CAP: u32 = 128;
/// Number of 64-bit words in `SiftMeasMask` (`SIFT_SCOPE_MEAS_WORDS`).
pub const SIFT_SCOPE_MEAS_WORDS: usize = (SIFT_SCOPE_MEAS_CAP as usize) / 64;

/// Bytes `put_varint` writes for `x` (`sift_varint_len`).
pub use sift_abi::varint::varint_len;

/// Appends LEB128 varint for `x` to `out` (1..=10 bytes).
pub use sift_abi::varint::put_varint as put_varint_vec;

/// Decodes a 64-bit LEB128 varint matching `wire_get_var` / `sift_get_varint64_n`.
/// Returns `(value, bytes_consumed)`.
pub fn get_varint(src: &[u8]) -> Result<(u64, usize), SiftError> {
    let mut v = 0u64;
    let mut shift = 0u32;
    let mut i = 0usize;
    while shift < 70 {
        let b = *src
            .get(i)
            .ok_or_else(|| SiftError::corrupt_data("truncated varint"))?;
        i += 1;
        if shift < 64 {
            v |= u64::from(b & 0x7F) << shift;
        }
        if (b & 0x80) == 0 {
            return Ok((v, i));
        }
        shift += 7;
    }
    Err(SiftError::corrupt_data("varint exceeds 10 bytes"))
}

/// Zigzag-encodes a signed 64-bit integer (`sift_zigzag`).
pub use sift_abi::varint::zigzag;

/// Zigzag-decodes an unsigned 64-bit integer (`sift_unzigzag`).
pub use sift_abi::varint::unzigzag;

/// Decodes one unsigned LEB128 `u64` from `buf[*pos..]`, rejecting >64-bit overflows.
pub fn get_varint_u64_checked(buf: &[u8], pos: &mut usize) -> Option<u64> {
    let mut v = 0u64;
    let mut shift = 0u32;
    while *pos < buf.len() && shift < 64 {
        let b = buf[*pos];
        *pos += 1;
        if shift == 63 && b > 1 {
            return None;
        }
        v |= u64::from(b & 0x7F) << shift;
        if (b & 0x80) == 0 {
            return Some(v);
        }
        shift += 7;
    }
    None
}

/// 128-bit measure bitmask matching `struct SiftMeasMask { uint64_t w[2]; }`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub struct SiftMeasMask {
    pub w: [u64; SIFT_SCOPE_MEAS_WORDS],
}

impl SiftMeasMask {
    pub const ZERO: Self = Self { w: [0, 0] };
    pub const ALL: Self = Self {
        w: [u64::MAX, u64::MAX],
    };

    #[inline]
    pub const fn new(lo: u64, hi: u64) -> Self {
        Self { w: [lo, hi] }
    }

    #[inline]
    pub const fn from_u32(v: u32) -> Self {
        Self { w: [v as u64, 0] }
    }

    #[inline]
    pub const fn bit(i: u32) -> Self {
        if i >= SIFT_SCOPE_MEAS_CAP {
            return Self::ZERO;
        }
        let mut w = [0u64; 2];
        w[(i >> 6) as usize] = 1u64 << (i & 63);
        Self { w }
    }

    #[inline]
    pub const fn low_bits(n: u32) -> Self {
        if n >= SIFT_SCOPE_MEAS_CAP {
            return Self::ALL;
        }
        if n >= 64 {
            let hi = if n > 64 { (1u64 << (n - 64)) - 1 } else { 0 };
            Self { w: [u64::MAX, hi] }
        } else if n > 0 {
            Self {
                w: [(1u64 << n) - 1, 0],
            }
        } else {
            Self::ZERO
        }
    }

    #[inline]
    pub const fn low32(self) -> u32 {
        let [lo, _] = self.w;
        lo as u32
    }

    #[inline]
    pub const fn test(self, i: u32) -> bool {
        if i >= SIFT_SCOPE_MEAS_CAP {
            return false;
        }
        ((self.w[(i >> 6) as usize] >> (i & 63)) & 1) != 0
    }

    #[inline]
    pub fn set(&mut self, i: u32) {
        if i < SIFT_SCOPE_MEAS_CAP {
            self.w[(i >> 6) as usize] |= 1u64 << (i & 63);
        }
    }

    #[inline]
    pub fn clear(&mut self, i: u32) {
        if i < SIFT_SCOPE_MEAS_CAP {
            self.w[(i >> 6) as usize] &= !(1u64 << (i & 63));
        }
    }

    #[inline]
    pub const fn any(self) -> bool {
        let [lo, hi] = self.w;
        (lo | hi) != 0
    }

    #[inline]
    pub const fn is_empty(self) -> bool {
        !self.any()
    }

    #[inline]
    pub const fn or(self, other: Self) -> Self {
        let [a0, a1] = self.w;
        let [b0, b1] = other.w;
        Self {
            w: [a0 | b0, a1 | b1],
        }
    }

    #[inline]
    pub const fn and(self, other: Self) -> Self {
        let [a0, a1] = self.w;
        let [b0, b1] = other.w;
        Self {
            w: [a0 & b0, a1 & b1],
        }
    }

    #[inline]
    pub const fn andnot(self, other: Self) -> Self {
        let [a0, a1] = self.w;
        let [b0, b1] = other.w;
        Self {
            w: [a0 & !b0, a1 & !b1],
        }
    }

    #[inline]
    pub const fn popcount(self) -> u32 {
        let [lo, hi] = self.w;
        lo.count_ones() + hi.count_ones()
    }

    #[inline]
    pub const fn popcount_below(self, bit: u32) -> u32 {
        let [lo, hi] = self.w;
        if bit == 0 {
            0
        } else if bit < 64 {
            (lo & ((1u64 << bit) - 1)).count_ones()
        } else if bit == 64 {
            lo.count_ones()
        } else if bit < SIFT_SCOPE_MEAS_CAP {
            lo.count_ones() + (hi & ((1u64 << (bit - 64)) - 1)).count_ones()
        } else {
            self.popcount()
        }
    }

    #[inline]
    pub const fn has_high32(self) -> bool {
        let [lo, hi] = self.w;
        (lo >> 32) != 0 || hi != 0
    }

    /// Pops and returns the lowest set bit index (`sift_mm_next`), or `None` when empty.
    #[inline]
    pub fn next_bit(&mut self) -> Option<u32> {
        let [lo, hi] = &mut self.w;
        if *lo != 0 {
            let bit = lo.trailing_zeros();
            *lo &= *lo - 1;
            return Some(bit);
        }
        if *hi != 0 {
            let bit = 64 + hi.trailing_zeros();
            *hi &= *hi - 1;
            return Some(bit);
        }
        None
    }

    /// Iterates set bit indices in ascending order.
    #[inline]
    pub const fn iter(self) -> MeasMaskIter {
        MeasMaskIter { rem: self }
    }

    /// Appends Format 2.0–2.5 backward-compatible varint encoding (`wire_put_mm`).
    #[inline]
    pub fn encode_wire(self, nmeas: u32, out: &mut Vec<u8>) {
        let [lo, hi] = self.w;
        put_varint_vec(out, lo);
        if nmeas > 64 {
            put_varint_vec(out, hi);
        }
    }

    /// Decodes Format 2.0–2.5 backward-compatible varint encoding (`wire_get_mm`),
    /// returning `(mask, bytes_consumed)`.
    pub fn decode_wire(src: &[u8], nmeas: u32) -> Result<(Self, usize), SiftError> {
        let (w0, n0) = get_varint(src)?;
        if nmeas > 64 {
            let (w1, n1) = get_varint(&src[n0..])?;
            Ok((Self { w: [w0, w1] }, n0 + n1))
        } else {
            Ok((Self { w: [w0, 0] }, n0))
        }
    }
}

impl BitOr for SiftMeasMask {
    type Output = Self;

    #[inline]
    fn bitor(self, rhs: Self) -> Self::Output {
        self.or(rhs)
    }
}

impl BitOrAssign for SiftMeasMask {
    #[inline]
    fn bitor_assign(&mut self, rhs: Self) {
        *self = self.or(rhs);
    }
}

impl BitAnd for SiftMeasMask {
    type Output = Self;

    #[inline]
    fn bitand(self, rhs: Self) -> Self::Output {
        self.and(rhs)
    }
}

impl BitAndAssign for SiftMeasMask {
    #[inline]
    fn bitand_assign(&mut self, rhs: Self) {
        *self = self.and(rhs);
    }
}

impl Not for SiftMeasMask {
    type Output = Self;

    #[inline]
    fn not(self) -> Self::Output {
        let [lo, hi] = self.w;
        Self { w: [!lo, !hi] }
    }
}

/// Ascending set-bit iterator over a `SiftMeasMask`.
#[derive(Copy, Clone, Debug)]
pub struct MeasMaskIter {
    rem: SiftMeasMask,
}

impl Iterator for MeasMaskIter {
    type Item = u32;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        self.rem.next_bit()
    }
}

impl IntoIterator for SiftMeasMask {
    type Item = u32;
    type IntoIter = MeasMaskIter;

    #[inline]
    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}
