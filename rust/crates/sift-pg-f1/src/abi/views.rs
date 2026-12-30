//! Zero-cost borrowed boundary views over Format 1 C-ABI structs.
//!
//! Parsed once at FFI entry points so internal helpers operate on safe slices
//! and `Option<&T>` accessors rather than raw pointer arithmetic.

#[cfg(feature = "host-pg")]
use crate::abi::src::SiftColSourceC;
#[cfg(feature = "host-pg")]
use crate::core::ctest::SiftColPredC;
use crate::guard::opt_slice;
#[cfg(feature = "host-pg")]
use crate::scan::{ColCursorC, ColMemC};
#[cfg(feature = "host-pg")]
use crate::wbuf::SiftCWbufTokenC;
use sift_pg_base::abi::sift_types::SiftColDef;
use sift_pg_col::host::types::{SiftCDictC, SiftCValsC, SiftColBatchC, SiftColSchema};

/// Borrowed view over a `SiftColSchema` parsed once at an FFI boundary.
#[derive(Copy, Clone, Debug)]
pub struct F1SchemaView<'a> {
    raw: &'a SiftColSchema,
    cols: &'a [SiftColDef],
}

impl<'a> F1SchemaView<'a> {
    /// Constructs a borrowed view from a valid `SiftColSchema` reference.
    ///
    /// # Safety
    /// If `raw.cols` is non-null and `raw.ncols > 0`, `raw.cols` must point to
    /// at least `raw.ncols` initialized `SiftColDef` entries valid for `'a`.
    #[inline]
    pub unsafe fn from_ref(raw: &'a SiftColSchema) -> Self {
        let ncols = raw.ncols.max(0) as usize;
        // SAFETY: Caller guarantees `raw.cols` is valid for `ncols` elements for `'a`.
        let cols = unsafe { opt_slice(raw.cols, ncols) };
        Self { raw, cols }
    }

    /// Constructs a borrowed view from a nullable `SiftColSchema` pointer.
    ///
    /// # Safety
    /// If `ptr` is non-null, it must be valid for `'a` and satisfy `from_ref`.
    #[inline]
    pub unsafe fn from_ptr(ptr: *const SiftColSchema) -> Option<Self> {
        if ptr.is_null() {
            None
        } else {
            // SAFETY: Non-null pointer guaranteed valid for `'a` by caller.
            Some(unsafe { Self::from_ref(&*ptr) })
        }
    }

    #[inline]
    pub fn raw(&self) -> &'a SiftColSchema {
        self.raw
    }

    #[inline]
    pub fn ncols(&self) -> usize {
        self.cols.len()
    }

    #[inline]
    pub fn cols(&self) -> &'a [SiftColDef] {
        self.cols
    }

    #[inline]
    pub fn col(&self, i: usize) -> Option<&'a SiftColDef> {
        self.cols.get(i)
    }

    #[inline]
    pub fn is_top_level(&self, i: usize) -> bool {
        self.col(i).is_some_and(|c| c.parent < 0)
    }
}

/// Borrowed view over a `SiftColBatchC` parsed once at an FFI boundary.
#[derive(Copy, Clone, Debug)]
pub struct F1BatchView<'a> {
    raw: &'a SiftColBatchC,
    schema: Option<F1SchemaView<'a>>,
    tids: &'a [u64],
    cols: &'a [SiftCValsC],
    dicts: &'a [*mut SiftCDictC],
    xmin: &'a [u32],
    cmin: &'a [u32],
}

impl<'a> F1BatchView<'a> {
    /// Constructs a borrowed view from a valid `SiftColBatchC` reference.
    ///
    /// # Safety
    /// Any non-null array pointers in `raw` (`schema`, `keys`, `col`, `dict`,
    /// `xmin`, `cmin`) must be valid for their respective lengths for `'a`.
    #[inline]
    pub unsafe fn from_ref(raw: &'a SiftColBatchC) -> Self {
        let nrows = raw.nrows as usize;
        // SAFETY: Caller guarantees all non-null batch buffers are valid for `'a`.
        let schema = unsafe { F1SchemaView::from_ptr(raw.schema) };
        let ncols = schema.map_or(0, |s| s.ncols());
        // SAFETY: Caller guarantees `raw.keys` has `nrows` elements if non-null.
        let tids = unsafe { opt_slice(raw.keys, nrows) };
        // SAFETY: Caller guarantees `raw.col` has `ncols` elements if non-null.
        let cols = unsafe { opt_slice(raw.col, ncols) };
        // SAFETY: Caller guarantees `raw.dict` has `ncols` elements if non-null.
        let dicts = unsafe { opt_slice(raw.dict, ncols) };
        // SAFETY: Caller guarantees `raw.xmin` has `nrows` elements if non-null.
        let xmin = unsafe { opt_slice(raw.xmin, nrows) };
        // SAFETY: Caller guarantees `raw.cmin` has `nrows` elements if non-null.
        let cmin = unsafe { opt_slice(raw.cmin, nrows) };
        Self {
            raw,
            schema,
            tids,
            cols,
            dicts,
            xmin,
            cmin,
        }
    }

    /// Constructs a borrowed view from a nullable `SiftColBatchC` pointer.
    ///
    /// # Safety
    /// If `ptr` is non-null, it must be valid for `'a` and satisfy `from_ref`.
    #[inline]
    pub unsafe fn from_ptr(ptr: *const SiftColBatchC) -> Option<Self> {
        if ptr.is_null() {
            None
        } else {
            // SAFETY: Non-null pointer guaranteed valid for `'a` by caller.
            Some(unsafe { Self::from_ref(&*ptr) })
        }
    }

    #[inline]
    pub fn raw(&self) -> &'a SiftColBatchC {
        self.raw
    }

    #[inline]
    pub fn schema(&self) -> Option<F1SchemaView<'a>> {
        self.schema
    }

    #[inline]
    pub fn rows(&self) -> usize {
        self.raw.nrows as usize
    }

    #[inline]
    pub fn tids(&self) -> &'a [u64] {
        self.tids
    }

    #[inline]
    pub fn tid(&self, row: usize) -> Option<u64> {
        self.tids.get(row).copied()
    }

    #[inline]
    pub fn cols(&self) -> &'a [SiftCValsC] {
        self.cols
    }

    #[inline]
    pub fn col(&self, i: usize) -> Option<&'a SiftCValsC> {
        self.cols.get(i)
    }

    #[inline]
    pub fn dicts(&self) -> &'a [*mut SiftCDictC] {
        self.dicts
    }

    #[inline]
    pub fn dict(&self, i: usize) -> *mut SiftCDictC {
        self.dicts.get(i).copied().unwrap_or(core::ptr::null_mut())
    }

    #[inline]
    pub fn xmin(&self) -> &'a [u32] {
        self.xmin
    }

    #[inline]
    pub fn cmin(&self) -> &'a [u32] {
        self.cmin
    }
}

/// Borrowed view over a `SiftColSourceC` parsed once at an FFI boundary.
#[cfg(feature = "host-pg")]
#[derive(Copy, Clone, Debug)]
pub struct F1SourceView<'a> {
    raw: &'a SiftColSourceC,
    schema: Option<F1SchemaView<'a>>,
    segs: &'a [ColCursorC],
    mems: &'a [ColMemC],
    gb: &'a [*mut SiftColBatchC],
    wtok: &'a [SiftCWbufTokenC],
    order: &'a [*mut ColMemC],
    sigs: &'a [SiftColPredC],
    chead: &'a [u64],
}

#[cfg(feature = "host-pg")]
impl<'a> F1SourceView<'a> {
    /// Constructs a borrowed view from a valid `SiftColSourceC` reference.
    ///
    /// # Safety
    /// All non-null slice pointers in `raw` (`schema`, `seg`, `mem`, `gb`,
    /// `wtok`, `order`, `sig`, `chead`) must be valid for their declared
    /// lengths for `'a`.
    #[inline]
    pub unsafe fn from_ref(raw: &'a SiftColSourceC) -> Self {
        // SAFETY: Caller guarantees all non-null source buffers are valid for `'a`.
        let schema = unsafe { F1SchemaView::from_ptr(raw.schema) };
        let segs = unsafe { opt_slice(raw.seg, raw.nseg.max(0) as usize) };
        let mems = unsafe { opt_slice(raw.mem, raw.nmem.max(0) as usize) };
        let gb = unsafe { opt_slice(raw.gb, raw.ngb.max(0) as usize) };
        let wtok = unsafe { opt_slice(raw.wtok, raw.nwtok.max(0) as usize) };
        let order = unsafe { opt_slice(raw.order, raw.norder.max(0) as usize) };
        let sigs = unsafe { opt_slice(raw.sig, raw.nsig.max(0) as usize) };
        let chead = unsafe { opt_slice(raw.chead, raw.nchead.max(0) as usize) };
        Self {
            raw,
            schema,
            segs,
            mems,
            gb,
            wtok,
            order,
            sigs,
            chead,
        }
    }

    /// Constructs a borrowed view from a nullable `SiftColSourceC` pointer.
    ///
    /// # Safety
    /// If `ptr` is non-null, it must be valid for `'a` and satisfy `from_ref`.
    #[inline]
    pub unsafe fn from_ptr(ptr: *const SiftColSourceC) -> Option<Self> {
        if ptr.is_null() {
            None
        } else {
            // SAFETY: Non-null pointer guaranteed valid for `'a` by caller.
            Some(unsafe { Self::from_ref(&*ptr) })
        }
    }

    #[inline]
    pub fn raw(&self) -> &'a SiftColSourceC {
        self.raw
    }

    #[inline]
    pub fn schema(&self) -> Option<F1SchemaView<'a>> {
        self.schema
    }

    #[inline]
    pub fn segs(&self) -> &'a [ColCursorC] {
        self.segs
    }

    #[inline]
    pub fn seg(&self, i: usize) -> Option<&'a ColCursorC> {
        self.segs.get(i)
    }

    #[inline]
    pub fn mems(&self) -> &'a [ColMemC] {
        self.mems
    }

    #[inline]
    pub fn mem(&self, i: usize) -> Option<&'a ColMemC> {
        self.mems.get(i)
    }

    #[inline]
    pub fn gb(&self) -> &'a [*mut SiftColBatchC] {
        self.gb
    }

    #[inline]
    pub fn wtok(&self) -> &'a [SiftCWbufTokenC] {
        self.wtok
    }

    #[inline]
    pub fn order(&self) -> &'a [*mut ColMemC] {
        self.order
    }

    #[inline]
    pub fn sigs(&self) -> &'a [SiftColPredC] {
        self.sigs
    }

    #[inline]
    pub fn chead(&self) -> &'a [u64] {
        self.chead
    }
}
