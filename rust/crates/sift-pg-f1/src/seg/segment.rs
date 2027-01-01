//! An open column segment, as its readers see it.
use crate::abi::bm::{
    LstHeaderC, SetsHeaderC, SetsLeafC, SiftColSBRefC, SiftSectionRefC, SiftSegHeaderDataC, SuperHeaderC, VersHeaderC,
    VersUnitC,
};
use crate::pagg::types::SiftCSuperLeafC;
use crate::seg::SiftCHeadEntC;
use crate::seg::core::seg_read;
use crate::seg::{SegLeaf, SegPriv, SiftColSegmentC};
use crate::table::col::api::{SIFT_COLS_STR, SiftColDef, SiftColSchema};
use crate::table::col::gorder::seek::SiftCGOrdGrpC;
use crate::table::col::point::SiftCPackParC;
use core::cell::Cell;
use core::ffi::c_int;
use core::marker::PhantomData;
use core::ops::Deref;
use core::ptr;
use sift_f1_store::seg_net_records::{NetAggC, NetHeaderC, NetUnitC};
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::{McxtOps, McxtRef};
/// A record that a segment stores as it is in memory.
///
/// # Safety
/// All initialized bytes are a value of the type: it has no reference, no `bool`, no enum and no padding.
pub(crate) unsafe trait Stored: Copy {}
macro_rules! stored {
    ($($ty:ty),* $(,)?) => {
        $(
            // SAFETY: the record holds only integers, and no byte of it is padding.
            unsafe impl Stored for $ty {}
        )*
    };
}
stored!(
    u8,
    u16,
    u32,
    u64,
    i32,
    i64,
    SiftColSBRefC,
    crate::abi::bm::SiftConnStampC,
    SetsHeaderC,
    SetsLeafC,
    SuperHeaderC,
    SiftCSuperLeafC,
    SiftCHeadEntC,
    LstHeaderC,
    VersHeaderC,
    VersUnitC,
    SiftCPackParC,
    NetHeaderC,
    NetUnitC,
    NetAggC,
    SiftCGOrdGrpC,
);
// SAFETY: an array has no bytes but those of its elements.
unsafe impl<T: Stored, const N: usize> Stored for [T; N] {}
/// A stream reader gains schema and unit access once the segment is open.
///
/// `'s` neither grows nor shrinks, so what a reader keeps in the state of the segment lives as long as the segment.
#[derive(Copy, Clone, Debug)]
pub(crate) struct SegmentReader<'s, const OPEN: bool> {
    seg: &'s SiftColSegmentC,
    exact: PhantomData<Cell<&'s ()>>,
}
pub(super) type Stream<'s> = SegmentReader<'s, false>;
pub(crate) type Segment<'s> = SegmentReader<'s, true>;
impl<'s, const OPEN: bool> SegmentReader<'s, OPEN> {
    /// # Safety
    /// The stream is initialized and OPEN requires a complete schema and directory.
    /// The segment and context stay alive without mutable borrows throughout 's.
    #[inline]
    pub(crate) const unsafe fn from_raw(seg: *const SiftColSegmentC) -> Self {
        // SAFETY: the caller keeps the segment open.
        Self { seg: unsafe { &*seg }, exact: PhantomData }
    }
    #[inline]
    pub(crate) const fn as_ptr(self) -> *mut SiftColSegmentC {
        ptr::from_ref(self.seg).cast_mut()
    }
    #[inline]
    pub(crate) fn state(self) -> &'s SegPriv<'s> {
        self.seg.state()
    }
    #[inline]
    pub(crate) fn memory(self) -> McxtRef<'s> {
        // SAFETY: the memory context of the segment lives for `'s`.
        unsafe { McxtRef::from_raw(self.seg.mcxt) }
    }
    #[inline]
    pub(crate) const fn header(self) -> &'s SiftSegHeaderDataC {
        // SAFETY: an open segment has its header.
        unsafe { &*self.seg.hdr }
    }
    #[inline]
    pub(crate) const fn section(self, section: usize) -> &'s SiftSectionRefC {
        &self.header().sections[section]
    }
    /// Fills `into` with what the stream of the segment holds from `at` on.
    pub(crate) fn read<T: Stored>(self, at: u64, into: &mut [T]) -> Result<(), SiftError> {
        // SAFETY: the stream writes bytes only, and every bit pattern is valid for Stored.
        seg_read(self, at, unsafe { opt_slice_mut(into.as_mut_ptr().cast(), size_of_val(into)) })
    }
    pub(crate) fn read_one<T: Stored + Default>(self, at: u64) -> Result<T, SiftError> {
        let mut one = [T::default()];
        self.read(at, &mut one)?;
        Ok(one[0])
    }
}
impl<'s> Segment<'s> {
    pub(super) const fn for_lookup(lookup: &crate::seg::DictLookC<'s>) -> Self {
        Self { seg: lookup.seg, exact: PhantomData }
    }
    pub(super) const fn record(self) -> &'s SiftColSegmentC {
        self.seg
    }
    #[inline]
    pub(crate) const fn schema(self) -> &'s SiftColSchema {
        // SAFETY: an open segment has its schema.
        unsafe { &*self.seg.schema }
    }
    #[inline]
    pub(crate) fn columns(self) -> &'s [SiftColDef] {
        let schema = self.schema();
        // SAFETY: a schema has `ncols` leaves.
        schema.cols()
    }
    #[inline]
    pub(crate) fn is_str(self, col: c_int) -> bool {
        self.columns()[col as usize].store == SIFT_COLS_STR
    }
    #[inline]
    pub(crate) fn leaf(self, col: c_int) -> SegLeaf<'s> {
        self.state().leaf(col as usize)
    }
    #[inline]
    pub(crate) fn change_leaf(self, col: c_int, change: impl FnOnce(&mut SegLeaf<'s>)) {
        self.state().change_leaf(col as usize, change);
    }
    /// The directory of the units, one for each superblock range.
    #[inline]
    pub(crate) fn units(self) -> &'s [SiftColSBRefC] {
        // SAFETY: an open segment has `nsb` units.
        unsafe { opt_slice(self.seg.sbdir, self.seg.nsb as usize) }
    }
    /// The number of rows in the segment.
    #[inline]
    pub(crate) fn rows(self) -> u64 {
        self.units().last().map_or(0, |last| last.rank_base + u64::from(last.nrows))
    }
}
impl<const OPEN: bool> Deref for SegmentReader<'_, OPEN> {
    type Target = SiftColSegmentC;
    #[inline]
    fn deref(&self) -> &SiftColSegmentC {
        self.seg
    }
}

pub(super) fn stored_bytes<T: Stored>(into: &mut [T]) -> &mut [u8] {
    // SAFETY: Stored values have no padding or invalid bit patterns.
    unsafe { opt_slice_mut(into.as_mut_ptr().cast(), size_of_val(into)) }
}
