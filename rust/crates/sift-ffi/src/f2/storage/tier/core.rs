//! C-ABI FFI exports for `src/col/f2/tier/{hash.c,sigv4.c}` and the pure range
//! planner (`sift_tier_plan_ranges` from `prefetch.h`), backed by `sift-f2-tier`.

use core::ffi::{CStr, c_char, c_void};
use core::ptr;
use core::slice;

use sift_f2_tier::TierStatus;
use sift_f2_tier::crypto::{Sha256, crc32c_extend};
use sift_f2_tier::prefetch::{PrefetchPlan, RawRange};
use sift_f2_tier::sigv4::{SigHeader, SigV4Input, sigv4_sign, uri_encode};

use crate::f2_store::common::host_palloc;
use crate::f2_store::common::host_palloc_copy;
use crate::f2_store::common::host_pfree;

#[allow(unused_imports)]
pub use crate::f2::consts::SIFT_TIER_OK;
pub const SIFT_TIER_E_ARG: i32 = 1;
pub const SIFT_TIER_E_URI: i32 = 2;
pub const SIFT_TIER_E_NO_CURL: i32 = 3;
pub const SIFT_TIER_E_NO_CRED: i32 = 4;
pub const SIFT_TIER_E_IO: i32 = 5;
#[allow(unused_imports)]
pub use crate::f2::consts::SIFT_TIER_E_CORRUPT;
#[allow(unused_imports)]
pub use crate::f2::consts::SIFT_TIER_E_MISMATCH;
#[allow(unused_imports)]
pub use crate::f2::consts::SIFT_TIER_E_NOT_FOUND;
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
/// `c` must point to writable `SiftSha256C` storage.
pub unsafe extern "C" fn sift_sha256_init(c: *mut SiftSha256C) {
    if c.is_null() {
        return;
    }
    let (h, len, buf, nbuf) = Sha256::new().into_raw();
    // SAFETY: `c` is valid writable storage.
    unsafe {
        ptr::write(
            c,
            SiftSha256C {
                h,
                len,
                buf,
                nbuf: nbuf as u32,
            },
        );
    }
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

unsafe fn opt_cstr<'a>(p: *const c_char) -> Option<&'a str> {
    if p.is_null() {
        return None;
    }
    // SAFETY: caller guarantees NUL-terminated C string.
    unsafe { CStr::from_ptr(p) }.to_str().ok()
}

fn copy_cstr_arr<const N: usize>(dst: &mut [c_char; N], src: &str) -> bool {
    let b = src.as_bytes();
    if b.len() >= N {
        return false;
    }
    dst.fill(0);
    for (i, &byte) in b.iter().enumerate() {
        dst[i] = byte as c_char;
    }
    true
}

/// # Safety
/// `input` must be a NUL-terminated C string; `out` must hold `cap` writable bytes.
pub unsafe extern "C" fn sift_sigv4_uri_encode(
    input: *const c_char,
    keep_slash: bool,
    out: *mut c_char,
    cap: usize,
) -> i32 {
    if input.is_null() || out.is_null() || cap == 0 {
        return -1;
    }
    // SAFETY: `input` is a NUL-terminated C string.
    let bytes = unsafe { CStr::from_ptr(input) }.to_bytes();
    let encoded = if let Ok(s) = core::str::from_utf8(bytes) {
        uri_encode(s, keep_slash).into_bytes()
    } else {
        const HEX: &[u8; 16] = b"0123456789ABCDEF";
        let mut buf = Vec::with_capacity(bytes.len());
        for &b in bytes {
            let plain = b.is_ascii_alphanumeric()
                || matches!(b, b'-' | b'_' | b'.' | b'~')
                || (keep_slash && b == b'/');
            if plain {
                buf.push(b);
            } else {
                buf.push(b'%');
                buf.push(HEX[(b >> 4) as usize]);
                buf.push(HEX[(b & 0x0f) as usize]);
            }
        }
        buf
    };
    if encoded.len() + 1 > cap {
        return -1;
    }
    // SAFETY: `out` holds `cap >= encoded.len() + 1` writable bytes.
    unsafe {
        ptr::copy_nonoverlapping(encoded.as_ptr().cast::<c_char>(), out, encoded.len());
        *out.add(encoded.len()) = 0;
    }
    encoded.len() as i32
}

/// # Safety
/// `input` and `out` must be valid; `err` may be null or valid writable `SiftTierErrC`.
pub unsafe extern "C" fn sift_sigv4_sign(
    input: *const SiftSigV4InC,
    out: *mut SiftSigV4OutC,
    err: *mut SiftTierErrC,
) -> bool {
    if out.is_null() {
        return false;
    }
    // SAFETY: zeroes `out`.
    unsafe { ptr::write_bytes(out, 0, 1) };
    if input.is_null() {
        // SAFETY: `err` is null or valid.
        unsafe { write_tier_err(err, SIFT_TIER_E_ARG, "the signing request is incomplete") };
        return false;
    }
    // SAFETY: caller guarantees valid `input`.
    let inp = unsafe { &*input };
    if inp.nhdrs <= 0 || inp.hdrs.is_null() {
        // SAFETY: `err` is null or valid.
        unsafe { write_tier_err(err, SIFT_TIER_E_ARG, "the signing request is incomplete") };
        return false;
    }
    // SAFETY: all string fields are NUL-terminated when non-null.
    let (
        Some(method),
        Some(canon_uri),
        Some(canon_query),
        Some(payload_hash),
        Some(amz_date),
        Some(region),
        Some(service),
        Some(access_key),
        Some(secret_key),
    ) = (unsafe {
        (
            opt_cstr(inp.method),
            opt_cstr(inp.canon_uri),
            opt_cstr(inp.canon_query),
            opt_cstr(inp.payload_hash),
            opt_cstr(inp.amz_date),
            opt_cstr(inp.region),
            opt_cstr(inp.service),
            opt_cstr(inp.access_key),
            opt_cstr(inp.secret_key),
        )
    })
    else {
        // SAFETY: `err` is null or valid.
        unsafe { write_tier_err(err, SIFT_TIER_E_ARG, "the signing request is incomplete") };
        return false;
    };

    let mut hdrs = Vec::with_capacity(inp.nhdrs as usize);
    for i in 0..(inp.nhdrs as usize) {
        // SAFETY: `inp.hdrs` holds `inp.nhdrs` valid entries.
        let h = unsafe { &*inp.hdrs.add(i) };
        // SAFETY: header name and value are NUL-terminated C strings.
        let (Some(name), Some(value)) = (unsafe { (opt_cstr(h.name), opt_cstr(h.value)) }) else {
            // SAFETY: `err` is null or valid.
            unsafe { write_tier_err(err, SIFT_TIER_E_ARG, "the signing request is incomplete") };
            return false;
        };
        hdrs.push(SigHeader { name, value });
    }

    let req = SigV4Input {
        method,
        canon_uri,
        canon_query,
        headers: &hdrs,
        payload_hash,
        amz_date,
        region,
        service,
        access_key,
        secret_key,
    };
    let signed = match sigv4_sign(&req) {
        Ok(res) => res,
        Err(e) => {
            // SAFETY: `err` is null or valid.
            unsafe { write_tier_err(err, map_tier_status(e.status), &e.msg) };
            return false;
        }
    };

    // SAFETY: `out` is valid writable storage.
    let o = unsafe { &mut *out };
    if !copy_cstr_arr(&mut o.signed_headers, &signed.signed_headers) {
        // SAFETY: `err` is null or valid.
        unsafe { write_tier_err(err, SIFT_TIER_E_ARG, "the signed header list is too long") };
        return false;
    }
    let _ = copy_cstr_arr(&mut o.string_to_sign, &signed.string_to_sign);
    let _ = copy_cstr_arr(&mut o.signature, &signed.signature);
    let _ = copy_cstr_arr(&mut o.authorization, &signed.authorization);

    let mut canon_nul = Vec::with_capacity(signed.canonical_request.len() + 1);
    canon_nul.extend_from_slice(signed.canonical_request.as_bytes());
    canon_nul.push(0);
    // SAFETY: allocates `canonical_request` in `CurrentMemoryContext` (freed by `sift_sigv4_out_free`).
    let canon_ptr = unsafe { host_palloc_copy(&canon_nul) };
    if canon_ptr.is_null() {
        return false;
    }
    o.canonical_request = canon_ptr.cast::<c_char>();
    true
}

/// # Safety
/// `out` must be null or point to a `SiftSigV4OutC` initialized by `sift_sigv4_sign`.
pub unsafe extern "C" fn sift_sigv4_out_free(out: *mut SiftSigV4OutC) {
    if out.is_null() {
        return;
    }
    // SAFETY: `out.canonical_request` was allocated in `CurrentMemoryContext`.
    unsafe {
        host_pfree((*out).canonical_request.cast());
        (*out).canonical_request = ptr::null_mut();
    }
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
