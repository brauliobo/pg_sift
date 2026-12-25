//! Core columnar primitives: `BitMask2048`, `Validity`, `NanMask`, `Num256`, `Uuid16`,
//! `Interval16`, `PgDatum`, `VariantExcStream`, `ArrayLayout`, and `AggBudget`.

use std::cmp::Ordering;

use sift_simd::{bits, popcount_u64};

/// Maximum rows in one execution batch (`SIFT_VEC_LEN`).
pub const VEC_LEN: usize = 2048;
/// Number of 64-bit words in a 2048-row bitmap (`SIFT_VEC_WORDS`).
pub const VEC_WORDS: usize = VEC_LEN / 64;
/// SIMD alignment in bytes (`SIFT_VEC_ALIGN`).
pub const VEC_ALIGN: usize = 64;
/// Trailing readable padding bytes for SIMD loads (`SIFT_VEC_PAD`).
pub const VEC_PAD: usize = 64;
/// Extra entries past `VEC_LEN` in selection vectors (`SIFT_SEL_SLACK`).
pub const SEL_SLACK: usize = 8;
/// Maximum rows in a Format 2 granule (`SIFT_GRAN_ROWS`).
pub const GRAN_ROWS: usize = 8192;

/// Element kind constants for shredded array-of-object members (`src/agg/vec.h`).
pub const ELEM_KIND_ABSENT: i64 = 0;
pub const ELEM_KIND_VALUE: i64 = 1;
pub const ELEM_KIND_JNULL: i64 = 7;

/// Number of 64-bit words needed to cover `n_raw` rows.
#[inline]
pub const fn vec_word_count(n_raw: u16) -> usize {
    (n_raw as usize).div_ceil(64)
}

/// Bitmask with the low `n_raw & 63` bits set (or `u64::MAX` when divisible by 64).
#[inline]
pub const fn tail_word_mask(n_raw: u16) -> u64 {
    let rem = (n_raw as usize) & 63;
    if rem == 0 {
        u64::MAX
    } else {
        (1u64 << rem) - 1
    }
}

/// 64-byte aligned 2048-bit row mask. Invariant: bits `>= len` are zero.
#[repr(C, align(64))]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BitMask2048 {
    pub words: [u64; VEC_WORDS],
}

impl Default for BitMask2048 {
    fn default() -> Self {
        Self::ZERO
    }
}

impl BitMask2048 {
    pub const ZERO: Self = Self {
        words: [0u64; VEC_WORDS],
    };

    /// Creates a mask with all bits in `0..n_raw` set and all bits `>= n_raw` cleared.
    pub fn all_set(n_raw: u16) -> Self {
        let mut out = Self::ZERO;
        let clamped = usize::from(n_raw).min(VEC_LEN);
        let nw = clamped.div_ceil(64);
        if nw > 0 {
            for w in &mut out.words[..nw - 1] {
                *w = u64::MAX;
            }
            out.words[nw - 1] = tail_word_mask(clamped as u16);
        }
        out
    }

    /// Clears all bits at or above `n_raw`.
    pub fn mask_tail(&mut self, n_raw: u16) {
        let clamped = usize::from(n_raw).min(VEC_LEN);
        let nw = clamped.div_ceil(64);
        if nw > 0 && (clamped & 63) != 0 {
            self.words[nw - 1] &= tail_word_mask(clamped as u16);
        }
        for w in &mut self.words[nw..] {
            *w = 0;
        }
    }

    #[inline]
    pub fn get(&self, row: usize) -> bool {
        debug_assert!(row < VEC_LEN);
        if row >= VEC_LEN {
            return false;
        }
        ((self.words[row >> 6] >> (row & 63)) & 1) != 0
    }

    #[inline]
    pub fn set(&mut self, row: usize) {
        debug_assert!(row < VEC_LEN);
        if row < VEC_LEN {
            self.words[row >> 6] |= 1u64 << (row & 63);
        }
    }

    #[inline]
    pub fn clear(&mut self, row: usize) {
        debug_assert!(row < VEC_LEN);
        if row < VEC_LEN {
            self.words[row >> 6] &= !(1u64 << (row & 63));
        }
    }

    #[inline]
    pub fn popcount(&self) -> u16 {
        bits::bits_count(&self.words) as u16
    }

    #[inline]
    pub fn popcount_prefix(&self, n_raw: u16) -> u16 {
        let clamped = usize::from(n_raw).min(VEC_LEN);
        let nw = clamped.div_ceil(64);
        if nw == 0 {
            return 0;
        }
        let mut total = bits::bits_count(&self.words[..nw - 1]);
        total += u64::from(popcount_u64(
            self.words[nw - 1] & tail_word_mask(clamped as u16),
        ));
        total as u16
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.words.iter().all(|&w| w == 0)
    }

    pub fn bitand_assign(&mut self, rhs: &Self, n_raw: u16) -> u16 {
        let clamped = usize::from(n_raw).min(VEC_LEN);
        let nw = clamped.div_ceil(64);
        let mut dst = [0u64; VEC_WORDS];
        bits::bits_and(&mut dst[..nw], &self.words[..nw], &rhs.words[..nw]);
        self.words = dst;
        self.mask_tail(clamped as u16);
        self.popcount_prefix(clamped as u16)
    }

    pub fn bitor_assign(&mut self, rhs: &Self, n_raw: u16) {
        let clamped = usize::from(n_raw).min(VEC_LEN);
        let nw = clamped.div_ceil(64);
        let mut dst = [0u64; VEC_WORDS];
        bits::bits_or(&mut dst[..nw], &self.words[..nw], &rhs.words[..nw]);
        self.words[..nw].copy_from_slice(&dst[..nw]);
        self.mask_tail(clamped as u16);
    }

    pub fn andnot_assign(&mut self, del: &Self, n_raw: u16) -> u16 {
        let clamped = usize::from(n_raw).min(VEC_LEN);
        let nw = clamped.div_ceil(64);
        let mut dst = [0u64; VEC_WORDS];
        bits::bits_andnot(&mut dst[..nw], &self.words[..nw], &del.words[..nw]);
        self.words = dst;
        self.mask_tail(clamped as u16);
        self.popcount_prefix(clamped as u16)
    }

    /// Materializes strictly increasing row indices into `sel` via SIMD `mask_to_sel16`.
    pub fn to_sel16(&self, n_raw: u16, sel: &mut [u16]) -> u16 {
        bits::mask_to_sel16(sel, &self.words, n_raw.min(VEC_LEN as u16))
    }

    /// Iterates set bit indices in ascending order up to `n_raw`.
    pub fn iter_ones(&self, n_raw: u16) -> BitMaskIter<'_> {
        let clamped = usize::from(n_raw).min(VEC_LEN);
        let nw = clamped.div_ceil(64);
        let first = if nw > 0 {
            self.words[0]
                & if nw == 1 {
                    tail_word_mask(clamped as u16)
                } else {
                    u64::MAX
                }
        } else {
            0
        };
        BitMaskIter {
            words: &self.words,
            nw,
            tail: tail_word_mask(clamped as u16),
            word_idx: 0,
            cur: first,
        }
    }
}

/// Ascending iterator over set row indices in a `BitMask2048`.
#[derive(Clone, Debug)]
pub struct BitMaskIter<'a> {
    words: &'a [u64; VEC_WORDS],
    nw: usize,
    tail: u64,
    word_idx: usize,
    cur: u64,
}

impl Iterator for BitMaskIter<'_> {
    type Item = u16;

    #[inline]
    fn next(&mut self) -> Option<u16> {
        while self.cur == 0 {
            self.word_idx += 1;
            if self.word_idx >= self.nw {
                return None;
            }
            let mask = if self.word_idx + 1 == self.nw {
                self.tail
            } else {
                u64::MAX
            };
            self.cur = self.words[self.word_idx] & mask;
        }
        let tz = self.cur.trailing_zeros() as u16;
        self.cur &= self.cur - 1;
        Some((self.word_idx as u16) * 64 + tz)
    }
}

/// Column validity: avoids nullable raw pointer checks on hot paths.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Validity<'a> {
    AllValid,
    Bitmap(&'a [u64; VEC_WORDS]),
}

impl<'a> Validity<'a> {
    #[inline]
    pub fn is_valid(&self, row: usize) -> bool {
        match self {
            Self::AllValid => true,
            Self::Bitmap(words) => ((words[row >> 6] >> (row & 63)) & 1) != 0,
        }
    }

    #[inline]
    pub fn word(&self, w: usize) -> u64 {
        match self {
            Self::AllValid => u64::MAX,
            Self::Bitmap(words) => words[w],
        }
    }

    #[inline]
    pub fn as_slice(&self) -> Option<&'a [u64]> {
        match self {
            Self::AllValid => None,
            Self::Bitmap(words) => Some(words.as_slice()),
        }
    }

    pub fn to_owned_mask(&self) -> Option<Box<BitMask2048>> {
        match self {
            Self::AllValid => None,
            Self::Bitmap(words) => Some(Box::new(BitMask2048 { words: **words })),
        }
    }
}

/// Optional NaN bitmap for scaled numeric vectors (`valid[r] == 0` when `nan[r] == 1`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NanMask<'a> {
    None,
    Bitmap(&'a [u64; VEC_WORDS]),
}

impl<'a> NanMask<'a> {
    #[inline]
    pub fn is_nan(&self, row: usize) -> bool {
        match self {
            Self::None => false,
            Self::Bitmap(words) => ((words[row >> 6] >> (row & 63)) & 1) != 0,
        }
    }

    #[inline]
    pub fn word(&self, w: usize) -> u64 {
        match self {
            Self::None => 0,
            Self::Bitmap(words) => words[w],
        }
    }

    #[inline]
    pub const fn is_present(&self) -> bool {
        matches!(self, Self::Bitmap(_))
    }

    pub fn to_owned_mask(&self) -> Option<Box<BitMask2048>> {
        match self {
            Self::None => None,
            Self::Bitmap(words) => Some(Box::new(BitMask2048 { words: **words })),
        }
    }
}

/// Per-cell tri-state matching `SIFT_CELL_STATE_*` in `src/agg/batch.h`.
#[repr(u8)]
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum CellState {
    Null = 0,
    Value = 1,
    Nan = 2,
}

/// Signed 192/256-bit two's complement integer (`SiftI256`), little-endian limbs.
#[repr(C, align(16))]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
pub struct Num256(pub [u64; 4]);

impl Num256 {
    pub const ZERO: Self = Self([0; 4]);

    #[inline]
    pub const fn from_i64(x: i64) -> Self {
        let sign = (x >> 63) as u64;
        Self([x as u64, sign, sign, sign])
    }

    #[inline]
    pub const fn from_i128(x: i128) -> Self {
        let lo = x as u64;
        let hi = (x >> 64) as u64;
        let sign = (x >> 127) as u64;
        Self([lo, hi, sign, sign])
    }

    #[inline]
    pub const fn from_i192(l0: u64, l1: u64, l2: i64) -> Self {
        let sign = (l2 >> 63) as u64;
        Self([l0, l1, l2 as u64, sign])
    }

    #[inline]
    pub const fn is_negative(&self) -> bool {
        (self.0[3] as i64) < 0
    }

    #[inline]
    pub const fn is_zero(&self) -> bool {
        (self.0[0] | self.0[1] | self.0[2] | self.0[3]) == 0
    }

    #[inline]
    pub const fn fits_i128(&self) -> bool {
        let sign = ((self.0[1] as i64) >> 63) as u64;
        self.0[2] == sign && self.0[3] == sign
    }

    #[inline]
    pub const fn to_i128(&self) -> Option<i128> {
        if self.fits_i128() {
            Some((((self.0[1] as u128) << 64) | (self.0[0] as u128)) as i128)
        } else {
            None
        }
    }

    pub const fn wrapping_neg(&self) -> Self {
        let mut out = [0u64; 4];
        let mut carry = 1u128;
        let mut i = 0;
        while i < 4 {
            let v = (!self.0[i]) as u128 + carry;
            out[i] = v as u64;
            carry = v >> 64;
            i += 1;
        }
        Self(out)
    }

    pub const fn checked_add(self, rhs: Self) -> Option<Self> {
        let mut out = [0u64; 4];
        let mut carry = 0u128;
        let mut i = 0;
        while i < 4 {
            let sum = (self.0[i] as u128) + (rhs.0[i] as u128) + carry;
            out[i] = sum as u64;
            carry = sum >> 64;
            i += 1;
        }
        let a_neg = self.is_negative();
        let b_neg = rhs.is_negative();
        let r_neg = (out[3] as i64) < 0;
        if a_neg == b_neg && r_neg != a_neg {
            None
        } else {
            Some(Self(out))
        }
    }
}

impl Ord for Num256 {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.0[3] as i64)
            .cmp(&(other.0[3] as i64))
            .then_with(|| self.0[2].cmp(&other.0[2]))
            .then_with(|| self.0[1].cmp(&other.0[1]))
            .then_with(|| self.0[0].cmp(&other.0[0]))
    }
}

impl PartialOrd for Num256 {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// 16-byte UUID stored big-endian in `(hi, lo)` so unsigned ordering matches PG `uuid`.
#[repr(C, align(16))]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub struct Uuid16 {
    pub hi: u64,
    pub lo: u64,
}

impl Uuid16 {
    #[inline]
    pub const fn from_bytes(b: [u8; 16]) -> Self {
        Self {
            hi: u64::from_be_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]),
            lo: u64::from_be_bytes([b[8], b[9], b[10], b[11], b[12], b[13], b[14], b[15]]),
        }
    }

    #[inline]
    pub const fn to_bytes(self) -> [u8; 16] {
        let h = self.hi.to_be_bytes();
        let l = self.lo.to_be_bytes();
        [
            h[0], h[1], h[2], h[3], h[4], h[5], h[6], h[7], l[0], l[1], l[2], l[3], l[4], l[5],
            l[6], l[7],
        ]
    }
}

/// PostgreSQL 16-byte `interval` (`SiftInterval16`).
#[repr(C, align(16))]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
pub struct Interval16 {
    pub time: i64,
    pub day: i32,
    pub month: i32,
}

/// Opaque PG `Datum` handle; never dereferenced in safe Rust.
#[repr(transparent)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
pub struct PgDatum(pub usize);

/// Metadata for a `ColData::Datum` column.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
pub struct PgTypeMeta {
    pub typid: u32,
    pub typlen: i16,
    pub typbyval: bool,
    pub collid: u32,
}

/// Variant exception kind (`SiftVariantKind`).
#[repr(u8)]
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum VariantKind {
    JsonbScalar = 0,
    NumSpecial = 1,
    JsonbDoc = 2,
}

/// Single exception entry sorted by `row_idx` (`SiftVariantExcEntry`, 8 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct VariantExcEntry {
    pub row_idx: u16,
    pub kind: u8,
    pub reserved: u8,
    pub payload_off: u32,
}

const _: () = assert!(core::mem::size_of::<VariantExcEntry>() == 8);

/// Borrowed granule exception stream (`SiftVariantExcStream`).
#[derive(Clone, Copy, Debug)]
pub struct VariantExcStream<'a> {
    pub exc_mask: &'a [u64],
    pub entries: &'a [VariantExcEntry],
    pub payload_buf: &'a [u8],
}

impl<'a> VariantExcStream<'a> {
    #[inline]
    pub fn n_entries(&self) -> usize {
        self.entries.len().saturating_sub(1)
    }

    #[inline]
    pub fn is_exception(&self, row: u16) -> bool {
        let w = (row as usize) >> 6;
        let b = (row as usize) & 63;
        self.exc_mask
            .get(w)
            .is_some_and(|&word| ((word >> b) & 1) != 0)
    }

    pub fn payload_at(&self, entry_idx: usize) -> Option<&'a [u8]> {
        let start = self.entries.get(entry_idx)?.payload_off as usize;
        let end = self.entries.get(entry_idx + 1)?.payload_off as usize;
        self.payload_buf.get(start..end)
    }
}

/// Borrowed array-of-elements layout (`SiftArrayLayout`).
#[derive(Clone, Copy, Debug)]
pub struct ArrayLayout<'a> {
    pub n_parents: u32,
    pub n_elems: u32,
    pub block_elem_off: &'a [u32],
    pub lengths: &'a [u32],
    pub offsets: &'a [u32],
}

/// Execution memory budget components (`SiftAggMemComp` in `src/agg/budget.h`).
#[repr(usize)]
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum AggMemComp {
    Group = 0,
    Dist = 1,
    Dim = 2,
    Decode = 3,
    Expr = 4,
    Spill = 5,
}

impl AggMemComp {
    pub const COUNT: usize = 6;
}

/// Unified execution memory budget mirroring `SiftAggBudget` (`src/agg/budget.h`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AggBudget {
    pub total: u64,
    pub reserved: u64,
    pub peak_total: u64,
    pub comp_cur: [u64; AggMemComp::COUNT],
    pub comp_peak: [u64; AggMemComp::COUNT],
}

impl AggBudget {
    pub const fn new(total: u64) -> Self {
        Self {
            total,
            reserved: 0,
            peak_total: 0,
            comp_cur: [0; AggMemComp::COUNT],
            comp_peak: [0; AggMemComp::COUNT],
        }
    }

    #[inline]
    pub const fn room(&self, self_bytes: u64) -> u64 {
        if self.total == u64::MAX {
            return u64::MAX;
        }
        let other = self.reserved.saturating_sub(self_bytes);
        self.total.saturating_sub(other)
    }

    #[inline]
    fn note(&mut self, c: AggMemComp) {
        let idx = c as usize;
        if self.comp_cur[idx] > self.comp_peak[idx] {
            self.comp_peak[idx] = self.comp_cur[idx];
        }
        if self.reserved > self.peak_total {
            self.peak_total = self.reserved;
        }
    }

    pub fn try_reserve(&mut self, c: AggMemComp, bytes: u64) -> bool {
        if bytes == 0 {
            return true;
        }
        if self.total != u64::MAX && (bytes > self.total || self.reserved > self.total - bytes) {
            return false;
        }
        self.comp_cur[c as usize] += bytes;
        self.reserved += bytes;
        self.note(c);
        true
    }

    pub fn reserve_force(&mut self, c: AggMemComp, bytes: u64) {
        if bytes == 0 {
            return;
        }
        self.comp_cur[c as usize] += bytes;
        self.reserved += bytes;
        self.note(c);
    }

    pub fn release(&mut self, c: AggMemComp, bytes: u64) {
        if bytes == 0 {
            return;
        }
        let idx = c as usize;
        let drop = bytes.min(self.comp_cur[idx]);
        self.comp_cur[idx] -= drop;
        self.reserved = self.reserved.saturating_sub(drop);
    }

    pub fn update(&mut self, c: AggMemComp, tracked: &mut u64, new_bytes: u64) {
        let old = *tracked;
        *tracked = new_bytes;
        if new_bytes > old {
            self.reserve_force(c, new_bytes - old);
        } else if old > new_bytes {
            self.release(c, old - new_bytes);
        }
    }
}
