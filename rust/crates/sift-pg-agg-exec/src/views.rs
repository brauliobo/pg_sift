//! Zero-cost borrowed view types over C-ABI vector, selection, and pipe structs.
//!
//! Constructing a view from a raw C-ABI struct is the `unsafe` trust boundary;
//! all slice accessors and element queries on the resulting view are safe Rust.

use crate::abi::vec::{
    CSiftBatchSel, CSiftGranuleDict, CSiftStrView, CSiftVec, SVEC_BOOL, SVEC_DICT32, SVEC_I32,
};
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_vec::VEC_LEN;

#[cfg(feature = "host-pg")]
use crate::abi::spec::{CSiftAggExt, CSiftAggPipe, CSiftAggPipeGate, CSiftAggSpec};
#[cfg(feature = "host-pg")]
use crate::shared::plan::abi_star::CSiftStarDim;
#[cfg(feature = "host-pg")]
use sift_vec::VEC_WORDS;

/// Borrowed view over a granule string dictionary (`CSiftGranuleDict`).
#[derive(Copy, Clone, Debug)]
pub struct DictView<'a> {
    off: &'a [u32],
    bytes: &'a [u8],
    n: u32,
}

impl<'a> DictView<'a> {
    /// Borrows `d`'s offset table and byte arena.
    ///
    /// # Safety
    /// `d.off` must be valid for `d.n + 1` elements and `d.bytes` valid for `d.off[d.n]` bytes.
    #[inline]
    pub unsafe fn new(d: &'a CSiftGranuleDict) -> Self {
        let n = d.n as usize;
        let off = unsafe { opt_slice(d.off, n + 1) };
        let total = off.get(n).copied().unwrap_or(0) as usize;
        let bytes = unsafe { opt_slice(d.bytes.cast::<u8>(), total) };
        Self { off, bytes, n: d.n }
    }

    #[inline]
    pub const fn n(&self) -> u32 {
        self.n
    }

    #[inline]
    pub const fn len(&self) -> usize {
        self.n as usize
    }

    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.n == 0
    }

    #[inline]
    pub const fn offsets(&self) -> &'a [u32] {
        self.off
    }

    #[inline]
    pub const fn bytes(&self) -> &'a [u8] {
        self.bytes
    }

    #[inline]
    pub fn entry(&self, code: usize) -> &'a [u8] {
        let start = self.off[code] as usize;
        let end = self.off[code + 1] as usize;
        &self.bytes[start..end]
    }
}

/// Zero-cost borrowed immutable view over a `CSiftVec`.
#[derive(Copy, Clone, Debug)]
pub struct VecView<'a> {
    raw: &'a CSiftVec,
    len: usize,
}

impl<'a> VecView<'a> {
    /// Creates a view using `raw.len` as the logical element count.
    ///
    /// # Safety
    /// `raw.data`, `raw.valid`, `raw.nan`, and `raw.dict` (when non-null) must be
    /// valid for `raw.len` elements of `raw.r#type`.
    #[inline]
    pub unsafe fn new(raw: &'a CSiftVec) -> Self {
        Self {
            raw,
            len: usize::from(raw.len),
        }
    }

    /// Creates a view with an explicit logical length `len`.
    ///
    /// # Safety
    /// `raw.data`, `raw.valid`, `raw.nan`, and `raw.dict` (when non-null) must be
    /// valid for `len` elements of `raw.r#type`.
    #[inline]
    pub unsafe fn with_len(raw: &'a CSiftVec, len: usize) -> Self {
        Self { raw, len }
    }

    #[inline]
    pub const fn raw(&self) -> &'a CSiftVec {
        self.raw
    }

    #[inline]
    pub const fn len(&self) -> usize {
        self.len
    }

    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    #[inline]
    pub const fn ty(&self) -> u32 {
        self.raw.r#type
    }

    #[inline]
    pub const fn all_valid(&self) -> bool {
        self.raw.all_valid || self.raw.valid.is_null()
    }

    #[inline]
    pub fn valid(&self) -> Option<&'a [u64]> {
        if self.raw.all_valid || self.raw.valid.is_null() || self.len == 0 {
            None
        } else {
            Some(unsafe { opt_slice(self.raw.valid, self.len.div_ceil(64)) })
        }
    }

    #[inline]
    pub fn valid_raw(&self) -> Option<&'a [u64]> {
        if self.raw.valid.is_null() || self.len == 0 {
            None
        } else {
            Some(unsafe { opt_slice(self.raw.valid, self.len.div_ceil(64)) })
        }
    }

    #[inline]
    pub fn is_valid(&self, r: usize) -> bool {
        match self.valid() {
            None => true,
            Some(words) => ((words[r >> 6] >> (r & 63)) & 1) != 0,
        }
    }

    #[inline]
    pub fn valid_word(&self, w: usize, mask: u64) -> u64 {
        match self.valid() {
            None => mask,
            Some(words) => words[w] & mask,
        }
    }

    #[inline]
    pub fn nan(&self) -> Option<&'a [u64]> {
        if self.raw.nan.is_null() || self.len == 0 {
            None
        } else {
            Some(unsafe { opt_slice(self.raw.nan, self.len.div_ceil(64)) })
        }
    }

    #[inline]
    pub fn is_nan(&self, r: usize) -> bool {
        self.nan()
            .is_some_and(|words| ((words[r >> 6] >> (r & 63)) & 1) != 0)
    }

    #[inline]
    pub fn nan_word(&self, w: usize, mask: u64) -> u64 {
        self.nan().map_or(0, |words| words[w] & mask)
    }

    #[inline]
    pub fn slice<T: Copy>(&self) -> &'a [T] {
        unsafe {
            {
                let ptr: *const T = self.raw.data.cast();
                opt_slice(ptr, self.len)
            }
        }
    }

    #[inline]
    pub fn i64s(&self) -> &'a [i64] {
        self.slice::<i64>()
    }

    #[inline]
    pub fn i32s(&self) -> &'a [i32] {
        self.slice::<i32>()
    }

    #[inline]
    pub fn f64s(&self) -> &'a [f64] {
        self.slice::<f64>()
    }

    #[inline]
    pub fn f32s(&self) -> &'a [f32] {
        self.slice::<f32>()
    }

    #[inline]
    pub fn u64s(&self) -> &'a [u64] {
        self.slice::<u64>()
    }

    #[inline]
    pub fn u32s(&self) -> &'a [u32] {
        self.slice::<u32>()
    }

    #[inline]
    pub fn u8s(&self) -> &'a [u8] {
        self.slice::<u8>()
    }

    #[inline]
    pub fn i128s(&self) -> &'a [i128] {
        self.slice::<i128>()
    }

    #[inline]
    pub fn usizes(&self) -> &'a [usize] {
        self.slice::<usize>()
    }

    #[inline]
    pub fn wide_raws(&self) -> &'a [[u64; 2]] {
        self.slice::<[u64; 2]>()
    }

    #[inline]
    pub fn strviews(&self) -> &'a [CSiftStrView] {
        self.slice::<CSiftStrView>()
    }

    #[inline]
    pub fn dict(&self) -> Option<DictView<'a>> {
        if self.raw.dict.is_null() {
            None
        } else {
            Some(unsafe { DictView::new(&*self.raw.dict.cast::<CSiftGranuleDict>()) })
        }
    }

    #[inline]
    pub fn int_at(&self, r: usize) -> i64 {
        match self.raw.r#type {
            SVEC_I32 => i64::from(self.i32s()[r]),
            SVEC_BOOL => i64::from(self.u8s()[r]),
            _ => self.i64s()[r],
        }
    }

    #[inline]
    pub fn str_at(&self, r: usize) -> &'a [u8] {
        if self.raw.r#type == SVEC_DICT32 {
            let code = self.u32s()[r] as usize;
            self.dict().map_or(&[], |d| d.entry(code))
        } else {
            let sv = &self.strviews()[r];
            unsafe { sv.as_bytes() }
        }
    }
}

/// Zero-cost borrowed mutable view over a `CSiftVec` for safe output filling.
#[derive(Debug)]
pub struct VecViewMut<'a> {
    raw: &'a mut CSiftVec,
    len: usize,
}

impl<'a> VecViewMut<'a> {
    /// Creates a mutable view using `raw.len` as the logical element count.
    ///
    /// # Safety
    /// `raw.data` and `raw.valid` (when non-null) must be exclusively writable for
    /// `raw.len` elements of `raw.r#type`.
    #[inline]
    pub unsafe fn new(raw: &'a mut CSiftVec) -> Self {
        let len = usize::from(raw.len);
        Self { raw, len }
    }

    /// Creates a mutable view with an explicit logical length `len`.
    ///
    /// # Safety
    /// `raw.data` and `raw.valid` (when non-null) must be exclusively writable for
    /// `len` elements of `raw.r#type`.
    #[inline]
    pub unsafe fn with_len(raw: &'a mut CSiftVec, len: usize) -> Self {
        Self { raw, len }
    }

    #[inline]
    pub const fn len(&self) -> usize {
        self.len
    }

    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    #[inline]
    pub const fn raw(&self) -> &CSiftVec {
        self.raw
    }

    #[inline]
    pub fn raw_mut(&mut self) -> &mut CSiftVec {
        self.raw
    }

    #[inline]
    pub fn as_view(&self) -> VecView<'_> {
        VecView {
            raw: self.raw,
            len: self.len,
        }
    }

    #[inline]
    pub fn slice_mut<T: Copy>(&mut self) -> &mut [T] {
        unsafe {
            {
                let ptr: *mut T = self.raw.data.cast();
                opt_slice_mut(ptr, self.len)
            }
        }
    }

    #[inline]
    pub fn i64s_mut(&mut self) -> &mut [i64] {
        self.slice_mut::<i64>()
    }

    #[inline]
    pub fn i32s_mut(&mut self) -> &mut [i32] {
        self.slice_mut::<i32>()
    }

    #[inline]
    pub fn f64s_mut(&mut self) -> &mut [f64] {
        self.slice_mut::<f64>()
    }

    #[inline]
    pub fn f32s_mut(&mut self) -> &mut [f32] {
        self.slice_mut::<f32>()
    }

    #[inline]
    pub fn u64s_mut(&mut self) -> &mut [u64] {
        self.slice_mut::<u64>()
    }

    #[inline]
    pub fn u32s_mut(&mut self) -> &mut [u32] {
        self.slice_mut::<u32>()
    }

    #[inline]
    pub fn u8s_mut(&mut self) -> &mut [u8] {
        self.slice_mut::<u8>()
    }

    #[inline]
    pub fn i128s_mut(&mut self) -> &mut [i128] {
        self.slice_mut::<i128>()
    }

    #[inline]
    pub fn strviews_mut(&mut self) -> &mut [CSiftStrView] {
        self.slice_mut::<CSiftStrView>()
    }

    #[inline]
    pub fn valid_mut(&mut self) -> Option<&mut [u64]> {
        if self.raw.valid.is_null() || self.len == 0 {
            None
        } else {
            Some(unsafe { opt_slice_mut(self.raw.valid, self.len.div_ceil(64)) })
        }
    }

    #[inline]
    pub fn set_valid(&mut self, r: usize, ok: bool) {
        if let Some(words) = self.valid_mut() {
            let bit = 1u64 << (r & 63);
            if ok {
                words[r >> 6] |= bit;
            } else {
                words[r >> 6] &= !bit;
            }
        }
    }
}

/// Zero-cost safe borrowed view over a `CSiftBatchSel`.
#[derive(Copy, Clone, Debug)]
pub struct SelView<'a> {
    raw: &'a CSiftBatchSel,
}

impl<'a> SelView<'a> {
    #[inline]
    pub const fn new(raw: &'a CSiftBatchSel) -> Self {
        Self { raw }
    }

    #[inline]
    pub const fn raw(&self) -> &'a CSiftBatchSel {
        self.raw
    }

    #[inline]
    pub const fn n_raw(&self) -> usize {
        let n = self.raw.n_raw as usize;
        if n > VEC_LEN { VEC_LEN } else { n }
    }

    #[inline]
    pub const fn n_active(&self) -> usize {
        let n = self.raw.n_active as usize;
        if n > VEC_LEN { VEC_LEN } else { n }
    }

    #[inline]
    pub const fn all_active(&self) -> bool {
        self.raw.all_active
    }

    #[inline]
    pub const fn has_sel(&self) -> bool {
        self.raw.has_sel
    }

    #[inline]
    pub const fn words(&self) -> usize {
        self.n_raw().div_ceil(64)
    }

    #[inline]
    pub fn mask(&self) -> &'a [u64] {
        &self.raw.mask[..self.words()]
    }

    #[inline]
    pub fn rows(&self) -> Option<&'a [u16]> {
        self.raw.has_sel.then(|| &self.raw.sel[..self.n_active()])
    }

    #[inline]
    pub fn is_active(&self, r: usize) -> bool {
        if self.raw.all_active {
            r < self.n_raw()
        } else {
            r < self.n_raw() && ((self.raw.mask[r >> 6] >> (r & 63)) & 1) != 0
        }
    }

    /// Copies the active bitmask (masked to `n_raw`) into `out`, zeroing trailing words.
    #[inline]
    pub fn copy_mask_to(&self, out: &mut [u64]) -> usize {
        let n_raw = self.n_raw();
        let words = n_raw.div_ceil(64).min(out.len());
        if words > 0 {
            out[..words].copy_from_slice(&self.raw.mask[..words]);
            let rem = n_raw & 63;
            if rem != 0 {
                out[words - 1] &= (1u64 << rem) - 1;
            }
        }
        if words < out.len() {
            out[words..].fill(0);
        }
        words
    }

    /// Iterates active row indices in ascending order.
    #[inline]
    pub fn iter_active(&self) -> SelActiveIter<'a> {
        if self.raw.has_sel {
            SelActiveIter::Sel {
                rows: &self.raw.sel[..self.n_active()],
                idx: 0,
            }
        } else if self.raw.all_active {
            SelActiveIter::Range {
                cur: 0,
                end: self.n_raw(),
            }
        } else {
            let n_raw = self.n_raw();
            let words = n_raw.div_ceil(64);
            let first = if words > 0 {
                let mut w = self.raw.mask[0];
                if words == 1 {
                    let rem = n_raw & 63;
                    if rem != 0 {
                        w &= (1u64 << rem) - 1;
                    }
                }
                w
            } else {
                0
            };
            SelActiveIter::Mask {
                mask: &self.raw.mask[..words],
                n_raw,
                word_idx: 0,
                word: first,
            }
        }
    }
}

/// Iterator over active row indices in a `SelView`.
#[derive(Clone, Debug)]
pub enum SelActiveIter<'a> {
    Sel {
        rows: &'a [u16],
        idx: usize,
    },
    Range {
        cur: usize,
        end: usize,
    },
    Mask {
        mask: &'a [u64],
        n_raw: usize,
        word_idx: usize,
        word: u64,
    },
}

impl Iterator for SelActiveIter<'_> {
    type Item = usize;

    #[inline]
    fn next(&mut self) -> Option<usize> {
        match self {
            Self::Sel { rows, idx } => {
                let r = *rows.get(*idx)?;
                *idx += 1;
                Some(usize::from(r))
            }
            Self::Range { cur, end } => {
                if *cur >= *end {
                    return None;
                }
                let r = *cur;
                *cur += 1;
                Some(r)
            }
            Self::Mask {
                mask,
                n_raw,
                word_idx,
                word,
            } => loop {
                if *word != 0 {
                    let bit = word.trailing_zeros() as usize;
                    *word &= *word - 1;
                    return Some((*word_idx << 6) | bit);
                }
                *word_idx += 1;
                if *word_idx >= mask.len() {
                    return None;
                }
                let mut next = mask[*word_idx];
                if *word_idx + 1 == mask.len() {
                    let rem = *n_raw & 63;
                    if rem != 0 {
                        next &= (1u64 << rem) - 1;
                    }
                }
                *word = next;
            },
        }
    }
}

/// Zero-cost borrowed view over `CSiftAggPipe`.
#[cfg(feature = "host-pg")]
#[derive(Copy, Clone, Debug)]
pub struct PipeView<'a> {
    raw: &'a CSiftAggPipe,
}

#[cfg(feature = "host-pg")]
impl<'a> PipeView<'a> {
    /// Creates a view over `raw`.
    ///
    /// # Safety
    /// Non-null pointers inside `raw` (`spec`, `gate`, `r#type`, `typlen`, `typbyval`,
    /// `key_slot`, `arg_slot`, `dim`) must be valid for the lifetime `'a`.
    #[inline]
    pub unsafe fn new(raw: &'a CSiftAggPipe) -> Self {
        Self { raw }
    }

    #[inline]
    pub const fn raw(&self) -> &'a CSiftAggPipe {
        self.raw
    }

    #[inline]
    pub fn spec(&self) -> Option<&'a CSiftAggSpec> {
        unsafe { self.raw.spec.as_ref() }
    }

    #[inline]
    pub fn gate(&self) -> Option<&'a CSiftAggPipeGate> {
        unsafe { self.raw.gate.as_ref() }
    }

    #[inline]
    pub fn ext(&self) -> Option<&'a CSiftAggExt> {
        self.spec().and_then(|s| unsafe { s.ext.as_ref() })
    }

    #[inline]
    pub const fn nslots(&self) -> usize {
        if self.raw.nslots > 0 {
            self.raw.nslots as usize
        } else {
            0
        }
    }

    #[inline]
    pub const fn nfact(&self) -> usize {
        if self.raw.nfact > 0 {
            self.raw.nfact as usize
        } else {
            0
        }
    }

    #[inline]
    pub const fn ndims(&self) -> usize {
        if self.raw.ndims > 0 {
            self.raw.ndims as usize
        } else {
            0
        }
    }

    #[inline]
    pub fn slot_types(&self) -> &'a [u32] {
        unsafe { opt_slice(self.raw.r#type, self.nslots()) }
    }

    #[inline]
    pub fn slot_typlens(&self) -> &'a [i16] {
        unsafe { opt_slice(self.raw.typlen, self.nslots()) }
    }

    #[inline]
    pub fn slot_typbyvals(&self) -> &'a [bool] {
        unsafe { opt_slice(self.raw.typbyval, self.nslots()) }
    }

    #[inline]
    pub fn key_slots(&self) -> &'a [i32] {
        let n = self.spec().map_or(0, |s| s.nkeys.max(0) as usize);
        unsafe { opt_slice(self.raw.key_slot, n) }
    }

    #[inline]
    pub fn arg_slots(&self, nvec: usize) -> &'a [i32] {
        unsafe { opt_slice(self.raw.arg_slot, nvec) }
    }

    #[inline]
    pub fn dim(&self, d: usize) -> Option<&'a CSiftStarDim> {
        self.raw.dim.get(d).and_then(|&p| unsafe { p.as_ref() })
    }

    #[inline]
    pub const fn batch_words() -> usize {
        VEC_WORDS
    }
}
