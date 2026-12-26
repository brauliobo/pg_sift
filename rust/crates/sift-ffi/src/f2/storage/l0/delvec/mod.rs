//! Live C-ABI cutover replacing `src/col/f2/del/{delvec,delvec_delta,delvec_write,delvec_v2,delvec_append}.c`.

pub use sift_abi::format::{
    SIFT_DV_MASK_WORDS, SIFT_F2_FMT_2_3, SIFT_GRANULE_ROWS, SIFT_PAGE_PAYLOAD,
    SIFT_PART_EXT_REMOTE, SIFT_PART_FLAG_DV_SETTLED, SIFT_PART_FLAG_HAS_TIME0,
};
pub use sift_abi::pg::INVALID_BLOCK_NUMBER;
pub mod api;
pub mod consolidate;
pub mod dv_core;
pub mod dv_delta;
pub mod dv_delta_exports;
pub mod dv_exports;
pub mod pg_leaf;
pub mod v2_append;
pub mod write;

pub use pg_leaf::{
    sift_r3_dv_conflict_out_try, sift_r3_dv_consolidate_try, sift_r3_dv_count_image_walk,
    sift_r3_dv_fsm_alloc, sift_r3_dv_fsm_alloc_meta, sift_r3_dv_fsm_alloc_stream,
    sift_r3_dv_guard_track_blocks, sift_r3_dv_guard_track_extents, sift_r3_dv_horizon_open_try,
    sift_r3_dv_meta_upgrade_v2, sift_r3_dv_ops_committed, sift_r3_dv_ops_fxid,
    sift_r3_dv_phase_visit, sift_r3_dv_settle_aux_try, sift_r3_dv_test_fail_replace,
    sift_r3_dv_write_delta_try, sift_r3_dv_write_fn_try, sift_r3_dv_write_streams_try,
};

pub(crate) use self::consolidate::sift_r3_dv_set_meta_try;

#[allow(unused_imports)]
pub use dv_core::*;
#[allow(unused_imports)]
pub use dv_delta::*;
#[allow(unused_imports)]
pub use dv_delta_exports::*;
#[allow(unused_imports)]
pub use dv_exports::*;
#[allow(unused_imports)]
pub use v2_append::*;
#[allow(unused_imports)]
pub use write::*;

use core::ffi::{c_char, c_int, c_void};

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::f2d_storage_ffi::abi::{CExtent, CPartDesc};

#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_DV_MAGIC;
pub const SIFT_DV_VERSION: u16 = 1;
pub const SIFT_DV_VERSION_V2: u16 = 2;
pub const SIFT_DV_ARRAY_MAX: u32 = 512;
pub const SIFT_DV_BITMAP_BYTES: usize = 1024;
pub const SIFT_DVG_RLE_MAX_UNIQ: usize = 32;
pub const SIFT_DVG_KIND_MASK: u16 = 0xFF;
pub const SIFT_DVG_SINGLE_XMAX: u16 = 0x100;
pub const SIFT_DVG_RLE_XMAX: u16 = 0x200;
pub const SIFT_DV_ARRAY16: u16 = 1;
pub const SIFT_DV_BITMAP: u16 = 2;
pub const SIFT_DV_ALL_DEAD: u16 = 3;
pub const SIFT_DV_FLAG_HAS_XMAX: u16 = 1;
#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_DV_FLAG_ALL_SETTLED;
pub const SIFT_DV_FLAG_SINGLE_XMAX: u16 = 4;
pub const SIFT_DV_FLAG_DELTA_TAIL: u16 = 8;
pub const SIFT_DV_FLAG_RLE_XMAX: u16 = 16;
pub const SIFT_DV_FLAG_HAS_COV: u16 = 32;
pub const SIFT_DV_DELTA_MAGIC: u16 = 0x4443;
pub const SIFT_DV_DELTA_MAGIC32: u16 = 0x4434;
pub const SIFT_DV_DELTA_MAX_MARKS: usize = 2048;
pub const SIFT_DV_DELTA_SETTLED: u16 = 1;
pub use crate::f2::storage::abi::consts::SIFT_FSM_MAX_EXTENT;
pub const SIFT_DV_MAX_EXTENTS: usize = 1010;
pub use crate::f2::storage::abi::consts::MAX_GENERIC_XLOG_PAGES;
pub const SIFT_PART_DESC_HAS_DELTA_TAIL: u32 = 64;
pub const SIFT_PART_DESC_DV_TAIL_KNOWN: u32 = 32;
pub const SIFT_PART_DESC_DV_META: u32 = 16;
pub const SIFT_F23_DV_V2: u64 = 134_217_728;

#[inline]
pub(crate) fn payload_page(off: u64) -> u64 {
    off / (SIFT_PAGE_PAYLOAD as u64)
}

#[inline]
pub(crate) fn payload_pages(len: u64) -> u32 {
    if len == 0 {
        1
    } else {
        len.div_ceil(SIFT_PAGE_PAYLOAD as u64) as u32
    }
}

#[inline]
pub(crate) fn payload_bytes(pages: u64) -> u64 {
    pages * (SIFT_PAGE_PAYLOAD as u64)
}

#[inline]
pub(crate) fn dv_hdr_is_v2(h: &CDvHeaderData) -> bool {
    h.version == SIFT_DV_VERSION_V2 && (h.flags & SIFT_DV_FLAG_HAS_COV) != 0
}

#[inline]
pub(crate) fn dv_hdr_ver_ok(h: &CDvHeaderData) -> bool {
    h.version == SIFT_DV_VERSION || dv_hdr_is_v2(h)
}

#[inline]
pub(crate) fn dv_entries_off(bytes: *const u8) -> u32 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let h = unsafe { &*bytes.cast::<CDvHeaderData>() };
    if dv_hdr_is_v2(h) {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let cov = unsafe {
            &*bytes
                .add(core::mem::size_of::<CDvHeaderData>())
                .cast::<CDvCoverage>()
        };
        cov.entries_off
    } else {
        core::mem::size_of::<CDvHeaderData>() as u32
    }
}

/// C-ABI mirror of `SiftDvHeaderData` (72 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CDvHeaderData {
    pub magic: u32,
    pub version: u16,
    pub flags: u16,
    pub crc32c: u32,
    pub ngranules: u32,
    pub part_gen: u64,
    pub dv_gen: u64,
    pub xid_min: u64,
    pub xid_max: u64,
    pub ndead_total: u64,
    pub ndirty_granules: u32,
    pub stream_len: u32,
    pub nextents: u32,
    pub pad: u32,
}

/// C-ABI mirror of `SiftDvCoverage` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CDvCoverage {
    pub nwords: u32,
    pub bitmap_crc: u32,
    pub entries_off: u32,
    pub coverage_flags: u32,
}

/// C-ABI mirror of `SiftDvGranuleEntry` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CDvGranuleEntry {
    pub granule_id: u32,
    pub kind: u16,
    pub ndead: u16,
    pub payload_off: u32,
    pub xmax_off: u32,
    pub xid_max: u64,
}

pub use crate::f2::storage::abi::base::CDvXmaxEntry;

/// C-ABI mirror of `SiftDvMark` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CDvMark {
    pub granule: u32,
    pub row: u16,
    pub _pad: u16,
    pub xmax: u32,
    pub cmax: u32,
}

/// C-ABI mirror of `SiftDvGran` (40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CDvGran {
    pub granule_id: u32,
    pub granule_rows: u16,
    pub _pad0: u16,
    pub ndead: c_int,
    pub _pad1: c_int,
    pub rows: *mut u16,
    pub xmax: *mut CDvXmaxEntry,
    pub xid_max: u64,
}

/// C-ABI mirror of `SiftDv` (48 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CDv {
    pub part_gen: u64,
    pub dv_gen: u64,
    pub ngranules: u32,
    pub ndirty: c_int,
    pub stream_flags: u16,
    pub _pad: [u8; 6],
    pub stream_xid_max: u64,
    pub gran: *mut CDvGran,
}

/// C-ABI mirror of `SiftDvOps` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CDvOps {
    pub ctx: *mut c_void,
    pub committed: Option<unsafe extern "C" fn(ctx: *mut c_void, xmax: u32) -> bool>,
    pub fxid: Option<unsafe extern "C" fn(ctx: *mut c_void, xmax: u32) -> u64>,
}

/// C-ABI mirror of `SiftDvStream` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CDvStream {
    pub bytes: *mut c_char,
    pub len: u32,
    pub _pad: u32,
    pub dv_gen: u64,
}

/// C-ABI mirror of `SiftDvQPage` (40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CDvQPage {
    pub blk: u32,
    pub _pad0: u32,
    pub bytes: *const c_char,
    pub n: u32,
    pub _pad1: u32,
    pub gen_id: u64,
    pub part_id: u32,
    pub _pad2: u32,
}

/// C-ABI mirror of `SiftDvDeltaChunkHdr` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CDvDeltaChunkHdr {
    pub magic: u16,
    pub granule_id: u16,
    pub nmarks: u16,
    pub chunk_flags: u16,
    pub xmax: u32,
    pub cmax: u32,
}

/// C-ABI mirror of `SiftDvDeltaChunkHdr32` (20 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CDvDeltaChunkHdr32 {
    pub magic: u16,
    pub nmarks: u16,
    pub granule_id: u32,
    pub chunk_flags: u16,
    pub pad: u16,
    pub xmax: u32,
    pub cmax: u32,
}

/// Opaque-to-C `SiftDvAppend` header (100 bytes before `data[]`, padded to 104 by Rust align 8).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CDvAppend {
    pub header: CDvHeaderData,
    pub cov: CDvCoverage,
    pub oldlen: u32,
    pub has_cov: bool,
    pub _pad: [u8; 3],
    pub cov_bytes: u32,
}

pub type CDvWriteFn = unsafe extern "C" fn(rel: *mut c_void, q: *const CDvQPage, nq: c_int);

const _: () = assert!(core::mem::size_of::<CDvHeaderData>() == 72);
const _: () = assert!(core::mem::size_of::<CDvCoverage>() == 16);
const _: () = assert!(core::mem::size_of::<CDvGranuleEntry>() == 24);
const _: () = assert!(core::mem::size_of::<CDvXmaxEntry>() == 8);
const _: () = assert!(core::mem::size_of::<CDvMark>() == 16);
const _: () = assert!(core::mem::size_of::<CDvGran>() == 40);
const _: () = assert!(core::mem::size_of::<CDv>() == 48);
const _: () = assert!(core::mem::size_of::<CDvOps>() == 24);
const _: () = assert!(core::mem::size_of::<CDvStream>() == 24);
const _: () = assert!(core::mem::size_of::<CDvQPage>() == 40);
const _: () = assert!(core::mem::size_of::<CDvDeltaChunkHdr>() == 16);
const _: () = assert!(core::mem::size_of::<CDvDeltaChunkHdr32>() == 20);

/// Accessor helpers on `CPartDesc` (312 bytes) using verified gcc offsets.
#[inline]
pub(crate) unsafe fn desc_u16_mut(d: *mut CPartDesc, off: usize) -> *mut u16 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { d.cast::<u8>().add(off).cast::<u16>() }
}
#[inline]
pub(crate) unsafe fn desc_u32_mut(d: *mut CPartDesc, off: usize) -> *mut u32 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { d.cast::<u8>().add(off).cast::<u32>() }
}
#[inline]
pub(crate) unsafe fn desc_u64_mut(d: *mut CPartDesc, off: usize) -> *mut u64 {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { d.cast::<u8>().add(off).cast::<u64>() }
}

pub const DESC_PART_GEN_OFF: usize = 0;
pub const DESC_EXT_FLAGS_OFF: usize = 9;
pub const DESC_FLAGS_OFF: usize = 10;
pub const DESC_HEADER_BLK_OFF: usize = 12;
pub const DESC_DV_BLK_OFF: usize = 16;
pub const DESC_DV_NBLOCKS_OFF: usize = 20;
pub const DESC_DV_GEN_OFF: usize = 24;
pub const DESC_DV_MAX_XID_OFF: usize = 48;
pub const DESC_NDEAD_OFF: usize = 64;
pub const DESC_TIME_MIN_OFF: usize = 160;
pub const DESC_TIME_MAX_OFF: usize = 176;
pub const DESC_NGRANULES_OFF: usize = 224;
pub const DESC_SEC_FLAGS_OFF: usize = 228;
pub const DESC_DV_NROWS_OFF: usize = 232;
pub const DESC_DV_TMIN_OFF: usize = 240;
pub const DESC_DV_TMAX_OFF: usize = 248;

#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_H_RUNNING;
pub use crate::f2::storage::abi::consts::SIFT_H_ABORTED;
pub use crate::f2::storage::abi::consts::SIFT_H_COMMITTED_NEW;
pub use crate::f2::storage::abi::consts::SIFT_H_COMMITTED_OLD;
pub use crate::f2::storage::abi::consts::SNAPSHOT_ANY;

/// C-ABI mirror of `SiftDvWalk` (72 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CDvWalk {
    pub rel: *mut c_void,
    pub desc: *const CPartDesc,
    pub granule_rows: *const u16,
    pub bytes: *const c_char,
    pub len: u32,
    pub base_len: u32,
    pub e: u32,
    pub t: c_int,
    pub tail: *mut CDv,
    pub ent: *const CDvGranuleEntry,
    pub patched: bool,
    pub _pad: [u8; 7],
}

/// C-ABI mirror of `SiftDvMask` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CDvMask {
    pub bits: *const u64,
    pub ndead: c_int,
    pub _pad: c_int,
}

/// C-ABI mirror of `SiftChainStamp` (32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CChainStamp {
    pub lsn: u64,
    pub count: u64,
    pub pages: u32,
    pub _pad: u32,
    pub max_xid: u64,
}

/// Opaque C-ABI buffer for `SiftXidCache` (536 bytes, align 8).
#[repr(C, align(8))]
#[derive(Copy, Clone, Debug)]
pub struct CXidCacheBuf(pub [u8; 536]);

/// Opaque C-ABI buffer for `SiftXidHorizonCache` (528 bytes, align 8).
#[repr(C, align(8))]
#[derive(Copy, Clone, Debug)]
pub struct CXidHorizonCacheBuf(pub [u8; 528]);

impl CXidHorizonCacheBuf {
    #[inline]
    pub fn next_fxid(&self) -> u64 {
        // `next` is at offset 0 of `SiftXidHorizonCache`.
        u64::from_ne_bytes(self.0[0..8].try_into().unwrap_or([0; 8]))
    }
}

/// C-ABI mirror of `SiftDvHorizon` (552 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CDvHorizon {
    pub hc: CXidHorizonCacheBuf,
    pub ops: CDvOps,
}

const _: () = assert!(core::mem::size_of::<CDvWalk>() == 72);
const _: () = assert!(core::mem::size_of::<CDvMask>() == 16);
const _: () = assert!(core::mem::size_of::<CChainStamp>() == 32);
const _: () = assert!(core::mem::size_of::<CDvHorizon>() == 552);

#[inline]
pub(crate) fn xid_is_valid(x: u32) -> bool {
    x != 0
}
#[inline]
pub(crate) fn xid_is_normal(x: u32) -> bool {
    x >= 3
}
#[inline]
pub(crate) fn fxid_is_valid(x: u64) -> bool {
    x != 0
}
#[inline]
pub(crate) fn fxid_precedes(a: u64, b: u64) -> bool {
    a < b
}
#[inline]
pub(crate) fn fxid_follows(a: u64, b: u64) -> bool {
    a > b
}

// Host leaf functions live in `pg_leaf.rs` backed by `src/host_pg/f2_del_uniq_pg.c`.

/// Direct Rust call to `sift_dv_image_header`.
///
/// # Safety
/// `img` must be a valid `CDvImage`.
#[inline]
pub unsafe fn sift_r3_dv_image_header(img: *const c_void) -> *const CDvHeaderData {
    unsafe { dv_exports::sift_dv_image_header(img.cast()) }
}

/// Direct Rust call to `sift_xid_cache_init`.
///
/// # Safety
/// `xc` and `snap` must be valid.
#[inline]
pub unsafe fn sift_r3_dv_xid_cache_init(xc: *mut CXidCacheBuf, snap: *mut c_void) {
    unsafe { crate::r3_core_ffi::xid_cache::sift_xid_cache_init(xc.cast(), snap) };
}

/// Direct Rust call to `sift_vis_deleted_cached`.
///
/// # Safety
/// `xc` and `out` must be valid.
#[inline]
pub unsafe fn sift_r3_dv_vis_deleted_cached_try(
    xc: *mut CXidCacheBuf,
    xmax: u32,
    cmax: u32,
    out: *mut bool,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *out = crate::f2d_storage_ffi::part_vis_ffi::sift_vis_deleted_cached(xc.cast(), xmax, cmax);
    }
    SiftStatus::Ok
}

/// Delegates to canonical `sift_r3_uniq_xid_is_current`.
///
/// # Safety
/// Safe in PostgreSQL backend context.
#[inline]
pub unsafe fn sift_r3_dv_xid_is_current(xid: u32) -> bool {
    unsafe { crate::r3_f2_gp_ffi::uniq_ffi::sift_r3_uniq_xid_is_current(xid) }
}

/// Direct Rust call to `sift_xid_horizon_init`.
///
/// # Safety
/// `hc` must be valid.
#[inline]
pub unsafe fn sift_r3_dv_horizon_init_try(
    hc: *mut CXidHorizonCacheBuf,
    horizon: u64,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::r3_core_ffi::xid_cache::sift_xid_horizon_init(
            hc.cast(),
            crate::r3_core_ffi::CFullTransactionId { value: horizon },
        );
    }
    SiftStatus::Ok
}

/// Pure Rust implementation of `sift_xid_horizon_older`.
///
/// # Safety
/// `hc` must be a valid `CXidHorizonCache`.
#[inline]
pub unsafe fn sift_r3_dv_horizon_older(hc: *const CXidHorizonCacheBuf, xid: u32) -> bool {
    unsafe {
        let c = &*hc.cast::<crate::r3_core_ffi::xid_cache::CXidHorizonCache>();
        sift_r3_dv_xid_fxid_at(c.next.value, xid) < c.horizon.value
    }
}

/// Direct Rust call to `sift_xid_horizon_status`.
///
/// # Safety
/// `hc` and `out` must be valid.
#[inline]
pub unsafe fn sift_r3_dv_horizon_status_try(
    hc: *mut CXidHorizonCacheBuf,
    xid: u32,
    out: *mut c_int,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *out = crate::r3_core_ffi::xid_cache::sift_xid_horizon_status(hc.cast(), xid);
    }
    SiftStatus::Ok
}

/// Delegates to canonical `sift_f2d_fsm_release_try`.
///
/// # Safety
/// `rel`, `exts`, and `err` must be valid.
#[inline]
pub unsafe fn sift_r3_dv_fsm_release_try(
    rel: *mut c_void,
    exts: *const CExtent,
    n: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crate::f2d_storage_ffi::abi::sift_f2d_fsm_release_try(rel, exts.cast(), n, err) }
}

/// Direct Rust call to `sift_ext_append`.
///
/// # Safety
/// `v`, `n`, and `exts` must be valid.
#[inline]
pub unsafe fn sift_r3_dv_ext_append_try(
    v: *mut *mut CExtent,
    n: *mut c_int,
    exts: *const CExtent,
    ne: c_int,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::flip7_core_root::extent::sift_ext_append(v.cast(), n, exts.cast(), ne);
    }
    SiftStatus::Ok
}

/// Delegates to canonical `sift_f2d_mcxt_create`.
///
/// # Safety
/// `parent`, `name`, and `err` must be valid.
#[inline]
pub unsafe fn sift_r3_dv_alloc_scratch_cx(
    parent: *mut c_void,
    name: *const c_char,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    unsafe { crate::f2d_storage_ffi::abi::sift_f2d_mcxt_create(parent.cast(), name, err).cast() }
}

/// Direct Rust call to `sift_mem_delete_release`.
///
/// # Safety
/// `cx` must be null or a valid PostgreSQL `MemoryContext`.
#[inline]
pub unsafe fn sift_r3_dv_delete_release_cx(cx: *mut c_void) {
    unsafe { crate::r3_core_ffi::memtrack::sift_mem_delete_release(cx) };
}

// Remaining host leaf wrappers live in `pg_leaf.rs`.

pub use crate::r3_f2_gp_ffi::l0_ffi::href::{
    sift_r3_l0h_next_fxid as sift_r3_dv_next_fxid,
    sift_r3_l0h_xid_fxid_at as sift_r3_dv_xid_fxid_at,
};

/// Pure-Rust replacement for `sift_r3_dv_read_page_lsn_try`.
pub(crate) unsafe fn sift_r3_dv_read_page_lsn_try(
    rel: *mut c_void,
    blk: u32,
    dv_gen: u64,
    out_data: *mut u8,
    out_used: *mut u32,
    out_lsn: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let mut buf = sift_abi::HostBuf::INVALID;
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: reads `blk` under share lock via `sift_host_buf_read`.
        let st = unsafe {
            crate::c_host::sift_host_buf_read(
                rel.cast(),
                blk,
                sift_abi::SIFT_BUF_LOCK_SHARE,
                &mut buf,
                &mut eb,
            )
        };
        if st != SiftStatus::Ok {
            return Err(crate::r3_f2_gp_ffi::err_from_buf(st, &eb));
        }
        let res = (|| -> Result<(), sift_host::SiftError> {
            // SAFETY: `buf.page` is a valid pinned 8 KiB page; released before return.
            let page = unsafe { &*buf.page.cast::<[u8; sift_abi::SIFT_RS_BLCKSZ]>() };
            let pr = sift_f2_wire::page::PageReader::open(page)?;
            pr.expect(
                sift_f2_wire::page::SiftPageType::Delvec,
                dv_gen,
                sift_f2_wire::page::SIFT_PART_ID_ANY,
            )?;
            let lsn = sift_f2_l0::l0_wire::slab_page_lsn(page);
            let used = pr.payload().len() as u32;
            // SAFETY: caller provides writable `out_data[8152]`, `out_used`, `out_lsn`.
            unsafe {
                core::ptr::copy_nonoverlapping(page.as_ptr().add(24), out_data, 8152);
                *out_used = used;
                *out_lsn = lsn;
            }
            Ok(())
        })();
        // SAFETY: always releases pinned buffer.
        unsafe { crate::c_host::sift_host_buf_release(&mut buf) };
        res
    })
}

/// Pure-Rust replacement for `sift_r3_dv_read_page_try`.
pub(crate) unsafe fn sift_r3_dv_read_page_try(
    rel: *mut c_void,
    blk: u32,
    dv_gen: u64,
    out_data: *mut u8,
    out_used: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut lsn = 0u64;
    // SAFETY: delegates to `sift_r3_dv_read_page_lsn_try`.
    unsafe { sift_r3_dv_read_page_lsn_try(rel, blk, dv_gen, out_data, out_used, &mut lsn, err) }
}

/// Pure-Rust replacement for `sift_r3_dv_stream_untailed_try`.
pub(crate) unsafe fn sift_r3_dv_stream_untailed_try(
    rel: *mut c_void,
    dv_blk: u32,
    len_out: *mut u32,
    untailed_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let bg = crate::r3_f2_gp_ffi::l0_ffi::slab::BufGuard::read_share(rel, dv_blk)?;
        // SAFETY: `SiftDvHeaderData` sits at byte 24 of `bg.page()`.
        unsafe {
            let h = &*bg.page_ptr().add(24).cast::<CDvHeaderData>();
            *untailed_out = (h.flags & SIFT_DV_FLAG_DELTA_TAIL) == 0;
            *len_out = h.stream_len;
        }
        Ok(())
    })
}
