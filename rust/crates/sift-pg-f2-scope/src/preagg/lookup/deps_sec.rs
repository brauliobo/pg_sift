//! Live C-ABI FFI exports for `SEC_LOOKUP_DEPS` validation and serialization
//! (split from `lookup_deps.rs`).

use core::ffi::{c_char, c_void};
use core::mem::size_of;
use core::{ptr, slice};

use sift_f2_derived::lookup::{
    SIFT_LDEP_HDR_BYPASS_ONLY, SIFT_LDEP_HDR_HAS_RDEP, SIFT_LDEP_HDR_HAS_REFS,
    SIFT_LDEP_HDR_REFS_POOLED, SIFT_LOOKUP_DEPS_MAGIC, SIFT_LOOKUP_DEPS_VERSION,
    SIFT_LOOKUP_DEPS_VERSION_V2,
};

use crate::host::sift_deps_pool_parse;
use crate::host::sift_deps_pooled_refs_validate;
use crate::host::sift_rdep_validate;
use crate::host::sift_rdep_validate_header;

use crate::preagg::F2C_PV_LDEP_V2_POOL_PARSE;
use crate::preagg::F2C_PV_LDEP_V2_POOLED_VAL;
use crate::preagg::F2C_PV_LDEP_V2_VALIDATE;
use crate::preagg::f2c_phase_visit;
use crate::preagg::lookup::deps::SiftDerivedListPart;
use crate::preagg::lookup::deps::SiftLookupDepsHdr;
use crate::preagg::lookup::deps::SiftLookupDepsSlot;
use crate::preagg::lookup::deps::align8;
use crate::preagg::lookup::deps::deps_slot_validate;
use crate::preagg::lookup::deps::deps_spec_valid;
#[cfg(feature = "testing")]
use crate::preagg::sift_preagg_refresh_stats;

pub(crate) unsafe fn validate_hdr_impl(
    sec: *const c_void,
    len: u64,
    ngranules: u32,
    expected_spec: u64,
    check_pool_monotonic: bool,
) -> Result<(SiftLookupDepsHdr, u64, u64, u32, bool), *const c_char> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let Some(h) = crate::preagg::read_sec_pod::<SiftLookupDepsHdr>(sec, len) else {
            return Err(c"the lookup dependencies header is truncated".as_ptr());
        };
        let known_flags = SIFT_LDEP_HDR_BYPASS_ONLY
            | SIFT_LDEP_HDR_HAS_REFS
            | SIFT_LDEP_HDR_HAS_RDEP
            | SIFT_LDEP_HDR_REFS_POOLED;
        if h.magic != SIFT_LOOKUP_DEPS_MAGIC
            || (h.version != SIFT_LOOKUP_DEPS_VERSION && h.version != SIFT_LOOKUP_DEPS_VERSION_V2)
            || (h.flags & !known_flags) != 0
            || h.ngranules != ngranules
            || !deps_spec_valid(h.spec)
        {
            return Err(c"the lookup dependencies header has invalid fields".as_ptr());
        }
        if expected_spec != 0 && h.spec != expected_spec {
            return Err(c"the lookup dependencies spec does not match the derived list".as_ptr());
        }
        if h.version == SIFT_LOOKUP_DEPS_VERSION_V2
            && (h.flags & SIFT_LDEP_HDR_BYPASS_ONLY) != 0
            && h.directory_off == 0
        {
            if (h.flags
                & (SIFT_LDEP_HDR_HAS_REFS | SIFT_LDEP_HDR_HAS_RDEP | SIFT_LDEP_HDR_REFS_POOLED))
                != 0
                || h.data_bytes != 0
                || len != size_of::<SiftLookupDepsHdr>() as u64
            {
                return Err(c"the all-bypass lookup dependencies header is inconsistent".as_ptr());
            }
            let sz = size_of::<SiftLookupDepsHdr>() as u64;
            return Ok((h, sz, sz, 0, true));
        }
        if h.directory_off != size_of::<SiftLookupDepsHdr>() as u32 {
            return Err(c"the lookup dependencies header has invalid fields".as_ptr());
        }
        let dir_bytes = u64::from(ngranules) * (size_of::<SiftLookupDepsSlot>() as u64);
        let dir_end = u64::from(h.directory_off) + dir_bytes;
        if dir_end > len || h.data_bytes > len - dir_end {
            return Err(c"the lookup dependencies directory lies outside the section".as_ptr());
        }
        if (h.flags & SIFT_LDEP_HDR_HAS_RDEP) == 0 && h.data_bytes != len - dir_end {
            return Err(c"the lookup dependencies directory lies outside the section".as_ptr());
        }
        let mut payload_end = dir_end + h.data_bytes;
        let mut pool_nstrings = 0u32;
        if (h.flags & SIFT_LDEP_HDR_REFS_POOLED) != 0 {
            if h.version < SIFT_LOOKUP_DEPS_VERSION_V2
                || (h.flags & SIFT_LDEP_HDR_HAS_REFS) == 0
                || (h.flags & SIFT_LDEP_HDR_BYPASS_ONLY) != 0
            {
                return Err(c"the lookup dependencies pooled refs flag is invalid".as_ptr());
            }
            f2c_phase_visit(F2C_PV_LDEP_V2_POOL_PARSE);
            let perr = sift_deps_pool_parse(
                sec,
                dir_end,
                h.data_bytes,
                check_pool_monotonic,
                &mut payload_end,
                &mut pool_nstrings,
                ptr::null_mut(),
                ptr::null_mut(),
            );
            if !perr.is_null() {
                return Err(perr);
            }
        }
        Ok((h, dir_end, payload_end, pool_nstrings, false))
    }
}

unsafe fn validate_rdep_tail(
    sec: *const c_void,
    len: u64,
    h: &SiftLookupDepsHdr,
    dir_end: u64,
    header_only: bool,
) -> *const c_char {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if (h.flags & SIFT_LDEP_HDR_HAS_RDEP) == 0 {
            return ptr::null();
        }
        let rdep_off = align8(dir_end + h.data_bytes);
        if rdep_off > len {
            return c"the reverse dependency directory lies outside the section".as_ptr();
        }
        let rdep_ptr = sec.byte_add(rdep_off as usize);
        if header_only {
            sift_rdep_validate_header(rdep_ptr, len - rdep_off)
        } else {
            sift_rdep_validate(rdep_ptr, len - rdep_off)
        }
    }
}

/// Validates only the header (and optional RDEP header) of a `SEC_LOOKUP_DEPS` section.
///
/// # Safety
/// `sec` must hold `len` readable bytes when non-null.
pub unsafe extern "C" fn sift_deps_sec_validate_header(
    sec: *const c_void,
    len: u64,
    ngranules: u32,
    expected_spec: u64,
) -> *const c_char {
    #[cfg(feature = "testing")]
    {
        // SAFETY: single-threaded PG backend stats struct.
        unsafe { sift_preagg_refresh_stats.deps_sec_validations += 1 };
    }
    // SAFETY: `sec` holds `len` readable bytes.
    let (h, dir_end, _, _, bypass_only) =
        match unsafe { validate_hdr_impl(sec, len, ngranules, expected_spec, false) } {
            Ok(v) => v,
            Err(e) => return e,
        };
    if bypass_only {
        return ptr::null();
    }
    // SAFETY: `sec` holds `len` readable bytes.
    unsafe { validate_rdep_tail(sec, len, &h, dir_end, true) }
}

/// Fully validates a `SEC_LOOKUP_DEPS` section including every slot and optional pool/RDEP.
///
/// # Safety
/// `sec` must hold `len` readable bytes when non-null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_deps_sec_validate(
    sec: *const c_void,
    len: u64,
    ngranules: u32,
) -> *const c_char {
    f2c_phase_visit(F2C_PV_LDEP_V2_VALIDATE);
    #[cfg(feature = "testing")]
    {
        // SAFETY: single-threaded PG backend stats struct.
        unsafe { sift_preagg_refresh_stats.deps_sec_validations += 1 };
    }
    // SAFETY: `sec` holds `len` readable bytes.
    let (h, dir_end, payload_end, pool_nstrings, bypass_only) =
        match unsafe { validate_hdr_impl(sec, len, ngranules, 0, true) } {
            Ok(v) => v,
            Err(e) => return e,
        };
    if bypass_only {
        return ptr::null();
    }
    // SAFETY: `sec` holds `len` readable bytes.
    let rerr = unsafe { validate_rdep_tail(sec, len, &h, dir_end, false) };
    if !rerr.is_null() {
        return rerr;
    }
    // SAFETY: `sec` holds `len` readable bytes.
    let sec_slice = unsafe { slice::from_raw_parts(sec.cast::<u8>(), len as usize) };
    // SAFETY: `h.directory_off + ngranules * 64 <= len`.
    let slots = unsafe {
        slice::from_raw_parts(
            sec.byte_add(h.directory_off as usize)
                .cast::<SiftLookupDepsSlot>(),
            ngranules as usize,
        )
    };
    for s in slots {
        if let Some(err) =
            deps_slot_validate(sec_slice, s, h.version, h.flags, dir_end, payload_end)
        {
            return err.as_ptr();
        }
        if (h.flags & SIFT_LDEP_HDR_REFS_POOLED) != 0 && s.refs_len > 0 {
            f2c_phase_visit(F2C_PV_LDEP_V2_POOLED_VAL);
            // SAFETY: `s.refs_off + s.refs_len <= payload_end <= len`.
            let perr = unsafe {
                sift_deps_pooled_refs_validate(
                    sec.byte_add(s.refs_off as usize).cast::<c_char>(),
                    s.refs_len,
                    pool_nstrings,
                )
            };
            if !perr.is_null() {
                return perr;
            }
        }
    }
    ptr::null()
}

/// Fully validates a `SEC_LOOKUP_DEPS` section and verifies its `spec` field.
///
/// # Safety
/// `sec` must hold `len` readable bytes when non-null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_deps_sec_validate_spec(
    sec: *const c_void,
    len: u64,
    ngranules: u32,
    expected_spec: u64,
) -> *const c_char {
    // SAFETY: delegates to `sift_deps_sec_validate`.
    let err = unsafe { sift_deps_sec_validate(sec, len, ngranules) };
    if !err.is_null() {
        return err;
    }
    if expected_spec != 0 {
        let mut h = SiftLookupDepsHdr::default();
        // SAFETY: `sift_deps_sec_validate` already confirmed `len >= 32`.
        unsafe {
            ptr::copy_nonoverlapping(
                sec.cast::<u8>(),
                (&raw mut h).cast::<u8>(),
                size_of::<SiftLookupDepsHdr>(),
            );
        }
        if h.spec != expected_spec {
            return c"the lookup dependencies spec does not match the derived list".as_ptr();
        }
    }
    ptr::null()
}

/// Returns true iff granule `g` of `dlp` stores exact lookup ref records.
///
/// # Safety
/// `dlp` must be valid.
pub unsafe fn sift_lookup_deps_has_slot_refs(dlp: *const SiftDerivedListPart, g: u32) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let p = &*dlp;
        if !p.deps_v2_slots.is_null() {
            return (*p.deps_v2_slots.add(g as usize)).refs_len != 0;
        }
        !p.refs.is_null() && (*p.refs.add(g as usize)).len != 0
    }
}
