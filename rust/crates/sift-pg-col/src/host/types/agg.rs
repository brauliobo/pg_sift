use core::ffi::{c_char, c_void};
use core::ptr;
use sift_abi::agg::{
    SVEC_BOOL, SVEC_DATUM, SVEC_DICT32, SVEC_F64, SVEC_I32, SVEC_I64, SVEC_INTERVAL, SVEC_NUM64, SVEC_NUM128,
    SVEC_NUM256, SVEC_STRVIEW, SVEC_UUID,
};
use sift_host::SiftError;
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
/// Raw C-ABI field values passed to [`CSiftVec::from_parts`].
#[derive(Copy, Clone, Debug)]
pub struct CSiftVecParts {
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
impl Default for CSiftVecParts {
    #[inline]
    fn default() -> Self {
        CSiftVec::default().parts()
    }
}
/// C-ABI mirror of `SiftVec` (`include/agg/vec.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftVec {
    data: *mut u8,
    valid: *mut u64,
    sel: *mut u16,
    len: u16,
    pub all_valid: bool,
    pub dense: bool,
    r#type: u32,
    pub scale: i16,
    dict: *const c_void,
    nan: *const u64,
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

    /// Validates and constructs a [`CSiftVec`] from raw C-ABI fields.
    ///
    /// Refuses any non-empty vector whose tag is unknown, whose `data` pointer is null or
    /// misaligned for `r#type`, or whose non-null `valid`/`nan`/`sel` bitmap/index pointer is
    /// misaligned.
    ///
    /// # Safety
    /// - When `p.len > 0`, `p.data` must point to at least `p.len` initialized elements of the
    ///   lane type tagged by `p.r#type` and remain valid for as long as this vector or any copy
    ///   of it is read.
    /// - When `p.len > 0` and `p.valid` (or `p.nan`) is non-null, it must point to at least
    ///   `usize::from(p.len).div_ceil(64)` readable `u64` words for the same lifetime.
    /// - When `p.len > 0` and `p.sel` is non-null, it must point to at least `p.len` readable `u16`
    ///   indices for the same lifetime.
    /// - When `p.dict` is non-null, it must point to a valid granule dictionary for the same
    ///   lifetime.
    pub unsafe fn from_parts(p: CSiftVecParts) -> Result<Self, SiftError> {
        if p.len > 0 {
            let align = match p.r#type {
                SVEC_BOOL | SVEC_UUID => 1,
                SVEC_I32 | SVEC_DICT32 => 4,
                SVEC_I64 | SVEC_F64 | SVEC_NUM64 | SVEC_NUM128 | SVEC_STRVIEW | SVEC_INTERVAL | SVEC_DATUM
                | SVEC_NUM256 => 8,
                _ => {
                    return Err(SiftError::invariant(format!("invalid CSiftVec type {} with len {}", p.r#type, p.len)));
                }
            };
            if p.data.is_null() && p.valid.is_null() {
                return Err(SiftError::invariant(format!(
                    "CSiftVec with len {} has neither data nor valid buffer",
                    p.len
                )));
            }
            if !p.data.is_null() && !(p.data as usize).is_multiple_of(align) {
                return Err(SiftError::invariant(format!(
                    "misaligned CSiftVec data pointer for type {} with len {}",
                    p.r#type, p.len
                )));
            }
            if !p.valid.is_null() && !p.valid.is_aligned() {
                return Err(SiftError::invariant(format!("misaligned CSiftVec valid bitmap with len {}", p.len)));
            }
            if !p.nan.is_null() && !p.nan.is_aligned() {
                return Err(SiftError::invariant(format!("misaligned CSiftVec nan bitmap with len {}", p.len)));
            }
            if !p.sel.is_null() && !p.sel.is_aligned() {
                return Err(SiftError::invariant(format!("misaligned CSiftVec sel array with len {}", p.len)));
            }
        }
        Ok(Self {
            data: p.data,
            valid: p.valid,
            sel: p.sel,
            len: p.len,
            all_valid: p.all_valid,
            dense: p.dense,
            r#type: p.r#type,
            scale: p.scale,
            dict: p.dict,
            nan: p.nan,
            typid: p.typid,
            typlen: p.typlen,
            typbyval: p.typbyval,
        })
    }

    /// Builds a dense [`CSiftVec`] from typed data and validity buffers, falling back to an empty
    /// typed vector if validation rejects the parts.
    ///
    /// # Safety
    /// Same requirements as [`Self::from_parts`].
    #[inline]
    pub unsafe fn dense_or_empty(
        data: *mut u8,
        valid: *mut u64,
        len: u16,
        all_valid: bool,
        r#type: u32,
        scale: i16,
    ) -> Self {
        // SAFETY: caller upholds `from_parts` buffer and lifetime requirements.
        unsafe {
            Self::from_parts(CSiftVecParts {
                data,
                valid,
                len,
                all_valid,
                dense: true,
                r#type,
                scale,
                ..CSiftVecParts::default()
            })
        }
        .unwrap_or_else(|_| Self::empty_typed(r#type))
    }

    #[inline]
    pub const fn parts(&self) -> CSiftVecParts {
        CSiftVecParts {
            data: self.data,
            valid: self.valid,
            sel: self.sel,
            len: self.len,
            all_valid: self.all_valid,
            dense: self.dense,
            r#type: self.r#type,
            scale: self.scale,
            dict: self.dict,
            nan: self.nan,
            typid: self.typid,
            typlen: self.typlen,
            typbyval: self.typbyval,
        }
    }

    #[inline]
    pub const fn len(&self) -> usize {
        self.len as usize
    }
    #[inline]
    pub const fn ty(&self) -> u32 {
        self.r#type
    }
    #[inline]
    pub const fn data_mut_ptr(&self) -> *mut u8 {
        self.data
    }
    #[inline]
    pub const fn valid_mut_ptr(&self) -> *mut u64 {
        self.valid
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
        // SAFETY: `from_parts` guarantees `ptr` is aligned and valid for `len` elements of `T`.
        unsafe { opt_slice(ptr, len) }
    }

    #[inline]
    fn data_slice<T>(&self) -> Option<&[T]> {
        (self.len == 0 || !self.data.is_null()).then(|| self.slice_at(self.data.cast(), self.len()))
    }

    #[inline]
    pub fn valid_words(&self) -> Option<&[u64]> {
        (!self.all_valid && !self.valid.is_null() && self.len > 0)
            .then(|| self.slice_at(self.valid, usize::from(self.len).div_ceil(64)))
    }

    #[inline]
    fn typed_slice<T>(&self, ok: bool) -> Option<&[T]> {
        ok.then(|| self.data_slice()).flatten()
    }

    #[inline]
    pub fn i32s(&self) -> Option<&[i32]> {
        self.typed_slice(self.r#type == SVEC_I32)
    }

    #[inline]
    pub fn u32s(&self) -> Option<&[u32]> {
        self.typed_slice(self.r#type == SVEC_DICT32)
    }

    #[inline]
    pub fn i64s(&self) -> Option<&[i64]> {
        self.typed_slice(matches!(self.r#type, SVEC_I64 | SVEC_NUM64))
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
const _: () = {
    use super::f2_gp::SiftVec;
    use core::mem::{align_of, offset_of, size_of};
    assert!(size_of::<SiftVec>() == size_of::<CSiftVec>());
    assert!(align_of::<SiftVec>() == align_of::<CSiftVec>());
    assert!(offset_of!(SiftVec, data) == offset_of!(CSiftVec, data));
    assert!(offset_of!(SiftVec, valid) == offset_of!(CSiftVec, valid));
    assert!(offset_of!(SiftVec, sel) == offset_of!(CSiftVec, sel));
    assert!(offset_of!(SiftVec, len) == offset_of!(CSiftVec, len));
    assert!(offset_of!(SiftVec, all_valid) == offset_of!(CSiftVec, all_valid));
    assert!(offset_of!(SiftVec, dense) == offset_of!(CSiftVec, dense));
    assert!(offset_of!(SiftVec, vtype) == offset_of!(CSiftVec, r#type));
    assert!(offset_of!(SiftVec, scale) == offset_of!(CSiftVec, scale));
    assert!(offset_of!(SiftVec, dict) == offset_of!(CSiftVec, dict));
    assert!(offset_of!(SiftVec, nan) == offset_of!(CSiftVec, nan));
    assert!(offset_of!(SiftVec, typid) == offset_of!(CSiftVec, typid));
    assert!(offset_of!(SiftVec, typlen) == offset_of!(CSiftVec, typlen));
    assert!(offset_of!(SiftVec, typbyval) == offset_of!(CSiftVec, typbyval));
};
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
