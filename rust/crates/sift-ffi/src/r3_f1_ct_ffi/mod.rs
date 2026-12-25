//! F1 Core Storage, Table-F1, and Scope Keystore live C-ABI cutover.
//!
//! Backed by `sift-f1-store`, `sift-table-f1`, and `sift-keystore`.
//! Strictly isolated from Format 2 (`f1 ⊥ f2`): zero `sift-f2-*` or `sift-table-f2` imports.

pub mod core_dirchain;
pub mod core_dirchain_memo;
pub mod core_dirchain_write;
pub mod core_f1_eng;
pub mod core_f1_eng_tbl;
pub mod core_f1_fl_ops;
pub mod core_f1_inspect_maint;
pub mod core_f1_inspect_ops;
pub mod core_f1_lane_ops;
pub mod core_f1_lane_write;
pub mod core_f1_live;
pub mod core_f1_live2;
pub mod core_f1_space_ops;
pub mod core_f1_space_steps;
pub mod core_f1_store_abi;
pub mod core_f1_store_abi2;
pub mod core_f1_store_ops;
pub mod core_f1_store_upd_ops;
pub mod core_f1_tomb_ext_abi;
pub mod core_f1_tomb_ops;
pub mod core_f1_tomb_rewrite;
pub mod core_freelist;
pub mod core_freelist_ops;
pub mod core_inspect;
pub mod core_lane;
pub mod core_live_repair;
pub mod core_relocate;
pub mod core_shrink_layout;
pub mod core_space;
pub mod core_space_ops;
pub mod core_store;
pub mod core_store_upd;
pub mod core_tomb;
pub mod core_tomb_abi;
pub mod core_tomb_iter;
pub mod core_tomb_journal;
pub mod core_tomb_runtime;
pub mod core_tomb_verdict;
pub mod core_tomb_write;
pub mod f1_host;
pub mod f1_shims;
pub mod f1_shims_ext;
pub mod f1_shims_tomb;
pub mod f1_store_entry_ffi;
pub mod f1_tomb_entry_ffi;
pub mod ks_rel;
pub mod ks_run;
pub mod ks_run_write;
pub mod ks_view;
pub mod tbl_maint_load;
pub mod tbl_mvcc;
pub mod tbl_scan_reader;
pub mod tbl_wbuf;

use core::ffi::c_void;
use core::mem::{offset_of, size_of};
use sift_abi::ffi::CRelFileLocator;
use sift_abi::format::SIFT_BOUND_BYTES;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

pub const SIFT_MAX_EXTENTS: usize = sift_f1_store::wire::SIFT_MAX_EXTENTS;
pub const SIFT_LANES: usize = 8;
pub const SIFT_BLCKSZ: usize = 8192;
pub const SIFT_PAGE_DATA_OFFSET: usize = 24;
pub const SIFT_PAGE_SPECIAL_SIZE: usize = 16;
pub use sift_abi::format::SIFT_PAGE_PAYLOAD;

/// C-ABI `SiftExtent` (8 bytes).
pub use sift_abi::ffi::CSiftExtent;

const _: () = assert!(size_of::<CSiftExtent>() == 8);

/// C-ABI `SiftFreeExtent` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CSiftFreeExtent {
    pub start: u32,
    pub nblocks: u32,
    pub safexid: u64,
}

const _: () = assert!(size_of::<CSiftFreeExtent>() == 16);

/// C-ABI `SiftSegEntry` matching `src/core/f1/page.h` (56 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CSiftSegEntry {
    pub generation: u64,
    pub kind: u8,
    pub format: u8,
    pub flags: u16,
    pub header_blk: u32,
    pub sb_lo: u32,
    pub sb_hi: u32,
    pub reserved: u32,
    pub pad: u32,
    pub ndocs: u64,
    pub sum_dl: u64,
    pub bytes: u64,
}

const _: () = assert!(size_of::<CSiftSegEntry>() == 56);
const _: () = assert!(offset_of!(CSiftSegEntry, generation) == 0);
const _: () = assert!(offset_of!(CSiftSegEntry, kind) == 8);
const _: () = assert!(offset_of!(CSiftSegEntry, header_blk) == 12);
const _: () = assert!(offset_of!(CSiftSegEntry, ndocs) == 32);
const _: () = assert!(offset_of!(CSiftSegEntry, bytes) == 48);

/// C-ABI `SiftChainRef` matching `src/core/f1/page.h` (64 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct CSiftChainRef {
    pub blk: u32,
    pub n: u16,
    pub at: u16,
    pub generation: u64,
    pub lineage: u64,
    pub lo: [u8; SIFT_BOUND_BYTES],
}

const _: () = assert!(size_of::<CSiftChainRef>() == 64);

/// C-ABI `SiftDirInner` matching `src/core/f1/dirchain/dirchain.h` (72 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftDirInner {
    pub r: CSiftChainRef,
    pub leaf0: u32,
    pub _pad: u32,
}

const _: () = assert!(size_of::<CSiftDirInner>() == 72);

/// C-ABI `SiftDirChain` matching `src/core/f1/dirchain/dirchain.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftDirChain {
    pub root: u32,
    pub nall: u32,
    pub ninner: u32,
    pub _pad0: u32,
    pub inner: *mut CSiftDirInner,
    pub nleaves: u32,
    pub _pad1: u32,
    pub leaf: *mut CSiftChainRef,
    pub blocks: *mut u32,
    pub nblocks: i32,
    pub maxblocks: i32,
}

/// C-ABI `SiftDirPart` matching `src/core/f1/dirchain/dirchain.h` (56 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct CSiftDirPart {
    pub lineage: u64,
    pub first: u32,
    pub n: u32,
    pub lo: [u8; SIFT_BOUND_BYTES],
}

const _: () = assert!(size_of::<CSiftDirPart>() == 56);

const _: () = assert!(size_of::<CRelFileLocator>() == 12);

#[inline]
pub(crate) fn corrupt_other_err(msg: impl Into<String>) -> SiftError {
    SiftError::CorruptOtherData {
        msg: msg.into(),
        detail: String::new(),
    }
}

#[allow(dead_code)]
#[inline]
pub(crate) fn corrupt_index_err(msg: impl Into<String>, detail: impl Into<String>) -> SiftError {
    SiftError::CorruptIndex {
        msg: msg.into(),
        detail: detail.into(),
    }
}

#[inline]
pub(crate) fn limit_err(
    msg: impl Into<String>,
    detail: impl Into<String>,
    hint: impl Into<String>,
) -> SiftError {
    SiftError::Limit {
        msg: msg.into(),
        detail: detail.into(),
        hint: hint.into(),
    }
}

#[allow(dead_code)]
#[inline]
pub(crate) fn invalid_err(msg: impl Into<String>) -> SiftError {
    SiftError::InvalidParam { msg: msg.into() }
}

#[inline]
pub(crate) fn invariant_err(msg: impl Into<String>) -> SiftError {
    SiftError::Invariant { msg: msg.into() }
}

#[inline]
pub(crate) fn err_from_buf(st: SiftStatus, eb: &SiftErrBuf) -> SiftError {
    SiftError::from_err_buf(st, eb)
}

/// Allocates memory in a PostgreSQL `MemoryContext` via `sift_host_alloc` (uses `SIFT_HOST_TRY`).
///
/// # Safety
/// `cx` must be null (meaning `CurrentMemoryContext`) or a valid PG `MemoryContext`.
pub(crate) unsafe fn pg_alloc(
    cx: *mut HostMemCtx,
    bytes: usize,
    zero: bool,
) -> Result<*mut u8, SiftError> {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `sift_host_alloc` is wrapped in `SIFT_HOST_TRY` and returns null on error.
    let p = unsafe {
        crate::c_host::sift_host_alloc(cx, core::ptr::null_mut(), bytes.max(1), 8, zero, &mut eb)
    };
    if p.is_null() {
        return Err(if eb.status != SiftStatus::Ok as u32 {
            SiftError::from_err_buf(SiftStatus::ErrOom, &eb)
        } else {
            SiftError::Oom {
                msg: "out of memory".to_owned(),
                hint: String::new(),
            }
        });
    }
    Ok(p.cast::<u8>())
}

/// Frees a PostgreSQL `palloc` pointer via `sift_host_free`.
///
/// # Safety
/// `ptr` must be null or a valid pointer allocated by PG `palloc`/`MemoryContextAlloc`.
#[inline]
pub(crate) unsafe fn pg_free(ptr: *mut c_void) {
    if !ptr.is_null() {
        // SAFETY: forwarded to `pfree`.
        unsafe { crate::c_host::sift_host_free(ptr) };
    }
}
