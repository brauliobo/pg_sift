//! An open column segment.
use crate::dml::stor_direct::{cseg_close, cseg_open};
use crate::seg::core_exports::sift_rs_cseg_page_rows;
use crate::seg::vers_live::{version_summary, version_unit};
use crate::store::types::CSiftSegEntry;
use core::marker::PhantomData;
use core::ptr::NonNull;
use sift_abi::{HostMemCtx, HostRel};
use sift_f1_store::wire::SIFT_OFFMASK_WORDS;
use sift_host::SiftError;

use crate::seg::segment::Segment;
use sift_pg_col::host::types::{SiftColSBRefC, SiftColSegmentC};
use sift_table_f1::mvcc::VerSum;
/// A column segment that is closed when dropped, tied to the lifetime of its open relation and context.
#[derive(Debug)]
pub(crate) struct OpenSegment<'a> {
    raw: NonNull<SiftColSegmentC>,
    _scope: PhantomData<(&'a HostRel, Option<&'a HostMemCtx>)>,
}
impl<'a> OpenSegment<'a> {
    pub(crate) fn open(rel: &'a HostRel, entry: &CSiftSegEntry, cx: Option<&'a HostMemCtx>) -> Result<Self, SiftError> {
        let raw = cseg_open(rel, entry, cx)?;
        NonNull::new(raw.cast())
            .map(|raw| Self { raw, _scope: PhantomData })
            .ok_or_else(|| SiftError::invariant("cseg_open returned null"))
    }
    pub(crate) fn get(&self) -> Segment<'_> {
        // SAFETY: the relation and context outlive the owner, which keeps the segment open.
        unsafe { Segment::from_raw(self.as_ptr()) }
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
        version_summary(self.get(), unit)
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
        version_unit(self.get(), unit, xmin, cmin)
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
        drop(cseg_close(self.get()));
    }
}
