//! Zero-cost borrowed view types over C-ABI vector, selection, and pipe structs.
//!
//! Constructing a view from a raw C-ABI struct is the `unsafe` trust boundary;
//! all slice accessors and element queries on the resulting view are safe Rust.

use crate::abi::vec::{CSiftBatchSel, CSiftGranuleDict, CSiftStrView, CSiftVec, SVEC_BOOL, SVEC_DICT32, SVEC_I32};
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_vec::VEC_LEN;
pub use sift_vec::sel_iter::SelActiveIter;
use sift_vec::sel_iter::copy_active_mask;

#[cfg(feature = "host-pg")]
use crate::abi::spec::{CSiftAggExt, CSiftAggPipe, CSiftAggPipeGate, CSiftAggSpec};
#[cfg(feature = "host-pg")]
use crate::shared::plan::abi_star::CSiftStarDim;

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

/// A batch can omit columns for aggregates such as count(*).
#[derive(Clone, Copy, Debug)]
pub struct BatchColumns<'a> {
    columns: &'a [*mut CSiftVec],
    rows: usize,
}
impl<'a> BatchColumns<'a> {
    /// # Safety
    /// Each present vector and its data cover the batch rows and stay shared for 'a.
    pub unsafe fn new(columns: &'a [*mut CSiftVec], rows: usize) -> Self {
        Self { columns, rows }
    }

    pub fn column(self, i: usize) -> Result<VecView<'a>, sift_host::SiftError> {
        // SAFETY: the batch owns the vector and all its lanes for the duration of the view.
        unsafe {
            let raw = self
                .columns
                .get(i)
                .and_then(|p| p.as_ref())
                .ok_or_else(|| sift_host::SiftError::invariant("missing group input column"))?;
            Ok(VecView::with_len(raw, self.rows))
        }
    }

    pub fn keys(self, indices: &[i32]) -> Result<GroupKeyColumns<'a>, sift_host::SiftError> {
        let Some((&first, rest)) = indices.split_first() else {
            return Err(sift_host::SiftError::invariant("missing group key"));
        };
        if indices.len() > crate::consts::SIFT_PACK_MAX_KEYS {
            return Err(sift_host::SiftError::invariant("too many compact group keys"));
        }
        let mut keys = [self.column(first as usize)?; crate::consts::SIFT_PACK_MAX_KEYS];
        for (slot, &index) in keys[1..indices.len()].iter_mut().zip(rest) {
            *slot = self.column(index as usize)?;
        }
        Ok(GroupKeyColumns { keys, len: indices.len() })
    }
}
#[derive(Debug)]
pub struct GroupKeyColumns<'a> {
    keys: [VecView<'a>; crate::consts::SIFT_PACK_MAX_KEYS],
    len: usize,
}
impl<'a> GroupKeyColumns<'a> {
    pub fn columns(&self) -> &[VecView<'a>] {
        &self.keys[..self.len]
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
        Self { raw, len: raw.len() }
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
        self.raw.ty()
    }

    #[inline]
    pub const fn all_valid(&self) -> bool {
        self.raw.all_valid || self.raw.valid_mut_ptr().is_null()
    }

    #[inline]
    fn bitmap(&self, nan: bool) -> Option<&'a [u64]> {
        let ptr = if nan { self.raw.nan_ptr() } else { self.raw.valid_mut_ptr().cast_const() };
        (!ptr.is_null() && self.len > 0).then(|| unsafe { opt_slice(ptr, self.len.div_ceil(64)) })
    }

    #[inline]
    pub fn valid(&self) -> Option<&'a [u64]> {
        (!self.raw.all_valid).then(|| self.bitmap(false)).flatten()
    }

    #[inline]
    pub fn valid_raw(&self) -> Option<&'a [u64]> {
        self.bitmap(false)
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
        self.bitmap(true)
    }

    #[inline]
    pub fn is_nan(&self, r: usize) -> bool {
        self.nan().is_some_and(|words| ((words[r >> 6] >> (r & 63)) & 1) != 0)
    }

    #[inline]
    pub fn nan_word(&self, w: usize, mask: u64) -> u64 {
        self.nan().map_or(0, |words| words[w] & mask)
    }

    #[inline]
    pub fn slice<T: Copy>(&self) -> &'a [T] {
        unsafe {
            {
                let ptr: *const T = self.raw.data_mut_ptr().cast();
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
        if self.raw.dict_ptr().is_null() {
            None
        } else {
            Some(unsafe { DictView::new(&*self.raw.dict_ptr().cast::<CSiftGranuleDict>()) })
        }
    }

    #[inline]
    pub fn int_at(&self, r: usize) -> i64 {
        match self.raw.ty() {
            SVEC_I32 => i64::from(self.i32s()[r]),
            SVEC_BOOL => i64::from(self.u8s()[r]),
            _ => self.i64s()[r],
        }
    }

    #[inline]
    pub fn str_at(&self, r: usize) -> &'a [u8] {
        if self.raw.ty() == SVEC_DICT32 {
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
        let len = raw.len();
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
        VecView { raw: self.raw, len: self.len }
    }

    #[inline]
    pub fn slice_mut<T: Copy>(&mut self) -> &mut [T] {
        unsafe {
            {
                let ptr: *mut T = self.raw.data_mut_ptr().cast();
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
    pub fn u64s_mut(&mut self) -> &mut [u64] {
        self.slice_mut::<u64>()
    }

    #[inline]
    pub fn i128s_mut(&mut self) -> &mut [i128] {
        self.slice_mut::<i128>()
    }

    #[inline]
    pub fn valid_mut(&mut self) -> Option<&mut [u64]> {
        if self.raw.valid_mut_ptr().is_null() || self.len == 0 {
            None
        } else {
            Some(unsafe { opt_slice_mut(self.raw.valid_mut_ptr(), self.len.div_ceil(64)) })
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
        copy_active_mask(&self.raw.mask, self.n_raw(), out)
    }

    /// Iterates active row indices in ascending order.
    #[inline]
    pub fn iter_active(&self) -> SelActiveIter<'a> {
        SelActiveIter::from_parts(
            self.raw.has_sel,
            self.raw.all_active,
            self.n_raw(),
            self.n_active(),
            &self.raw.sel,
            &self.raw.mask,
        )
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
        if self.raw.nslots > 0 { self.raw.nslots as usize } else { 0 }
    }

    #[inline]
    pub const fn nfact(&self) -> usize {
        if self.raw.nfact > 0 { self.raw.nfact as usize } else { 0 }
    }

    #[inline]
    pub const fn ndims(&self) -> usize {
        if self.raw.ndims > 0 { self.raw.ndims as usize } else { 0 }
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
        let n = self.spec().map_or(0, |s| s.keys.len());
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
}
