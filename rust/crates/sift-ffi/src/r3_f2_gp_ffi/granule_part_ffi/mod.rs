//! Live C-ABI cutover replacing `src/col/granule/part/{read,read_tids,write,write_stream,join}.c`.

pub use sift_abi::format::{SIFT_GRANULE_ROWS, SIFT_PAGE_PAYLOAD, SIFT_PART_FLAG_INLINE_STREAM};
pub mod join;
pub mod read;
pub mod read_exports;
pub mod read_tids;
pub mod write;
pub mod write_abi;
pub mod write_stream;

#[allow(unused_imports)]
pub use join::*;
#[allow(unused_imports)]
pub use read::*;
#[allow(unused_imports)]
pub use read_exports::*;
#[allow(unused_imports)]
pub use read_tids::*;
#[allow(unused_imports)]
pub use write::*;
#[allow(unused_imports)]
pub use write_stream::*;

use core::ffi::{c_char, c_int, c_void};

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::f2_part_l0_ffi::vers_codec::{sift_vers_v2_decode_slice, sift_vers_v2_validate_hdr};
use crate::f2d_storage_ffi::abi::CGranuleDesc;
use crate::flip3_f2_storage::codec_blob_ffi::{sift_rs_cc_decode_strs_into, sift_rs_cc_strs_bytes};
use crate::r3_f2_gp_ffi::f2_part_ffi::read::{
    sift_r3_part_read_bytes, sift_r3_part_read_ranges, sift_r3_part_read_section_kept,
};
use crate::r3_f2_gp_ffi::gbuf_ffi::CByteRange;

pub const SEC_GRANULE_DIR: u16 = 0x0002;
pub const SEC_GRANULES: u16 = 0x0003;
pub const SEC_DICTS: u16 = 0x0004;
pub const SEC_VERS: u16 = 0x0100;
pub const SEC_TID_OFFSETS: u16 = 0x0105;
pub const SEC_GRANULE_TSTRIDE: u16 = 0x0110;
pub const SEC_VARIANT_EXC: u16 = 0x0111;
pub const SEC_ZONES: u16 = 0x0200;

pub const SIFT_GRANULE_MAGIC: u32 = 0x4752_4E32;
pub const SIFT_DICTS_CHUNK: u32 = 16384;
pub const SIFT_DICT_KIND_STR: u16 = 0;
pub const SIFT_DICT_KIND_FSST: u16 = 1;
pub const SIFT_DICT_KIND_ZSTD: u16 = 2;
pub const SIFT_ZSTD_DICT_MIN_BYTES: u64 = 1024;
pub const SIFT_ZSTD_DICT_MAX_BYTES: u64 = 16384;
pub const SIFT_GDESC_ALL_FROZEN: u16 = 0x1;
pub const SIFT_GDESC_SINGLE_XACT: u16 = 0x10;
pub const SIFT_PART_F24_COMPACT_VERS: u32 = 0x20;
pub const SIFT_IOS_FULL_SEQ: c_int = 0;
pub const SIFT_IOS_SELECTIVE: c_int = 2;
pub const SIFT_ENC_FRAMED: u16 = 0x8000;
pub const SIFT_FRAME_ROWS: u32 = 256;

/// C-ABI mirror of `SiftDictsEntry` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CDictsEntry {
    pub col: u16,
    pub nchunks: u16,
    pub n: u32,
    pub off: u64,
    pub len: u64,
}

/// C-ABI mirror of `SiftPartDict` (40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CPartDict {
    pub col: u16,
    pub kind: u16,
    pub n: u32,
    pub off: *mut u32,
    pub bytes: *mut c_char,
    pub fsst: *mut c_void,
    pub zstd_ddict: *mut c_void,
}

/// C-ABI mirror of `SiftPartDicts` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CPartDicts {
    pub n: c_int,
    pub _pad: c_int,
    pub d: *mut CPartDict,
    pub dir: *mut CDictsEntry,
}

/// C-ABI mirror of `SiftLazyGranule` (104 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CLazyGranule {
    pub part: *const c_void,
    pub gd: CGranuleDesc,
    pub rec: *mut c_char,
    pub loaded: *mut bool,
    pub base: u64,
    pub prefix_len: u32,
    pub nchunks: u32,
}

/// C-ABI mirror of `SiftRowVer` (8 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CRowVer {
    pub xmin: u32,
    pub cmin: u32,
}

/// C-ABI mirror of `SiftTStrideHeader` (8 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CTStrideHeader {
    pub ngranules: u32,
    pub total_strides: u32,
}

/// C-ABI mirror of `SiftTimeStride` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CTimeStride {
    pub time_min: i64,
    pub time_max: i64,
}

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

/// Per-part auxiliary cache stored in `part->aux` (allocated in `part`'s MemoryContext).
#[repr(C)]
#[derive(Debug)]
pub struct CPartAux {
    pub cx: *mut c_void,
    pub vers_base: *mut u64,
    pub vers_palette: *mut CRowVer,
    pub vers_palette_n: u32,
    pub vers_bit_width: u8,
    pub vers_v2_loaded: bool,
    pub _pad0: [u8; 2],
    pub vers_indices_off: u64,
    pub tstride_off: *mut u32,
    pub tstride_vals: *mut CTimeStride,
    pub tstride_ng: u32,
    pub _pad1: u32,
    pub tstride_data: u64,
    pub tid_end: *mut u32,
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
pub(crate) fn part_flags(p: *const c_void) -> u32 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *p.cast::<u8>().add(12).cast::<u32>() }
}
#[inline]
pub(crate) fn part_ncols(p: *const c_void) -> u16 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *p.cast::<u8>().add(30).cast::<u16>() }
}
#[inline]
pub(crate) fn part_ngranules(p: *const c_void) -> u32 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *p.cast::<u8>().add(48).cast::<u32>() }
}
#[inline]
pub(crate) fn part_fmt21_flags(p: *const c_void) -> u32 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *p.cast::<u8>().add(100).cast::<u32>() }
}
#[inline]
pub(crate) fn part_pin(p: *const c_void) -> *mut c_void {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *p.cast::<u8>().add(104).cast::<*mut c_void>() }
}
#[inline]
pub(crate) fn part_remote(p: *const c_void) -> *const c_void {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *p.cast::<u8>().add(176).cast::<*const c_void>() }
}
#[inline]
pub(crate) fn part_wide(p: *const c_void) -> *const c_void {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *p.cast::<u8>().add(184).cast::<*const c_void>() }
}
#[inline]
pub(crate) fn part_dicts_slot(p: *const c_void) -> *mut *mut CPartDicts {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { p.cast_mut().cast::<u8>().add(192).cast() }
}
#[inline]
pub(crate) fn part_aux_slot(p: *const c_void) -> *mut *mut CPartAux {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { p.cast_mut().cast::<u8>().add(216).cast() }
}
#[inline]
pub(crate) fn part_granule_hdrlen(p: *const c_void) -> u32 {
    16 + (part_ncols(p) as u32 + 1) * 16
}

#[inline]
pub(crate) fn gd_data_off(gd: *const CGranuleDesc) -> u64 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *gd.cast::<u8>().cast::<u64>() }
}
#[inline]
pub(crate) fn gd_data_len(gd: *const CGranuleDesc) -> u32 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *gd.cast::<u8>().add(8).cast::<u32>() }
}
#[inline]
pub(crate) fn gd_nrows(gd: *const CGranuleDesc) -> u16 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *gd.cast::<u8>().add(12).cast::<u16>() }
}
#[inline]
pub(crate) fn gd_flags(gd: *const CGranuleDesc) -> u16 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *gd.cast::<u8>().add(14).cast::<u16>() }
}
#[inline]
pub(crate) fn gd_single_cmin(gd: *const CGranuleDesc) -> u32 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *gd.cast::<u8>().add(20).cast::<u32>() }
}
#[inline]
pub(crate) fn gd_min_xid(gd: *const CGranuleDesc) -> u64 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *gd.cast::<u8>().add(24).cast::<u64>() }
}

#[inline]
pub(crate) fn sec_off(s: *const c_void) -> u64 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *s.cast::<u8>().add(8).cast::<u64>() }
}
#[inline]
pub(crate) fn sec_len(s: *const c_void) -> u64 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *s.cast::<u8>().add(16).cast::<u64>() }
}

#[inline]
pub(crate) unsafe fn sift_r3_gp_cc_strs_bytes_try(
    blob: *const u8,
    blen: u32,
    nstr: u32,
    out: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut total = 0u32;
    // SAFETY: forwards directly to Rust `sift_rs_cc_strs_bytes`.
    let st = unsafe { sift_rs_cc_strs_bytes(blob, blen as usize, nstr, &mut total, err) };
    if st == SiftStatus::Ok {
        // SAFETY: caller provides writable `out`.
        unsafe { *out = total as usize };
    }
    st
}
#[inline]
pub(crate) unsafe fn sift_r3_gp_cc_decode_strs_into_try(
    blob: *const u8,
    blen: u32,
    nstr: u32,
    off: *mut u32,
    bytes: *mut c_char,
    cap: usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards directly to Rust `sift_rs_cc_decode_strs_into`.
    unsafe {
        sift_rs_cc_decode_strs_into(
            blob,
            blen as usize,
            nstr,
            core::ptr::null(),
            off,
            bytes,
            cap,
            err,
        )
    }
}
#[inline]
pub(crate) unsafe fn sift_r3_gp_part_read_bytes_try(
    rel: *mut c_void,
    part: *const c_void,
    off: u64,
    len: u64,
    dst: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards directly to Rust `sift_r3_part_read_bytes`.
    unsafe { sift_r3_part_read_bytes(rel, part, off, len, dst, err) }
}
#[inline]
pub(crate) unsafe fn sift_r3_gp_part_read_ranges_try(
    rel: *mut c_void,
    part: *const c_void,
    ranges: *const CByteRange,
    n: c_int,
    dst: *mut c_void,
    mode: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards directly to Rust `sift_r3_part_read_ranges`.
    unsafe { sift_r3_part_read_ranges(rel, part, ranges, n, dst.cast(), mode, err) }
}
#[inline]
pub(crate) unsafe fn sift_r3_gp_part_read_sec_kept_try(
    rel: *mut c_void,
    part: *const c_void,
    sec: *const c_void,
    off: u64,
    len: u64,
    cx: *mut c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards directly to Rust `sift_r3_part_read_section_kept`.
    unsafe { sift_r3_part_read_section_kept(rel, part, sec.cast(), off, len, cx, out, err) }
}
#[inline]
pub(crate) unsafe fn sift_r3_gp_vers_v2_validate_hdr(
    buf: *const c_char,
    sec_len: u64,
    total_rows: u64,
    out: *mut CVersV2Hdr,
) -> *const c_char {
    // SAFETY: forwards directly to Rust `sift_vers_v2_validate_hdr`.
    unsafe { sift_vers_v2_validate_hdr(buf.cast(), sec_len, total_rows, out.cast()) }
}
#[inline]
pub(crate) unsafe fn sift_r3_gp_vers_v2_indices_off(palette_n: u32) -> u64 {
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
    // SAFETY: forwards directly to Rust `sift_vers_v2_decode_slice`.
    unsafe {
        sift_vers_v2_decode_slice(
            pal.cast(),
            pal_n,
            bw,
            packed,
            bit_off,
            u32::from(nrows),
            out.cast(),
        )
    }
}

unsafe extern "C" {
    pub fn sift_r3_gp_chunk_context(ptr: *const c_void) -> *mut c_void;
    pub fn sift_r3_gp_phase_visit(which: c_int);
    pub fn sift_r3_gp_count_gdir_load();
    pub fn sift_r3_gp_cache_stats_dict(hit: bool);
    pub fn sift_r3_gp_fsst_read_table(
        cx: *mut c_void,
        src: *const u8,
        len: u32,
        out_fsst: *mut *mut c_void,
        out_nsym: *mut u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_gp_zstd_create_ddict_try(
        cx: *mut c_void,
        bytes: *const c_char,
        len: u64,
        out: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_gp_visit_read_ranges_try(
        rel: *mut c_void,
        part: *const c_void,
        ranges: *const CByteRange,
        n: c_int,
        dst: *mut c_char,
        mode: c_int,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_gp_visit_tids_cb_try(
        visit: unsafe extern "C" fn(*mut c_void, u32, *const u64, u16),
        arg: *mut c_void,
        g: u32,
        tids: *const u64,
        nrows: u16,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}
