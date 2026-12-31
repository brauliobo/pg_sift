//! An open column segment.
use crate::dml::stor_direct::{cseg_close, cseg_open};
use crate::seg::core_exports::sift_rs_cseg_page_rows;
use crate::seg::segment::Segment;
use crate::seg::vers_live::{version_summary, version_unit};
use crate::store::types::CSiftSegEntry;
use core::ptr;
use sift_abi::{HostMemCtx, HostRel};
use sift_f1_store::wire::SIFT_OFFMASK_WORDS;
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_col::host::types::{SiftColSBRefC, SiftColSegmentC};
use sift_table_f1::mvcc::VerSum;
/// A column segment that is closed when dropped.
#[derive(Debug)]
pub(crate) struct OpenSegment(*mut SiftColSegmentC);
impl OpenSegment {
    /// # Safety
    /// `rel` stays open and `cx` lives as long as this value.
    pub(crate) unsafe fn open(
        rel: *mut HostRel,
        entry: &CSiftSegEntry,
        cx: *mut HostMemCtx,
    ) -> Result<Self, SiftError> {
        cseg_open(rel, ptr::from_ref(entry).cast(), cx).map(Self)
    }
    pub(crate) const fn get(&self) -> &SiftColSegmentC {
        // SAFETY: this value keeps the segment open.
        unsafe { &*self.0 }
    }
    pub(crate) const fn as_ptr(&self) -> *mut SiftColSegmentC {
        self.0
    }
    /// The directory of the units, one for each superblock range.
    pub(crate) fn units(&self) -> &[SiftColSBRefC] {
        // SAFETY: an open segment has `nsb` units.
        unsafe { opt_slice(self.get().sbdir, self.get().nsb as usize) }
    }
    pub(crate) fn version_summary(&mut self, unit: u32) -> Result<VerSum, SiftError> {
        // SAFETY: the segment is open.
        version_summary(unsafe { Segment::from_raw(self.0) }, unit)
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
        version_unit(unsafe { Segment::from_raw(self.0) }, unit, xmin, cmin)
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
            sift_rs_cseg_page_rows(self.0, unit, vblock, &raw mut first, offsets.as_mut_ptr(), &raw mut found)?;
        }
        Ok(found.then_some((first, offsets)))
    }
}
impl Drop for OpenSegment {
    fn drop(&mut self) {
        drop(cseg_close(self.0));
    }
}
