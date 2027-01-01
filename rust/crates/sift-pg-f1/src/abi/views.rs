//! Zero-cost borrowed boundary views over Format 1 C-ABI structs.
//!
//! Parsed once at FFI entry points so internal helpers operate on safe slices
//! and `Option<&T>` accessors rather than raw pointer arithmetic.

use crate::guard::opt_slice;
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
    #[inline]
    pub fn from_ref(raw: &'a SiftColSchema) -> Self {
        Self { raw, cols: raw.cols() }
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
    #[cfg(feature = "host-pg")]
    pub(crate) fn path(&self, i: usize) -> Option<&'a core::ffi::CStr> {
        // SAFETY: a non-null column path belongs to this schema.
        let text = unsafe { self.col(i)?.path() }?;
        (!text.is_empty()).then_some(text)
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
    pub dicts: &'a [*mut SiftCDictC],
    xmin: &'a [u32],
    cmin: &'a [u32],
}

impl<'a> F1BatchView<'a> {
    /// Constructs a borrowed view from a valid `SiftColBatchC` reference.
    ///
    /// # Safety
    /// The non-null `schema`, `keys`, `col`, `dict`, `xmin` and `cmin` pointers of `raw` must be valid for their lengths for `'a`.
    #[inline]
    pub unsafe fn from_ref(raw: &'a SiftColBatchC) -> Self {
        let nrows = raw.nrows as usize;
        // SAFETY: Caller guarantees all non-null batch buffers are valid for `'a`.
        let schema = unsafe { raw.schema.as_ref() }.map(F1SchemaView::from_ref);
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
        Self { raw, schema, tids, cols, dicts, xmin, cmin }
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
    pub fn cols(&self) -> &'a [SiftCValsC] {
        self.cols
    }

    #[inline]
    #[cfg(feature = "host-pg")]
    pub(crate) fn column_keys(&self, col: usize) -> &'a [i64] {
        let values = &self.cols[col];
        // SAFETY: a batch stores one initialized key per value of a keyed column.
        unsafe { opt_slice(values.key, values.n as usize) }
    }

    #[cfg(feature = "host-pg")]
    #[inline]
    pub(crate) fn dead(&self, row: u32) -> bool {
        let b = self.raw;
        b.ndead > 0
            && row < b.deadrows
            && sift_abi::bits::bit_test(unsafe { opt_slice(b.dead, b.deadrows.div_ceil(64) as usize) }, row as usize)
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
