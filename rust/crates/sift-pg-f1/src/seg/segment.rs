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
/// An open segment for as long as the memory context that it lies in.
///
/// `'s` neither grows nor shrinks, so what a reader keeps in the state of the segment lives as long as the segment.
#[derive(Copy, Clone, Debug)]
pub(crate) struct Segment<'s> {
    seg: &'s SiftColSegmentC,
    exact: PhantomData<Cell<&'s ()>>,
}
impl<'s> Segment<'s> {
    /// # Safety
    /// `seg` is an open segment that is not closed during `'s`, `'s` is the time that its memory context lives, and
    /// nothing borrows the segment mutably.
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
    /// Fills `into` with what the stream of the segment holds from `at` on.
    pub(crate) fn read<T: Stored>(self, at: u64, into: &mut [T]) -> Result<(), SiftError> {
        // SAFETY: `T: Stored` has no padding or invalid bit patterns.
        let bytes = unsafe { opt_slice_mut(into.as_mut_ptr().cast::<u8>(), size_of_val(into)) };
        seg_read(self, at, bytes)
    }
    pub(crate) fn read_one<T: Stored + Default>(self, at: u64) -> Result<T, SiftError> {
        let mut one = [T::default()];
        self.read(at, &mut one)?;
        Ok(one[0])
    }
}
impl Deref for Segment<'_> {
    type Target = SiftColSegmentC;
    #[inline]
    fn deref(&self) -> &SiftColSegmentC {
        self.seg
    }
}
