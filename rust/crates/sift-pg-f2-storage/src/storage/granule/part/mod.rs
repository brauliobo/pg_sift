pub use sift_abi::format::{SIFT_GRANULE_ROWS, SIFT_PAGE_PAYLOAD, SIFT_PART_FLAG_INLINE_STREAM};
pub mod join;
pub mod read;
pub mod read_exports;
pub mod read_tids;
pub mod write;
pub mod write_abi;
pub mod write_stream;
pub use crate::f2::consts::{SEC_ZONES, SIFT_DICT_KIND_FSST, SIFT_DICT_KIND_STR};
use crate::f2::storage::abi::base::CGranuleDesc;
pub use crate::f2::storage::abi::consts::{
    SEC_DICTS, SEC_GRANULE_DIR, SEC_GRANULE_TSTRIDE, SEC_GRANULES, SEC_TID_OFFSETS, SEC_VARIANT_EXC, SEC_VERS,
    SIFT_DICT_KIND_ZSTD, SIFT_DICTS_CHUNK, SIFT_GRANULE_MAGIC,
};
use crate::f2::storage::l0::vers_codec::{sift_vers_v2_decode_slice, sift_vers_v2_validate_hdr};
use core::cell::OnceCell;
use core::ffi::{c_char, c_void};
pub use join::*;
pub use read::*;
pub(crate) use read_exports::*;
pub use write::*;
pub use write_stream::*;
pub const MIN_ZSTD_DICTIONARY_BYTES: u64 = sift_pg_base::abi::consts_shared::SIFT_ZSTD_DICT_MIN_BYTES as u64;
pub use crate::f2::consts::GRANULE_FRAME_ROWS;
pub use crate::f2::consts::SIFT_ZSTD_DICT_MAX_BYTES;
pub use crate::f2::storage::abi::base::CRowVer;
pub use crate::f2::storage::abi::consts::{
    SIFT_ENC_FRAMED, SIFT_GDESC_ALL_FROZEN, SIFT_GDESC_SINGLE_XACT, SIFT_IOS_SELECTIVE, SIFT_PART_F24_COMPACT_VERS,
};
pub use crate::f2::storage::codec::p1::CDictsEntry;
pub use sift_pg_col::host::types::part::{CLazyGranule, CPartDict, CPartDicts, SIFT_IOS_FULL_SEQ};
/// C-ABI mirror of `SiftTStrideHeader` (8 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CTStrideHeader {
    pub ngranules: u32,
    pub total_strides: u32,
}
pub use crate::f2::storage::build::proj_scan::CTimeStride;
/// C-ABI mirror of `SiftChunkFrameHdr` (8 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CChunkFrameHdr {
    pub nframes: u32,
    pub frame_rows: u32,
}
/// C-ABI mirror of `SiftVersV2Hdr` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CVersV2Hdr {
    pub magic: u32,
    pub version: u16,
    pub bit_width: u8,
    pub pad: u8,
    pub palette_n: u32,
    pub pad2: u32,
}
/// What a part keeps of its sections of granules; everything lives in the context of the part.
#[derive(Debug, Default)]
pub(crate) struct PartAux<'a> {
    tid_ends: OnceCell<&'a [u32]>,
    vers_base: OnceCell<&'a [u64]>,
    compact_vers: OnceCell<CompactVers<'a>>,
    strides: OnceCell<Strides<'a>>,
}
#[derive(Copy, Clone, Debug)]
pub(crate) struct CompactVers<'a> {
    palette: &'a [CRowVer],
    bit_width: u8,
    indices_off: u64,
}
#[derive(Copy, Clone, Debug)]
pub(crate) struct Strides<'a> {
    off: &'a [u32],
    data: u64,
    vals: Option<&'a [CTimeStride]>,
}
const _: () = assert!(core::mem::size_of::<CDictsEntry>() == 24);
const _: () = assert!(core::mem::size_of::<CPartDict>() == 40);
const _: () = assert!(core::mem::size_of::<CPartDicts>() == 24);
const _: () = assert!(core::mem::size_of::<CLazyGranule>() == 104);
const _: () = assert!(core::mem::size_of::<CRowVer>() == 8);
const _: () = assert!(core::mem::size_of::<CTStrideHeader>() == 8);
const _: () = assert!(core::mem::size_of::<CTimeStride>() == 16);
const _: () = assert!(core::mem::size_of::<CChunkFrameHdr>() == 8);
const _: () = assert!(core::mem::size_of::<CVersV2Hdr>() == 16);
#[inline]
pub fn part_flags(p: *const sift_pg_col::host::types::CSiftPart) -> u32 {
    unsafe { &*p }.hdr().flags
}
#[inline]
pub(crate) fn part_ncols(p: *const sift_pg_col::host::types::CSiftPart) -> u16 {
    unsafe { &*p }.hdr().ncols
}
#[inline]
pub(crate) fn part_ngranules(p: *const sift_pg_col::host::types::CSiftPart) -> u32 {
    unsafe { &*p }.hdr().ngranules
}
#[inline]
pub(crate) fn gd_data_off(gd: *const CGranuleDesc) -> u64 {
    unsafe { &*gd }.data_off
}
#[inline]
pub(crate) fn gd_data_len(gd: *const CGranuleDesc) -> u32 {
    unsafe { &*gd }.data_len
}
#[inline]
pub fn gd_nrows(gd: *const CGranuleDesc) -> u16 {
    unsafe { &*gd }.nrows
}
#[inline]
pub fn sec_len(s: *const c_void) -> u64 {
    unsafe { (*s.cast::<sift_pg_col::host::types::CSecDirEntry>()).len }
}
#[inline]
pub(crate) unsafe fn sift_r3_gp_vers_v2_validate_hdr(
    buf: *const c_char,
    sec_len: u64,
    total_rows: u64,
    out: *mut CVersV2Hdr,
) -> *const c_char {
    unsafe { sift_vers_v2_validate_hdr(buf.cast(), sec_len, total_rows, out.cast()) }
}
#[inline]
pub(crate) fn sift_r3_gp_vers_v2_indices_off(palette_n: u32) -> u64 {
    16 + u64::from(palette_n) * 8
}
#[inline]
pub(crate) unsafe fn sift_r3_gp_vers_v2_decode_slice(
    pal: *const CRowVer,
    pal_n: u32,
    bw: u8,
    packed: *const u8,
    bit_off: u32,
    nrows: u16,
    out: *mut CRowVer,
) -> bool {
    unsafe { sift_vers_v2_decode_slice(pal.cast(), pal_n, bw, packed, bit_off, u32::from(nrows), out.cast()) }
}
pub use crate::host::{
    sift_r3_gp_cache_stats_dict, sift_r3_gp_chunk_context, sift_r3_gp_count_gdir_load, sift_r3_gp_fsst_read_table,
    sift_r3_gp_phase_visit, sift_r3_gp_visit_read_ranges_try, sift_r3_gp_visit_tids_cb_try,
    sift_r3_gp_zstd_create_ddict_try,
};
