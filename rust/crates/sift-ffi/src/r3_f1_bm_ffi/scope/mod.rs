//! Format 1 scope fill, metapage floor, and precheck sampling
//! (`src/col/f1/scope/{fill,floor,sample}.c` cutover).

pub mod fill;
pub mod fill_expand;
pub mod floor_sample;

use core::ffi::{c_int, c_void};
use core::mem::{offset_of, size_of};

use crate::r3_f1_bm_ffi::abi::{SIFT_SCOPE_JOURNALS, SIFT_SCOPE_MAX, SiftConnStampC};

/// C-ABI mirror of `SiftScopePair` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct SiftScopePairC {
    pub member: i64,
    pub key: i64,
}

/// C-ABI mirror of `SiftScopeStamps` (216 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftScopeStampsC {
    pub n: c_int,
    pub nj: [c_int; SIFT_SCOPE_MAX],
    pub _pad: u32,
    pub stamp: [[SiftConnStampC; SIFT_SCOPE_JOURNALS]; SIFT_SCOPE_MAX],
}

/// C-ABI mirror of `SiftColFill` (40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftColFillC {
    pub batch: *const c_void,
    pub stamp: *const c_void,
    pub scope_journals: *const c_void,
    pub scope_stamp: *const c_void,
    pub end: *const c_void,
}

const _: () = assert!(size_of::<SiftScopePairC>() == 16);
const _: () = assert!(size_of::<SiftScopeStampsC>() == 216);
const _: () = assert!(offset_of!(SiftScopeStampsC, nj) == 4);
const _: () = assert!(offset_of!(SiftScopeStampsC, stamp) == 24);
const _: () = assert!(size_of::<SiftColFillC>() == 40);
