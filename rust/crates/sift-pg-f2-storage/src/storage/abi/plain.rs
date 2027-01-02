//! Records of storage that are their bytes.
use super::base::{CGranuleDesc, CRowVer};
use super::granule::CChunkRef;
use crate::f2::storage::granule::part::{CDictsEntry, CTStrideHeader, CTimeStride};
use crate::f2::storage::part::base::{
    CWideBlockDesc, CWideChunkLoc, CWideGranIdx, CWideIdxHdr, CWideMeta, CWideNonGranSeg, CWideStreamHdr,
    CWideStreamLoc,
};
use sift_pg_base::guard::{opt_slice, opt_slice_mut};

/// Records that are read from storage and written to it as they lie in memory.
///
/// # Safety
/// `#[repr(C)]`, only integers, floats and arrays of them, and no padding: every byte pattern is a value and every byte
/// is initialized.
pub unsafe trait Plain: Copy + Default {
    fn as_bytes(&self) -> &[u8] {
        // SAFETY: a plain record is its bytes.
        unsafe { opt_slice(core::ptr::from_ref(self).cast::<u8>(), size_of::<Self>()) }
    }
    fn as_bytes_mut(&mut self) -> &mut [u8] {
        records_as_bytes_mut(core::slice::from_mut(self))
    }
}

/// The bytes of plain records that lie one after the other.
pub(crate) fn records_as_bytes_mut<T: Plain>(records: &mut [T]) -> &mut [u8] {
    // SAFETY: a plain record is its bytes.
    unsafe { opt_slice_mut(records.as_mut_ptr().cast::<u8>(), size_of_val(records)) }
}

pub(crate) fn records_opt<T: Plain>(bytes: &[u8]) -> Option<&[T]> {
    // SAFETY: every bit pattern is valid for a plain record.
    let (prefix, records, tail) = unsafe { bytes.align_to::<T>() };
    (prefix.is_empty() && tail.is_empty()).then_some(records)
}

pub(crate) fn records<T: Plain>(bytes: &[u8]) -> Result<&[T], sift_host::SiftError> {
    records_opt(bytes).ok_or_else(|| crate::storage::common::corrupt_err("Misaligned or incomplete storage record."))
}
macro_rules! plain {
    ($($ty:ty: $size:literal),* $(,)?) => { $(
        const _: () = assert!(size_of::<$ty>() == $size);
        // SAFETY: a `repr(C)` record of integers whose sizes add up to `$size`.
        unsafe impl Plain for $ty {}
    )* };
}
plain!(
    sift_f2_part::prune::SiftVariantExcSummary: 16,
    crate::storage::granule::part::CVersV2Hdr: 16,
    crate::storage::build::stream::CPointHdr: 8,
    crate::storage::l0::delvec::CDvHeaderData: 72,
    crate::host::SiftPreaggSecHdr: 32,
    crate::host::SiftPreaggGranNulls: 8,
    crate::host::SiftPreaggSketchSpec: 8,
    crate::storage::preagg::types::SiftPreaggCubeDesc: 152,
    sift_table_f2::row::pack::SiftRowPackHdr: 32,
    sift_table_f2::row::pack::SiftRowPackBlockEntryV2: 20,
    sift_f2_wire::tags::part_hdr::SiftSecBlockHdr: 32,
    sift_f2_wire::tags::part_hdr::SiftSecBlockDesc: 24,
    u32: 4,
    u64: 8,
    sift_f2_compact::compact_xform_draft_abi_types::CSiftLineagePartRef: 32,
    sift_f2_compact::compact_xform_draft_abi_types::CSiftLineageGranMap: 32,
    sift_f2_compact::compact_xform_draft_abi_types::CSiftLineageFoldedRow: 24,
    CChunkRef: 16,
    sift_pg_col::host::types::CZone: 24,
    sift_pg_col::host::types::CTidIndexEntry: 24,
    sift_pg_table::types::CPendDelRec: 16,
    CRowVer: 8,
    CTStrideHeader: 8,
    CTimeStride: 16,
    CDictsEntry: 24,
    sift_pg_col::host::types::CVariantExcSummary: 16,
    CGranuleDesc: 64,
    CWideStreamLoc: 16,
    CWideBlockDesc: 24,
    CWideChunkLoc: 24,
    CWideNonGranSeg: 24,
    CWideGranIdx: 32,
    CWideIdxHdr: 32,
    CWideStreamHdr: 40,
    CWideMeta: 80,
);
