//! Types the table code shares with the l0 layer of `sift-ffi`.

#[cfg(feature = "host-pg")]
use crate::types::{CGranuleDesc, CGranuleView, CPartDesc};
#[cfg(feature = "host-pg")]
use core::ffi::{c_char, c_int, c_void};

#[cfg(feature = "host-pg")]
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

#[cfg(feature = "host-pg")]
const _: () = assert!(core::mem::size_of::<crate::types::CChainStamp>() == 32);

#[cfg(feature = "host-pg")]
pub use sift_pg_col::host::types::CDv;

#[cfg(feature = "host-pg")]
const _: () = assert!(core::mem::size_of::<crate::types::CDv>() == 48);

#[cfg(feature = "host-pg")]
pub use sift_pg_col::host::types::CDvGran;

#[cfg(feature = "host-pg")]
const _: () = assert!(core::mem::size_of::<crate::types::CDvGran>() == 40);

#[cfg(feature = "host-pg")]
/// Offset-based accessor wrapper for `SiftF2GranuleBuf` (416 bytes).
#[derive(Copy, Clone, Debug)]
pub struct CGbufPtr(pub *mut u8);

#[cfg(feature = "host-pg")]
impl crate::types::CGbufPtr {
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
    pub unsafe fn refcnt<'a>(self) -> &'a mut u32 {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { &mut *self.f(8) }
    }
    #[inline]
    pub unsafe fn cx(&self) -> *mut c_void {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *self.f(16) }
    }
    #[inline]
    pub unsafe fn pin(&self) -> crate::types::CPinPtr {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        crate::types::CPinPtr(unsafe { *self.f(32) })
    }
    #[inline]
    pub unsafe fn granule_id(&self) -> u32 {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *self.f(72) }
    }
    #[inline]
    pub unsafe fn nrows(&self) -> u16 {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *self.f(76) }
    }
    #[inline]
    pub unsafe fn rec<'a>(self) -> &'a mut *mut c_char {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { &mut *self.f(80) }
    }
    #[inline]
    pub unsafe fn chunk_slices<'a>(self) -> &'a mut *mut *mut c_char {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { &mut *self.f(88) }
    }
    #[inline]
    pub unsafe fn nchunks<'a>(self) -> &'a mut u32 {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { &mut *self.f(96) }
    }
    #[inline]
    pub unsafe fn prefix_len<'a>(self) -> &'a mut u32 {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { &mut *self.f(100) }
    }
    #[inline]
    pub unsafe fn gran_base<'a>(self) -> &'a mut u64 {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { &mut *self.f(104) }
    }
    #[inline]
    pub unsafe fn view(&self) -> *mut CGranuleView {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { self.f(112) }
    }
    #[inline]
    pub unsafe fn gdesc(&self) -> *const CGranuleDesc {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { self.f(176) }
    }
    #[inline]
    pub unsafe fn tids<'a>(self) -> &'a mut *mut u64 {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { &mut *self.f(240) }
    }
    #[inline]
    pub unsafe fn single_xmin_mut<'a>(self) -> &'a mut u32 {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { &mut *self.f(256) }
    }
    #[inline]
    pub unsafe fn single_cmin_mut<'a>(self) -> &'a mut u32 {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { &mut *self.f(260) }
    }
    #[inline]
    pub unsafe fn is_single_xact_mut<'a>(self) -> &'a mut bool {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { &mut *self.f(264) }
    }
    #[inline]
    pub unsafe fn is_all_frozen_mut<'a>(self) -> &'a mut bool {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { &mut *self.f(265) }
    }
    #[inline]
    pub unsafe fn maint_io<'a>(self) -> &'a mut bool {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { &mut *self.f(266) }
    }
    #[inline]
    pub unsafe fn point_reads<'a>(self) -> &'a mut u16 {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { &mut *self.f(268) }
    }
    #[inline]
    pub unsafe fn col_decoded_mut<'a>(self) -> &'a mut *mut bool {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { &mut *self.f(272) }
    }
    #[inline]
    pub unsafe fn col_i_mut<'a>(self) -> &'a mut *mut *mut i64 {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { &mut *self.f(280) }
    }
    #[inline]
    pub unsafe fn col_f_mut<'a>(self) -> &'a mut *mut *mut f64 {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { &mut *self.f(288) }
    }
    #[inline]
    pub unsafe fn col_s_mut<'a>(
        self,
    ) -> &'a mut *mut *mut sift_pg_base::abi::sift_types::CSiftStrCell {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { &mut *self.f(296) }
    }
    #[inline]
    pub unsafe fn col_tag_mut<'a>(self) -> &'a mut *mut *mut u8 {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { &mut *self.f(304) }
    }
    #[inline]
    pub unsafe fn col_isnull_mut<'a>(self) -> &'a mut *mut *mut bool {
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
    pub unsafe fn col_s(&self) -> *mut *mut sift_pg_base::abi::sift_types::CSiftStrCell {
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
    pub unsafe fn tids_sorted<'a>(self) -> &'a mut bool {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { &mut *self.f(344) }
    }
    #[inline]
    pub unsafe fn tid_ht<'a>(self) -> &'a mut *mut u16 {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { &mut *self.f(352) }
    }
    #[inline]
    pub unsafe fn tid_ht_mask<'a>(self) -> &'a mut u32 {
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

#[cfg(feature = "host-pg")]
/// Offset-based accessor wrapper for `SiftF2PartPin` (720 bytes).
#[derive(Copy, Clone, Debug)]
pub struct CPinPtr(pub *mut u8);

#[cfg(feature = "host-pg")]
impl crate::types::CPinPtr {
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
    pub unsafe fn refcnt_mut<'a>(self) -> &'a mut u32 {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { &mut *self.f(28) }
    }
    #[inline]
    pub unsafe fn stale(&self) -> bool {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *self.f(32) }
    }
    #[inline]
    pub unsafe fn stale_mut<'a>(self) -> &'a mut bool {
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
    pub unsafe fn uncached_mut<'a>(self) -> &'a mut bool {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { &mut *self.f(33) }
    }
    #[inline]
    pub unsafe fn lru_tick_mut<'a>(self) -> &'a mut u64 {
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
    pub unsafe fn entry(&self) -> *mut c_void {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *self.f(72) }
    }
    #[inline]
    pub unsafe fn entry_mut<'a>(self) -> &'a mut *mut c_void {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { &mut *self.f(72) }
    }
    #[inline]
    pub unsafe fn tdir(&self) -> *mut c_void {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *self.f(664) }
    }
    #[inline]
    pub unsafe fn rescan(&self) -> *mut c_void {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *self.f(680) }
    }
    #[inline]
    pub unsafe fn dv_cx<'a>(self) -> &'a mut *mut c_void {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { &mut *self.f(56) }
    }
    #[inline]
    pub unsafe fn dv_old<'a>(self) -> &'a mut *mut c_void {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { &mut *self.f(64) }
    }
    #[inline]
    pub unsafe fn part(&self) -> *mut c_void {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *self.f(160) }
    }
    #[inline]
    pub unsafe fn desc(&self) -> *mut CPartDesc {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { self.f(168) }
    }
    #[inline]
    pub unsafe fn gdir(&self) -> *const CGranuleDesc {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *self.f(480) }
    }
    #[inline]
    pub unsafe fn tidx<'a>(self) -> &'a mut *const c_void {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { &mut *self.f(488) }
    }
    #[inline]
    pub unsafe fn dv_current<'a>(self) -> &'a mut bool {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { &mut *self.f(536) }
    }
    #[inline]
    pub unsafe fn dv_blk<'a>(self) -> &'a mut u32 {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { &mut *self.f(540) }
    }
    #[inline]
    pub unsafe fn dv_gen<'a>(self) -> &'a mut u64 {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { &mut *self.f(544) }
    }
    #[inline]
    pub unsafe fn dv_len<'a>(self) -> &'a mut u32 {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { &mut *self.f(552) }
    }
    #[inline]
    pub unsafe fn dv<'a>(self) -> &'a mut *mut crate::types::CDv {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { &mut *self.f(560) }
    }
    #[inline]
    pub unsafe fn dv_cov_bits<'a>(self) -> &'a mut *mut u64 {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { &mut *self.f(568) }
    }
    #[inline]
    pub unsafe fn dv_cov_nwords<'a>(self) -> &'a mut u32 {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { &mut *self.f(576) }
    }
    #[inline]
    pub unsafe fn dv_cov_len<'a>(self) -> &'a mut u32 {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { &mut *self.f(580) }
    }
    #[inline]
    pub unsafe fn dv_cov_gen<'a>(self) -> &'a mut u64 {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { &mut *self.f(584) }
    }
    #[inline]
    pub unsafe fn dv_cov_blk<'a>(self) -> &'a mut u32 {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { &mut *self.f(592) }
    }
    #[inline]
    pub unsafe fn dv_cov_valid<'a>(self) -> &'a mut bool {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { &mut *self.f(596) }
    }
}

#[cfg(feature = "host-pg")]
/// C-ABI mirror of `SiftL0Bounds` (120 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CL0Bounds {
    pub time_min: [i64; 2],
    pub time_max: [i64; 2],
    pub key_lo: [u8; sift_abi::format::SIFT_BOUND_BYTES],
    pub key_hi: [u8; sift_abi::format::SIFT_BOUND_BYTES],
    pub flags: u32,
    pub key_sig: u32,
}

#[cfg(feature = "host-pg")]
impl Default for crate::types::CL0Bounds {
    fn default() -> Self {
        Self {
            time_min: [0; 2],
            time_max: [0; 2],
            key_lo: [0; sift_abi::format::SIFT_BOUND_BYTES],
            key_hi: [0; sift_abi::format::SIFT_BOUND_BYTES],
            flags: 0,
            key_sig: 0,
        }
    }
}

#[cfg(feature = "host-pg")]
const _: () = assert!(core::mem::size_of::<crate::types::CL0Bounds>() == 120);

#[cfg(feature = "host-pg")]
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

#[cfg(feature = "host-pg")]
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

#[cfg(feature = "host-pg")]
const _: () = assert!(core::mem::size_of::<crate::types::CStageBy>() == 24);

#[cfg(feature = "host-pg")]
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

#[cfg(feature = "host-pg")]
const _: () = assert!(core::mem::size_of::<crate::types::CStageDel>() == 72);

#[cfg(feature = "host-pg")]
/// C-ABI mirror of `SiftXlog` from `src/core/xlog.h` (80 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftXlog {
    pub index: *mut c_void,
    pub state: *mut c_void,
    pub n: c_int,
    pub buf: [c_int; 4],
    pub page: [*mut c_char; 4],
    pub full: [bool; 4],
}

#[cfg(feature = "host-pg")]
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

#[cfg(feature = "host-pg")]
const _: () = assert!(core::mem::size_of::<crate::types::CSiftXlog>() == 80);

#[cfg(feature = "host-pg")]
/// C-ABI mirror of `SiftRowBuf` (272 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CRowBuf {
    pub ncols: c_int,
    pub _pad0: c_int,
    pub kinds: *mut c_int,
    pub n: c_int,
    pub max: c_int,
    pub tid: *mut u64,
    pub xmin: *mut u32,
    pub cmin: *mut u32,
    pub subxid: *mut u32,
    pub keys: *mut [u8; sift_abi::format::SIFT_BOUND_BYTES],
    pub i: *mut *mut i64,
    pub f: *mut *mut f64,
    pub s: *mut *mut *const c_char,
    pub slen: *mut *mut u32,
    pub isnull: *mut *mut bool,
    pub tag: *mut *mut u8,
    pub xpay: *mut *mut *const c_char,
    pub xplen: *mut *mut u32,
    pub parent: *mut i16,
    pub ngroups: i16,
    pub _pad1: [u8; 6],
    pub groups: *mut i16,
    pub child_off: *mut i16,
    pub children: *mut i16,
    pub estart: *mut *mut u32,
    pub nelem: *mut u32,
    pub ecap: *mut u32,
    pub dropped_refs: bool,
    pub _pad2: [u8; 7],
    pub mem_bytes: u64,
    pub row_slot_bytes: u32,
    pub _pad3: u32,
    pub cx: *mut c_void,
    pub strs: [u8; 48],
}

#[cfg(feature = "host-pg")]
const _: () = assert!(core::mem::size_of::<crate::types::CRowBuf>() == 272);

#[cfg(feature = "host-pg")]
pub use sift_pg_col::host::types::SiftColPred;
