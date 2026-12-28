pub use sift_abi::format::{SIFT_PAGE_PAYLOAD, SIFT_PART_FLAG_INLINE_STREAM};
pub mod api;
pub mod dyn_part;
pub mod format;
pub mod format_abi;
pub mod read;
pub mod wide;
pub mod wide_write;
pub use crate::f2::consts::{SIFT_SEC_FLAG_BLOCKED, SIFT_SEC_FLAG_COMPRESSED};
use crate::f2::storage::abi::base::CExtent;
pub use crate::f2::storage::abi::consts::{SIFT_SEC_FLAG_INLINE, SIFT_SEC_FLAG_NO_CRC};
use crate::f2::storage::part::sec_comp::{
    sift_rs_part_blocked_decompress_all, sift_rs_part_blocked_dir_open,
    sift_rs_part_decompress_prefix, sift_rs_part_decompress_section,
};
use crate::f2::storage::tier::build_anchor::sift_rs_tier_host_read;
use crate::guard::opt_slice;
use core::ffi::{c_char, c_int, c_void};
pub use format::*;
pub use read::*;
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
pub use wide::*;
pub use wide_write::*;
pub const SIFT_SEC_DECOMP_MAX: u64 = 135_266_304;
pub use crate::f2::consts::SEC_WIDE_STREAMS;
pub use crate::f2::storage::abi::consts::SIFT_IOS_MAINT_SEQ;
pub const SIFT_WIDE_STREAM_HDR: u32 = u32::MAX;
pub use crate::f2::consts::SIFT_WIDE_BLOCK_SIZE;
pub const SIFT_WIDE_META_MAGIC: u32 = 0x5346_5750;
pub const SIFT_WIDE_STREAM_MAGIC: u32 = 0x5346_5753;
pub const SIFT_WIDE_IDX_MAGIC: u32 = 0x5346_5749;
pub const SIFT_WIDE_FORMAT_VER_1: u16 = 1;
pub const SIFT_WIDE_FORMAT_VER: u16 = 3;
pub use crate::f2::storage::abi::base::CSecDirEntry;
pub use sift_pg_col::host::types::{CBlockReq, CCopySlice};
/// C-ABI mirror of `SiftSecDecoded` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSecDecoded {
    pub data: *const c_char,
    pub len: u64,
    pub blk_dir: *mut c_void,
}
/// C-ABI mirror of `SiftWideMeta` (80 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CWideMeta {
    pub magic: u32,
    pub version: u16,
    pub flags: u16,
    pub nstreams: u32,
    pub ngranules: u32,
    pub block_size: u32,
    pub granule_bytes_target: u32,
    pub n_adaptive_marks: u32,
    pub crc32c: u32,
    pub idx_phys_off: u64,
    pub idx_phys_len: u64,
    pub phys_bytes: u64,
    pub granules_sec_off: u64,
    pub granules_sec_len: u64,
    pub stream_bytes: u64,
}
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CWideIdxHdr {
    pub magic: u32,
    pub version: u16,
    pub pad: u16,
    pub ngranules: u32,
    pub nstreams: u32,
    pub n_nongran: u32,
    pub n_chunks: u32,
    pub n_marks: u32,
    pub crc32c: u32,
}
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CWideStreamLoc {
    pub phys_off: u64,
    pub phys_len: u64,
}
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CWideStreamHdr {
    pub magic: u32,
    pub version: u16,
    pub pad: u16,
    pub stream_id: u32,
    pub block_size: u32,
    pub nblocks: u32,
    pub crc32c: u32,
    pub raw_bytes: u64,
    pub disk_bytes: u64,
}
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CWideBlockDesc {
    pub file_off: u64,
    pub comp_len: u32,
    pub raw_len: u32,
    pub crc32c: u32,
    pub alg: u16,
    pub flags: u16,
}
/// C-ABI mirror of `SiftWideNonGranSeg` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CWideNonGranSeg {
    pub virt_off: u64,
    pub len: u64,
    pub hdr_raw_off: u64,
}
/// C-ABI mirror of `SiftWideGranIdx` (32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CWideGranIdx {
    pub virt_off: u64,
    pub hdr_raw_off: u64,
    pub data_len: u32,
    pub hdr_len: u32,
    pub chunk_base: u32,
    pub nchunks_stored: u32,
}
/// C-ABI mirror of `SiftWideChunkLoc` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CWideChunkLoc {
    pub virt_off: u32,
    pub len: u32,
    pub raw_off: u64,
    pub stream_id: u16,
    pub pad: u16,
    pub pad2: u32,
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
    unsafe { *p.byte_add(6).cast::<u16>() }
}
pub use crate::f2::storage::granule::part::part_flags;
#[inline]
pub(crate) fn part_part_gen(p: *const sift_pg_col::host::types::CSiftPart) -> u64 {
    unsafe { *p.byte_add(16).cast::<u64>() }
}
#[inline]
pub(crate) fn part_part_id(p: *const sift_pg_col::host::types::CSiftPart) -> u32 {
    unsafe { *p.byte_add(24).cast::<u32>() }
}
pub(crate) use crate::f2::storage::granule::part::part_ncols;
#[inline]
pub(crate) fn part_stream_bytes(p: *const sift_pg_col::host::types::CSiftPart) -> u64 {
    unsafe { *p.byte_add(40).cast::<u64>() }
}
#[inline]
pub(crate) fn part_total_extents(p: *const sift_pg_col::host::types::CSiftPart) -> u32 {
    unsafe { *p.byte_add(72).cast::<u32>() }
}
#[inline]
pub(crate) fn part_header_blk(p: *const sift_pg_col::host::types::CSiftPart) -> u32 {
    unsafe { *p.byte_add(136).cast::<u32>() }
}
#[inline]
pub(crate) fn part_nextlist_pages(p: *const sift_pg_col::host::types::CSiftPart) -> c_int {
    unsafe { *p.byte_add(152).cast::<c_int>() }
}
#[inline]
pub(crate) fn part_inline_len(p: *const sift_pg_col::host::types::CSiftPart) -> u32 {
    unsafe { *p.byte_add(168).cast::<u32>() }
}
#[inline]
pub(crate) fn part_is_packed(p: *const sift_pg_col::host::types::CSiftPart) -> bool {
    unsafe { *p.byte_add(172).cast::<bool>() }
}
#[inline]
pub(crate) fn part_decoded_slot(
    p: *const sift_pg_col::host::types::CSiftPart,
) -> *mut *mut CSecDecoded {
    unsafe { p.cast_mut().byte_add(240).cast() }
}
#[inline]
pub(crate) fn part_io_mode(p: *const sift_pg_col::host::types::CSiftPart) -> c_int {
    unsafe { *p.byte_add(256).cast::<c_int>() }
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
#[inline]
pub(crate) unsafe fn sift_r3_part_tier_read_try(
    rel: *mut HostRel,
    remote: *mut c_void,
    off: u64,
    len: u64,
    dst: *mut u8,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crate::guard::run_ffi(err, || sift_rs_tier_host_read(rel, remote, off, len, dst)) }
}
#[inline]
pub(crate) unsafe fn sift_r3_part_blocked_dir_open_try(
    rel: *mut HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    sec: *const CSecDirEntry,
    cx: *mut sift_abi::HostMemCtx,
    out: *mut *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            sift_rs_part_blocked_dir_open(rel, part, sec, cx.cast::<HostMemCtx>(), out.cast())
        })
    }
}
pub(crate) struct SiftR3PartBlockedDecompAllTryArgs<'a0, 'a1> {
    pub(crate) rel: *mut HostRel,
    pub(crate) part: *const sift_pg_col::host::types::CSiftPart,
    pub(crate) sec: *const CSecDirEntry,
    pub(crate) dir: *mut c_void,
    pub(crate) cx: *mut sift_abi::HostMemCtx,
    pub(crate) len_out: &'a0 mut u64,
    pub(crate) out: *mut *const c_char,
    pub(crate) err: &'a1 mut SiftErrBuf,
}
#[inline]
pub(crate) unsafe fn sift_r3_part_blocked_decomp_all_try(
    SiftR3PartBlockedDecompAllTryArgs {
        rel,
        part,
        sec,
        dir,
        cx,
        len_out,
        out,
        err,
    }: SiftR3PartBlockedDecompAllTryArgs<'_, '_>,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            sift_rs_part_blocked_decompress_all(
                rel,
                part,
                &*sec,
                dir.cast(),
                cx.cast::<HostMemCtx>(),
                len_out,
                out.cast::<*mut c_char>(),
            )
        })
    }
}
pub(crate) struct SiftR3PartDecompSectionTryArgs<'a0, 'a1> {
    pub(crate) _rel: *mut c_void,
    pub(crate) _part: *const sift_pg_col::host::types::CSiftPart,
    pub(crate) sec: *const CSecDirEntry,
    pub(crate) stored: *const c_char,
    pub(crate) cx: *mut sift_abi::HostMemCtx,
    pub(crate) len_out: &'a0 mut u64,
    pub(crate) out: *mut *const c_char,
    pub(crate) err: &'a1 mut SiftErrBuf,
}
#[inline]
pub(crate) unsafe fn sift_r3_part_decomp_section_try(
    SiftR3PartDecompSectionTryArgs {
        _rel,
        _part,
        sec,
        stored,
        cx,
        len_out,
        out,
        err,
    }: SiftR3PartDecompSectionTryArgs<'_, '_>,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            sift_rs_part_decompress_section(
                &*sec,
                stored,
                cx.cast::<HostMemCtx>(),
                len_out,
                out.cast::<*mut c_char>(),
            )
        })
    }
}
#[inline]
pub(crate) unsafe fn sift_r3_part_decomp_prefix_try(
    _rel: *mut c_void,
    _part: *const sift_pg_col::host::types::CSiftPart,
    sec: *const CSecDirEntry,
    stored: *const c_char,
    dst: *mut u8,
    len: u64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            sift_rs_part_decompress_prefix(sec, stored, dst, len)
        })
    }
}
pub use crate::f2::storage::root::stor::{
    SiftR3PartIosExecSlicesTryArgs, SiftR3WideReadBlockTryArgs, sift_r3_part_ios_exec_slices_try,
    sift_r3_part_read_page_cached_try, sift_r3_part_read_single_req_try,
    sift_r3_part_read_streamed_try, sift_r3_wide_colz_require_try, sift_r3_wide_note_disk,
    sift_r3_wide_note_stream, sift_r3_wide_read_block_try,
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
