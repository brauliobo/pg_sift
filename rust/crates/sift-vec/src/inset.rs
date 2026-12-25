//! Typed `IN` / `NOT IN` membership sets (`InSet`) and blocked-Bloom integer sets (`IntInSet`).
//!
//! Mirrors `src/agg/inset/{inset.h,filter.c}` and `SiftInSet` in `src/agg/filter/eval.{h,c}`,
//! supporting `i64`, `i32` (with dense LUT), `i128` (wide numeric + NaN), `f64`
//! (PG `-0.0`/NaN parity), `str`, and `dict32` sets with vectorized SIMD fast paths.

use sift_simd::agg as simd_agg;

use crate::float_ord::{f8_cmp, f8_total_cmp};
use crate::vec::{BitMask2048, ColData, ColVec, DictView, STRVIEW_INLINE_MAX, vec_word_count};

/// Threshold at or below which `IntInSet` searches sorted values / uses SIMD `in_set_i64`
/// (`SIFT_AGG_INSET_PLAIN = 16`).
pub const INSET_PLAIN_LIMIT: usize = 16;

/// Sentinel marking an empty slot in `IntInSet`'s open-addressed hash table (`SIFT_AGG_INSET_EMPTY`).
pub const INSET_EMPTY_SENTINEL: i64 = i64::MIN;

/// Maximum span for dense `i32` LUT evaluation (`4096`, matching `src/agg/filter/eval.c`).
pub const INSET_DENSE_LUT_MAX_SPAN: u64 = 4096;

/// Maximum dictionary entries eligible for `Dict32` LUT evaluation (`4096`).
pub const INSET_DICT_LUT_MAX: usize = 4096;

/// Maximum words in `IntInSet`'s cache-resident blocked Bloom filter (2048 * 8 = 16 KiB).
const BLOOM_MAX_WORDS: usize = 2048;

#[inline]
const fn inset_mix(v: i64) -> u64 {
    let mut z = (v as u64).wrapping_add(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

#[inline]
const fn bloom_bits(h: u64) -> u64 {
    (1u64 << (h >> 58)) | (1u64 << ((h >> 52) & 63))
}

#[inline]
const fn table_slot(h: u64, mask: usize) -> usize {
    ((h >> 16) as usize) & mask
}

#[inline]
fn hash_bytes_u32(bytes: &[u8]) -> u32 {
    let crc = simd_agg::crc32c(bytes);
    (simd_agg::hash1(u64::from(crc) ^ ((bytes.len() as u64) << 32)) >> 32) as u32
}

#[inline]
fn hash_i128_u32(v: i128) -> u32 {
    let lo = v as u64;
    let hi = (v >> 64) as u64;
    (simd_agg::hash1(simd_agg::hash1(lo).rotate_left(5) ^ hi) >> 32) as u32
}

#[inline]
fn hash_f64_pg_u32(v: f64) -> u32 {
    if v.is_nan() {
        return 0;
    }
    let canon = if v == 0.0 { 0.0f64 } else { v };
    (simd_agg::hash1(canon.to_bits()) >> 32) as u32
}

/// High-performance `i64` membership set matching `SiftAggInSet` (`src/agg/inset/`):
/// - Range check `[vmin, vmax]`
/// - `<= 16` values: sorted binary search & SIMD `sift_simd::agg::in_set_i64`
/// - `> 16` values: 2-bit-per-word blocked Bloom filter (<= 16 KiB) + open-addressed table
///   with `i64::MIN` sentinel and `has_empty` flag.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct IntInSet {
    vals: Vec<i64>,
    vmin: i64,
    vmax: i64,
    bloom: Option<Vec<u64>>,
    bloom_mask: usize,
    table: Option<Vec<i64>>,
    table_mask: usize,
    has_empty: bool,
}

impl IntInSet {
    /// Builds an `IntInSet` from unsorted/possibly-duplicated `i64` values.
    /// If `max_table_bytes` is `Some(limit)` and the hash table would exceed `limit`,
    /// skips building the index and falls back to sorted binary search (matching `work_mem` cap).
    pub fn build(values: &[i64], max_table_bytes: Option<usize>) -> Self {
        let mut vals = values.to_vec();
        vals.sort_unstable();
        vals.dedup();
        let (vmin, vmax) = if vals.is_empty() {
            (i64::MAX, i64::MIN)
        } else {
            (vals[0], vals[vals.len() - 1])
        };

        let mut set = Self {
            vals,
            vmin,
            vmax,
            bloom: None,
            bloom_mask: 0,
            table: None,
            table_mask: 0,
            has_empty: false,
        };

        if set.vals.len() <= INSET_PLAIN_LIMIT {
            return set;
        }

        let mut words = 64usize;
        while words < set.vals.len() / 4 && words < BLOOM_MAX_WORDS {
            words <<= 1;
        }
        let mut cap = 32usize;
        while cap < set.vals.len().saturating_mul(2) {
            cap <<= 1;
        }
        let table_bytes = cap.saturating_mul(core::mem::size_of::<i64>());
        if max_table_bytes.is_some_and(|limit| table_bytes > limit) {
            return set;
        }

        let mut bloom = vec![0u64; words];
        let bloom_mask = words - 1;
        let mut table = vec![INSET_EMPTY_SENTINEL; cap];
        let table_mask = cap - 1;
        let mut has_empty = false;

        for &v in &set.vals {
            let h = inset_mix(v);
            bloom[(h as usize) & bloom_mask] |= bloom_bits(h);
            if v == INSET_EMPTY_SENTINEL {
                has_empty = true;
                continue;
            }
            let mut at = table_slot(h, table_mask);
            while table[at] != INSET_EMPTY_SENTINEL {
                at = (at + 1) & table_mask;
            }
            table[at] = v;
        }

        set.bloom = Some(bloom);
        set.bloom_mask = bloom_mask;
        set.table = Some(table);
        set.table_mask = table_mask;
        set.has_empty = has_empty;
        set
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.vals.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.vals.is_empty()
    }

    #[inline]
    pub fn values(&self) -> &[i64] {
        &self.vals
    }

    #[inline]
    pub const fn has_index(&self) -> bool {
        self.table.is_some()
    }

    /// Tests whether `v` is a member of this set (`member` in `src/agg/inset/filter.c`).
    #[inline]
    pub fn contains(&self, v: i64) -> bool {
        if v < self.vmin || v > self.vmax {
            return false;
        }
        let (Some(bloom), Some(table)) = (&self.bloom, &self.table) else {
            return self.vals.binary_search(&v).is_ok();
        };
        let h = inset_mix(v);
        let m = bloom_bits(h);
        if (bloom[(h as usize) & self.bloom_mask] & m) != m {
            return false;
        }
        if v == INSET_EMPTY_SENTINEL {
            return self.has_empty;
        }
        let mut at = table_slot(h, self.table_mask);
        while table[at] != INSET_EMPTY_SENTINEL {
            if table[at] == v {
                return true;
            }
            at = (at + 1) & self.table_mask;
        }
        false
    }

    /// Filters active rows in `mask` in place, retaining only non-NULL rows of `col`
    /// whose value is in `self`. Returns the surviving active row count (`sift_agg_inset_filter`).
    pub fn filter_mask(&self, col: &ColVec<'_>, mask: &mut BitMask2048, n_raw: u16) -> u16 {
        let n = usize::from(n_raw.min(col.len));
        let nw = vec_word_count(n as u16);
        mask.mask_tail(n as u16);

        if self.is_empty() {
            *mask = BitMask2048::ZERO;
            return 0;
        }

        // Vectorized SIMD fast path for <= 16 values on I64 / Num64 without NaN mask.
        if self.vals.len() <= INSET_PLAIN_LIMIT
            && !col.data.nan_mask().is_present()
            && let ColData::I64(vals) | ColData::Num64 { vals, .. } = col.data
        {
            let mut tmp = BitMask2048::ZERO;
            simd_agg::in_set_i64(&mut tmp.words[..nw], &vals[..n], &self.vals);
            for w in 0..nw {
                mask.words[w] &= col.valid.word(w) & tmp.words[w];
            }
            mask.mask_tail(n as u16);
            return mask.popcount_prefix(n as u16);
        }

        for w in 0..nw {
            let mut bits = mask.words[w];
            let mut kept = 0u64;
            while bits != 0 {
                let tz = bits.trailing_zeros() as usize;
                let bit = 1u64 << tz;
                bits &= bits - 1;
                let row = w * 64 + tz;
                if let Some(v) = col.int_at(row)
                    && self.contains(v)
                {
                    kept |= bit;
                }
            }
            mask.words[w] = kept;
        }
        mask.popcount_prefix(n as u16)
    }
}

/// Dense byte lookup table for narrow-span `i32` IN-sets (`span < 4096`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DenseI32Lut {
    pub base: i32,
    pub lut: Vec<u8>,
}

impl DenseI32Lut {
    pub fn try_build(sorted_vals: &[i32]) -> Option<Self> {
        let (&first, &last) = (sorted_vals.first()?, sorted_vals.last()?);
        let span = (i64::from(last) - i64::from(first)) as u64;
        if span >= INSET_DENSE_LUT_MAX_SPAN {
            return None;
        }
        let mut lut = vec![0u8; (span as usize) + 1];
        for &x in sorted_vals {
            let idx = (i64::from(x) - i64::from(first)) as usize;
            lut[idx] = 1;
        }
        Some(Self { base: first, lut })
    }

    #[inline]
    pub fn contains(&self, x: i32) -> bool {
        let off = (x as u32).wrapping_sub(self.base as u32) as usize;
        self.lut.get(off).is_some_and(|&b| b != 0)
    }
}

/// Typed `IN` / `NOT IN` set for `FilterClause` (`SiftInSet` in `src/agg/filter/eval.h`).
#[derive(Clone, Debug)]
pub enum InSet {
    I64 {
        inner: IntInSet,
        has_null: bool,
        has_nan: bool,
    },
    I32 {
        sorted: Vec<i32>,
        lut: Option<DenseI32Lut>,
        wide_index: Option<IntInSet>,
        has_null: bool,
    },
    I128 {
        sorted: Vec<i128>,
        lookup: Option<Vec<u32>>,
        mask: usize,
        has_null: bool,
        has_nan: bool,
    },
    F64 {
        sorted: Vec<f64>,
        lookup: Option<Vec<u32>>,
        mask: usize,
        has_null: bool,
        has_nan: bool,
    },
    Str {
        values: Vec<Vec<u8>>,
        lookup: Option<Vec<u32>>,
        mask: usize,
        has_null: bool,
    },
    Dict32 {
        codes: Vec<u32>,
        bitset: Vec<u64>,
        has_null: bool,
    },
}

impl InSet {
    pub fn from_i64(values: &[i64], has_null: bool) -> Self {
        Self::I64 {
            inner: IntInSet::build(values, None),
            has_null,
            has_nan: false,
        }
    }

    pub fn from_i64_with_nan(values: &[i64], has_null: bool, has_nan: bool) -> Self {
        Self::I64 {
            inner: IntInSet::build(values, None),
            has_null,
            has_nan,
        }
    }

    pub fn from_i32(values: &[i32], has_null: bool) -> Self {
        let mut sorted = values.to_vec();
        sorted.sort_unstable();
        sorted.dedup();
        let lut = DenseI32Lut::try_build(&sorted);
        let wide_index = if lut.is_none() && sorted.len() > INSET_PLAIN_LIMIT {
            let widened: Vec<i64> = sorted.iter().map(|&x| i64::from(x)).collect();
            Some(IntInSet::build(&widened, None))
        } else {
            None
        };
        Self::I32 {
            sorted,
            lut,
            wide_index,
            has_null,
        }
    }

    pub fn from_i128(values: &[i128], has_null: bool, has_nan: bool) -> Self {
        let mut sorted = values.to_vec();
        sorted.sort_unstable();
        sorted.dedup();
        let (lookup, mask) = build_open_table(&sorted, |&v| hash_i128_u32(v));
        Self::I128 {
            sorted,
            lookup,
            mask,
            has_null,
            has_nan,
        }
    }

    pub fn from_f64(values: &[f64], has_null: bool) -> Self {
        let mut has_nan = false;
        let mut sorted: Vec<f64> = Vec::with_capacity(values.len());
        for &x in values {
            if x.is_nan() {
                has_nan = true;
            } else {
                sorted.push(if x == 0.0 { 0.0 } else { x });
            }
        }
        sorted.sort_by(|&a, &b| f8_total_cmp(a, b));
        sorted.dedup_by(|a, b| f8_cmp(*a, *b) == 0);
        if has_nan {
            sorted.push(f64::NAN);
        }

        let (lookup, mask) = build_open_table(&sorted, |&v| hash_f64_pg_u32(v));
        Self::F64 {
            sorted,
            lookup,
            mask,
            has_null,
            has_nan,
        }
    }

    pub fn from_bytes<B: AsRef<[u8]>>(raw: &[B], has_null: bool) -> Self {
        let mut values: Vec<Vec<u8>> = raw.iter().map(|b| b.as_ref().to_vec()).collect();
        values.sort_by(|a, b| a.len().cmp(&b.len()).then_with(|| a.cmp(b)));
        values.dedup();
        let (lookup, mask) = build_open_table(&values, |v| hash_bytes_u32(v));
        Self::Str {
            values,
            lookup,
            mask,
            has_null,
        }
    }

    pub fn from_dict_codes(raw: &[u32], has_null: bool) -> Self {
        let mut codes = raw.to_vec();
        codes.sort_unstable();
        codes.dedup();
        let max_code = codes.last().copied().unwrap_or(0) as usize;
        let bitset = if codes.is_empty() || max_code > 65_535 {
            Vec::new()
        } else {
            let mut bs = vec![0u64; (max_code >> 6) + 1];
            for &c in &codes {
                let ci = c as usize;
                bs[ci >> 6] |= 1u64 << (ci & 63);
            }
            bs
        };
        Self::Dict32 {
            codes,
            bitset,
            has_null,
        }
    }

    /// Number of distinct non-NULL elements in the set.
    pub fn len(&self) -> usize {
        match self {
            Self::I64 { inner, .. } => inner.len(),
            Self::I32 { sorted, .. } => sorted.len(),
            Self::I128 { sorted, .. } => sorted.len(),
            Self::F64 { sorted, .. } => sorted.len(),
            Self::Str { values, .. } => values.len(),
            Self::Dict32 { codes, .. } => codes.len(),
        }
    }

    /// True if the set contains zero distinct non-NULL elements.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// True if the set contains zero non-NULL elements AND no NULL element.
    pub fn is_empty_array(&self) -> bool {
        self.is_empty() && !self.has_null() && !self.has_nan()
    }

    #[inline]
    pub const fn has_null(&self) -> bool {
        match self {
            Self::I64 { has_null, .. }
            | Self::I32 { has_null, .. }
            | Self::I128 { has_null, .. }
            | Self::F64 { has_null, .. }
            | Self::Str { has_null, .. }
            | Self::Dict32 { has_null, .. } => *has_null,
        }
    }

    #[inline]
    pub const fn has_nan(&self) -> bool {
        match self {
            Self::I64 { has_nan, .. } | Self::I128 { has_nan, .. } | Self::F64 { has_nan, .. } => {
                *has_nan
            }
            _ => false,
        }
    }

    #[inline]
    pub fn contains_i64(&self, v: i64) -> bool {
        match self {
            Self::I64 { inner, .. } => inner.contains(v),
            Self::I32 { .. } => i32::try_from(v).is_ok_and(|x| self.contains_i32(x)),
            Self::I128 { .. } => self.contains_i128(i128::from(v)),
            _ => false,
        }
    }

    #[inline]
    pub fn contains_i32(&self, v: i32) -> bool {
        match self {
            Self::I32 {
                sorted,
                lut,
                wide_index,
                ..
            } => {
                if let Some(l) = lut {
                    l.contains(v)
                } else if let Some(idx) = wide_index {
                    idx.contains(i64::from(v))
                } else {
                    sorted.binary_search(&v).is_ok()
                }
            }
            Self::I64 { inner, .. } => inner.contains(i64::from(v)),
            _ => false,
        }
    }

    #[inline]
    pub fn contains_i128(&self, v: i128) -> bool {
        let Self::I128 {
            sorted,
            lookup,
            mask,
            ..
        } = self
        else {
            return false;
        };
        if let Some(table) = lookup {
            probe_open_table(table, *mask, hash_i128_u32(v), |idx| sorted[idx] == v)
        } else {
            sorted.binary_search(&v).is_ok()
        }
    }

    #[inline]
    pub fn contains_f64(&self, v: f64) -> bool {
        let Self::F64 {
            sorted,
            lookup,
            mask,
            has_nan,
            ..
        } = self
        else {
            return false;
        };
        if v.is_nan() {
            return *has_nan;
        }
        if let Some(table) = lookup {
            probe_open_table(table, *mask, hash_f64_pg_u32(v), |idx| {
                f8_cmp(sorted[idx], v) == 0
            })
        } else {
            sorted.binary_search_by(|&x| f8_total_cmp(x, v)).is_ok()
        }
    }

    #[inline]
    pub fn contains_bytes(&self, bytes: &[u8]) -> bool {
        let Self::Str {
            values,
            lookup,
            mask,
            ..
        } = self
        else {
            return false;
        };
        if let Some(table) = lookup {
            probe_open_table(table, *mask, hash_bytes_u32(bytes), |idx| {
                values[idx].as_slice() == bytes
            })
        } else {
            values
                .binary_search_by(|v| {
                    v.len()
                        .cmp(&bytes.len())
                        .then_with(|| v.as_slice().cmp(bytes))
                })
                .is_ok()
        }
    }

    #[inline]
    pub fn contains_dict_code(&self, code: u32) -> bool {
        let Self::Dict32 { codes, bitset, .. } = self else {
            return false;
        };
        let ci = code as usize;
        if !bitset.is_empty() {
            bitset
                .get(ci >> 6)
                .is_some_and(|&w| ((w >> (ci & 63)) & 1) != 0)
        } else {
            codes.binary_search(&code).is_ok()
        }
    }

    /// Tests row `row` of `col` for membership in `self` (`sift_in_set_has_row`).
    pub fn contains_row(&self, col: &ColVec<'_>, row: usize) -> bool {
        if col.nan_at(row) {
            return self.has_nan();
        }
        if !col.valid_at(row) {
            return false;
        }
        match self {
            Self::I64 { .. } => col.int_at(row).is_some_and(|x| self.contains_i64(x)),
            Self::I32 { .. } => col
                .int_at(row)
                .and_then(|x| i32::try_from(x).ok())
                .is_some_and(|x| self.contains_i32(x)),
            Self::I128 { .. } => col.i128_at(row).is_some_and(|x| self.contains_i128(x)),
            Self::F64 { .. } => col.f64_at(row).is_some_and(|x| self.contains_f64(x)),
            Self::Str { .. } => {
                let mut buf = [0u8; STRVIEW_INLINE_MAX];
                col.str_at(row, &mut buf)
                    .is_some_and(|s| self.contains_bytes(s))
            }
            Self::Dict32 { .. } => match col.data {
                ColData::Dict32 { codes, .. } => {
                    codes.get(row).is_some_and(|&c| self.contains_dict_code(c))
                }
                _ => false,
            },
        }
    }

    /// Builds a per-code membership LUT for a `DictView` (`eval_dict32_lut` in `src/agg/filter/eval.c`).
    /// Returns `Some((lut, matches, first_match))` when `dict.len() <= 4096`.
    pub fn build_dict_lut(&self, dict: DictView<'_>) -> Option<(Vec<u8>, usize, u32)> {
        let n = dict.len();
        if n > INSET_DICT_LUT_MAX {
            return None;
        }
        let mut lut = vec![0u8; n];
        let mut matches = 0usize;
        let mut first = 0u32;
        for (c, slot) in lut.iter_mut().enumerate() {
            let hit = match self {
                Self::Str { .. } => dict.get(c as u32).is_some_and(|b| self.contains_bytes(b)),
                Self::Dict32 { .. } => self.contains_dict_code(c as u32),
                _ => return None,
            };
            if hit {
                *slot = 1;
                if matches == 0 {
                    first = c as u32;
                }
                matches += 1;
            }
        }
        Some((lut, matches, first))
    }

    /// Vectorized evaluation of `col IN self` / `col NOT IN self` into `out_mask`.
    /// Returns `Some(mask)` if handled by a vectorized fast path, or `None` to fall back
    /// to per-row evaluation.
    pub fn try_eval_vec(&self, col: &ColVec<'_>, n_raw: u16, negate: bool) -> Option<BitMask2048> {
        let n = usize::from(n_raw.min(col.len));
        let nw = vec_word_count(n as u16);

        if self.is_empty_array() {
            return Some(if negate {
                BitMask2048::all_set(n as u16)
            } else {
                BitMask2048::ZERO
            });
        }
        // SQL 3VL: `x NOT IN (..., NULL)` is never TRUE.
        if negate && self.has_null() {
            return Some(BitMask2048::ZERO);
        }
        if col.data.nan_mask().is_present() {
            return None;
        }

        match (self, col.data) {
            (Self::I64 { inner, .. }, ColData::I64(vals) | ColData::Num64 { vals, .. })
                if !inner.is_empty() && inner.len() <= INSET_PLAIN_LIMIT =>
            {
                let mut tmp = BitMask2048::ZERO;
                simd_agg::in_set_i64(&mut tmp.words[..nw], &vals[..n], inner.values());
                Some(finalize_pred_mask(tmp, col, n as u16, negate))
            }
            (Self::I32 { lut: Some(l), .. }, ColData::I32(vals)) => {
                let tmp = eval_lut_i32(&vals[..n], l.base, &l.lut);
                Some(finalize_pred_mask(tmp, col, n as u16, negate))
            }
            (Self::I64 { inner, .. }, ColData::I32(vals)) if !inner.is_empty() => {
                let mut i32_vals = Vec::new();
                for &x in inner.values() {
                    if let Ok(x32) = i32::try_from(x) {
                        i32_vals.push(x32);
                    }
                }
                if i32_vals.is_empty() {
                    let empty = BitMask2048::ZERO;
                    return Some(finalize_pred_mask(empty, col, n as u16, negate));
                }
                let l = DenseI32Lut::try_build(&i32_vals)?;
                let tmp = eval_lut_i32(&vals[..n], l.base, &l.lut);
                Some(finalize_pred_mask(tmp, col, n as u16, negate))
            }
            (Self::Str { .. } | Self::Dict32 { .. }, ColData::Dict32 { codes, dict }) => {
                let (lut, matches, first) = self.build_dict_lut(dict)?;
                if matches == 0 || matches == dict.len() {
                    let all_match = matches == dict.len() && matches > 0;
                    let tmp = if all_match {
                        BitMask2048::all_set(n as u16)
                    } else {
                        BitMask2048::ZERO
                    };
                    return Some(finalize_pred_mask(tmp, col, n as u16, negate));
                }
                let mut tmp = BitMask2048::ZERO;
                if matches == 1 {
                    let signed_codes: Vec<i32> = codes[..n].iter().map(|&c| c as i32).collect();
                    simd_agg::cmp_i32(
                        &mut tmp.words[..nw],
                        &signed_codes,
                        simd_agg::CmpOp::Eq,
                        first as i32,
                    );
                } else {
                    tmp = eval_lut_u32(&codes[..n], 0, &lut);
                }
                Some(finalize_pred_mask(tmp, col, n as u16, negate))
            }
            _ => None,
        }
    }
}

fn eval_lut_i32(vals: &[i32], base: i32, lut: &[u8]) -> BitMask2048 {
    let mut out = BitMask2048::ZERO;
    let nlut = lut.len();
    let base_u = base as u32;
    for (w, chunk) in vals.chunks(64).enumerate() {
        let mut word = 0u64;
        for (j, &v) in chunk.iter().enumerate() {
            let off = (v as u32).wrapping_sub(base_u) as usize;
            if off < nlut && lut[off] != 0 {
                word |= 1u64 << j;
            }
        }
        out.words[w] = word;
    }
    out
}

pub(crate) fn eval_lut_u32(vals: &[u32], base: u32, lut: &[u8]) -> BitMask2048 {
    let mut out = BitMask2048::ZERO;
    let nlut = lut.len();
    for (w, chunk) in vals.chunks(64).enumerate() {
        let mut word = 0u64;
        for (j, &v) in chunk.iter().enumerate() {
            let off = v.wrapping_sub(base) as usize;
            if off < nlut && lut[off] != 0 {
                word |= 1u64 << j;
            }
        }
        out.words[w] = word;
    }
    out
}

fn finalize_pred_mask(
    mut tmp: BitMask2048,
    col: &ColVec<'_>,
    n_raw: u16,
    negate: bool,
) -> BitMask2048 {
    let nw = vec_word_count(n_raw);
    for w in 0..nw {
        let raw = if negate { !tmp.words[w] } else { tmp.words[w] };
        tmp.words[w] = col.valid.word(w) & raw;
    }
    tmp.mask_tail(n_raw);
    tmp
}

fn build_open_table<T>(items: &[T], hash: impl Fn(&T) -> u32) -> (Option<Vec<u32>>, usize) {
    if items.len() <= INSET_PLAIN_LIMIT {
        return (None, 0);
    }
    let mut cap = 32usize;
    while cap < items.len() * 2 {
        cap <<= 1;
    }
    let mask = cap - 1;
    let mut table = vec![0u32; cap];
    for (i, item) in items.iter().enumerate() {
        let mut slot = (hash(item) as usize) & mask;
        while table[slot] != 0 {
            slot = (slot + 1) & mask;
        }
        table[slot] = (i + 1) as u32;
    }
    (Some(table), mask)
}

#[inline]
fn probe_open_table(
    table: &[u32],
    mask: usize,
    hash: u32,
    mut eq: impl FnMut(usize) -> bool,
) -> bool {
    let mut slot = (hash as usize) & mask;
    while table[slot] != 0 {
        if eq((table[slot] - 1) as usize) {
            return true;
        }
        slot = (slot + 1) & mask;
    }
    false
}
