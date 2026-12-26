//! C-ABI FFI exports for `src/col/f2/tier/{hash.c,sigv4.c}` and the pure range
//! planner (`sift_tier_plan_ranges` from `prefetch.h`), backed by `sift-f2-tier`.

use core::ffi::{c_char, c_void};
use core::{ptr, slice};

use sift_f2_tier::TierStatus;
use sift_f2_tier::crypto::crc32c_extend;
use sift_f2_tier::prefetch::{PrefetchPlan, RawRange};

use crate::f2::storage::common::host_palloc;

pub use crate::f2::consts::SIFT_TIER_OK;
pub const SIFT_TIER_E_ARG: i32 = 1;
pub const SIFT_TIER_E_URI: i32 = 2;
pub const SIFT_TIER_E_NO_CURL: i32 = 3;
pub const SIFT_TIER_E_NO_CRED: i32 = 4;
pub const SIFT_TIER_E_IO: i32 = 5;
pub use crate::f2::consts::{SIFT_TIER_E_CORRUPT, SIFT_TIER_E_MISMATCH, SIFT_TIER_E_NOT_FOUND};
pub const SIFT_TIER_E_TOO_LARGE: i32 = 9;

/// C-ABI mirror of `SiftTierErr` in `src/col/f2/tier/tier.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftTierErrC {
    pub code: i32,
    pub msg: [c_char; 224],
}

impl Default for SiftTierErrC {
    fn default() -> Self {
        Self {
            code: 0,
            msg: [0; 224],
        }
    }
}

pub(crate) fn map_tier_status(st: TierStatus) -> i32 {
    match st {
        TierStatus::Arg => SIFT_TIER_E_ARG,
        TierStatus::Uri => SIFT_TIER_E_URI,
        TierStatus::NoCurl => SIFT_TIER_E_NO_CURL,
        TierStatus::NoCred => SIFT_TIER_E_NO_CRED,
        TierStatus::Io => SIFT_TIER_E_IO,
        TierStatus::NotFound => SIFT_TIER_E_NOT_FOUND,
        TierStatus::Corrupt => SIFT_TIER_E_CORRUPT,
        TierStatus::Mismatch => SIFT_TIER_E_MISMATCH,
        TierStatus::TooLarge => SIFT_TIER_E_TOO_LARGE,
    }
}

pub(crate) unsafe fn write_tier_err(err: *mut SiftTierErrC, code: i32, msg: &str) -> i32 {
    if !err.is_null() {
        let mut buf = [0u8; 224];
        let b = msg.as_bytes();
        let n = b.len().min(223);
        buf[..n].copy_from_slice(&b[..n]);
        // SAFETY: `err` is valid writable storage.
        unsafe {
            (*err).code = code;
            ptr::copy_nonoverlapping(buf.as_ptr().cast::<c_char>(), (*err).msg.as_mut_ptr(), 224);
        }
    }
    code
}

/// C-ABI mirror of `SiftSha256` in `src/col/f2/tier/tier.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftSha256C {
    pub h: [u32; 8],
    pub len: u64,
    pub buf: [u8; 64],
    pub nbuf: u32,
}

/// # Safety
/// `data` must be readable for `len` bytes when `len > 0`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tier_crc32c_extend(crc: u32, data: *const c_void, len: usize) -> u32 {
    if len == 0 || data.is_null() {
        return crc;
    }
    // SAFETY: `data` is readable for `len` bytes.
    let bytes = unsafe { slice::from_raw_parts(data.cast::<u8>(), len) };
    crc32c_extend(crc, bytes)
}

/* ---- SigV4 (src/col/f2/tier/sigv4.c) ---- */

/// C-ABI mirror of `SiftSigHdr` in `src/col/f2/tier/tier.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftSigHdrC {
    pub name: *const c_char,
    pub value: *const c_char,
}

/// C-ABI mirror of `SiftSigV4In` in `src/col/f2/tier/tier.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftSigV4InC {
    pub method: *const c_char,
    pub canon_uri: *const c_char,
    pub canon_query: *const c_char,
    pub hdrs: *const SiftSigHdrC,
    pub nhdrs: i32,
    pub payload_hash: *const c_char,
    pub amz_date: *const c_char,
    pub region: *const c_char,
    pub service: *const c_char,
    pub access_key: *const c_char,
    pub secret_key: *const c_char,
}

/// C-ABI mirror of `SiftSigV4Out` in `src/col/f2/tier/tier.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftSigV4OutC {
    pub canonical_request: *mut c_char,
    pub signed_headers: [c_char; 256],
    pub string_to_sign: [c_char; 512],
    pub signature: [c_char; 65],
    pub authorization: [c_char; 768],
}

/* ---- Pure range coalescer (`sift_tier_plan_ranges`) ---- */

/// C-ABI mirror of `SiftTierRawRange` in `src/col/f2/tier/prefetch.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftTierRawRangeC {
    pub off: u64,
    pub len: u64,
}

/// C-ABI mirror of `SiftTierPlanRange` in `src/col/f2/tier/prefetch.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftTierPlanRangeC {
    pub off: u64,
    pub len: u64,
    pub useful_bytes: u64,
    pub gap_bytes: u64,
}

/// # Safety
/// `input` must hold `nin` valid entries when `nin > 0`; `out` must be valid writable storage.
pub unsafe fn sift_tier_plan_ranges(
    input: *const SiftTierRawRangeC,
    nin: i32,
    out: *mut *mut SiftTierPlanRangeC,
) -> i32 {
    if out.is_null() {
        return 0;
    }
    // SAFETY: `out` is valid writable pointer.
    unsafe { *out = ptr::null_mut() };
    if nin <= 0 || input.is_null() {
        return 0;
    }
    // SAFETY: `input` holds `nin` entries.
    let raw_c = unsafe { slice::from_raw_parts(input, nin as usize) };
    let raw: Vec<RawRange> = raw_c.iter().map(|r| RawRange::new(r.off, r.len)).collect();
    let plan = PrefetchPlan::plan_default(&raw);
    if plan.ranges.is_empty() {
        return 0;
    }
    let bytes = plan.ranges.len() * core::mem::size_of::<SiftTierPlanRangeC>();
    // SAFETY: allocates output array in `CurrentMemoryContext` (caller `pfree()`s `*out`).
    let dst = unsafe { host_palloc(bytes, false) }.cast::<SiftTierPlanRangeC>();
    if dst.is_null() {
        return 0;
    }
    for (i, r) in plan.ranges.iter().enumerate() {
        // SAFETY: `dst` has space for `plan.ranges.len()` entries.
        unsafe {
            ptr::write(
                dst.add(i),
                SiftTierPlanRangeC {
                    off: r.off,
                    len: r.len,
                    useful_bytes: r.useful_bytes,
                    gap_bytes: r.gap_bytes,
                },
            );
        }
    }
    // SAFETY: `out` is valid writable pointer.
    unsafe { *out = dst };
    plan.ranges.len() as i32
}
