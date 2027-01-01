//! Borrowed boundary views over C-ABI granule, schema, and part descriptors.
//!
//! These lightweight `Copy` wrappers borrow the C-ABI struct for lifetime `'a`
//! and expose bounds-checked slice accessors so internal Rust code can iterate
//! safely without raw `*ptr.add(i)` arithmetic.

use crate::f2::manifest::col_delta::cd_att_bit;
use crate::f2::storage::abi::base::sift_f2d_alloc_huge;
use crate::f2::storage::abi::base::{CColDef, CExtent, CPartHeaderData, CSecDirEntry};
use crate::f2::storage::abi::granule::{CChunkRef, CGranuleHeader, CGranuleView, CPartDicts};
use crate::f2::storage::abi::structs::{CSiftColSchema, CSiftPart, CSiftPartDesc};
use crate::f2::storage::granule::part::{CDictsEntry, CPartDict};
use crate::f2::storage::part::base::SecDecoded;
use crate::f2::storage::part::base::read::{alloc_bytes, keep_records};
use crate::f2::storage::part::base::wide::CWidePart;
use core::ffi::{c_char, c_int, c_void};
use core::ptr::NonNull;
use sift_abi::HostMemCtx;
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, write_slice};
use sift_pg_base::zero::FromZeros;
use sift_pg_col::host::types::CSiftPartReadPage;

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
        self.raw.ncols()
    }

    #[inline]
    pub const fn ngroups(&self) -> usize {
        self.raw.ngroups()
    }

    #[inline]
    pub fn cols(&self) -> &'a [CColDef] {
        self.raw.cols()
    }

    #[inline]
    pub fn col(&self, idx: usize) -> Option<&'a CColDef> {
        self.cols().get(idx)
    }

    /// The bits of the column changes that replace a value of attribute `attno`: a change names one leaf, or the
    /// first leaf of the attribute for all of them.
    pub fn attr_delta_bits(&self, attno: i16) -> u64 {
        let leaves = self.cols().iter().zip(1i16..).filter(|(col, _)| col.attno == attno);
        leaves.fold(0, |bits, (_, number)| bits | cd_att_bit(number))
    }

    #[inline]
    pub fn col_ptr(&self, idx: usize) -> Option<*const CColDef> {
        self.col(idx).map(|c| c as *const CColDef)
    }

    #[inline]
    pub fn child_off(&self) -> &'a [i16] {
        self.raw.child_off()
    }

    #[inline]
    pub const fn is_wide(&self) -> bool {
        self.raw.wide
    }

    #[inline]
    pub const fn is_scoped(&self) -> bool {
        self.raw.scoped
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

    #[inline]
    pub const fn from_ref(raw: &'a CGranuleView) -> Self {
        Self { raw, schema: None }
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

/// An open part, borrowed for as long as its memory context lives.
///
/// Reads keep what they decode in the part itself, so this is a pointer and not a `&CSiftPart`: a shared reference to
/// the whole struct would promise that nothing in it changes.
#[derive(Copy, Clone, Debug)]
pub struct PartViewRef<'a> {
    open: sift_pg_col::host::types::OpenPart<'a>,
}

/// One entry of the section directory of an open part.
#[derive(Copy, Clone, Debug)]
pub struct PartSection<'a> {
    part: PartViewRef<'a>,
    entry: &'a CSecDirEntry,
    at: usize,
}

impl<'a> From<sift_pg_col::host::types::OpenPart<'a>> for PartViewRef<'a> {
    fn from(part: sift_pg_col::host::types::OpenPart<'a>) -> Self {
        Self { open: part }
    }
}

impl<'a> PartViewRef<'a> {
    pub fn open(self) -> sift_pg_col::host::types::OpenPart<'a> {
        self.open
    }

    /// Borrows `ptr` if non-null.
    ///
    /// # Safety
    /// If non-null, `ptr` must point to a part that is open for `'a`, writable through this pointer: every array has the
    /// length its header states, `extents` is an allocation even when it is empty, and `decoded`, `read_page` and `wide`
    /// were set by the part reader. No `&mut` to the part exists while this view is used.
    #[inline]
    pub unsafe fn from_ptr(ptr: *const CSiftPart) -> Option<Self> {
        unsafe { sift_pg_col::host::types::OpenPart::borrow(ptr) }.ok().map(Self::from)
    }

    #[inline]
    pub const fn as_ptr(&self) -> *const CSiftPart {
        self.open.raw().as_ptr()
    }

    #[inline]
    pub const fn hdr(&self) -> &'a CPartHeaderData {
        // SAFETY: the part is open for `'a` and its header does not change.
        unsafe { self.open.raw().as_ref().hdr() }
    }

    #[inline]
    pub const fn nrows(&self) -> u64 {
        self.hdr().nrows
    }

    #[inline]
    pub const fn ngranules(&self) -> u32 {
        self.hdr().ngranules
    }

    #[inline]
    pub const fn part_gen(&self) -> u64 {
        self.hdr().part_gen
    }

    #[inline]
    pub const fn part_id(&self) -> u32 {
        self.hdr().part_id
    }

    #[inline]
    pub const fn level(&self) -> u16 {
        self.hdr().level
    }

    #[inline]
    pub const fn ncols(&self) -> u16 {
        self.hdr().ncols
    }

    #[inline]
    pub fn nextlist_pages(&self) -> c_int {
        // SAFETY: as in `hdr`.
        unsafe { self.open.raw().as_ref() }.nextlist_pages()
    }

    #[inline]
    pub fn secdir(&self) -> &'a [CSecDirEntry] {
        unsafe { self.open.raw().as_ref().secdir() }
    }

    /// Binary-searches the sorted section directory by `tag`.
    #[inline]
    pub fn section(&self, tag: u16) -> Option<PartSection<'a>> {
        let dir = self.secdir();
        let at = dir.binary_search_by_key(&tag, |e| e.tag).ok()?;
        Some(PartSection { part: *self, entry: &dir[at], at })
    }

    #[inline]
    pub fn has(&self, tag: u16) -> bool {
        self.section(tag).is_some()
    }

    #[inline]
    pub fn extents(&self) -> &'a [CExtent] {
        unsafe { self.open.raw().as_ref().extents() }
    }

    #[inline]
    pub fn pagestart(&self) -> &'a [u64] {
        unsafe { self.open.raw().as_ref().pagestart() }
    }

    #[inline]
    pub fn extlist_pages(&self) -> &'a [u32] {
        unsafe { self.open.raw().as_ref().extlist_pages() }
    }

    #[inline]
    pub fn inline_payload(&self) -> &'a [u8] {
        unsafe { self.open.raw().as_ref().inline_payload().unwrap_or_default() }
    }

    #[inline]
    pub const fn header_blk(&self) -> u32 {
        // SAFETY: the part is open for `'a`.
        unsafe { (*self.open.raw().as_ptr()).header_blk }
    }

    #[inline]
    pub const fn is_packed(&self) -> bool {
        // SAFETY: the part is open for `'a`.
        unsafe { (*self.open.raw().as_ptr()).is_packed }
    }

    #[inline]
    pub const fn io_mode(&self) -> c_int {
        // SAFETY: the part is open for `'a`.
        unsafe { (*self.open.raw().as_ptr()).io_mode }
    }

    #[inline]
    pub const fn read_uncached(&self) -> bool {
        // SAFETY: the part is open for `'a`.
        unsafe { (*self.open.raw().as_ptr()).read_uncached }
    }

    #[inline]
    pub(crate) const fn pin(&self) -> *mut c_void {
        // SAFETY: the part is open for `'a`.
        unsafe { (*self.open.raw().as_ptr()).pin.cast() }
    }

    #[inline]
    pub fn remote(&self) -> Option<NonNull<c_void>> {
        // SAFETY: the part is open for `'a`.
        NonNull::new(unsafe { (*self.open.raw().as_ptr()).remote })
    }

    #[inline]
    pub fn wide(&self) -> Option<&'a CWidePart> {
        // SAFETY: `wide` is null or what `sift_r3_wide_open` made for this part; it is only read after that.
        unsafe { (*self.open.raw().as_ptr()).wide.cast::<CWidePart>().as_ref() }
    }

    /// The decoded sections, one for each directory entry, made on the first use.
    #[inline]
    pub(crate) fn decoded(&self) -> Option<&'a [SecDecoded]> {
        // SAFETY: `decoded` is null or the array of `alloc_decoded`, with one slot for each entry.
        unsafe {
            let slots = (*self.open.raw().as_ptr()).decoded.cast::<SecDecoded>();
            (!slots.is_null()).then(|| opt_slice(slots, usize::from(self.hdr().nsec)))
        }
    }

    pub(crate) fn decoded_or_alloc(&self) -> Result<&'a [SecDecoded], SiftError> {
        if let Some(slots) = self.decoded() {
            return Ok(slots);
        }
        let bytes = usize::from(self.hdr().nsec).max(1) * size_of::<SecDecoded>();
        // SAFETY: the slots live in the context of the part; all-zero bytes are an empty slot.
        unsafe { (*self.open.raw().as_ptr()).decoded = sift_f2d_alloc_huge(Some(self.context()), bytes, true)? };
        Ok(self.decoded().unwrap_or_default())
    }

    /// The dictionaries if an earlier read opened them.
    #[inline]
    pub(crate) fn dicts(&self) -> Option<&'a CPartDicts> {
        // SAFETY: `dicts` is null or what `keep_dicts` stored; it does not change after that.
        unsafe { (*self.open.raw().as_ptr()).dicts.cast::<CPartDicts>().as_ref() }
    }

    /// Keeps the table of dictionaries of the part, each one still to be decoded.
    pub(crate) fn keep_dicts(&self, entries: &[CDictsEntry]) -> Result<&'a CPartDicts, SiftError> {
        let dicts: Vec<CPartDict> = entries
            .iter()
            .map(|e| CPartDict { col: e.col, kind: (e.nchunks >> 12) as u8, ..CPartDict::new_zeroed() })
            .collect();
        let dir = keep_records(self.context(), entries)?.as_ptr().cast_mut();
        let d = alloc_bytes(Some(self.context()), size_of_val(&dicts[..]))?.cast::<CPartDict>();
        // SAFETY: the memory was just allocated for these values and lives in the context of the part.
        unsafe {
            write_slice(d, &dicts);
            let kept = sift_f2d_alloc_huge(Some(self.context()), size_of::<CPartDicts>(), false)?;
            kept.cast::<CPartDicts>().write(CPartDicts { n: entries.len() as c_int, _pad: 0, d, dir });
            (*self.open.raw().as_ptr()).dicts = kept;
            Ok(&*kept.cast())
        }
    }

    /// The slot for what the granule reader keeps.
    #[inline]
    pub(crate) fn aux_slot(&self) -> *mut *mut c_void {
        // SAFETY: the part is open for `'a`.
        unsafe { &raw mut (*self.open.raw().as_ptr()).aux }
    }

    /// The memory context that holds the arrays of the part.
    #[inline]
    pub(crate) fn context(&self) -> &'a HostMemCtx {
        // SAFETY: `extents` is an allocation, so it has a context, which lives as long as the part.
        unsafe {
            &*sift_pg_base::pg::externs::sift_r3_host_mcxt_chunk_ctx(self.open.raw().as_ref().extents_ptr().cast())
                .cast()
        }
    }

    /// The slot that may hold the page `block`.
    #[inline]
    pub(crate) fn read_page_slot(&self, block: u32) -> Option<NonNull<CSiftPartReadPage>> {
        // SAFETY: `read_page` is null or holds `read_page_mask + 1` slots.
        unsafe {
            let part = self.open.raw().as_ptr();
            NonNull::new((*part).read_page).map(|p| p.add((block & u32::from((*part).read_page_mask)) as usize))
        }
    }
}

impl<'a> PartSection<'a> {
    #[inline]
    pub const fn part(&self) -> PartViewRef<'a> {
        self.part
    }

    #[inline]
    pub const fn entry(&self) -> &'a CSecDirEntry {
        self.entry
    }

    /// The position in the section directory.
    #[inline]
    pub(crate) const fn at(&self) -> usize {
        self.at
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

/// Borrowed view over a deletion vector (`CDv`), exposing its dirty granules and dead row lists as slices.
#[derive(Copy, Clone, Debug)]
pub struct Deletes<'a> {
    raw: &'a crate::f2::storage::l0::delvec::CDv,
}

impl<'a> Deletes<'a> {
    /// Borrows `ptr` if non-null.
    ///
    /// # Safety
    /// If non-null, `ptr` must point to a valid `CDv` whose `gran` and per-granule `rows` live for `'a`.
    #[inline]
    pub unsafe fn from_ptr(ptr: *const crate::f2::storage::l0::delvec::CDv) -> Option<Self> {
        unsafe { ptr.as_ref() }.map(|raw| Self { raw })
    }

    #[inline]
    pub const fn as_raw(self) -> &'a crate::f2::storage::l0::delvec::CDv {
        self.raw
    }

    #[inline]
    pub const fn as_ptr(self) -> *const crate::f2::storage::l0::delvec::CDv {
        core::ptr::from_ref(self.raw)
    }

    #[inline]
    pub fn dirty_granules(self) -> &'a [crate::f2::storage::l0::delvec::CDvGran] {
        // SAFETY: `raw.gran` has `ndirty` initialized entries for `'a`.
        unsafe { opt_slice(self.raw.gran, self.raw.ndirty.max(0) as usize) }
    }

    #[inline]
    pub fn granule(self, granule_id: u32) -> Option<&'a crate::f2::storage::l0::delvec::CDvGran> {
        let granules = self.dirty_granules();
        granules.binary_search_by_key(&granule_id, |g| g.granule_id).ok().map(|at| &granules[at])
    }

    #[inline]
    pub fn dead_rows(self, granule_id: u32) -> &'a [u16] {
        let Some(g) = self.granule(granule_id) else {
            return &[];
        };
        // SAFETY: `g.rows` has `ndead` initialized row indices for `'a`.
        unsafe { opt_slice(g.rows, g.ndead.max(0) as usize) }
    }

    #[inline]
    pub fn dead_count(self, granule_id: u32) -> usize {
        self.granule(granule_id).map_or(0, |g| g.ndead.max(0) as usize)
    }

    #[inline]
    pub fn granules_equal(left: Option<Self>, lg: u32, right: Option<Self>, rg: u32) -> bool {
        left.map_or(&[][..], |d| d.dead_rows(lg)) == right.map_or(&[][..], |d| d.dead_rows(rg))
    }
}
