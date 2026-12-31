use core::ffi::{c_char, c_void};
use core::ptr;
use sift_abi::agg::{
    SVEC_BOOL, SVEC_DATUM, SVEC_DICT32, SVEC_F64, SVEC_I32, SVEC_I64, SVEC_INTERVAL, SVEC_NUM64, SVEC_NUM128, SVEC_UUID,
};
use sift_abi::ffi::{CSiftI128, CSiftInterval16};
use sift_pg_base::guard::opt_slice;
use sift_scope_plan::decl::{ScopeDecl, ScopeRelDecl};
use sift_vec::{SEL_SLACK, VEC_LEN, VEC_WORDS};
use std::ffi::CString;
/// C-ABI mirror of `SiftBatchSel` (`src/agg/planning.h`, `src/agg/vec.h`).
#[repr(C, align(64))]
#[derive(Copy, Clone, Debug)]
pub struct CSiftBatchSel {
    pub mask: [u64; VEC_WORDS],
    pub sel: [u16; VEC_LEN + SEL_SLACK],
    pub n_raw: u16,
    pub n_active: u16,
    pub all_active: bool,
    pub has_sel: bool,
}
sift_pg_base::from_zeros!(CSiftBatchSel);
/// Scalar metadata carried alongside [`CSiftVec`] buffers.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CSiftVecMeta {
    pub all_valid: bool,
    pub dense: bool,
    pub scale: i16,
    pub typid: u32,
    pub typlen: i16,
    pub typbyval: bool,
}
/// C-ABI mirror of `SiftVec` (`include/agg/vec.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftVec {
    pub data: *mut u8,
    pub valid: *mut u64,
    pub sel: *mut u16,
    pub len: u16,
    pub all_valid: bool,
    pub dense: bool,
    pub r#type: u32,
    pub scale: i16,
    pub dict: *const c_void,
    pub nan: *const u64,
    pub typid: u32,
    pub typlen: i16,
    pub typbyval: bool,
}
sift_pg_base::from_zeros!(CSiftVec);
impl CSiftVec {
    /// The first `rows` values, whose type the caller knows from `type`.
    ///
    /// # Safety
    /// `data` must hold `rows` initialized values of `T` for `'a`.
    #[inline]
    pub unsafe fn values<'a, T>(&self, rows: usize) -> &'a [T] {
        let data: *const T = self.data.cast();
        unsafe { sift_pg_base::guard::opt_slice(data, rows) }
    }
    #[inline]
    pub const fn empty_typed(ty: u32) -> Self {
        Self {
            r#type: ty,
            dense: true,
            typbyval: true,
            all_valid: false,
            len: 0,
            scale: 0,
            typid: 0,
            typlen: 0,
            data: ptr::null_mut(),
            valid: ptr::null_mut(),
            sel: ptr::null_mut(),
            dict: ptr::null(),
            nan: ptr::null(),
        }
    }

    /// Constructs a [`CSiftVec`] from its C-ABI buffers and logical element count.
    ///
    /// # Safety
    /// - When `len > 0` and `data` is non-null, `data` must point to at least `len` initialized
    ///   elements of the lane type tagged by `ty`, properly aligned for that type, and remain
    ///   valid for as long as this vector or any copy of it is read.
    /// - When `len > 0` and `valid` (or `nan`) is non-null, it must point to at least
    ///   `usize::from(len).div_ceil(64)` readable `u64` words for the same lifetime.
    /// - When `len > 0` and `sel` is non-null, `sel` must point to at least `len` readable `u16`
    ///   indices for the same lifetime.
    /// - When `dict` is non-null, it must point to a valid granule dictionary for the same lifetime.
    #[inline]
    #[allow(clippy::too_many_arguments)]
    pub const unsafe fn from_parts(
        ty: u32,
        len: u16,
        data: *mut u8,
        valid: *mut u64,
        sel: *mut u16,
        nan: *const u64,
        dict: *const c_void,
        meta: CSiftVecMeta,
    ) -> Self {
        Self {
            data,
            valid,
            sel,
            len,
            all_valid: meta.all_valid,
            dense: meta.dense,
            r#type: ty,
            scale: meta.scale,
            dict,
            nan,
            typid: meta.typid,
            typlen: meta.typlen,
            typbyval: meta.typbyval,
        }
    }

    #[inline]
    pub const fn len(&self) -> usize {
        self.len as usize
    }
    #[inline]
    pub const fn len_raw(&self) -> u16 {
        self.len
    }
    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }
    #[inline]
    pub const fn ty(&self) -> u32 {
        self.r#type
    }
    #[inline]
    pub const fn data_ptr(&self) -> *const u8 {
        self.data
    }
    #[inline]
    pub const fn data_mut_ptr(&self) -> *mut u8 {
        self.data
    }
    #[inline]
    pub const fn valid_ptr(&self) -> *const u64 {
        self.valid
    }
    #[inline]
    pub const fn valid_mut_ptr(&self) -> *mut u64 {
        self.valid
    }
    #[inline]
    pub const fn sel_ptr(&self) -> *const u16 {
        self.sel
    }
    #[inline]
    pub const fn sel_mut_ptr(&self) -> *mut u16 {
        self.sel
    }
    #[inline]
    pub const fn nan_ptr(&self) -> *const u64 {
        self.nan
    }
    #[inline]
    pub const fn dict_ptr(&self) -> *const c_void {
        self.dict
    }

    #[inline]
    fn slice_at<T>(&self, ptr: *const T, len: usize) -> &[T] {
        // SAFETY: `from_parts` guarantees the backing buffer is null or valid for `len` elements of `T`.
        unsafe { opt_slice(ptr, len) }
    }

    #[inline]
    pub fn valid_words(&self) -> Option<&[u64]> {
        if self.all_valid || self.valid.is_null() || self.len == 0 {
            None
        } else {
            Some(self.slice_at(self.valid, usize::from(self.len).div_ceil(64)))
        }
    }

    #[inline]
    pub fn valid_words_raw(&self) -> Option<&[u64]> {
        if self.valid.is_null() || self.len == 0 {
            None
        } else {
            Some(self.slice_at(self.valid, usize::from(self.len).div_ceil(64)))
        }
    }

    #[inline]
    pub fn nan_words(&self) -> Option<&[u64]> {
        if self.nan.is_null() || self.len == 0 {
            None
        } else {
            Some(self.slice_at(self.nan, usize::from(self.len).div_ceil(64)))
        }
    }

    #[inline]
    pub fn sel_slice(&self) -> Option<&[u16]> {
        if self.sel.is_null() || self.len == 0 { None } else { Some(self.slice_at(self.sel, self.len())) }
    }

    #[inline]
    pub fn is_valid(&self, r: usize) -> bool {
        match self.valid_words() {
            None => true,
            Some(words) => words.get(r >> 6).is_some_and(|&w| ((w >> (r & 63)) & 1) != 0),
        }
    }

    #[inline]
    pub fn is_nan(&self, r: usize) -> bool {
        self.nan_words().is_some_and(|words| words.get(r >> 6).is_some_and(|&w| ((w >> (r & 63)) & 1) != 0))
    }

    #[inline]
    pub fn bools(&self) -> Option<&[u8]> {
        (self.r#type == SVEC_BOOL).then(|| self.slice_at(self.data, self.len()))
    }

    #[inline]
    pub fn i32s(&self) -> Option<&[i32]> {
        (self.r#type == SVEC_I32).then(|| self.slice_at(self.data.cast(), self.len()))
    }

    #[inline]
    pub fn u32s(&self) -> Option<&[u32]> {
        (self.r#type == SVEC_DICT32).then(|| self.slice_at(self.data.cast(), self.len()))
    }

    #[inline]
    pub fn i64s(&self) -> Option<&[i64]> {
        matches!(self.r#type, SVEC_I64 | SVEC_NUM64).then(|| self.slice_at(self.data.cast(), self.len()))
    }

    #[inline]
    pub fn f64s(&self) -> Option<&[f64]> {
        (self.r#type == SVEC_F64).then(|| self.slice_at(self.data.cast(), self.len()))
    }

    #[inline]
    pub fn u64s(&self) -> Option<&[u64]> {
        matches!(self.r#type, SVEC_I64 | SVEC_F64 | SVEC_NUM64 | SVEC_DATUM)
            .then(|| self.slice_at(self.data.cast(), self.len()))
    }

    #[inline]
    pub fn uuids(&self) -> Option<&[[u8; 16]]> {
        (self.r#type == SVEC_UUID).then(|| self.slice_at(self.data.cast(), self.len()))
    }

    #[inline]
    pub fn i128s(&self) -> Option<&[CSiftI128]> {
        (self.r#type == SVEC_NUM128).then(|| self.slice_at(self.data.cast(), self.len()))
    }

    #[inline]
    pub fn intervals(&self) -> Option<&[CSiftInterval16]> {
        (self.r#type == SVEC_INTERVAL).then(|| self.slice_at(self.data.cast(), self.len()))
    }

    #[inline]
    pub fn int_value_at(&self, r: usize) -> Option<i64> {
        match self.r#type {
            SVEC_BOOL => self.bools()?.get(r).map(|&v| i64::from(v)),
            SVEC_I32 => self.i32s()?.get(r).map(|&v| i64::from(v)),
            SVEC_I64 | SVEC_NUM64 => self.i64s()?.get(r).copied(),
            SVEC_DATUM => self.u64s()?.get(r).map(|&v| v as i64),
            _ => None,
        }
    }

    #[inline]
    pub fn truncate(&mut self, len: u16) {
        self.len = self.len.min(len);
    }

    #[inline]
    pub fn clear_sel(&mut self) {
        self.sel = ptr::null_mut();
    }

    #[inline]
    pub fn clear_nan(&mut self) {
        self.nan = ptr::null();
    }

    #[inline]
    pub fn clear_valid(&mut self) {
        self.valid = ptr::null_mut();
        self.all_valid = true;
    }

    #[inline]
    pub fn clear_dict(&mut self) {
        self.dict = ptr::null();
    }

    #[inline]
    pub unsafe fn valid_at(&self, r: usize) -> bool {
        if self.all_valid || self.valid.is_null() {
            return true;
        }
        let word = unsafe { *self.valid.add(r >> 6) };
        ((word >> (r & 63)) & 1) != 0
    }
    #[inline]
    pub unsafe fn int_at(&self, r: usize) -> i64 {
        unsafe {
            match self.r#type {
                SVEC_I32 => i64::from(self.data.cast::<i32>().add(r).read_unaligned()),
                SVEC_BOOL => i64::from(*self.data.cast::<u8>().add(r)),
                _ => self.data.cast::<i64>().add(r).read_unaligned(),
            }
        }
    }
}
#[cfg(feature = "host-pg")]
/// C-ABI mirror of `SiftPfPlan` (`src/col/f2/prefetch/prefetch.h`, size 32).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPfPlan {
    pub runs: *mut CSiftPfRun,
    pub nruns: u32,
    pub total_pages: u64,
    pub cursor_run: u32,
    pub cursor_page: u32,
}
#[derive(Debug)]
pub struct OwnedScopeRel {
    pub schema: Option<CString>,
    pub name: CString,
    pub a: CString,
    pub b: CString,
    pub index_name: Option<CString>,
}
pub use OwnedScopeRel as CScopeRel;
impl OwnedScopeRel {
    pub fn from_decl(d: &ScopeRelDecl) -> Self {
        let to_cs = |s: &str| CString::new(s).unwrap_or_default();
        Self {
            schema: d.schema.as_deref().map(to_cs),
            name: to_cs(&d.name),
            a: to_cs(&d.col_a),
            b: to_cs(&d.col_b),
            index_name: d.index_name.as_deref().map(to_cs),
        }
    }
    pub fn as_view(&self) -> SiftRsScopeRelView {
        SiftRsScopeRelView {
            schema: self.schema.as_ref().map_or(ptr::null(), |s| s.as_ptr()),
            name: self.name.as_ptr(),
            a: self.a.as_ptr(),
            b: self.b.as_ptr(),
            index_name: self.index_name.as_ref().map_or(ptr::null(), |s| s.as_ptr()),
        }
    }
}
#[derive(Debug)]
pub struct SiftRsScopeParsed {
    pub specs: Vec<OwnedScopeSpec>,
}
/// Borrowed C-ABI view of one `SiftScopeRel` (`src/col/pg.h`).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct SiftRsScopeRelView {
    pub schema: *const c_char,
    pub name: *const c_char,
    pub a: *const c_char,
    pub b: *const c_char,
    pub index_name: *const c_char,
}
impl Default for SiftRsScopeRelView {
    fn default() -> Self {
        Self { schema: ptr::null(), name: ptr::null(), a: ptr::null(), b: ptr::null(), index_name: ptr::null() }
    }
}
/// Borrowed C-ABI view of one `SiftScopeSpec` (`src/col/pg.h`).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct SiftRsScopeSpecView {
    pub key_name: *const c_char,
    pub fk: *const c_char,
    pub rel: SiftRsScopeRelView,
    pub has_joined: bool,
    pub joined: SiftRsScopeRelView,
    pub has_via: bool,
    pub via: SiftRsScopeRelView,
    pub ncols: u32,
    pub max_multiplicity: f64,
    pub raw_text: *const c_char,
}
sift_pg_base::from_zeros!(SiftRsScopeSpecView);
pub use sift_pg_base::abi::shared_types::SiftSegEntry;
#[cfg(feature = "host-pg")]
/// C-ABI mirror of `SiftPfRun` (`src/col/f2/prefetch/prefetch.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPfRun {
    pub first: u64,
    pub npages: u32,
}
#[derive(Debug)]
pub struct OwnedScopeSpec {
    pub key_name: CString,
    pub fk: CString,
    pub rel: OwnedScopeRel,
    pub joined: Option<OwnedScopeRel>,
    pub via: Option<OwnedScopeRel>,
    pub cols: Vec<CString>,
    pub max_multiplicity: f64,
    pub raw_text: CString,
}
impl OwnedScopeSpec {
    pub fn from_decl(d: &ScopeDecl) -> Self {
        let to_cs = |s: &str| CString::new(s).unwrap_or_default();
        Self {
            key_name: to_cs(&d.key_name),
            fk: to_cs(&d.fk),
            rel: OwnedScopeRel::from_decl(&d.rel),
            joined: d.joined.as_ref().map(OwnedScopeRel::from_decl),
            via: d.via.as_ref().map(OwnedScopeRel::from_decl),
            cols: d.cols.iter().map(|c| to_cs(c)).collect(),
            max_multiplicity: d.max_multiplicity.unwrap_or(0.0),
            raw_text: to_cs(&d.raw_text),
        }
    }
}
pub use sift_pg_base::abi::consts_shared::SIFT_NSECTIONS;
