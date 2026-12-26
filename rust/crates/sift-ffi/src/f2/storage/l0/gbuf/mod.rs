//! Live C-ABI cutover replacing `src/col/f2/gbuf/{dv,pin,slice,gbuf}.c`.

pub use crate::r3_core_ffi::cachebudget_ops::sift_cache_delete_context;
pub use crate::r3_core_ffi::crt::cache_prog::{
    sift_cache_adopt_in, sift_cache_commit, sift_cache_resync_context, sift_cache_room,
};
pub use sift_abi::format::SIFT_PAGE_PAYLOAD;
pub use sift_abi::pg::INVALID_BLOCK_NUMBER;
pub mod dv;
pub mod gbuf;
pub mod pin_cache;
pub mod slice;

#[allow(unused_imports)]
pub use dv::*;
#[allow(unused_imports)]
pub use gbuf::*;
#[allow(unused_imports)]
pub use pin_cache::*;
#[allow(unused_imports)]
pub use slice::*;

use core::ffi::{c_char, c_int, c_void};

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::f2d_storage_ffi::abi::{CGranuleDesc, CPartDesc};
use crate::f2d_storage_ffi::granule_abi::{CGranuleView, CStrCell};
use crate::r3_f2_gp_ffi::delvec_ffi::CDv;

pub const SIFT_GBUF_SLICE_BATCH_BYTES: u64 = 4 << 20;
pub use crate::f2::storage::abi::consts::SIFT_IOS_MAINT_SEQ;
pub use crate::f2::storage::abi::consts::SIFT_IOS_SELECTIVE;
pub const SIFT_F2_POINT_READS: u16 = 64;
pub use crate::f2::storage::abi::consts::SEC_GRANULES;
pub use crate::f2::storage::abi::consts::SEC_TID_INDEX;

pub use sift_abi::ffi::CByteRange;

/// C-ABI mirror of `SiftF2Cell` (40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CF2Cell {
    pub isnull: bool,
    pub tag: u8,
    pub _pad: [u8; 6],
    pub i: i64,
    pub f: f64,
    pub s: CStrCell,
}

const _: () = assert!(core::mem::size_of::<CByteRange>() == 16);
const _: () = assert!(core::mem::size_of::<CF2Cell>() == 40);

/// Offset-based accessor wrapper for `SiftF2PartPin` (720 bytes).
#[derive(Copy, Clone, Debug)]
pub struct CPinPtr(pub *mut u8);

impl CPinPtr {
    /// # Safety
    /// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
    #[inline]
    pub unsafe fn f<T>(&self, off: usize) -> *mut T {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { self.0.add(off).cast::<T>() }
    }
    /// # Safety
    /// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
    #[inline]
    pub unsafe fn part_gen(&self) -> u64 {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *self.f(16) }
    }
    /// # Safety
    /// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
    #[inline]
    pub unsafe fn part_id(&self) -> u32 {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *self.f(24) }
    }
    /// # Safety
    /// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
    #[inline]
    pub unsafe fn refcnt(&self) -> u32 {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *self.f(28) }
    }
    #[inline]
    pub(crate) unsafe fn refcnt_mut<'a>(self) -> &'a mut u32 {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { &mut *self.f(28) }
    }
    #[inline]
    pub(crate) unsafe fn stale(&self) -> bool {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *self.f(32) }
    }
    #[inline]
    pub(crate) unsafe fn stale_mut<'a>(self) -> &'a mut bool {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { &mut *self.f(32) }
    }
    /// # Safety
    /// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
    #[inline]
    pub unsafe fn uncached(&self) -> bool {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *self.f(33) }
    }
    #[inline]
    pub(crate) unsafe fn uncached_mut<'a>(self) -> &'a mut bool {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { &mut *self.f(33) }
    }
    #[inline]
    pub(crate) unsafe fn lru_tick_mut<'a>(self) -> &'a mut u64 {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { &mut *self.f(40) }
    }
    /// # Safety
    /// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
    #[inline]
    pub unsafe fn cx(&self) -> *mut c_void {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *self.f(48) }
    }
    #[inline]
    pub(crate) unsafe fn entry(&self) -> *mut c_void {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *self.f(72) }
    }
    #[inline]
    pub(crate) unsafe fn entry_mut<'a>(self) -> &'a mut *mut c_void {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { &mut *self.f(72) }
    }
    #[inline]
    pub(crate) unsafe fn tdir(&self) -> *mut c_void {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *self.f(664) }
    }
    #[inline]
    pub(crate) unsafe fn rescan(&self) -> *mut c_void {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *self.f(680) }
    }
    #[inline]
    pub(crate) unsafe fn dv_cx<'a>(self) -> &'a mut *mut c_void {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { &mut *self.f(56) }
    }
    #[inline]
    pub(crate) unsafe fn dv_old<'a>(self) -> &'a mut *mut c_void {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { &mut *self.f(64) }
    }
    #[inline]
    pub(crate) unsafe fn part(&self) -> *mut c_void {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *self.f(160) }
    }
    #[inline]
    pub(crate) unsafe fn desc(&self) -> *mut CPartDesc {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { self.f(168) }
    }
    #[inline]
    pub(crate) unsafe fn gdir(&self) -> *const CGranuleDesc {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *self.f(480) }
    }
    #[inline]
    pub(crate) unsafe fn tidx<'a>(self) -> &'a mut *const c_void {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { &mut *self.f(488) }
    }
    #[inline]
    pub(crate) unsafe fn dv_current<'a>(self) -> &'a mut bool {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { &mut *self.f(536) }
    }
    #[inline]
    pub(crate) unsafe fn dv_blk<'a>(self) -> &'a mut u32 {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { &mut *self.f(540) }
    }
    #[inline]
    pub(crate) unsafe fn dv_gen<'a>(self) -> &'a mut u64 {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { &mut *self.f(544) }
    }
    #[inline]
    pub(crate) unsafe fn dv_len<'a>(self) -> &'a mut u32 {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { &mut *self.f(552) }
    }
    #[inline]
    pub(crate) unsafe fn dv<'a>(self) -> &'a mut *mut CDv {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { &mut *self.f(560) }
    }
    #[inline]
    pub(crate) unsafe fn dv_cov_bits<'a>(self) -> &'a mut *mut u64 {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { &mut *self.f(568) }
    }
    #[inline]
    pub(crate) unsafe fn dv_cov_nwords<'a>(self) -> &'a mut u32 {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { &mut *self.f(576) }
    }
    #[inline]
    pub(crate) unsafe fn dv_cov_len<'a>(self) -> &'a mut u32 {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { &mut *self.f(580) }
    }
    #[inline]
    pub(crate) unsafe fn dv_cov_gen<'a>(self) -> &'a mut u64 {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { &mut *self.f(584) }
    }
    #[inline]
    pub(crate) unsafe fn dv_cov_blk<'a>(self) -> &'a mut u32 {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { &mut *self.f(592) }
    }
    #[inline]
    pub(crate) unsafe fn dv_cov_valid<'a>(self) -> &'a mut bool {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { &mut *self.f(596) }
    }
}

/// Offset-based accessor wrapper for `SiftF2GranuleBuf` (416 bytes).
#[derive(Copy, Clone, Debug)]
pub struct CGbufPtr(pub *mut u8);

impl CGbufPtr {
    /// # Safety
    /// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
    #[inline]
    pub unsafe fn f<T>(&self, off: usize) -> *mut T {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { self.0.add(off).cast::<T>() }
    }
    /// # Safety
    /// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
    #[inline]
    pub unsafe fn cache_hold(&self) -> *mut c_void {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *self.f(0) }
    }
    #[inline]
    pub(crate) unsafe fn refcnt<'a>(self) -> &'a mut u32 {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { &mut *self.f(8) }
    }
    #[inline]
    pub(crate) unsafe fn cx(&self) -> *mut c_void {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *self.f(16) }
    }
    #[inline]
    pub(crate) unsafe fn pin(&self) -> CPinPtr {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        CPinPtr(unsafe { *self.f(32) })
    }
    #[inline]
    pub(crate) unsafe fn granule_id(&self) -> u32 {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *self.f(72) }
    }
    #[inline]
    pub(crate) unsafe fn nrows(&self) -> u16 {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *self.f(76) }
    }
    #[inline]
    pub(crate) unsafe fn rec<'a>(self) -> &'a mut *mut c_char {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { &mut *self.f(80) }
    }
    #[inline]
    pub(crate) unsafe fn chunk_slices<'a>(self) -> &'a mut *mut *mut c_char {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { &mut *self.f(88) }
    }
    #[inline]
    pub(crate) unsafe fn nchunks<'a>(self) -> &'a mut u32 {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { &mut *self.f(96) }
    }
    #[inline]
    pub(crate) unsafe fn prefix_len<'a>(self) -> &'a mut u32 {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { &mut *self.f(100) }
    }
    #[inline]
    pub(crate) unsafe fn gran_base<'a>(self) -> &'a mut u64 {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { &mut *self.f(104) }
    }
    #[inline]
    pub(crate) unsafe fn view(&self) -> *mut CGranuleView {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { self.f(112) }
    }
    #[inline]
    pub(crate) unsafe fn gdesc(&self) -> *const CGranuleDesc {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { self.f(176) }
    }
    #[inline]
    pub(crate) unsafe fn tids<'a>(self) -> &'a mut *mut u64 {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { &mut *self.f(240) }
    }
    #[inline]
    pub(crate) unsafe fn single_xmin_mut<'a>(self) -> &'a mut u32 {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { &mut *self.f(256) }
    }
    #[inline]
    pub(crate) unsafe fn single_cmin_mut<'a>(self) -> &'a mut u32 {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { &mut *self.f(260) }
    }
    #[inline]
    pub(crate) unsafe fn is_single_xact_mut<'a>(self) -> &'a mut bool {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { &mut *self.f(264) }
    }
    #[inline]
    pub(crate) unsafe fn is_all_frozen_mut<'a>(self) -> &'a mut bool {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { &mut *self.f(265) }
    }
    #[inline]
    pub(crate) unsafe fn maint_io<'a>(self) -> &'a mut bool {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { &mut *self.f(266) }
    }
    #[inline]
    pub(crate) unsafe fn point_reads<'a>(self) -> &'a mut u16 {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { &mut *self.f(268) }
    }
    #[inline]
    pub(crate) unsafe fn col_decoded_mut<'a>(self) -> &'a mut *mut bool {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { &mut *self.f(272) }
    }
    #[inline]
    pub(crate) unsafe fn col_i_mut<'a>(self) -> &'a mut *mut *mut i64 {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { &mut *self.f(280) }
    }
    #[inline]
    pub(crate) unsafe fn col_f_mut<'a>(self) -> &'a mut *mut *mut f64 {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { &mut *self.f(288) }
    }
    #[inline]
    pub(crate) unsafe fn col_s_mut<'a>(self) -> &'a mut *mut *mut CStrCell {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { &mut *self.f(296) }
    }
    #[inline]
    pub(crate) unsafe fn col_tag_mut<'a>(self) -> &'a mut *mut *mut u8 {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { &mut *self.f(304) }
    }
    #[inline]
    pub(crate) unsafe fn col_isnull_mut<'a>(self) -> &'a mut *mut *mut bool {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { &mut *self.f(312) }
    }
    /// # Safety
    /// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
    #[inline]
    pub unsafe fn col_decoded(&self) -> *mut bool {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *self.f(272) }
    }
    /// # Safety
    /// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
    #[inline]
    pub unsafe fn col_i(&self) -> *mut *mut i64 {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *self.f(280) }
    }
    /// # Safety
    /// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
    #[inline]
    pub unsafe fn col_f(&self) -> *mut *mut f64 {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *self.f(288) }
    }
    /// # Safety
    /// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
    #[inline]
    pub unsafe fn col_s(&self) -> *mut *mut CStrCell {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *self.f(296) }
    }
    /// # Safety
    /// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
    #[inline]
    pub unsafe fn col_tag(&self) -> *mut *mut u8 {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *self.f(304) }
    }
    /// # Safety
    /// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
    #[inline]
    pub unsafe fn col_isnull(&self) -> *mut *mut bool {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *self.f(312) }
    }
    /// # Safety
    /// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
    #[inline]
    pub unsafe fn patch(&self) -> Option<unsafe extern "C" fn(*mut c_void, c_int)> {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *self.f(320) }
    }
    /// # Safety
    /// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
    #[inline]
    pub unsafe fn lazy(&self) -> *mut c_void {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *self.f(336) }
    }
    #[inline]
    pub(crate) unsafe fn tids_sorted<'a>(self) -> &'a mut bool {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { &mut *self.f(344) }
    }
    #[inline]
    pub(crate) unsafe fn tid_ht<'a>(self) -> &'a mut *mut u16 {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { &mut *self.f(352) }
    }
    #[inline]
    pub(crate) unsafe fn tid_ht_mask<'a>(self) -> &'a mut u32 {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { &mut *self.f(360) }
    }
    /// # Safety
    /// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
    #[inline]
    pub unsafe fn cached(&self) -> bool {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *self.f(364) }
    }
    /// # Safety
    /// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
    #[inline]
    pub unsafe fn cache_entry(&self) -> *mut c_void {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *self.f(368) }
    }
    /// # Safety
    /// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
    #[inline]
    pub unsafe fn on_idle(&self) -> Option<unsafe extern "C" fn(*mut c_void, bool)> {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *self.f(376) }
    }
}

pub use self::sift_cache_commit as sift_r3_gb_cache_commit;
pub use self::sift_cache_resync_context as sift_r3_gb_cache_resync_cx;
pub use self::sift_cache_room as sift_r3_gb_cache_room;
pub use self::sift_f2_pin_uncache as sift_r3_gb_pin_uncache;

/// # Safety
/// Forwards to `sift_cache_delete_context` with `*mut c_void` pointer.
#[inline]
pub unsafe fn sift_cache_delete_cx_raw(cx: *mut c_void) {
    // SAFETY: `cx` is a PostgreSQL `MemoryContext` (`HostMemCtx`).
    unsafe { sift_cache_delete_context(cx) };
}

/// # Safety
/// Forwards to `sift_cache_adopt_in` with `*mut c_void` pointers.
#[inline]
pub unsafe fn sift_cache_adopt_in_raw(cx: *mut c_void, parent: *mut c_void) {
    // SAFETY: `cx` and `parent` are PostgreSQL `MemoryContext`s (`HostMemCtx`).
    unsafe { sift_cache_adopt_in(cx, parent) };
}

pub use self::sift_cache_adopt_in_raw as sift_r3_gb_cache_adopt_in;
pub use self::sift_cache_delete_cx_raw as sift_r3_gb_cache_delete_cx;

/// Creates a child cache context via canonical `host_pg/core_cache_prog.c`.
///
/// # Safety
/// `parent`, `name`, and `err` must be valid PG pointers.
#[inline]
pub unsafe extern "C" fn sift_r3_gb_cache_create_cx_in(
    parent: *mut c_void,
    name: *const c_char,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    let mut out = core::ptr::null_mut();
    // SAFETY: `sift_r3_host_cache_create_child` runs under `SIFT_HOST_TRY`.
    let st = unsafe { sift_r3_host_cache_create_child(parent, name, &mut out, err) };
    if st == SiftStatus::Ok {
        out
    } else {
        core::ptr::null_mut()
    }
}

/// Reads part bytes bypassing `part.read_page` directly in Rust.
///
/// # Safety
/// `rel`, `part`, `dst`, and `err` must uphold `sift_r3_part_read_bytes` invariants.
#[inline]
pub unsafe extern "C" fn sift_r3_gb_part_read_bytes_no_page_try(
    rel: *mut c_void,
    part: *const c_void,
    off: u64,
    len: u64,
    dst: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `part` is a valid `CSiftPart`; clear `read_page` on local copy.
    let mut pcopy = unsafe { *part.cast::<crate::f2d_storage_ffi::abi_structs::CSiftPart>() };
    pcopy.read_page = core::ptr::null_mut();
    pcopy.read_page_mask = 0;
    // SAFETY: direct Rust call to `sift_r3_part_read_bytes`.
    unsafe {
        crate::r3_f2_gp_ffi::f2_part_ffi::read::sift_r3_part_read_bytes(
            rel,
            (&raw const pcopy).cast(),
            off,
            len,
            dst,
            err,
        )
    }
}

/// Reads part byte ranges bypassing `part.read_page` directly in Rust.
///
/// # Safety
/// `rel`, `part`, `ranges`, `dst`, and `err` must uphold `sift_r3_part_read_ranges` invariants.
#[inline]
pub unsafe extern "C" fn sift_r3_gb_part_read_ranges_no_page_try(
    rel: *mut c_void,
    part: *const c_void,
    ranges: *const CByteRange,
    nr: c_int,
    dst: *mut c_void,
    mode: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `part` is a valid `CSiftPart`; clear `read_page` on local copy.
    let mut pcopy = unsafe { *part.cast::<crate::f2d_storage_ffi::abi_structs::CSiftPart>() };
    pcopy.read_page = core::ptr::null_mut();
    pcopy.read_page_mask = 0;
    // SAFETY: direct Rust call to `sift_r3_part_read_ranges`.
    unsafe {
        crate::r3_f2_gp_ffi::f2_part_ffi::read::sift_r3_part_read_ranges(
            rel,
            (&raw const pcopy).cast(),
            ranges,
            nr,
            dst.cast(),
            mode,
            err,
        )
    }
}

/// Opens a granule view bound to `part` directly in Rust.
///
/// # Safety
/// Caller upholds `sift_rs_granule_open_part` C-ABI preconditions.
#[inline]
pub unsafe extern "C" fn sift_r3_gb_granule_open_part_try(
    rel: *mut c_void,
    part: *const c_void,
    rec: *const c_char,
    len: u32,
    gd: *const CGranuleDesc,
    out: *mut CGranuleView,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct Rust call to `sift_rs_granule_open_part`.
    unsafe {
        crate::f2d_storage_ffi::granule_core_ffi::sift_rs_granule_open_part(
            rel, part, rec, len, gd, out, err,
        )
    }
}

pub use crate::f2d_storage_ffi::stor_pg::{
    sift_r3_gb_count_dv_full_load, sift_r3_gb_count_dv_v2_neg_hit, sift_r3_gb_lru_hold,
    sift_r3_gb_patch_try,
};
#[inline]
unsafe fn sift_r3_host_cache_create_child(
    parent: *mut c_void,
    name: *const c_char,
    out_cx: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crate::pg::externs::sift_r3_host_cache_create_child(parent, name, out_cx, err) }
}
