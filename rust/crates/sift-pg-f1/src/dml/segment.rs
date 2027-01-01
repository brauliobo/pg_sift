//! An open column segment.
use crate::dml::stor_direct::{cseg_close, cseg_open};
use crate::seg::core_exports::sift_rs_cseg_page_rows;
use crate::seg::vers_live::{sift_rs_cseg_ver_sum, sift_rs_cseg_ver_unit};
use crate::store::types::CSiftSegEntry;
use core::marker::PhantomData;
use core::ptr::NonNull;
use sift_abi::{HostMemCtx, HostRel};
use sift_f1_store::wire::SIFT_OFFMASK_WORDS;
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_col::host::types::{SiftColSBRefC, SiftColSegmentC};
use sift_table_f1::mvcc::VerSum;
#[repr(transparent)]
pub(crate) struct Segment(SiftColSegmentC);
impl Segment {
    pub(crate) fn units(&self) -> &[SiftColSBRefC] {
        // SAFETY: the open segment owns its directory and schema.
        unsafe { opt_slice(self.0.sbdir, self.0.nsb as usize) }
    }
    pub(crate) fn schema(&self) -> crate::abi::F1SchemaView<'_> {
        // SAFETY: only open segments are borrowed as Segment.
        unsafe { crate::abi::F1SchemaView::from_ref(&*self.0.schema.cast()) }
    }
    pub(crate) fn raw(&mut self) -> *mut SiftColSegmentC {
        &raw mut self.0
    }
}
/// A column segment that is closed when dropped, tied to the lifetime of its open relation and context.
#[derive(Debug)]
pub(crate) struct OpenSegment<'a> {
    raw: NonNull<Segment>,
    _scope: PhantomData<(&'a HostRel, Option<&'a HostMemCtx>)>,
}
impl<'a> OpenSegment<'a> {
    pub(crate) fn open(rel: &'a HostRel, entry: &CSiftSegEntry, cx: Option<&'a HostMemCtx>) -> Result<Self, SiftError> {
        let raw = cseg_open(rel, entry, cx)?;
        NonNull::new(raw.cast())
            .map(|raw| Self { raw, _scope: PhantomData })
            .ok_or_else(|| SiftError::invariant("cseg_open returned null"))
    }
    pub(crate) const fn get(&self) -> &Segment {
        // SAFETY: this value keeps the segment open.
        unsafe { self.raw.as_ref() }
    }
    pub(crate) const fn as_mut(&mut self) -> &mut Segment {
        // SAFETY: this value has exclusive ownership of the open segment.
        unsafe { self.raw.as_mut() }
    }
    pub(crate) const fn as_ptr(&self) -> *mut SiftColSegmentC {
        self.raw.as_ptr().cast()
    }
    /// The directory of the units, one for each superblock range.
    pub(crate) fn units(&self) -> &[SiftColSBRefC] {
        self.get().units()
    }
    pub(crate) fn version_summary(&mut self, unit: u32) -> Result<VerSum, SiftError> {
        // SAFETY: the segment is open.
        unsafe { sift_rs_cseg_ver_sum(self.as_ptr(), unit) }
    }
    /// Reads the insert versions of all rows of a unit.
    pub(crate) fn read_versions(
        &mut self,
        unit: u32,
        xmin: &mut Vec<u32>,
        cmin: &mut Vec<u32>,
    ) -> Result<(), SiftError> {
        let rows = self.units()[unit as usize].nrows as usize;
        xmin.resize(rows, 0);
        cmin.resize(rows, 0);
        // SAFETY: the segment is open, and both vectors have a place for each row of the unit.
        unsafe { sift_rs_cseg_ver_unit(self.as_ptr(), unit, xmin.as_mut_ptr(), cmin.as_mut_ptr()) }
    }
    /// The first row of a block in its unit and the offsets that the unit stores.
    pub(crate) fn block_rows(
        &mut self,
        unit: u32,
        vblock: u32,
    ) -> Result<Option<(u32, [u64; SIFT_OFFMASK_WORDS])>, SiftError> {
        let (mut first, mut offsets, mut found) = (0, [0; SIFT_OFFMASK_WORDS], false);
        // SAFETY: the segment is open, and the mask has a bit for each offset of a block.
        unsafe {
            sift_rs_cseg_page_rows(self.as_ptr(), unit, vblock, &raw mut first, offsets.as_mut_ptr(), &raw mut found)?;
        }
        Ok(found.then_some((first, offsets)))
    }
}
impl Drop for OpenSegment<'_> {
    fn drop(&mut self) {
        drop(cseg_close(self.as_mut()));
    }
}
