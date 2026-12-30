use crate::host::{sift_deps_pool_parse, sift_deps_pooled_refs_validate};
use crate::preagg::lookup::deps::{
    SiftDerivedListPart, SiftLookupDepsHdr, SiftLookupDepsSlot, align8, deps_slot_validate, deps_spec_valid,
};
#[cfg(feature = "testing")]
use crate::preagg::sift_preagg_refresh_stats;
use crate::preagg::{F2C_PV_LDEP_V2_POOL_PARSE, F2C_PV_LDEP_V2_POOLED_VAL, F2C_PV_LDEP_V2_VALIDATE, f2c_phase_visit};
use core::ffi::{c_char, c_void};
use core::mem::size_of;
use core::ptr;
use sift_f2_derived::lookup::{
    SIFT_LDEP_HDR_BYPASS_ONLY, SIFT_LDEP_HDR_HAS_RDEP, SIFT_LDEP_HDR_HAS_REFS, SIFT_LDEP_HDR_REFS_POOLED,
    SIFT_LOOKUP_DEPS_MAGIC, SIFT_LOOKUP_DEPS_VERSION, SIFT_LOOKUP_DEPS_VERSION_V2,
};
use sift_f2_part::rdep::RdepDir;
pub(crate) unsafe fn validate_hdr_impl(
    sec: *const c_void,
    len: u64,
    ngranules: u32,
    expected_spec: u64,
    check_pool_monotonic: bool,
) -> Result<(SiftLookupDepsHdr, u64, u64, u32, bool), *const c_char> {
    unsafe {
        let Some(h) = crate::preagg::read_sec_pod::<SiftLookupDepsHdr>(sec, len) else {
            return Err(c"the lookup dependencies header is truncated".as_ptr());
        };
        let known_flags =
            SIFT_LDEP_HDR_BYPASS_ONLY | SIFT_LDEP_HDR_HAS_REFS | SIFT_LDEP_HDR_HAS_RDEP | SIFT_LDEP_HDR_REFS_POOLED;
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
            if (h.flags & (SIFT_LDEP_HDR_HAS_REFS | SIFT_LDEP_HDR_HAS_RDEP | SIFT_LDEP_HDR_REFS_POOLED)) != 0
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
/// Null when the reverse dependency directory is sound.
pub(super) unsafe fn rdep_damage(data: *const u8, len: u64, header_only: bool) -> *const c_char {
    let bytes = unsafe { sift_pg_base::guard::opt_slice(data, len as usize) };
    let dir = if header_only { RdepDir::open(bytes) } else { RdepDir::open_checked(bytes) };
    dir.err().map_or(ptr::null(), |damage| damage.0.as_ptr())
}
unsafe fn validate_rdep_tail(
    sec: *const c_void,
    len: u64,
    h: &SiftLookupDepsHdr,
    dir_end: u64,
    header_only: bool,
) -> *const c_char {
    unsafe {
        if (h.flags & SIFT_LDEP_HDR_HAS_RDEP) == 0 {
            return ptr::null();
        }
        let rdep_off = align8(dir_end + h.data_bytes);
        if rdep_off > len {
            return c"the reverse dependency directory lies outside the section".as_ptr();
        }
        rdep_damage(sec.byte_add(rdep_off as usize).cast(), len - rdep_off, header_only)
    }
}
pub unsafe fn sift_deps_sec_validate_header(
    sec: *const c_void,
    len: u64,
    ngranules: u32,
    expected_spec: u64,
) -> *const c_char {
    unsafe {
        #[cfg(feature = "testing")]
        {
            sift_preagg_refresh_stats.deps_sec_validations += 1;
        }
        let (h, dir_end, _, _, bypass_only) = match validate_hdr_impl(sec, len, ngranules, expected_spec, false) {
            Ok(v) => v,
            Err(e) => return e,
        };
        if bypass_only {
            return ptr::null();
        }
        validate_rdep_tail(sec, len, &h, dir_end, true)
    }
}
unsafe fn validated_dependencies(
    sec: *const c_void,
    len: u64,
    ngranules: u32,
) -> Result<SiftLookupDepsHdr, *const c_char> {
    unsafe {
        f2c_phase_visit(F2C_PV_LDEP_V2_VALIDATE);
        #[cfg(feature = "testing")]
        {
            sift_preagg_refresh_stats.deps_sec_validations += 1;
        }
        let (h, dir_end, payload_end, pool_nstrings, bypass_only) = validate_hdr_impl(sec, len, ngranules, 0, true)?;
        if bypass_only {
            return Ok(h);
        }
        let rerr = validate_rdep_tail(sec, len, &h, dir_end, false);
        if !rerr.is_null() {
            return Err(rerr);
        }
        let sec_slice = sift_pg_base::guard::opt_slice(sec.cast::<u8>(), len as usize);
        let slot_sz = core::mem::size_of::<SiftLookupDepsSlot>();
        let slots_off = (h.directory_off as usize).min(sec_slice.len());
        let slots_end = slots_off.saturating_add((ngranules as usize).saturating_mul(slot_sz)).min(sec_slice.len());
        for chunk in sec_slice[slots_off..slots_end].chunks_exact(slot_sz) {
            let s = chunk.as_ptr().cast::<SiftLookupDepsSlot>().read_unaligned();
            if let Some(err) = deps_slot_validate(sec_slice, &s, h.version, h.flags, dir_end, payload_end) {
                return Err(err.as_ptr());
            }
            if (h.flags & SIFT_LDEP_HDR_REFS_POOLED) != 0 && s.refs_len > 0 {
                f2c_phase_visit(F2C_PV_LDEP_V2_POOLED_VAL);
                let perr = sift_deps_pooled_refs_validate(
                    sec.byte_add(s.refs_off as usize).cast::<c_char>(),
                    s.refs_len,
                    pool_nstrings,
                );
                if !perr.is_null() {
                    return Err(perr);
                }
            }
        }
        Ok(h)
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_deps_sec_validate(sec: *const c_void, len: u64, ngranules: u32) -> *const c_char {
    unsafe { sift_deps_sec_validate_spec(sec, len, ngranules, 0) }
}
pub unsafe extern "C" fn sift_deps_sec_validate_spec(
    sec: *const c_void,
    len: u64,
    ngranules: u32,
    expected_spec: u64,
) -> *const c_char {
    match unsafe { validated_dependencies(sec, len, ngranules) } {
        Err(err) => err,
        Ok(h) if expected_spec != 0 && h.spec != expected_spec => {
            c"the lookup dependencies spec does not match the derived list".as_ptr()
        }
        Ok(_) => ptr::null(),
    }
}
pub unsafe fn sift_lookup_deps_has_slot_refs(p: &SiftDerivedListPart, g: u32) -> bool {
    unsafe {
        if !p.deps_v2_slots.is_null() {
            return (*p.deps_v2_slots.add(g as usize)).refs_len != 0;
        }
        !p.refs.is_null() && (*p.refs.add(g as usize)).len != 0
    }
}
