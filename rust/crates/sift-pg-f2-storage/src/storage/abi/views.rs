//! Borrowed boundary views over C-ABI granule, schema, and part descriptors.
//!
//! These lightweight `Copy` wrappers borrow the C-ABI struct for lifetime `'a`
//! and expose bounds-checked slice accessors so internal Rust code can iterate
//! safely without raw `*ptr.add(i)` arithmetic.

use crate::f2::storage::abi::base::{
    CColDef, CExtent, CGranuleDesc, CPartHeaderData, CSecDirEntry,
};
use crate::f2::storage::abi::granule::{CChunkRef, CGranuleHeader, CGranuleView, CPartDicts};
use crate::f2::storage::abi::structs::{CSiftColSchema, CSiftPart, CSiftPartDesc};
use core::ffi::{c_char, c_void};
use core::ptr::NonNull;
use sift_pg_base::guard::opt_slice;

/// Borrowed view over a C-ABI `CSiftColSchema`.
#[derive(Copy, Clone, Debug)]
pub struct ColSchemaRef<'a> {
    raw: &'a CSiftColSchema,
}

impl<'a> ColSchemaRef<'a> {
    /// Borrows `ptr` if non-null.
    ///
    /// # Safety
    /// If non-null, `ptr` must point to a valid, initialized `CSiftColSchema`
    /// whose backing arrays live for at least `'a`.
    #[inline]
    pub unsafe fn from_ptr(ptr: *const CSiftColSchema) -> Option<Self> {
        unsafe { ptr.as_ref() }.map(Self::from_ref)
    }

    #[inline]
    pub const fn from_ref(raw: &'a CSiftColSchema) -> Self {
        Self { raw }
    }

    #[inline]
    pub const fn as_raw(&self) -> &'a CSiftColSchema {
        self.raw
    }

    #[inline]
    pub const fn ncols(&self) -> usize {
        if self.raw.ncols > 0 {
            self.raw.ncols as usize
        } else {
            0
        }
    }

    #[inline]
    pub const fn ngroups(&self) -> usize {
        if self.raw.ngroups > 0 {
            self.raw.ngroups as usize
        } else {
            0
        }
    }

    #[inline]
    pub fn cols(&self) -> &'a [CColDef] {
        // SAFETY: `raw.cols` points to `ncols` initialized `CColDef`s for `'a`.
        unsafe { opt_slice(self.raw.cols, self.ncols()) }
    }

    #[inline]
    pub fn col(&self, idx: usize) -> Option<&'a CColDef> {
        self.cols().get(idx)
    }

    #[inline]
    pub fn col_ptr(&self, idx: usize) -> Option<*const CColDef> {
        self.col(idx).map(|c| c as *const CColDef)
    }

    #[inline]
    pub fn child_off(&self) -> &'a [i16] {
        let n = self.ngroups();
        if n == 0 {
            &[]
        } else {
            // SAFETY: `child_off` has `ngroups + 1` entries when `ngroups > 0`.
            unsafe { opt_slice(self.raw.child_off, n + 1) }
        }
    }

    #[inline]
    pub const fn is_wide(&self) -> bool {
        self.raw.wide
    }

    #[inline]
    pub const fn is_scoped(&self) -> bool {
        self.raw.scoped
    }

    #[inline]
    pub const fn is_coded(&self) -> bool {
        self.raw.coded
    }

    #[inline]
    pub const fn is_connected(&self) -> bool {
        self.raw.connected
    }
}

/// Borrowed view over a C-ABI `CGranuleView` with optional `CSiftColSchema`.
#[derive(Copy, Clone, Debug)]
pub struct GranuleViewRef<'a> {
    raw: &'a CGranuleView,
    schema: Option<ColSchemaRef<'a>>,
}

impl<'a> GranuleViewRef<'a> {
    /// Borrows `ptr` if non-null.
    ///
    /// # Safety
    /// If non-null, `ptr` must point to a valid `CGranuleView` whose backing
    /// header, record buffer, and chunk pointer array live for at least `'a`.
    #[inline]
    pub unsafe fn from_ptr(ptr: *const CGranuleView) -> Option<Self> {
        unsafe { ptr.as_ref() }.map(Self::from_ref)
    }

    /// Borrows `view` and optional `schema` pointers.
    ///
    /// # Safety
    /// Non-null pointers must be valid for `'a`.
    #[inline]
    pub unsafe fn from_ptrs(
        view: *const CGranuleView,
        schema: *const CSiftColSchema,
    ) -> Option<Self> {
        let g = unsafe { Self::from_ptr(view) }?;
        let s = unsafe { ColSchemaRef::from_ptr(schema) };
        Some(Self {
            raw: g.raw,
            schema: s,
        })
    }

    #[inline]
    pub const fn from_ref(raw: &'a CGranuleView) -> Self {
        Self { raw, schema: None }
    }

    #[inline]
    pub const fn with_schema(mut self, schema: &'a CSiftColSchema) -> Self {
        self.schema = Some(ColSchemaRef::from_ref(schema));
        self
    }

    #[inline]
    pub const fn as_raw(&self) -> &'a CGranuleView {
        self.raw
    }

    #[inline]
    pub fn header(&self) -> Option<&'a CGranuleHeader> {
        // SAFETY: `raw.hdr` is null or points to a valid `CGranuleHeader` for `'a`.
        unsafe { self.raw.hdr.as_ref() }
    }

    #[inline]
    pub fn nrows(&self) -> u16 {
        self.header().map_or(0, |h| h.nrows)
    }

    #[inline]
    pub fn nchunks(&self) -> usize {
        self.header().map_or(0, |h| usize::from(h.nchunks))
    }

    #[inline]
    pub fn rec(&self) -> &'a [u8] {
        // SAFETY: `raw.rec` points to `raw.len` valid bytes for `'a`.
        unsafe { opt_slice(self.raw.rec.cast::<u8>(), self.raw.len as usize) }
    }

    /// Flexible `CChunkRef` array immediately following `CGranuleHeader`.
    #[inline]
    pub fn chunk_refs(&self) -> &'a [CChunkRef] {
        let Some(hdr) = self.header() else {
            return &[];
        };
        let n = usize::from(hdr.nchunks);
        if n == 0 {
            return &[];
        }
        // SAFETY: `CGranuleHeader` is immediately followed by `nchunks` `CChunkRef`s.
        let base = unsafe { (hdr as *const CGranuleHeader).add(1).cast::<CChunkRef>() };
        unsafe { opt_slice(base, n) }
    }

    #[inline]
    pub fn chunk_ref(&self, idx: usize) -> Option<&'a CChunkRef> {
        self.chunk_refs().get(idx)
    }

    /// Pre-materialized chunk payload pointers, if `raw.chunks` is populated.
    #[inline]
    pub fn chunk_ptrs(&self) -> &'a [*const c_char] {
        let n = self.nchunks();
        if n == 0 || self.raw.chunks.is_null() {
            return &[];
        }
        // SAFETY: `raw.chunks` holds `nchunks` pointers when non-null.
        unsafe { opt_slice(self.raw.chunks, n) }
    }

    /// Resolves the payload pointer for chunk `idx`, returning `None` if `idx`
    /// is out of bounds or the chunk is not loaded in a lazy granule view.
    #[inline]
    pub fn chunk_ptr(&self, idx: usize) -> Option<*const c_char> {
        let rf = self.chunk_ref(idx)?;
        if !self.raw.chunks.is_null() {
            if rf.len == 0 {
                return Some(self.raw.rec);
            }
            let p = *self.chunk_ptrs().get(idx)?;
            return (!p.is_null()).then_some(p);
        }
        if self.raw.rec.is_null() || (rf.off as usize) > (self.raw.len as usize) {
            return None;
        }
        // SAFETY: `rf.off <= raw.len` within `raw.rec`.
        Some(unsafe { self.raw.rec.add(rf.off as usize) })
    }

    #[inline]
    pub fn dicts(&self) -> Option<&'a CPartDicts> {
        // SAFETY: `raw.dicts` is null or valid for `'a`.
        unsafe { self.raw.dicts.as_ref() }
    }

    #[inline]
    pub const fn schema(&self) -> Option<ColSchemaRef<'a>> {
        self.schema
    }

    #[inline]
    pub fn cols(&self) -> &'a [CColDef] {
        self.schema.map_or(&[], |s| s.cols())
    }

    #[inline]
    pub fn col(&self, idx: usize) -> Option<&'a CColDef> {
        self.schema.and_then(|s| s.col(idx))
    }
}

/// Borrowed view over a C-ABI `CSiftPart` with optional granule directory and descriptor.
#[derive(Copy, Clone, Debug)]
pub struct PartViewRef<'a> {
    raw: &'a CSiftPart,
    desc: Option<&'a CSiftPartDesc>,
    granules: &'a [CGranuleDesc],
}

impl<'a> PartViewRef<'a> {
    /// Borrows `ptr` if non-null.
    ///
    /// # Safety
    /// If non-null, `ptr` must point to a valid `CSiftPart` whose arrays live for `'a`.
    #[inline]
    pub unsafe fn from_ptr(ptr: *const CSiftPart) -> Option<Self> {
        unsafe { ptr.as_ref() }.map(Self::from_ref)
    }

    #[inline]
    pub const fn from_ref(raw: &'a CSiftPart) -> Self {
        Self {
            raw,
            desc: None,
            granules: &[],
        }
    }

    #[inline]
    pub const fn with_desc(mut self, desc: &'a CSiftPartDesc) -> Self {
        self.desc = Some(desc);
        self
    }

    #[inline]
    pub const fn with_granules(mut self, granules: &'a [CGranuleDesc]) -> Self {
        self.granules = granules;
        self
    }

    /// Attaches a raw granule descriptor array of length `self.ngranules()`.
    ///
    /// # Safety
    /// If non-null, `dir` must point to `self.ngranules()` valid `CGranuleDesc`s for `'a`.
    #[inline]
    pub unsafe fn with_granules_ptr(mut self, dir: *const CGranuleDesc) -> Self {
        self.granules = unsafe { opt_slice(dir, self.ngranules() as usize) };
        self
    }

    #[inline]
    pub const fn as_raw(&self) -> &'a CSiftPart {
        self.raw
    }

    #[inline]
    pub const fn hdr(&self) -> &'a CPartHeaderData {
        &self.raw.hdr
    }

    #[inline]
    pub const fn desc(&self) -> Option<&'a CSiftPartDesc> {
        self.desc
    }

    #[inline]
    pub const fn nrows(&self) -> u64 {
        self.raw.hdr.nrows
    }

    #[inline]
    pub const fn ngranules(&self) -> u32 {
        self.raw.hdr.ngranules
    }

    #[inline]
    pub const fn part_gen(&self) -> u64 {
        self.raw.hdr.part_gen
    }

    #[inline]
    pub const fn part_id(&self) -> u32 {
        self.raw.hdr.part_id
    }

    #[inline]
    pub const fn level(&self) -> u16 {
        self.raw.hdr.level
    }

    #[inline]
    pub const fn ncols(&self) -> u16 {
        self.raw.hdr.ncols
    }

    #[inline]
    pub fn secdir(&self) -> &'a [CSecDirEntry] {
        // SAFETY: `secdir` holds `hdr.nsec` entries when non-null.
        unsafe { opt_slice(self.raw.secdir, usize::from(self.raw.hdr.nsec)) }
    }

    /// Binary-searches the sorted section directory by `tag`.
    #[inline]
    pub fn section(&self, tag: u16) -> Option<&'a CSecDirEntry> {
        let dir = self.secdir();
        dir.binary_search_by_key(&tag, |e| e.tag)
            .ok()
            .and_then(|i| dir.get(i))
    }

    #[inline]
    pub fn extents(&self) -> &'a [CExtent] {
        // SAFETY: `extents` holds `hdr.total_extents` entries when non-null.
        unsafe { opt_slice(self.raw.extents, self.raw.hdr.total_extents as usize) }
    }

    #[inline]
    pub fn pagestart(&self) -> &'a [u64] {
        // SAFETY: `pagestart` holds `hdr.total_extents` entries when non-null.
        unsafe { opt_slice(self.raw.pagestart, self.raw.hdr.total_extents as usize) }
    }

    #[inline]
    pub fn extlist_pages(&self) -> &'a [u32] {
        let n = usize::try_from(self.raw.nextlist_pages).unwrap_or(0);
        // SAFETY: `extlist_pages` holds `nextlist_pages` entries when non-null.
        unsafe { opt_slice(self.raw.extlist_pages, n) }
    }

    #[inline]
    pub fn inline_payload(&self) -> Option<&'a [u8]> {
        if self.raw.inline_payload.is_null() {
            return None;
        }
        // SAFETY: `inline_payload` points to `inline_len` bytes when non-null.
        Some(unsafe {
            opt_slice(
                self.raw.inline_payload.cast::<u8>(),
                self.raw.inline_len as usize,
            )
        })
    }

    #[inline]
    pub const fn granules(&self) -> &'a [CGranuleDesc] {
        self.granules
    }

    #[inline]
    pub fn granule(&self, idx: usize) -> Option<&'a CGranuleDesc> {
        self.granules.get(idx)
    }

    #[inline]
    pub fn remote(&self) -> Option<NonNull<c_void>> {
        NonNull::new(self.raw.remote)
    }

    #[inline]
    pub fn wide(&self) -> Option<NonNull<c_void>> {
        NonNull::new(self.raw.wide)
    }

    #[inline]
    pub const fn is_remote(&self) -> bool {
        !self.raw.remote.is_null()
    }

    #[inline]
    pub const fn is_wide(&self) -> bool {
        !self.raw.wide.is_null()
    }
}

/// Borrowed view over a C-ABI `CSiftPartDesc`.
#[derive(Copy, Clone, Debug)]
pub struct PartDescRef<'a> {
    raw: &'a CSiftPartDesc,
}

impl<'a> PartDescRef<'a> {
    /// Borrows `ptr` if non-null.
    ///
    /// # Safety
    /// If non-null, `ptr` must point to a valid `CSiftPartDesc` for `'a`.
    #[inline]
    pub unsafe fn from_ptr(ptr: *const CSiftPartDesc) -> Option<Self> {
        unsafe { ptr.as_ref() }.map(Self::from_ref)
    }

    #[inline]
    pub const fn from_ref(raw: &'a CSiftPartDesc) -> Self {
        Self { raw }
    }

    #[inline]
    pub const fn as_raw(&self) -> &'a CSiftPartDesc {
        self.raw
    }

    #[inline]
    pub const fn nrows(&self) -> u64 {
        self.raw.nrows
    }

    #[inline]
    pub const fn ngranules(&self) -> u32 {
        self.raw.ngranules
    }

    #[inline]
    pub const fn part_gen(&self) -> u64 {
        self.raw.part_gen
    }

    #[inline]
    pub const fn level(&self) -> u8 {
        self.raw.level
    }

    #[inline]
    pub const fn header_blk(&self) -> u32 {
        self.raw.header_blk
    }

    #[inline]
    pub const fn has_dv(&self) -> bool {
        self.raw.dv_nblocks > 0
    }

    #[inline]
    pub const fn has_col_delta(&self) -> bool {
        self.raw.col_delta_nblocks > 0
    }
}
