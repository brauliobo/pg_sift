use crate::core::SiftCUnitViewC;
#[cfg(feature = "host-pg")]
use crate::core::unit::{keyed_load_inner, keyed_walk_begin};
#[cfg(feature = "host-pg")]
use crate::core::unit::{page_offsets_all_inner, sift_rs_cunit_page_offsets};
#[cfg(feature = "host-pg")]
use crate::core::unit_read::unit_parse;
#[cfg(feature = "host-pg")]
use crate::core::unit_read::{
    page_block, sift_cunit_find_rows, sift_cunit_page_sparse_len, sift_cunit_row_page_from,
    sift_rs_cunit_page_offmask_at, unit_chunk, unit_keys, unit_row_keys,
};
#[cfg(feature = "host-pg")]
use crate::core::{MAX_HEAP_TUPLES_PER_PAGE, SIFT_PAGEMASK_WORDS, SiftCKeyedWalkC};
#[cfg(feature = "host-pg")]
use crate::seg::segment::Segment;
#[cfg(feature = "host-pg")]
use crate::table::col::api::SiftColSchema;
use core::marker::PhantomData;
use core::ptr;
#[cfg(feature = "host-pg")]
use sift_abi::format::SIFT_OFFMASK_WORDS;
#[cfg(feature = "host-pg")]
use sift_f1_store::chunk::Chunk;
#[cfg(feature = "host-pg")]
use sift_host::SiftError;
#[cfg(feature = "host-pg")]
use sift_pg_base::guard::opt_slice;
#[cfg(feature = "host-pg")]
use sift_pg_base::pg::{McxtOps, McxtRef};

/// Parsed header and directory of one open unit, tying its slices to `'u`.
#[repr(transparent)]
#[derive(Copy, Clone, Default)]
pub(crate) struct UnitView<'u> {
    pub(super) raw: SiftCUnitViewC,
    _life: PhantomData<&'u [u8]>,
}

impl<'u> UnitView<'u> {
    /// # Safety
    /// `raw` must be a parsed `SiftCUnitViewC` whose backing record stays valid for `'u`.
    #[inline]
    pub(crate) const unsafe fn from_raw(raw: &'u SiftCUnitViewC) -> &'u Self {
        unsafe { &*ptr::from_ref(raw).cast() }
    }

    /// # Safety
    /// `raw` must be a parsed `SiftCUnitViewC` whose backing record stays valid for `'u`.
    #[inline]
    pub(crate) unsafe fn from_raw_mut(raw: &'u mut SiftCUnitViewC) -> &'u mut Self {
        unsafe { &mut *ptr::from_mut(raw).cast() }
    }
}

#[cfg(feature = "host-pg")]
impl<'u> UnitView<'u> {
    #[inline]
    pub(crate) fn with_nrows(nrows: u32) -> Self {
        Self { raw: SiftCUnitViewC { nrows, ..SiftCUnitViewC::default() }, _life: PhantomData }
    }

    #[cfg(feature = "host-pg")]
    pub(crate) fn open_segment(seg: Segment<'u>, u: u32) -> Result<Option<Self>, SiftError> {
        let mut raw = SiftCUnitViewC::default();
        if !crate::seg::seg_checked(seg, |seg| crate::seg::core::cseg_unit_view(seg, u, &mut raw))? {
            return Ok(None);
        }
        Ok(Some(Self { raw, _life: PhantomData }))
    }

    #[cfg(feature = "host-pg")]
    pub(crate) fn parse(raw_bytes: &'u [u8], schema: &'u SiftColSchema) -> Option<Self> {
        let mut raw = SiftCUnitViewC::default();
        unit_parse(raw_bytes, schema, &mut raw).then_some(Self { raw, _life: PhantomData })
    }

    #[cfg(feature = "host-pg")]
    pub(crate) fn fill(&self, seg: Segment<'_>, u: u32, col: usize) -> Result<(), SiftError> {
        let (off, len) = self.chunk_span(col)?;
        if len > 0 {
            crate::seg::seg_checked(seg, |seg| crate::seg::core::cseg_unit_fill(seg, u, off, len))?;
        }
        Ok(())
    }

    #[inline]
    pub(crate) const fn nrows(&self) -> u32 {
        self.raw.nrows
    }

    #[inline]
    pub(crate) const fn npages(&self) -> u32 {
        self.raw.npages
    }

    #[inline]
    pub(crate) const fn keyed(&self) -> bool {
        self.raw.keyed
    }

    #[inline]
    pub(crate) const fn pagemask(&self) -> &[u64; SIFT_PAGEMASK_WORDS] {
        &self.raw.pagemask
    }

    #[inline]
    pub(crate) const fn kblk0(&self) -> u32 {
        self.raw.kblk0
    }

    #[inline]
    pub(crate) const fn kblk1(&self) -> u32 {
        self.raw.kblk1
    }

    #[inline]
    pub(crate) fn chunk_span(&self, col: usize) -> Result<(u32, u32), SiftError> {
        crate::core::unit_read::unit_chunk_span(self, col)
    }

    #[inline]
    pub(crate) fn blocks(&self) -> &'u [u32] {
        if self.raw.blocks.is_null() {
            &[]
        } else {
            // SAFETY: `load_keyed` populates `npages` block numbers.
            unsafe { opt_slice(self.raw.blocks, self.raw.npages as usize) }
        }
    }

    #[inline]
    pub(crate) fn rowstart(&self) -> &[u32] {
        if self.raw.rowstart.is_null() {
            &[]
        } else {
            // SAFETY: parsed unit view holds `npages + 1` row starts.
            unsafe { opt_slice(self.raw.rowstart, self.raw.npages as usize + 1) }
        }
    }

    #[inline]
    pub(crate) fn chunk(&self, col: usize) -> Result<Option<Chunk<'u>>, SiftError> {
        // SAFETY: `self.raw` is parsed for `'u`.
        unsafe { unit_chunk(&self.raw, col) }
    }

    #[inline]
    pub(crate) fn load_keyed(&mut self) -> Result<(), SiftError> {
        keyed_load_inner(&mut self.raw)
    }

    #[inline]
    pub(crate) fn page_rows(&mut self, page: u32) -> Result<Option<(u32, [u64; SIFT_OFFMASK_WORDS])>, SiftError> {
        let Some(p) = self.raw.page[..self.npages() as usize].iter().position(|&n| u32::from(n) == page) else {
            return Ok(None);
        };
        self.load_keyed()?;
        let mut mask = [0; SIFT_OFFMASK_WORDS];
        self.page_offmask_at(p as u32, crate::core::unit::page_sparse_off(&self.raw, p as u32), &mut mask)?;
        Ok(Some((self.rowstart()[p], mask)))
    }

    #[cfg(feature = "host-pg")]
    #[inline]
    pub(crate) fn page_offsets_all(&self) -> Result<(), SiftError> {
        page_offsets_all_inner(self)
    }

    #[cfg(feature = "host-pg")]
    #[inline]
    pub(crate) fn page_offsets(
        &self,
        p: u32,
        offs: &mut [u16; MAX_HEAP_TUPLES_PER_PAGE as usize],
    ) -> Result<(), SiftError> {
        sift_rs_cunit_page_offsets(self, p, offs)
    }

    #[inline]
    pub(crate) fn page_sparse_len(&self, p: u32) -> u32 {
        sift_cunit_page_sparse_len(&self.raw, p)
    }

    #[inline]
    pub(crate) fn page_offmask_at(
        &self,
        p: u32,
        soff: u32,
        om: &mut [u64; SIFT_OFFMASK_WORDS],
    ) -> Result<(), SiftError> {
        sift_rs_cunit_page_offmask_at(self, p, soff, om)
    }

    #[inline]
    pub(crate) fn page_block(&self, sb: u32, p: u32) -> Result<u32, SiftError> {
        page_block(self, sb, p)
    }

    #[inline]
    pub(crate) fn row_page_from(&self, p: u32, row: u32) -> u32 {
        sift_cunit_row_page_from(self.rowstart(), p, row)
    }

    #[inline]
    pub(crate) fn keys(&mut self, sb: u32, out: &mut [u64]) -> Result<(), SiftError> {
        unit_keys(self, sb, out)
    }

    #[inline]
    pub(crate) fn row_keys(&mut self, sb: u32, ords: &[u32], dst: &mut [u64]) -> Result<(), SiftError> {
        unit_row_keys(self, sb, ords, dst)
    }

    #[inline]
    pub(crate) fn find_rows(&self, sb: u32, keys: &[u64], rows: &mut [u32]) -> u32 {
        sift_cunit_find_rows(&self.raw, sb, keys, keys.len() as u32, rows)
    }

    #[inline]
    pub(crate) fn keyed_walk_begin(&mut self) -> Result<SiftCKeyedWalkC, SiftError> {
        keyed_walk_begin(self)
    }

    #[cfg(feature = "host-pg")]
    pub(crate) fn clone_plain_in<'a>(&self, cx: McxtRef<'a>) -> Result<Option<PlainIndex>, SiftError> {
        if self.raw.keyed {
            return Ok(None);
        }
        let mut v = SiftCUnitViewC { npages: self.raw.npages, page: self.raw.page, ..Default::default() };
        let pages = v.npages as usize;
        let sparse = (0..v.npages).map(|p| self.page_sparse_len(p) as usize).sum::<usize>();
        // SAFETY: plain parsed unit views hold valid `rowstart`, `maxoff`, and `sparse` arrays.
        unsafe {
            v.rowstart = cx.alloc_slice(self.rowstart())?.as_ptr();
            v.maxoff = cx.alloc_slice(opt_slice(self.raw.maxoff, pages))?.as_ptr();
            v.sparse = cx.alloc_slice(opt_slice(self.raw.sparse, sparse))?.as_ptr();
        }
        Ok(Some(PlainIndex(v)))
    }
}

#[cfg(feature = "host-pg")]
#[derive(Debug)]
pub struct PlainIndex(SiftCUnitViewC);

#[cfg(feature = "host-pg")]
impl PlainIndex {
    pub(crate) fn find(&self, sb: u32, key: u64) -> u32 {
        let mut row = [u32::MAX];
        sift_cunit_find_rows(&self.0, sb, &[key], 1, &mut row);
        row[0]
    }
}
