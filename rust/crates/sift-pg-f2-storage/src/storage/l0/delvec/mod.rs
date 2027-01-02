pub use sift_abi::format::{
    SIFT_DV_MASK_WORDS, SIFT_F2_FMT_2_3, SIFT_GRANULE_ROWS, SIFT_PAGE_PAYLOAD, SIFT_PART_EXT_REMOTE,
    SIFT_PART_FLAG_DV_SETTLED, SIFT_PART_FLAG_HAS_TIME0,
};
pub use sift_abi::pg::INVALID_BLOCK_NUMBER;
pub use sift_f2_l0::delvec_abi_types::{
    CDvAppend, CDvCoverage, CDvDeltaChunkHdr, CDvDeltaChunkHdr32, CDvGranuleEntry, CDvHeaderData, CDvMark, CXidCacheBuf,
};
pub mod api;
pub mod consolidate;
pub mod dv;
pub mod dv_delta;
pub mod dv_delta_exports;
pub mod dv_exports;
pub mod pg;
pub mod v2_append;
pub mod write;
pub(crate) use self::consolidate::sift_r3_dv_set_meta_try;
pub use crate::abi::consts::SIFT_DV_MAGIC;
pub use crate::storage::l0::delvec::dv::*;
pub use crate::storage::l0::delvec::pg::{
    dv_horizon_open, sift_r3_dv_conflict_out_try, sift_r3_dv_consolidate_try, sift_r3_dv_count_image_walk,
    sift_r3_dv_fsm_alloc, sift_r3_dv_fsm_alloc_stream, sift_r3_dv_meta_upgrade_v2, sift_r3_dv_ops_committed,
    sift_r3_dv_ops_fxid, sift_r3_dv_phase_visit, sift_r3_dv_test_fail_replace, sift_r3_dv_write_delta_try,
    sift_r3_dv_write_fn_try, sift_r3_dv_write_streams_try,
};
use core::ffi::{c_char, c_int, c_void};
pub use dv_delta_exports::*;
pub use dv_exports::*;
use sift_abi::HostRel;
use sift_pg_base::read_page::ReadPage;
pub use v2_append::*;
pub use write::*;
pub const SIFT_DV_VERSION: u16 = 1;
pub const SIFT_DV_VERSION_V2: u16 = 2;
pub const SIFT_DV_BITMAP_BYTES: usize = 1024;
pub const SIFT_DVG_RLE_MAX_UNIQ: usize = 32;
pub const SIFT_DVG_KIND_MASK: u16 = 0xFF;
pub const SIFT_DVG_SINGLE_XMAX: u16 = 0x100;
pub const SIFT_DVG_RLE_XMAX: u16 = 0x200;
pub const SIFT_DV_ARRAY16: u16 = 1;
pub const SIFT_DV_BITMAP: u16 = 2;
pub const SIFT_DV_ALL_DEAD: u16 = 3;
pub use crate::abi::consts::SIFT_DV_FLAG_ALL_SETTLED;
pub use sift_f2_l0::SIFT_DV_FLAG_HAS_XMAX;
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
pub use crate::f2::consts::{SIFT_PART_DESC_DV_META, SIFT_PART_DESC_DV_TAIL_KNOWN, SIFT_PART_DESC_HAS_DELTA_TAIL};
pub use crate::f2::storage::abi::consts::MAX_GENERIC_XLOG_PAGES;
pub const SIFT_F23_DV_V2: u64 = 134_217_728;
#[inline]
pub(crate) fn payload_page(off: u64) -> u64 {
    off / (SIFT_PAGE_PAYLOAD as u64)
}
#[inline]
pub(crate) fn payload_pages(len: u64) -> u32 {
    if len == 0 { 1 } else { len.div_ceil(SIFT_PAGE_PAYLOAD as u64) as u32 }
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
fn dv_entries_off(h: &CDvHeaderData, bytes: &[u8]) -> Result<usize, sift_host::SiftError> {
    let start = size_of::<CDvHeaderData>();
    if dv_hdr_is_v2(h) {
        Ok(sift_f2_l0::delvec::DvCoverage::decode(&bytes[start..])?.entries_off as usize)
    } else {
        Ok(start)
    }
}
pub use crate::f2::storage::abi::base::CDvXmaxEntry;
pub use sift_pg_col::host::types::{CDv, CDvGran};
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
impl CDvStream {
    pub(super) fn from_bytes(dv_gen: u64, data: crate::host::HostBytes) -> Self {
        let len = data.len() as u32;
        Self { dv_gen, bytes: unsafe { data.leak() }.as_mut_ptr().cast(), len, _pad: 0 }
    }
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
pub type CDvWriteFn = unsafe extern "C" fn(rel: *mut HostRel, q: *const CDvQPage, nq: c_int);
const _: () = assert!(core::mem::size_of::<CDvHeaderData>() == 72);
const _: () = assert!(core::mem::size_of::<CDvCoverage>() == 16);
const _: () = assert!(core::mem::size_of::<CDvGranuleEntry>() == 24);
const _: () = assert!(core::mem::size_of::<CDvXmaxEntry>() == 8);
const _: () = assert!(core::mem::size_of::<CDvMark>() == 16);
const _: () = assert!(core::mem::size_of::<CDvOps>() == 24);
const _: () = assert!(core::mem::size_of::<CDvStream>() == 24);
const _: () = assert!(core::mem::size_of::<CDvQPage>() == 40);
const _: () = assert!(core::mem::size_of::<CDvDeltaChunkHdr>() == 16);
const _: () = assert!(core::mem::size_of::<CDvDeltaChunkHdr32>() == 20);
pub use crate::abi::consts::SIFT_H_RUNNING;
pub use crate::f2::storage::abi::consts::{SIFT_H_ABORTED, SIFT_H_COMMITTED_NEW, SIFT_H_COMMITTED_OLD, SNAPSHOT_ANY};
/// C-ABI mirror of `SiftDvMask` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CDvMask {
    pub bits: *const u64,
    pub ndead: c_int,
    pub _pad: c_int,
}
pub use sift_pg_table::types::CChainStamp;
#[repr(C, align(8))]
#[derive(Copy, Clone, Debug)]
pub struct CXidHorizonCacheBuf(pub [u8; 528]);
impl CXidHorizonCacheBuf {
    #[inline]
    pub fn next_fxid(&self) -> u64 {
        u64::from_ne_bytes(self.0[0..8].try_into().unwrap_or([0; 8]))
    }
}
/// C-ABI mirror of `SiftDvHorizon` (552 bytes).
#[repr(C)]
#[derive(Debug)]
pub struct CDvHorizon {
    pub hc: CXidHorizonCacheBuf,
    pub ops: CDvOps,
}
sift_pg_base::from_zeros!(CDvHorizon);
const _: () = assert!(core::mem::size_of::<CDvMask>() == 16);
const _: () = assert!(core::mem::size_of::<CDvHorizon>() == 552);
const _: () = assert!(core::mem::offset_of!(CDvHorizon, ops) == 528);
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
pub fn fxid_precedes(a: u64, b: u64) -> bool {
    a < b
}
#[inline]
pub(crate) fn fxid_follows(a: u64, b: u64) -> bool {
    a > b
}
#[inline]
pub fn sift_r3_dv_xid_cache_init(xc: &mut CXidCacheBuf, snap: Option<&sift_abi::HostSnap>) {
    unsafe {
        (crate::host::bindings().crt.sift_xid_cache_init)(
            core::ptr::from_mut(xc).cast(),
            snap.map_or(core::ptr::null_mut(), sift_abi::HostSnap::as_ptr),
        )
    };
}
pub fn sift_r3_dv_horizon_init_try(hc: &mut CXidHorizonCacheBuf, horizon: u64) -> Result<(), sift_host::SiftError> {
    unsafe {
        (crate::host::bindings().crt.sift_xid_horizon_init)(
            core::ptr::from_mut(hc).cast(),
            sift_pg_core::sys::common::CFullTransactionId { value: horizon },
        );
    }
    Ok(())
}
#[inline]
pub fn sift_r3_dv_horizon_older(hc: &CXidHorizonCacheBuf, xid: u32) -> bool {
    unsafe {
        let c = &*core::ptr::from_ref(hc).cast::<crate::host::CXidHorizonCache>();
        sift_r3_dv_xid_fxid_at(c.next.value, xid) < c.horizon.value
    }
}
#[inline]
pub fn sift_r3_dv_horizon_status_try(hc: &mut CXidHorizonCacheBuf, xid: u32) -> c_int {
    unsafe { (crate::host::bindings().crt.sift_xid_horizon_status)(core::ptr::from_mut(hc).cast(), xid) }
}
pub use crate::f2::storage::abi::base::sift_f2d_fsm_release_try as sift_r3_dv_fsm_release_try;
pub use sift_f2_manifest::col_delta_helpers::xid_fxid_at as sift_r3_dv_xid_fxid_at;
fn read_dv_page(
    rel: &HostRel,
    blk: u32,
    dv_gen: u64,
    data: &mut [u8; SIFT_PAGE_PAYLOAD],
) -> Result<(u32, u64), sift_host::SiftError> {
    use sift_f2_wire::page::{PageReader, SIFT_PAGE_DATA_OFFSET, SIFT_PART_ID_ANY, SiftPageType};
    let page = ReadPage::read(rel, blk)?;
    let pr = PageReader::open(&page)?;
    pr.check_header(SiftPageType::Delvec, dv_gen, SIFT_PART_ID_ANY)?;
    data.copy_from_slice(&page[SIFT_PAGE_DATA_OFFSET..SIFT_PAGE_DATA_OFFSET + SIFT_PAGE_PAYLOAD]);
    Ok((pr.payload().len() as u32, sift_f2_l0::l0_wire::slab_page_lsn(&page)))
}
fn sift_r3_dv_stream_untailed_try(rel: &HostRel, dv_blk: u32) -> Result<(u32, bool), sift_host::SiftError> {
    let page = ReadPage::read(rel, dv_blk)?;
    let data = &page[sift_f2_wire::page::SIFT_PAGE_DATA_OFFSET..];
    let flags = sift_abi::bytes::u16_at(data, core::mem::offset_of!(CDvHeaderData, flags));
    let len = sift_abi::bytes::u32_at(data, core::mem::offset_of!(CDvHeaderData, stream_len));
    Ok((len, flags & SIFT_DV_FLAG_DELTA_TAIL == 0))
}
#[inline]
pub(super) fn dv_grans(dv: &CDv) -> &[CDvGran] {
    unsafe { sift_pg_base::guard::opt_slice(dv.gran, dv.ndirty.max(0) as usize) }
}
#[inline]
pub(super) fn gran_rows(g: &CDvGran) -> &[u16] {
    unsafe { sift_pg_base::guard::opt_slice(g.rows, g.ndead.max(0) as usize) }
}
#[inline]
pub(super) fn gran_xmaxs(g: &CDvGran) -> &[CDvXmaxEntry] {
    unsafe { sift_pg_base::guard::opt_slice(g.xmax, g.ndead.max(0) as usize) }
}
#[inline]
pub(super) fn gran_rows_xmaxs_mut(g: &mut CDvGran, cap: usize) -> (&mut [u16], &mut [CDvXmaxEntry]) {
    unsafe { (sift_pg_base::guard::opt_slice_mut(g.rows, cap), sift_pg_base::guard::opt_slice_mut(g.xmax, cap)) }
}
#[inline]
pub(super) fn dv_header_ref(bytes: &[u8]) -> &CDvHeaderData {
    unsafe { &*bytes.as_ptr().cast() }
}
#[inline]
pub(super) fn read_dv_header(bytes: &[u8]) -> CDvHeaderData {
    let mut h = CDvHeaderData::default();
    unsafe {
        sift_pg_base::guard::copy_opt(bytes.as_ptr(), (&raw mut h).cast(), core::mem::size_of::<CDvHeaderData>());
    }
    h
}
#[inline]
pub(super) fn vis_deleted_cached(xc: &mut CXidCacheBuf, x: CDvXmaxEntry) -> bool {
    unsafe { crate::storage::part::vis::sift_vis_deleted_cached(core::ptr::from_mut(xc).cast(), x.xmax, x.cmax) }
}
#[inline]
pub(crate) fn part_desc_ref(
    d: &crate::f2::storage::abi::base::CPartDesc,
) -> &sift_pg_base::abi::sift_types::CSiftPartDesc {
    unsafe { &*core::ptr::from_ref(d).cast() }
}
#[inline]
pub(crate) fn part_desc_mut(
    d: &mut crate::f2::storage::abi::base::CPartDesc,
) -> &mut sift_pg_base::abi::sift_types::CSiftPartDesc {
    unsafe { &mut *core::ptr::from_mut(d).cast() }
}
