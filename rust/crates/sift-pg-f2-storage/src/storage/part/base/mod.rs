pub use sift_abi::format::{SIFT_PAGE_PAYLOAD, SIFT_PART_FLAG_INLINE_STREAM};
pub mod api;
pub mod dyn_part;
pub mod format;
pub mod format_abi;
pub mod read;
pub mod wide;
pub mod wide_write;
pub use crate::f2::consts::{SEC_WIDE_STREAMS, SIFT_WIDE_BLOCK_SIZE};
pub use crate::f2::consts::{SIFT_SEC_FLAG_BLOCKED, SIFT_SEC_FLAG_COMPRESSED};
use crate::f2::storage::abi::base::CExtent;
pub use crate::f2::storage::abi::base::CSecDirEntry;
pub use crate::f2::storage::abi::consts::SIFT_IOS_MAINT_SEQ;
pub use crate::f2::storage::abi::consts::{SIFT_SEC_FLAG_INLINE, SIFT_SEC_FLAG_NO_CRC};
use crate::guard::opt_slice;
use core::ffi::{c_char, c_int, c_void};
pub use format::*;
pub use read::*;
pub use sift_f2_part::wide_abi_types::*;
pub use sift_pg_col::host::types::{CBlockReq, CCopySlice};
pub use wide::*;
pub use wide_write::*;
/// C-ABI mirror of `SiftSecDecoded` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSecDecoded {
    pub data: *const c_char,
    pub len: u64,
    pub blk_dir: *mut c_void,
}
const _: () = assert!(core::mem::size_of::<CSecDirEntry>() == 24);
const _: () = assert!(core::mem::size_of::<CBlockReq>() == 16);
const _: () = assert!(core::mem::size_of::<CCopySlice>() == 8);
const _: () = assert!(core::mem::size_of::<CWideMeta>() == 80);
const _: () = assert!(core::mem::size_of::<CWideIdxHdr>() == 32);
const _: () = assert!(core::mem::size_of::<CWideStreamLoc>() == 16);
const _: () = assert!(core::mem::size_of::<CWideStreamHdr>() == 40);
const _: () = assert!(core::mem::size_of::<CWideBlockDesc>() == 24);
const _: () = assert!(core::mem::size_of::<CWideNonGranSeg>() == 24);
const _: () = assert!(core::mem::size_of::<CWideGranIdx>() == 32);
const _: () = assert!(core::mem::size_of::<CWideChunkLoc>() == 24);
#[inline]
pub(crate) fn part_nsec(p: *const sift_pg_col::host::types::CSiftPart) -> u16 {
    unsafe { (*p).hdr.nsec }
}
pub use crate::f2::storage::granule::part::part_flags;
#[inline]
pub(crate) fn part_part_gen(p: *const sift_pg_col::host::types::CSiftPart) -> u64 {
    unsafe { (*p).hdr.part_gen }
}
#[inline]
pub(crate) fn part_part_id(p: *const sift_pg_col::host::types::CSiftPart) -> u32 {
    unsafe { (*p).hdr.part_id }
}
pub(crate) use crate::f2::storage::granule::part::part_ncols;
#[inline]
pub(crate) fn part_stream_bytes(p: *const sift_pg_col::host::types::CSiftPart) -> u64 {
    unsafe { (*p).hdr.stream_bytes }
}
#[inline]
pub(crate) fn part_total_extents(p: *const sift_pg_col::host::types::CSiftPart) -> u32 {
    unsafe { (*p).hdr.total_extents }
}
#[inline]
pub(crate) fn part_header_blk(p: *const sift_pg_col::host::types::CSiftPart) -> u32 {
    unsafe { (*p).header_blk }
}
#[inline]
pub(crate) fn part_nextlist_pages(p: *const sift_pg_col::host::types::CSiftPart) -> c_int {
    unsafe { (*p).nextlist_pages }
}
#[inline]
pub(crate) fn part_inline_len(p: *const sift_pg_col::host::types::CSiftPart) -> u32 {
    unsafe { (*p).inline_len }
}
#[inline]
pub(crate) fn part_is_packed(p: *const sift_pg_col::host::types::CSiftPart) -> bool {
    unsafe { (*p).is_packed }
}
#[inline]
pub(crate) fn part_decoded_slot(
    p: *const sift_pg_col::host::types::CSiftPart,
) -> *mut *mut CSecDecoded {
    unsafe { (&raw mut (*p.cast_mut()).decoded).cast() }
}
#[inline]
pub(crate) fn part_io_mode(p: *const sift_pg_col::host::types::CSiftPart) -> c_int {
    unsafe { (*p).io_mode }
}
#[inline]
pub(crate) unsafe fn sift_r3_part_crc32c(data: *const u8, len: usize) -> u32 {
    sift_simd::agg::crc32c(unsafe { opt_slice(data.cast::<u8>(), len) })
}
#[inline]
pub(crate) unsafe fn sift_r3_part_crc32c_pair(
    a: *const c_void,
    alen: usize,
    b: *const c_void,
    blen: usize,
) -> u32 {
    unsafe {
        let mut crc = 0xFFFF_FFFFu32;
        if alen > 0 {
            crc = sift_simd::agg::crc32c_update(crc, opt_slice(a.cast::<u8>(), alen));
        }
        if blen > 0 {
            crc = sift_simd::agg::crc32c_update(crc, opt_slice(b.cast::<u8>(), blen));
        }
        crc ^ 0xFFFF_FFFF
    }
}
pub use crate::f2::storage::root::stor::{
    sift_r3_part_ios_exec_slices_try, sift_r3_part_read_page_cached_try,
    sift_r3_part_read_single_req_try, sift_r3_part_read_streamed_try,
    sift_r3_wide_colz_require_try, sift_r3_wide_note_disk, sift_r3_wide_note_stream,
    sift_r3_wide_read_block_try,
};
sift_pg_base::ptr_field_accessors! { val;
    pub(crate) fn part_secdir(p: *const sift_pg_col::host::types::CSiftPart) -> *const CSecDirEntry = @112;
    pub(crate) fn part_extents(p: *const sift_pg_col::host::types::CSiftPart) -> *const CExtent = @120;
    pub(crate) fn part_pagestart(p: *const sift_pg_col::host::types::CSiftPart) -> *const u64 = @128;
    pub(crate) fn part_extlist_pages(p: *const sift_pg_col::host::types::CSiftPart) -> *const u32 = @144;
    pub(crate) fn part_inline_payload(p: *const sift_pg_col::host::types::CSiftPart) -> *const c_char = @160;
    pub fn part_remote(p: *const sift_pg_col::host::types::CSiftPart) -> *mut c_void = @176;
    pub(crate) fn part_wide(p: *const sift_pg_col::host::types::CSiftPart) -> *mut c_void = @184;
}
