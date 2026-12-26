//! Shared C-ABI mirrors, constants, and host-safe C hook imports for
//! `f2_part_ffi::{format, wide_write, dyn_part}`.

use core::ffi::{c_char, c_int, c_void};
pub use sift_abi::col::{SIFT_COLTAG_JNULL, SIFT_COLTAG_OBJECT, SIFT_COLTAG_WIDE_BLOB};
pub use sift_abi::format::{
    SIFT_CC_ALG_LZ4, SIFT_CC_ALG_NONE, SIFT_F2_FMT_2_1, SIFT_F2_FMT_2_3, SIFT_F2_FMT_2_4,
    SIFT_PART_EXT_REMOTE, SIFT_PART_FLAG_PACKED_SLOT, SIFT_PART_FLAG_SCOPE,
};
pub use sift_abi::pg::{BLCKSZ, INVALID_BLOCK_NUMBER};

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_f2_l0::l0_wire::part_desc_f21_flags;
use sift_f2_wire::page::{
    PageReader, PageWriter, SIFT_PAGE_DATA_OFFSET, SiftPageOpaque, SiftPageType, page_layout_ok,
};
use sift_f2_wire::tags::{section_flags_allowed, section_known};

use crate::f2d_storage_ffi::abi::{CExtent, CPartDesc};
use crate::f2d_storage_ffi::part_packed_ffi::sift_rs_pack_read;
use crate::f2d_storage_ffi::part_sec_comp_ffi::{
    sift_rs_part_prepare_sections, sift_rs_part_publish_caps,
};
use crate::guard::{opt_slice, opt_slice_mut};
use crate::r3_f2_fm_ffi::core_ext_vis::{sift_rs_extlist_read, sift_rs_extlist_write_guarded};
use crate::r3_f2_gp_ffi::f2_part_ffi::CSecDirEntry;
use crate::r3_f2_gp_ffi::f2_part_ffi::wide::sift_r3_wide_open;
use crate::r3_f2_gp_ffi::granule_part_ffi::write_abi::CSecInput;

pub const SIFT_PARTHDR_MAGIC: u32 = 0x5048_4432;
pub const SIFT_PARTHDR_VERSION_2_0: u16 = 1;
pub use crate::f2::storage::abi::consts::SIFT_PARTHDR_VERSION_2_1;
pub use crate::f2::storage::abi::consts::SIFT_PARTHDR_VERSION_2_3;
pub const SIFT_PARTHDR_VERSION_2_4: u16 = 4;

pub use crate::f2::storage::abi::consts::SIFT_PART_F21_DYN_JSONB;
pub use crate::f2::storage::abi::consts::SIFT_PART_F21_WIDE;
pub const SIFT_PART_F21_SEC_COMP: u32 = 8;
pub const SIFT_PART_F24_BLOCKED_SEC: u32 = 16;
pub const SIFT_PART_F21_KNOWN_MASK: u32 = 0x3f;

pub const SIFT_PART_DESC_KNOWN_SECTIONS: u32 = 1;
pub use crate::f2::storage::abi::consts::SIFT_PART_DESC_AGG_TOTALS;
pub const SIFT_PART_DESC_UNIQUE_FILTER: u32 = 0x4000;

pub const SIFT_PART_PACK_SLOT_SHIFT: u32 = 12;

pub use crate::f2::storage::abi::consts::SIFT_PACKED_MAGIC;
pub use crate::f2::storage::abi::consts::SIFT_PACKED_VERSION;
pub const SIFT_PACKED_MAX_SLOTS: u16 = 16;

pub const SIFT_INLINE_EXTENT_RESERVE: u64 = 256;
pub use crate::f2::storage::abi::consts::SIFT_EXTLIST_CAP;
pub const SIFT_FSM_MAX_EXTENT: u64 = 1024;
pub use crate::f2::storage::abi::consts::SIFT_PT_DATA;
pub const SIFT_PT_PARTHDR: u16 = 34;
pub const SIFT_PT_PACKED_PART: u16 = 43;
pub const SIFT_PART_ID_ANY: u32 = u32::MAX;
pub use crate::f2::storage::abi::consts::SIFT_SEC_FLAG_REQUIRED;
pub const SIFT_SEC_FLAG_KNOWN_MASK: u16 = 0x1f;

pub const SIFT_WIDE_DEFAULT_GRANULE_BYTES: u32 = 10 << 20;
pub const SIFT_WIDE_MIN_COLS: i32 = 32;
pub const SIFT_WIDE_MEM_SPOOL_BYTES: usize = 16 << 20;
pub use crate::f2::storage::abi::consts::SIFT_CHUNK_COMPRESSED;

pub const SEC_DYN_JSONB: u16 = 0x0113;
pub use crate::f2::storage::abi::consts::SEC_LOOKUP_DEPS;
pub use crate::f2::storage::abi::consts::SEC_LOOKUP_RAW_CUBE;
pub const SEC_PREAGG_CONTRIB: u16 = 0x0220;
pub use crate::f2::storage::abi::consts::SEC_LOOKUP_ROUTE;
pub use crate::f2::storage::abi::consts::SEC_PREAGG_CELL_COUNTS;
pub use crate::f2::storage::abi::consts::SEC_TIME_DAYMASK;

#[inline]
pub fn payload_pages(n: u64) -> u64 {
    n.div_ceil(crate::r3_f2_gp_ffi::f2_part_ffi::SIFT_PAGE_PAYLOAD as u64)
}

#[inline]
pub fn payload_bytes(np: u64) -> u64 {
    np * (crate::r3_f2_gp_ffi::f2_part_ffi::SIFT_PAGE_PAYLOAD as u64)
}

/// C-ABI mirror of `SiftPartHeaderData` (104 bytes).
#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct CPartHeaderData {
    pub magic: u32,
    pub version: u16,
    pub nsec: u16,
    pub _pad0: u32,
    pub flags: u32,
    pub part_gen: u64,
    pub part_id: u32,
    pub level: u16,
    pub ncols: u16,
    pub nrows: u64,
    pub stream_bytes: u64,
    pub ngranules: u32,
    pub granule_rows: u32,
    pub min_xid: u64,
    pub max_xid: u64,
    pub total_extents: u32,
    pub ninline_extents: u32,
    pub extlist_blk: u32,
    pub inline_meta_off: u32,
    pub inline_meta_len: u32,
    pub secdir_off: u32,
    pub extents_off: u32,
    pub fmt21_flags: u32,
}

/// C-ABI mirror of `SiftPartWriteOut` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct CPartWriteOut {
    pub total_extents: u32,
    pub extlist_pages: u32,
    pub data_pages: u64,
}

/// C-ABI mirror of `SiftPartMove` (40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CPartMove {
    pub header_blk: u32,
    pub _pad0: u32,
    pub made: *mut CExtent,
    pub nmade: c_int,
    pub _pad1: u32,
    pub freed: *mut CExtent,
    pub nfreed: c_int,
    pub _pad2: u32,
}

impl Default for CPartMove {
    fn default() -> Self {
        Self {
            header_blk: INVALID_BLOCK_NUMBER,
            _pad0: 0,
            made: core::ptr::null_mut(),
            nmade: 0,
            _pad1: 0,
            freed: core::ptr::null_mut(),
            nfreed: 0,
            _pad2: 0,
        }
    }
}

pub use crate::f2::storage::abi::base::CPackedSlot;

/// C-ABI mirror of `SiftPackedPageData` (272 bytes).
#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct CPackedPageData {
    pub magic: u32,
    pub version: u16,
    pub nslots: u16,
    pub _pad0: u32,
    pub used_end: u16,
    pub _pad1: u16,
    pub slots: [CPackedSlot; 16],
}

/// C-ABI mirror of `SiftWideAdaptiveMark` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct CWideAdaptiveMark {
    pub row_start: u64,
    pub cum_bytes: u64,
    pub first_granule: u32,
    pub ngranules: u32,
}

/// Probed dynamic JSONB target metadata returned from C.
#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct CDynProbe {
    pub ok: bool,
    pub is_index: bool,
    pub val_is_bool: bool,
    pub has_wide_blob_reader: bool,
    pub jsonb_att: c_int,
    pub jsonb_col: c_int,
    pub group_col: c_int,
    pub key_col: c_int,
    pub val_col: c_int,
    pub val_kind: c_int,
    pub store: *mut c_void,
}

const _: () = assert!(core::mem::size_of::<CPartHeaderData>() == 104);
const _: () = assert!(core::mem::size_of::<CPartWriteOut>() == 16);
const _: () = assert!(core::mem::size_of::<CPartMove>() == 40);
const _: () = assert!(core::mem::size_of::<CPackedSlot>() == 16);
const _: () = assert!(core::mem::size_of::<CPackedPageData>() == 272);
const _: () = assert!(core::mem::size_of::<CWideAdaptiveMark>() == 24);

// Verified SiftPart mutators (sizeof == 264).
pub const SIZEOF_SIFT_PART: usize = 264;
#[inline]
pub fn part_hdr_mut(p: *mut c_void) -> *mut CPartHeaderData {
    p.cast()
}
#[inline]
pub fn part_secdir_mut(p: *mut c_void) -> *mut *mut CSecDirEntry {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { p.cast::<u8>().add(112).cast() }
}
#[inline]
pub fn part_extents_mut(p: *mut c_void) -> *mut *mut CExtent {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { p.cast::<u8>().add(120).cast() }
}
#[inline]
pub fn part_pagestart_mut(p: *mut c_void) -> *mut *mut u64 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { p.cast::<u8>().add(128).cast() }
}
#[inline]
pub fn part_header_blk_mut(p: *mut c_void) -> *mut u32 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { p.cast::<u8>().add(136).cast() }
}
#[inline]
pub fn part_extlist_pages_mut(p: *mut c_void) -> *mut *mut u32 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { p.cast::<u8>().add(144).cast() }
}
#[inline]
pub fn part_nextlist_pages_mut(p: *mut c_void) -> *mut c_int {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { p.cast::<u8>().add(152).cast() }
}
#[inline]
pub fn part_inline_payload_mut(p: *mut c_void) -> *mut *mut c_char {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { p.cast::<u8>().add(160).cast() }
}
#[inline]
pub fn part_inline_len_mut(p: *mut c_void) -> *mut u32 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { p.cast::<u8>().add(168).cast() }
}
#[inline]
pub fn part_is_packed_mut(p: *mut c_void) -> *mut bool {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { p.cast::<u8>().add(172).cast() }
}
#[inline]
pub fn part_pack_slot_mut(p: *mut c_void) -> *mut u8 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { p.cast::<u8>().add(173).cast() }
}
#[inline]
pub fn part_remote_mut(p: *mut c_void) -> *mut *mut c_void {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { p.cast::<u8>().add(176).cast() }
}
#[inline]
pub fn part_wide_mut(p: *mut c_void) -> *mut *mut c_void {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { p.cast::<u8>().add(184).cast() }
}

// Verified SiftPartDesc field mutators (sizeof == 312).
#[inline]
pub fn pd_part_gen_mut(d: *mut CPartDesc) -> *mut u64 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { d.cast::<u8>().add(0).cast() }
}
#[inline]
pub fn pd_level_mut(d: *mut CPartDesc) -> *mut u8 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { d.cast::<u8>().add(8).cast() }
}
#[inline]
pub fn pd_ext_flags(d: *const CPartDesc) -> u8 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *d.cast::<u8>().add(9) }
}
#[inline]
pub fn pd_flags_mut(d: *mut CPartDesc) -> *mut u16 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { d.cast::<u8>().add(10).cast() }
}
#[inline]
pub fn pd_header_blk_mut(d: *mut CPartDesc) -> *mut u32 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { d.cast::<u8>().add(12).cast() }
}
#[inline]
pub fn pd_dv_blk_mut(d: *mut CPartDesc) -> *mut u32 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { d.cast::<u8>().add(16).cast() }
}
#[inline]
pub fn pd_min_xid_mut(d: *mut CPartDesc) -> *mut u64 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { d.cast::<u8>().add(32).cast() }
}
#[inline]
pub fn pd_max_xid_mut(d: *mut CPartDesc) -> *mut u64 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { d.cast::<u8>().add(40).cast() }
}
#[inline]
pub fn pd_dv_max_xid_mut(d: *mut CPartDesc) -> *mut u64 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { d.cast::<u8>().add(48).cast() }
}
#[inline]
pub fn pd_nrows_mut(d: *mut CPartDesc) -> *mut u64 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { d.cast::<u8>().add(56).cast() }
}
#[inline]
pub fn pd_nbytes_mut(d: *mut CPartDesc) -> *mut u64 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { d.cast::<u8>().add(72).cast() }
}
#[inline]
pub fn pd_tid_min_mut(d: *mut CPartDesc) -> *mut u64 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { d.cast::<u8>().add(192).cast() }
}
#[inline]
pub fn pd_tid_max_mut(d: *mut CPartDesc) -> *mut u64 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { d.cast::<u8>().add(200).cast() }
}
#[inline]
pub fn pd_col_delta_blk_mut(d: *mut CPartDesc) -> *mut u32 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { d.cast::<u8>().add(208).cast() }
}
#[inline]
pub fn pd_ngranules_mut(d: *mut CPartDesc) -> *mut u32 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { d.cast::<u8>().add(224).cast() }
}
#[inline]
pub fn pd_section_flags_mut(d: *mut CPartDesc) -> *mut u32 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { d.cast::<u8>().add(228).cast() }
}

#[inline]
pub(crate) unsafe fn sift_r3_pf_section_known(tag: u16) -> bool {
    section_known(tag)
}
#[inline]
pub(crate) unsafe fn sift_r3_pf_section_flags_allowed(tag: u16, flags: u16) -> bool {
    section_flags_allowed(tag, flags)
}
#[inline]
pub(crate) unsafe fn sift_r3_pf_desc_f21_flags(hdr_ver: u16, fmt21_flags: u32) -> u32 {
    part_desc_f21_flags(hdr_ver, fmt21_flags)
}
#[inline]
pub(crate) unsafe fn sift_r3_pf_crc_init() -> u32 {
    0xFFFF_FFFF
}
#[inline]
pub(crate) unsafe fn sift_r3_pf_crc_comp(crc: u32, data: *const c_void, len: usize) -> u32 {
    // SAFETY: caller provides `len` readable bytes at `data` (or `len == 0`).
    let bytes = unsafe { opt_slice(data.cast::<u8>(), len) };
    sift_simd::agg::crc32c_update(crc, bytes)
}
#[inline]
pub(crate) unsafe fn sift_r3_pf_crc_fin(crc: u32) -> u32 {
    crc ^ 0xFFFF_FFFF
}
#[inline]
pub(crate) unsafe fn sift_r3_pf_page_data(page: *mut c_char) -> *mut c_char {
    // SAFETY: `page` points to an 8 KiB Format 2 page buffer.
    unsafe { page.add(SIFT_PAGE_DATA_OFFSET) }
}
#[inline]
pub(crate) unsafe fn sift_r3_pf_page_get_used(page: *const c_char) -> u32 {
    // SAFETY: `page` points to an 8 KiB Format 2 page buffer.
    let raw = unsafe { core::slice::from_raw_parts(page.cast::<u8>(), BLCKSZ) };
    u16::from_le_bytes([raw[12], raw[13]]).saturating_sub(SIFT_PAGE_DATA_OFFSET as u16) as u32
}
#[inline]
pub(crate) unsafe fn sift_r3_pf_page_set_used(page: *mut c_char, used: u32) {
    // SAFETY: `page` points to a writable 8 KiB Format 2 page buffer.
    let raw = unsafe { core::slice::from_raw_parts_mut(page.cast::<u8>(), BLCKSZ) };
    let lower = (SIFT_PAGE_DATA_OFFSET as u32 + used) as u16;
    raw[12..14].copy_from_slice(&lower.to_le_bytes());
}
#[inline]
pub(crate) unsafe fn sift_r3_pf_page_init_part(
    page: *mut c_char,
    ptype: u16,
    part_gen: u64,
    part_id: u32,
) {
    if let Some(ty) = SiftPageType::from_u16(ptype) {
        // SAFETY: `page` points to a writable 8 KiB page buffer.
        let arr = unsafe { &mut *page.cast::<[u8; BLCKSZ]>() };
        let _ = PageWriter::init(arr, ty, part_gen, part_id);
    }
}
#[inline]
pub(crate) unsafe fn sift_r3_pf_page_seal(page: *mut c_char) {
    // SAFETY: `page` points to an initialized writable 8 KiB page buffer.
    let arr = unsafe { &mut *page.cast::<[u8; BLCKSZ]>() };
    if let Ok(mut w) = PageWriter::from_existing(arr) {
        let _ = w.seal();
    }
}
#[inline]
pub(crate) unsafe fn sift_r3_pf_page_layout_ok(page: *const c_char) -> bool {
    // SAFETY: `page` points to an 8 KiB page buffer.
    page_layout_ok(unsafe { &*page.cast::<[u8; BLCKSZ]>() })
}
#[inline]
pub(crate) unsafe fn sift_r3_pf_page_sum_ok(page: *const c_char) -> bool {
    // SAFETY: `page` points to an 8 KiB page buffer.
    PageReader::open(unsafe { &*page.cast::<[u8; BLCKSZ]>() })
        .map(|r| r.sum_ok())
        .unwrap_or(false)
}
#[inline]
pub(crate) unsafe fn sift_r3_pf_page_opaque_type(page: *const c_char) -> u16 {
    // SAFETY: `page` points to an 8 KiB page buffer.
    SiftPageOpaque::decode(unsafe { &*page.cast::<[u8; BLCKSZ]>() }).page_type
}
#[inline]
pub(crate) unsafe fn sift_r3_pf_page_opaque_part_id(page: *const c_char) -> u32 {
    // SAFETY: `page` points to an 8 KiB page buffer.
    SiftPageOpaque::decode(unsafe { &*page.cast::<[u8; BLCKSZ]>() }).part_id
}
#[inline]
pub(crate) unsafe fn sift_r3_pf_copy_stream_page_try(
    rel: *mut c_void,
    bw: *mut c_void,
    part_gen: u64,
    part_id: u32,
    from: u32,
    to: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut img = [0u8; BLCKSZ];
    // SAFETY: reads `from` block into `img` and validates page header.
    let st = unsafe { sift_r3_pf_blk_copy_try(rel, from, img.as_mut_ptr().cast(), err) };
    if st != SiftStatus::Ok {
        return st;
    }
    // SAFETY: validates `img` against expected type/gen/part_id.
    let st = unsafe {
        sift_r3_pf_page_expect_try(
            rel,
            img.as_ptr().cast(),
            from,
            SIFT_PT_DATA,
            part_gen,
            part_id,
            err,
        )
    };
    if st != SiftStatus::Ok {
        return st;
    }
    let mut fresh = false;
    let mut dst = core::ptr::null_mut();
    // SAFETY: obtains destination page pointer in bulk writer `bw`.
    let st = unsafe {
        sift_r3_pf_bulk_page_try(bw, core::ptr::null_mut(), to, &mut fresh, &mut dst, err)
    };
    if st != SiftStatus::Ok {
        return st;
    }
    // SAFETY: `dst` points to a writable 8 KiB page slot in `bw`.
    unsafe { opt_slice_mut(dst.cast::<u8>(), BLCKSZ).copy_from_slice(&img) };
    SiftStatus::Ok
}
#[inline]
pub(crate) unsafe fn sift_r3_pf_prepare_sections_try(
    secs: *mut CSecInput,
    nsec: c_int,
    hdr_ver: u16,
    fmt21_flags: *mut u32,
    req_compat: *mut u64,
    cx_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards directly to Rust `sift_rs_part_prepare_sections` (same ABI).
    unsafe {
        sift_rs_part_prepare_sections(
            secs.cast(),
            nsec,
            hdr_ver,
            fmt21_flags,
            req_compat,
            cx_out.cast::<*mut HostMemCtx>(),
            err,
        )
    }
}
#[inline]
pub(crate) unsafe fn sift_r3_pf_publish_caps_try(
    rel: *mut c_void,
    hdr_ver: u16,
    fmt21_flags: u32,
    req_compat: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards directly to Rust `sift_rs_part_publish_caps`.
    unsafe { sift_rs_part_publish_caps(rel, hdr_ver, fmt21_flags, req_compat, err) }
}
#[inline]
pub(crate) unsafe fn sift_r3_pf_extlist_write_try(
    rel: *mut c_void,
    part_gen: u64,
    part_id: u32,
    ext: *const CExtent,
    n: c_int,
    guard: *mut c_void,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards directly to Rust `sift_rs_extlist_write_guarded` (`guard` may be null).
    unsafe { sift_rs_extlist_write_guarded(rel, part_gen, part_id, ext.cast(), n, guard, out, err) }
}
#[inline]
pub(crate) unsafe fn sift_r3_pf_extlist_read_try(
    rel: *mut c_void,
    blk: u32,
    part_gen: u64,
    part_id: u32,
    n: c_int,
    pages_out: *mut *mut u32,
    npages_out: *mut c_int,
    out: *mut *mut CExtent,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards directly to Rust `sift_rs_extlist_read`.
    unsafe {
        sift_rs_extlist_read(
            rel,
            blk,
            part_gen,
            part_id,
            n,
            pages_out,
            npages_out,
            out.cast(),
            err,
        )
    }
}
#[inline]
pub(crate) unsafe fn sift_r3_pf_pack_read_try(
    _rel: *mut c_void,
    slot: *const CPackedSlot,
    src: *const c_char,
    len_out: *mut u32,
    out: *mut *mut c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards directly to Rust `sift_rs_pack_read`.
    unsafe { sift_rs_pack_read(slot.cast(), src, len_out, out, err) }
}
#[inline]
pub(crate) unsafe fn sift_r3_pf_wide_open_try(
    rel: *mut c_void,
    part: *const c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards directly to Rust `sift_r3_wide_open`.
    unsafe { sift_r3_wide_open(rel, part, out.cast(), err) }
}

/// Reads a full 8KB block into `dst` via canonical `host_pg/primitives.c`.
///
/// # Safety
/// `rel` is a valid PG `Relation`; `dst` holds `BLCKSZ` writable bytes; `err` is valid.
#[inline]
pub(crate) unsafe fn sift_r3_pf_blk_copy_try(
    rel: *mut c_void,
    blk: u32,
    dst: *mut c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `sift_host_pg_blk_read_copy` runs under `SIFT_HOST_TRY`.
    unsafe { sift_host_pg_blk_read_copy(rel, blk, core::ptr::null_mut(), dst.cast(), err) }
}

pub use crate::f2d_storage_ffi::stor_pg::{
    sift_r3_dyn_builder_create_try, sift_r3_dyn_builder_finish_serialize_try,
    sift_r3_dyn_builder_free, sift_r3_dyn_probe_rel_try, sift_r3_dyn_process_granule_try,
    sift_r3_pf_abandon_quiet, sift_r3_pf_admission_accept_try, sift_r3_pf_buffile_write_try,
    sift_r3_pf_bulk_abort, sift_r3_pf_bulk_finish_try, sift_r3_pf_bulk_n, sift_r3_pf_bulk_open_try,
    sift_r3_pf_bulk_page_try, sift_r3_pf_bulk_run_write_try, sift_r3_pf_call_fill_try,
    sift_r3_pf_desc_set_exact_mask, sift_r3_pf_fsm_alloc_meta_try, sift_r3_pf_holdoff_count,
    sift_r3_pf_manifest_new_gen_try, sift_r3_pf_meta_minor_try, sift_r3_pf_page_expect_try,
    sift_r3_pf_part_alloc_try, sift_r3_pf_part_write_cost_try, sift_r3_pf_point_hit_try,
    sift_r3_pf_preagg_cell_counts_try, sift_r3_pf_relname, sift_r3_pf_temp_file_limit,
    sift_r3_pf_tier_host_open_try, sift_r3_pf_write_hdr_xlog_try,
    sift_r3_pf_write_moved_hdr_page_try,
};
#[inline]
unsafe fn sift_host_pg_blk_read_copy(
    rel: *mut c_void,
    blk: u32,
    bas: *mut c_void,
    dst: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::f2::storage::build::scan::op_dispatch::sift_host_pg_blk_read_copy(
            rel,
            blk,
            bas,
            dst,
            err.cast(),
        )
    }
}
