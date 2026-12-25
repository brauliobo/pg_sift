//! Flip 5 live C-ABI cutover modules for vectorized execution & F2 analytical execution.
//!
//! All algorithmic execution runs in Rust (`sift-vec`, `sift-ht`, `sift-agg-vexpr`,
//! `sift-agg-group`, `sift-agg-exec`, `sift-agg-two`, `sift-f2-agg`, `sift-gpu`) with
//! control-flow-inverted C shells in `src/host_pg/agg_exec_shells.c` so zero PostgreSQL
//! callbacks or `siglongjmp` unwinds ever cross a Rust stack frame.

pub use sift_abi::pg::PG_MAX_ALLOC_SIZE;
pub mod dictseen;
pub mod distinct_key;
pub mod f2_bridge_stream;
pub mod f2_prefetch;
pub mod filter_eval;
pub mod gather;
pub mod gpu_emit;
pub mod gpu_unwrap;
pub mod group_cmp;
pub mod group_str;
pub mod ht;
pub mod ht_dist;
pub mod ht_rec;
pub mod ht_twolevel;
pub mod par_distinct_p2;
pub mod par_group_key;
pub mod par_keytab;
pub mod par_plan;
pub mod par_tseries;
pub mod vexpr_compile;
pub mod vexpr_eval;
pub mod vexpr_ops;
pub mod vexpr_types;
pub mod win_whole;

use core::ffi::{c_char, c_void};

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

pub const SIFT_HT_GROUP_WIDTH: usize = 16;
pub const SIFT_HT_MIN_SLOTS: u32 = 64;
pub const SIFT_HT_MAX_LOAD_NUM: u64 = 7;
pub const SIFT_HT_MAX_LOAD_DEN: u64 = 8;
pub const SIFT_HT_NO_EXT: u32 = u32::MAX;
pub const SIFT_HT_EXT_ALIGN: usize = 64;
pub const SIFT_TWOLEVEL_BUCKETS: usize = 256;
pub const SIFT_TWOLEVEL_THRESHOLD: u32 = 98_304;

/// C-ABI mirror of `SiftGranuleDict` (`src/core/scan_types.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftGranuleDict {
    pub n: u32,
    pub off: *const u32,
    pub bytes: *const c_char,
    pub part: bool,
    pub gcx_gen: u64,
}

/// C-ABI mirror of `SiftBytes` (`src/agg/bytes.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftBytes {
    pub cx: *mut HostMemCtx,
    pub buf: *mut u8,
    pub len: u32,
    pub cap: u32,
}

/// C-ABI mirror of `SiftAggSlot64` (`src/agg/ht/ht.h`).
#[repr(C, align(64))]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggSlot64 {
    pub hash64: u64,
    pub key: [u64; 2],
    pub flags: u32,
    pub ext_idx: u32,
    pub agg_raw: [u8; 32],
}

/// C-ABI mirror of `SiftSaltedHT` (`src/agg/ht/ht.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftSaltedHT {
    pub ctrl: *mut u8,
    pub slots: *mut CSiftAggSlot64,
    pub capacity: u32,
    pub mask: u32,
    pub count: u32,
    pub grow_at: u32,
    pub lock_at: u32,
    pub gen_id: u32,
    pub cxt: *mut HostMemCtx,
    pub key_is_wide: bool,
    pub key_is_text: bool,
    pub ext_stride: u32,
    pub ext_dist_off: u32,
    pub ext_used: u32,
    pub ext_cap: u32,
    pub ext_slab: *mut u8,
    pub arena_used: u64,
    pub arena_cap: u64,
    pub arena: *mut c_void,
    pub inline_ext: bool,
}

/// C-ABI mirror of `SiftDistSet` (`src/agg/ht/dist.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftDistSet {
    pub cells: *mut u64,
    pub cap: u32,
    pub used: u32,
    pub has_zero: bool,
    pub wide: bool,
    pub chunk: *mut *mut u8,
    pub nchunk: u32,
    pub chunk_cap: u32,
    pub arena_used: u64,
    pub arena_cap: u64,
    pub final_count: u64,
    pub arena_bytes: u64,
    pub cxt: *mut HostMemCtx,
}

/// C-ABI mirror of `SiftRadixShape` (`src/agg/ht/rec.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftRadixShape {
    pub wide_key: bool,
    pub inline_ext: bool,
    pub ext_stride: u32,
    pub ext_dist_off: u32,
    pub ctx: *const c_void,
    pub init: *const c_void,
    pub merge: *const c_void,
    pub flush: *const c_void,
    pub merge_rec: *const c_void,
    pub part_begin: *const c_void,
    pub held: *const c_void,
}

/// C-ABI mirror of `SiftTwoLevelHT` (`src/agg/ht/twolevel.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftTwoLevelHT {
    pub shape: CSiftRadixShape,
    pub cxt: *mut HostMemCtx,
    pub two_level: bool,
    pub single: CSiftSaltedHT,
    pub buckets: [CSiftSaltedHT; SIFT_TWOLEVEL_BUCKETS],
    pub bucket_init: [bool; SIFT_TWOLEVEL_BUCKETS],
    pub bucket_epoch: [u64; SIFT_TWOLEVEL_BUCKETS],
    pub spilled_mask: [u64; SIFT_TWOLEVEL_BUCKETS / 64],
    pub epoch: u64,
    pub count: u64,
    pub evictions: u32,
}

/// C-ABI mirror of `SiftRecBuf` (`src/agg/ht/rec.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftRecBuf {
    pub p: *mut u8,
    pub cap: u32,
}

/// C-ABI mirror of `SiftRecOrderKey` (`src/agg/ht/rec.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftRecOrderKey {
    pub kind: u32,
    pub nulls: u64,
    pub key: *const u8,
    pub klen: u32,
    pub value: *const u8,
    pub vlen: u32,
}

/// C-ABI mirror of `SiftRecMerge` (`src/agg/ht/rec.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftRecMerge {
    pub shape: *const CSiftRadixShape,
    pub ht: *mut CSiftSaltedHT,
    pub dist_bytes: u64,
    pub ext_copy: *mut u8,
}

unsafe extern "C" {
    pub fn sift_host_current_mcxt() -> *mut HostMemCtx;
    pub fn sift_host_alloc_huge(
        cx: *mut HostMemCtx,
        bytes: usize,
        align: usize,
        zero: bool,
        err: *mut SiftErrBuf,
    ) -> *mut c_void;
    pub fn sift_host_realloc_huge(
        ptr: *mut c_void,
        new_bytes: usize,
        err: *mut SiftErrBuf,
    ) -> *mut c_void;
    pub fn sift_host_mem_release_os(bytes: u64);
}

/// Writes a status + message + optional detail/hint into `err` when non-null.
pub(crate) fn write_err_buf(
    err: *mut SiftErrBuf,
    status: SiftStatus,
    msg: &str,
    detail: Option<&str>,
    hint: Option<&str>,
) {
    // SAFETY: `err` is null or a valid writable `SiftErrBuf`.
    if let Some(eb) = unsafe { err.as_mut() } {
        eb.set(status, msg, detail.unwrap_or(""), hint.unwrap_or(""));
    }
}

/// Allocates `bytes` (aligned to `align`, optionally zeroed, `MCXT_ALLOC_HUGE`) in `cx`.
///
/// # Safety
/// `cx` must be null (uses `CurrentMemoryContext`) or a valid host `MemoryContext`.
#[inline]
pub(crate) unsafe fn host_alloc_huge(
    cx: *mut HostMemCtx,
    bytes: usize,
    align: usize,
    zero: bool,
    err: *mut SiftErrBuf,
) -> Result<*mut c_void, SiftStatus> {
    let mut local_eb = SiftErrBuf::zeroed();
    let eb_ptr = if err.is_null() { &mut local_eb } else { err };
    // SAFETY: `sift_host_alloc_huge` wraps PG allocation in `SIFT_HOST_TRY`.
    let p = unsafe { sift_host_alloc_huge(cx, bytes, align, zero, eb_ptr) };
    if p.is_null() {
        // SAFETY: `eb_ptr` is valid and written by `sift_host_alloc_huge` on failure.
        let raw = unsafe { (*eb_ptr).status };
        let st = SiftStatus::from_u32(raw);
        Err(if st.is_ok() { SiftStatus::ErrOom } else { st })
    } else {
        Ok(p)
    }
}

/// Reallocates `ptr` to `new_bytes` with `MCXT_ALLOC_HUGE`.
///
/// # Safety
/// `ptr` must be a valid pointer previously allocated in PG `MemoryContext`.
#[inline]
pub(crate) unsafe fn host_realloc_huge(
    ptr: *mut c_void,
    new_bytes: usize,
    err: *mut SiftErrBuf,
) -> Result<*mut c_void, SiftStatus> {
    let mut local_eb = SiftErrBuf::zeroed();
    let eb_ptr = if err.is_null() { &mut local_eb } else { err };
    // SAFETY: `sift_host_realloc_huge` wraps PG `repalloc_huge` in `SIFT_HOST_TRY`.
    let p = unsafe { sift_host_realloc_huge(ptr, new_bytes, eb_ptr) };
    if p.is_null() {
        // SAFETY: `eb_ptr` is valid and written on failure.
        let raw = unsafe { (*eb_ptr).status };
        let st = SiftStatus::from_u32(raw);
        Err(if st.is_ok() { SiftStatus::ErrOom } else { st })
    } else {
        Ok(p)
    }
}

#[inline]
pub(crate) const fn align_up(v: usize, align: usize) -> usize {
    (v + (align - 1)) & !(align - 1)
}

const _: () = {
    assert!(core::mem::size_of::<CSiftAggSlot64>() == 64);
    assert!(core::mem::align_of::<CSiftAggSlot64>() == 64);
};
