use crate::types::{CGranuleDesc, CGranuleView, CPartDesc};
use core::ffi::{c_char, c_int, c_void};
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
sift_pg_base::from_zeros!(CChainStamp);
impl CChainStamp {
    /// Adds a page of a slab; its directory has no rows.
    pub const fn add_page(&mut self, lsn: u64, rows: u16, max_xid: u64) {
        self.lsn = self.lsn.wrapping_add(lsn);
        self.pages = self.pages.saturating_add(1);
        self.count = self.count.saturating_add(rows as u64);
        if max_xid > self.max_xid {
            self.max_xid = max_xid;
        }
    }
}
const _: () = assert!(core::mem::size_of::<crate::types::CChainStamp>() == 32);
pub use sift_pg_col::host::types::CDv;
const _: () = assert!(core::mem::size_of::<crate::types::CDv>() == 48);
pub use sift_pg_col::host::types::CDvGran;
const _: () = assert!(core::mem::size_of::<crate::types::CDvGran>() == 40);
#[derive(Copy, Clone, Debug)]
pub struct CGbufPtr(pub *mut u8);
impl crate::types::CGbufPtr {
    #[inline]
    pub unsafe fn f<T>(&self, off: usize) -> *mut T {
        unsafe { self.0.add(off).cast::<T>() }
    }
    #[inline]
    pub unsafe fn cache_hold(&self) -> *mut c_void {
        unsafe { *self.f(0) }
    }
    #[inline]
    pub unsafe fn refcnt<'a>(self) -> &'a mut u32 {
        unsafe { &mut *self.f(8) }
    }
    #[inline]
    pub unsafe fn cx(&self) -> *mut c_void {
        unsafe { *self.f(16) }
    }
    #[inline]
    pub unsafe fn pin(&self) -> crate::types::CPinPtr {
        crate::types::CPinPtr(unsafe { *self.f(32) })
    }
    #[inline]
    pub unsafe fn granule_id(&self) -> u32 {
        unsafe { *self.f(72) }
    }
    #[inline]
    pub unsafe fn nrows(&self) -> u16 {
        unsafe { *self.f(76) }
    }
    #[inline]
    pub unsafe fn rec<'a>(self) -> &'a mut *mut c_char {
        unsafe { &mut *self.f(80) }
    }
    #[inline]
    pub unsafe fn chunk_slices<'a>(self) -> &'a mut *mut *mut c_char {
        unsafe { &mut *self.f(88) }
    }
    #[inline]
    pub unsafe fn nchunks<'a>(self) -> &'a mut u32 {
        unsafe { &mut *self.f(96) }
    }
    #[inline]
    pub unsafe fn prefix_len<'a>(self) -> &'a mut u32 {
        unsafe { &mut *self.f(100) }
    }
    #[inline]
    pub unsafe fn gran_base<'a>(self) -> &'a mut u64 {
        unsafe { &mut *self.f(104) }
    }
    #[inline]
    pub unsafe fn view(&self) -> *mut CGranuleView {
        unsafe { self.f(112) }
    }
    #[inline]
    pub unsafe fn gdesc(&self) -> *const CGranuleDesc {
        unsafe { self.f(176) }
    }
    #[inline]
    pub unsafe fn tids<'a>(self) -> &'a mut *mut u64 {
        unsafe { &mut *self.f(240) }
    }
    #[inline]
    pub unsafe fn single_xmin_mut<'a>(self) -> &'a mut u32 {
        unsafe { &mut *self.f(256) }
    }
    #[inline]
    pub unsafe fn single_cmin_mut<'a>(self) -> &'a mut u32 {
        unsafe { &mut *self.f(260) }
    }
    #[inline]
    pub unsafe fn is_single_xact_mut<'a>(self) -> &'a mut bool {
        unsafe { &mut *self.f(264) }
    }
    #[inline]
    pub unsafe fn is_all_frozen_mut<'a>(self) -> &'a mut bool {
        unsafe { &mut *self.f(265) }
    }
    #[inline]
    pub unsafe fn maint_io<'a>(self) -> &'a mut bool {
        unsafe { &mut *self.f(266) }
    }
    #[inline]
    pub unsafe fn point_reads<'a>(self) -> &'a mut u16 {
        unsafe { &mut *self.f(268) }
    }
    #[inline]
    pub unsafe fn col_decoded_mut<'a>(self) -> &'a mut *mut bool {
        unsafe { &mut *self.f(272) }
    }
    #[inline]
    pub unsafe fn col_i_mut<'a>(self) -> &'a mut *mut *mut i64 {
        unsafe { &mut *self.f(280) }
    }
    #[inline]
    pub unsafe fn col_f_mut<'a>(self) -> &'a mut *mut *mut f64 {
        unsafe { &mut *self.f(288) }
    }
    #[inline]
    pub unsafe fn col_s_mut<'a>(self) -> &'a mut *mut *mut sift_pg_base::abi::sift_types::CSiftStrCell {
        unsafe { &mut *self.f(296) }
    }
    #[inline]
    pub unsafe fn col_tag_mut<'a>(self) -> &'a mut *mut *mut u8 {
        unsafe { &mut *self.f(304) }
    }
    #[inline]
    pub unsafe fn col_isnull_mut<'a>(self) -> &'a mut *mut *mut bool {
        unsafe { &mut *self.f(312) }
    }
    #[inline]
    pub unsafe fn col_decoded(&self) -> *mut bool {
        unsafe { *self.f(272) }
    }
    #[inline]
    pub unsafe fn col_i(&self) -> *mut *mut i64 {
        unsafe { *self.f(280) }
    }
    #[inline]
    pub unsafe fn col_f(&self) -> *mut *mut f64 {
        unsafe { *self.f(288) }
    }
    #[inline]
    pub unsafe fn col_s(&self) -> *mut *mut sift_pg_base::abi::sift_types::CSiftStrCell {
        unsafe { *self.f(296) }
    }
    #[inline]
    pub unsafe fn col_tag(&self) -> *mut *mut u8 {
        unsafe { *self.f(304) }
    }
    #[inline]
    pub unsafe fn col_isnull(&self) -> *mut *mut bool {
        unsafe { *self.f(312) }
    }
    #[inline]
    pub unsafe fn patch(&self) -> Option<unsafe extern "C" fn(*mut c_void, c_int)> {
        unsafe { *self.f(320) }
    }
    #[inline]
    pub unsafe fn lazy(&self) -> *mut c_void {
        unsafe { *self.f(336) }
    }
    #[inline]
    pub unsafe fn tids_sorted<'a>(self) -> &'a mut bool {
        unsafe { &mut *self.f(344) }
    }
    #[inline]
    pub unsafe fn tid_ht<'a>(self) -> &'a mut *mut u16 {
        unsafe { &mut *self.f(352) }
    }
    #[inline]
    pub unsafe fn tid_ht_mask<'a>(self) -> &'a mut u32 {
        unsafe { &mut *self.f(360) }
    }
    #[inline]
    pub unsafe fn cached(&self) -> bool {
        unsafe { *self.f(364) }
    }
    #[inline]
    pub unsafe fn cache_entry(&self) -> *mut c_void {
        unsafe { *self.f(368) }
    }
    #[inline]
    pub unsafe fn on_idle(&self) -> Option<unsafe fn(*mut c_void, bool)> {
        unsafe { *self.f(376) }
    }
}
#[derive(Copy, Clone, Debug)]
pub struct CPinPtr(pub *mut u8);
impl crate::types::CPinPtr {
    #[inline]
    pub unsafe fn f<T>(&self, off: usize) -> *mut T {
        unsafe { self.0.add(off).cast::<T>() }
    }
    #[inline]
    pub unsafe fn part_gen(&self) -> u64 {
        unsafe { *self.f(16) }
    }
    #[inline]
    pub unsafe fn part_id(&self) -> u32 {
        unsafe { *self.f(24) }
    }
    #[inline]
    pub unsafe fn refcnt(&self) -> u32 {
        unsafe { *self.f(28) }
    }
    #[inline]
    pub unsafe fn refcnt_mut<'a>(self) -> &'a mut u32 {
        unsafe { &mut *self.f(28) }
    }
    #[inline]
    pub unsafe fn stale(&self) -> bool {
        unsafe { *self.f(32) }
    }
    #[inline]
    pub unsafe fn stale_mut<'a>(self) -> &'a mut bool {
        unsafe { &mut *self.f(32) }
    }
    #[inline]
    pub unsafe fn uncached(&self) -> bool {
        unsafe { *self.f(33) }
    }
    #[inline]
    pub unsafe fn uncached_mut<'a>(self) -> &'a mut bool {
        unsafe { &mut *self.f(33) }
    }
    #[inline]
    pub unsafe fn lru_tick_mut<'a>(self) -> &'a mut u64 {
        unsafe { &mut *self.f(40) }
    }
    #[inline]
    pub unsafe fn cx(&self) -> *mut c_void {
        unsafe { *self.f(48) }
    }
    #[inline]
    pub unsafe fn entry(&self) -> *mut c_void {
        unsafe { *self.f(72) }
    }
    #[inline]
    pub unsafe fn entry_mut<'a>(self) -> &'a mut *mut c_void {
        unsafe { &mut *self.f(72) }
    }
    #[inline]
    pub unsafe fn tdir(&self) -> *mut c_void {
        unsafe { *self.f(664) }
    }
    #[inline]
    pub unsafe fn rescan(&self) -> *mut c_void {
        unsafe { *self.f(680) }
    }
    #[inline]
    pub unsafe fn dv_cx<'a>(self) -> &'a mut *mut c_void {
        unsafe { &mut *self.f(56) }
    }
    #[inline]
    pub unsafe fn dv_old<'a>(self) -> &'a mut *mut c_void {
        unsafe { &mut *self.f(64) }
    }
    #[inline]
    pub unsafe fn part(&self) -> *mut c_void {
        unsafe { *self.f(160) }
    }
    #[inline]
    pub unsafe fn desc(&self) -> *mut CPartDesc {
        unsafe { self.f(168) }
    }
    #[inline]
    pub unsafe fn gdir(&self) -> *const CGranuleDesc {
        unsafe { *self.f(480) }
    }
    #[inline]
    pub unsafe fn tidx<'a>(self) -> &'a mut *const c_void {
        unsafe { &mut *self.f(488) }
    }
    #[inline]
    pub unsafe fn dv_current<'a>(self) -> &'a mut bool {
        unsafe { &mut *self.f(536) }
    }
    #[inline]
    pub unsafe fn dv_blk<'a>(self) -> &'a mut u32 {
        unsafe { &mut *self.f(540) }
    }
    #[inline]
    pub unsafe fn dv_gen<'a>(self) -> &'a mut u64 {
        unsafe { &mut *self.f(544) }
    }
    #[inline]
    pub unsafe fn dv_len<'a>(self) -> &'a mut u32 {
        unsafe { &mut *self.f(552) }
    }
    #[inline]
    pub unsafe fn dv<'a>(self) -> &'a mut *mut crate::types::CDv {
        unsafe { &mut *self.f(560) }
    }
    #[inline]
    pub unsafe fn dv_cov_bits<'a>(self) -> &'a mut *mut u64 {
        unsafe { &mut *self.f(568) }
    }
    #[inline]
    pub unsafe fn dv_cov_nwords<'a>(self) -> &'a mut u32 {
        unsafe { &mut *self.f(576) }
    }
    #[inline]
    pub unsafe fn dv_cov_len<'a>(self) -> &'a mut u32 {
        unsafe { &mut *self.f(580) }
    }
    #[inline]
    pub unsafe fn dv_cov_gen<'a>(self) -> &'a mut u64 {
        unsafe { &mut *self.f(584) }
    }
    #[inline]
    pub unsafe fn dv_cov_blk<'a>(self) -> &'a mut u32 {
        unsafe { &mut *self.f(592) }
    }
    #[inline]
    pub unsafe fn dv_cov_valid<'a>(self) -> &'a mut bool {
        unsafe { &mut *self.f(596) }
    }
}
pub use sift_f2_manifest::wire::SiftL0Bounds as CL0Bounds;
/// C-ABI mirror of `SiftStageBy` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CStageBy {
    pub xid: u32,
    pub cid: u32,
    pub sub: u32,
    pub provisional: bool,
    pub unchanged: bool,
    pub _pad: [u8; 2],
    pub row_bounds: *const crate::types::CL0Bounds,
}
sift_pg_base::from_zeros!(CStageBy);
impl Default for crate::types::CStageBy {
    fn default() -> Self {
        Self {
            xid: 0,
            cid: 0,
            sub: 0,
            provisional: false,
            unchanged: false,
            _pad: [0; 2],
            row_bounds: core::ptr::null(),
        }
    }
}
const _: () = assert!(core::mem::size_of::<crate::types::CStageBy>() == 24);
/// C-ABI mirror of `SiftStageDel` (72 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CStageDel {
    pub _head: [u8; 40],
    pub tid: u64,
    pub succ_tid: u64,
    pub xmax: u32,
    pub cmax: u32,
    pub subxid: u32,
    pub _pad0: u8,
    pub is_update: bool,
    pub _pad1: [u8; 2],
}
sift_pg_base::from_zeros!(CStageDel);
const _: () = assert!(core::mem::size_of::<crate::types::CStageDel>() == 72);
/// The partition a key was last found in.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftManifestRoute {
    pub entry: sift_f2_manifest::wire::SiftPartitionEntry,
    pub version: u64,
}
/// What a transaction holds back of a relation; `SiftTxnStage` in C.
#[repr(C)]
#[derive(Debug)]
pub struct CTxnStage {
    pub cx: *mut sift_abi::HostMemCtx,
    pub relid: u32,
    pub locator: sift_abi::ffi::CRelFileLocator,
    pub spec: sift_pg_base::abi::CSiftPartSpec,
    pub routing: CSiftManifestRoute,
    pub updates: *mut c_void,
    /// The `StagedRows`, which live in `cx`.
    pub rows: *mut c_void,
    pub dels: *mut CStageDel,
    pub ndels: c_int,
    pub capdels: c_int,
    pub del_htab: *mut u32,
    pub del_htab_cap: u32,
    pub dels_disordered: bool,
    pub cd_cache: *mut c_void,
    pub host_stage: *mut u8,
    pub host_event: *mut u8,
    pub host_holds_in: *const u8,
    pub bulk_rows: u32,
    pub bulk_budget: u64,
    pub host_pending: u32,
    pub host_mem: u64,
    pub row_source: c_int,
    pub sub_max: u32,
}
const _: () = {
    assert!(core::mem::size_of::<CTxnStage>() == 520);
    assert!(core::mem::offset_of!(CTxnStage, spec) == 24);
    assert!(core::mem::offset_of!(CTxnStage, routing) == 200);
    assert!(core::mem::offset_of!(CTxnStage, rows) == 408);
    assert!(core::mem::offset_of!(CTxnStage, host_stage) == 456);
};
/// C-ABI mirror of `SiftXlog` from `src/core/span.h` (80 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftXlog {
    pub index: *mut sift_abi::HostRel,
    pub state: *mut c_void,
    pub n: c_int,
    pub buf: [c_int; 4],
    pub page: [*mut c_char; 4],
    pub full: [bool; 4],
}
impl Default for crate::types::CSiftXlog {
    fn default() -> Self {
        Self {
            index: core::ptr::null_mut(),
            state: core::ptr::null_mut(),
            n: 0,
            buf: [sift_abi::pg::INVALID_BUFFER; 4],
            page: [core::ptr::null_mut(); 4],
            full: [false; 4],
        }
    }
}
const _: () = assert!(core::mem::size_of::<crate::types::CSiftXlog>() == 80);
pub use sift_pg_col::host::types::SiftColPred;
