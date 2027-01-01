//! Records that spools and segments store as their bytes.
use crate::fst_api::CSiftFstHeader;
use crate::guard::{opt_slice, opt_slice_mut};
use crate::seg_abi::{
    CSiftAttrColHdr, CSiftAttrDirEntry, CSiftDocSBRef, CSiftFieldDlRef, CSiftFieldDlTrailer, CSiftLive2RegionData,
};
use core::mem::size_of;
use core::ptr;

/// # Safety
/// The type is `repr(C)`, has no padding, and every bit pattern is a value.
pub(crate) unsafe trait Record: Copy {}
// SAFETY: integer fields that fill each record without gaps.
unsafe impl Record for CSiftAttrColHdr {}
unsafe impl Record for CSiftAttrDirEntry {}
unsafe impl Record for CSiftDocSBRef {}
unsafe impl Record for CSiftFieldDlRef {}
unsafe impl Record for CSiftFieldDlTrailer {}
unsafe impl Record for CSiftFstHeader {}
unsafe impl Record for CSiftLive2RegionData {}

pub(crate) fn bytes_of<T: Record>(record: &T) -> &[u8] {
    // SAFETY: a record has no padding.
    unsafe { opt_slice(ptr::from_ref(record).cast(), size_of::<T>()) }
}
pub(crate) fn bytes_of_mut<T: Record>(record: &mut T) -> &mut [u8] {
    // SAFETY: a record has no padding, and any bytes are a value of it.
    unsafe { opt_slice_mut(ptr::from_mut(record).cast(), size_of::<T>()) }
}
