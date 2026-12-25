//! Live C-ABI cutover replacing `src/col/f2/part/{format,read,wide,wide_write,dyn_part}.c`.

pub use sift_abi::format::{SIFT_PAGE_PAYLOAD, SIFT_PART_FLAG_INLINE_STREAM};
pub mod api;
pub mod dyn_part;
pub mod format;
pub mod format_abi;
pub mod read;
pub mod wide;
pub mod wide_write;

#[allow(unused_imports)]
pub use dyn_part::*;
#[allow(unused_imports)]
pub use format::*;
#[allow(unused_imports)]
pub use read::*;
#[allow(unused_imports)]
pub use wide::*;
#[allow(unused_imports)]
pub use wide_write::*;

use core::ffi::{c_char, c_int, c_void};

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use crate::f2d_storage_ffi::abi::CExtent;
use crate::f2d_storage_ffi::build_tier_anchor_ffi::{
    sift_rs_tier_host_read, sift_rs_tier_host_read_ranges,
};
use crate::f2d_storage_ffi::part_sec_comp_ffi::{
    sift_part_blocked_dir_raw_len, sift_rs_part_blocked_decompress_all,
    sift_rs_part_blocked_dir_open, sift_rs_part_blocked_read_slice, sift_rs_part_decompress_prefix,
    sift_rs_part_decompress_section,
};
use crate::guard::opt_slice;
use crate::r3_f2_gp_ffi::gbuf_ffi::CByteRange;

pub const SIFT_SEC_FLAG_INLINE: u16 = 0x2;
pub const SIFT_SEC_FLAG_COMPRESSED: u16 = 0x4;
pub const SIFT_SEC_FLAG_NO_CRC: u16 = 0x8;
pub const SIFT_SEC_FLAG_BLOCKED: u16 = 0x10;
pub const SIFT_SEC_DECOMP_MAX: u64 = 135_266_304;
pub const SIFT_IOS_MAINT_SEQ: c_int = 1;

pub const SEC_WIDE_STREAMS: u16 = 0x112;
pub const SIFT_WIDE_STREAM_HDR: u32 = u32::MAX;
pub const SIFT_WIDE_BLOCK_SIZE: u32 = 65536;
pub const SIFT_WIDE_META_MAGIC: u32 = 0x5346_5750;
pub const SIFT_WIDE_STREAM_MAGIC: u32 = 0x5346_5753;
pub const SIFT_WIDE_IDX_MAGIC: u32 = 0x5346_5749;
pub const SIFT_WIDE_FORMAT_VER_1: u16 = 1;
pub const SIFT_WIDE_FORMAT_VER: u16 = 3;

/// C-ABI mirror of `SiftSecDirEntry` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSecDirEntry {
    pub tag: u16,
    pub flags: u16,
    pub crc32c: u32,
    pub off: u64,
    pub len: u64,
}

/// C-ABI mirror of `SiftBlockReq` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CBlockReq {
    pub blkno: u32,
    pub logical_page: u32,
    pub slice_first: u32,
    pub slice_count: u32,
}

/// C-ABI mirror of `SiftCopySlice` (8 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CCopySlice {
    pub page_off: u16,
    pub len: u16,
    pub dst_off: u32,
}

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

/// C-ABI mirror of `WideIdxHdr` (32 bytes).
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

/// C-ABI mirror of `SiftWideStreamLoc` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CWideStreamLoc {
    pub phys_off: u64,
    pub phys_len: u64,
}

/// C-ABI mirror of `SiftWideStreamHdr` (40 bytes).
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

/// C-ABI mirror of `SiftWideBlockDesc` (24 bytes).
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
pub(crate) fn part_nsec(p: *const c_void) -> u16 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *p.cast::<u8>().add(6).cast::<u16>() }
}
#[inline]
pub(crate) fn part_flags(p: *const c_void) -> u32 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *p.cast::<u8>().add(12).cast::<u32>() }
}
#[inline]
pub(crate) fn part_part_gen(p: *const c_void) -> u64 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *p.cast::<u8>().add(16).cast::<u64>() }
}
#[inline]
pub(crate) fn part_part_id(p: *const c_void) -> u32 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *p.cast::<u8>().add(24).cast::<u32>() }
}
#[inline]
pub(crate) fn part_ncols(p: *const c_void) -> u16 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *p.cast::<u8>().add(30).cast::<u16>() }
}
#[inline]
pub(crate) fn part_stream_bytes(p: *const c_void) -> u64 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *p.cast::<u8>().add(40).cast::<u64>() }
}
#[inline]
pub(crate) fn part_total_extents(p: *const c_void) -> u32 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *p.cast::<u8>().add(72).cast::<u32>() }
}
#[inline]
pub(crate) fn part_secdir(p: *const c_void) -> *const CSecDirEntry {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *p.cast::<u8>().add(112).cast() }
}
#[inline]
pub(crate) fn part_extents(p: *const c_void) -> *const CExtent {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *p.cast::<u8>().add(120).cast() }
}
#[inline]
pub(crate) fn part_pagestart(p: *const c_void) -> *const u64 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *p.cast::<u8>().add(128).cast() }
}
#[inline]
pub(crate) fn part_header_blk(p: *const c_void) -> u32 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *p.cast::<u8>().add(136).cast::<u32>() }
}
#[inline]
pub(crate) fn part_extlist_pages(p: *const c_void) -> *const u32 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *p.cast::<u8>().add(144).cast() }
}
#[inline]
pub(crate) fn part_nextlist_pages(p: *const c_void) -> c_int {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *p.cast::<u8>().add(152).cast::<c_int>() }
}
#[inline]
pub(crate) fn part_inline_payload(p: *const c_void) -> *const c_char {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *p.cast::<u8>().add(160).cast() }
}
#[inline]
pub(crate) fn part_inline_len(p: *const c_void) -> u32 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *p.cast::<u8>().add(168).cast::<u32>() }
}
#[inline]
pub(crate) fn part_is_packed(p: *const c_void) -> bool {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *p.cast::<u8>().add(172).cast::<bool>() }
}
#[inline]
pub(crate) fn part_remote(p: *const c_void) -> *mut c_void {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *p.cast::<u8>().add(176).cast() }
}
#[inline]
pub(crate) fn part_wide(p: *const c_void) -> *mut c_void {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *p.cast::<u8>().add(184).cast() }
}
#[inline]
pub(crate) fn part_decoded_slot(p: *const c_void) -> *mut *mut CSecDecoded {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { p.cast_mut().cast::<u8>().add(240).cast() }
}
#[inline]
pub(crate) fn part_io_mode(p: *const c_void) -> c_int {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *p.cast::<u8>().add(256).cast::<c_int>() }
}

#[inline]
pub(crate) unsafe fn sift_r3_part_crc32c(data: *const c_void, len: usize) -> u32 {
    // SAFETY: caller provides `len` readable bytes at `data` (or `len == 0`).
    sift_simd::agg::crc32c(unsafe { opt_slice(data.cast::<u8>(), len) })
}
#[inline]
pub(crate) unsafe fn sift_r3_part_crc32c_pair(
    a: *const c_void,
    alen: usize,
    b: *const c_void,
    blen: usize,
) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    if alen > 0 {
        // SAFETY: caller provides `alen` readable bytes at `a`.
        crc = sift_simd::agg::crc32c_update(crc, unsafe { opt_slice(a.cast::<u8>(), alen) });
    }
    if blen > 0 {
        // SAFETY: caller provides `blen` readable bytes at `b`.
        crc = sift_simd::agg::crc32c_update(crc, unsafe { opt_slice(b.cast::<u8>(), blen) });
    }
    crc ^ 0xFFFF_FFFF
}
#[inline]
pub(crate) unsafe fn sift_r3_part_tier_read_try(
    rel: *mut c_void,
    remote: *mut c_void,
    off: u64,
    len: u64,
    dst: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards directly to Rust `sift_rs_tier_host_read`.
    unsafe { sift_rs_tier_host_read(rel, remote, off, len, dst, err) }
}
#[inline]
pub(crate) unsafe fn sift_r3_part_tier_read_ranges_try(
    rel: *mut c_void,
    remote: *mut c_void,
    ranges: *const CByteRange,
    n: c_int,
    dst_base: *mut c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards directly to Rust `sift_rs_tier_host_read_ranges`.
    unsafe { sift_rs_tier_host_read_ranges(rel, remote, ranges.cast(), n, dst_base, err) }
}
#[inline]
pub(crate) unsafe fn sift_r3_part_blocked_dir_open_try(
    rel: *mut c_void,
    part: *const c_void,
    sec: *const CSecDirEntry,
    cx: *mut c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards directly to Rust `sift_rs_part_blocked_dir_open`.
    unsafe {
        sift_rs_part_blocked_dir_open(
            rel,
            part,
            sec.cast(),
            cx.cast::<HostMemCtx>(),
            out.cast(),
            err,
        )
    }
}
#[inline]
pub(crate) unsafe fn sift_r3_part_blocked_dir_raw_len(dir: *const c_void) -> u64 {
    // SAFETY: forwards directly to Rust `sift_part_blocked_dir_raw_len`.
    unsafe { sift_part_blocked_dir_raw_len(dir.cast()) }
}
#[inline]
pub(crate) unsafe fn sift_r3_part_blocked_decomp_all_try(
    rel: *mut c_void,
    part: *const c_void,
    sec: *const CSecDirEntry,
    dir: *mut c_void,
    cx: *mut c_void,
    len_out: *mut u64,
    out: *mut *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards directly to Rust `sift_rs_part_blocked_decompress_all`.
    unsafe {
        sift_rs_part_blocked_decompress_all(
            rel,
            part,
            sec.cast(),
            dir.cast(),
            cx.cast::<HostMemCtx>(),
            len_out,
            out.cast::<*mut c_char>(),
            err,
        )
    }
}
#[inline]
pub(crate) unsafe fn sift_r3_part_blocked_read_slice_try(
    rel: *mut c_void,
    part: *const c_void,
    sec: *const CSecDirEntry,
    dir: *mut c_void,
    off: u64,
    len: u64,
    dst: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards directly to Rust `sift_rs_part_blocked_read_slice`.
    unsafe {
        sift_rs_part_blocked_read_slice(rel, part, sec.cast(), dir.cast(), off, len, dst, err)
    }
}
#[inline]
pub(crate) unsafe fn sift_r3_part_decomp_section_try(
    _rel: *mut c_void,
    _part: *const c_void,
    sec: *const CSecDirEntry,
    stored: *const c_char,
    cx: *mut c_void,
    len_out: *mut u64,
    out: *mut *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards directly to Rust `sift_rs_part_decompress_section`.
    unsafe {
        sift_rs_part_decompress_section(
            sec.cast(),
            stored,
            cx.cast::<HostMemCtx>(),
            len_out,
            out.cast::<*mut c_char>(),
            err,
        )
    }
}
#[inline]
pub(crate) unsafe fn sift_r3_part_decomp_prefix_try(
    _rel: *mut c_void,
    _part: *const c_void,
    sec: *const CSecDirEntry,
    stored: *const c_char,
    dst: *mut c_void,
    len: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards directly to Rust `sift_rs_part_decompress_prefix`.
    unsafe { sift_rs_part_decompress_prefix(sec.cast(), stored, dst, len, err) }
}

pub use crate::f2d_storage_ffi::stor_pg::{
    sift_r3_part_ios_exec_slices_try, sift_r3_part_read_page_cached_try,
    sift_r3_part_read_single_req_try, sift_r3_part_read_streamed_try,
    sift_r3_wide_colz_require_try, sift_r3_wide_note_disk, sift_r3_wide_note_stream,
    sift_r3_wide_read_block_try,
};
