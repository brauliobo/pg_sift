//! Live C-ABI FFI exports replacing pure routing validation and budget helpers in
//! `src/col/f2/lookup/route.c`.

use crate::maint_pg_ffi::pace_crash::sift_f2_step_budget;
use crate::maint_pg_ffi::runtime::sift_maint_step_active;
use crate::maint_pg_ffi::runtime::sift_maint_step_spent;
use core::ffi::{c_char, c_void};
use core::mem::size_of;
use core::ptr;
use core::slice;

use crate::f2_part_l0_ffi::rdep_read::{sift_rdep_validate, sift_rdep_validate_header};

const SIFT_LOOKUP_ROUTE_MAGIC: u32 = 0x5452_4B4C; // "LKRT"
const SIFT_LOOKUP_ROUTE_VERSION: u16 = 1;

/// C-ABI mirror of `SiftPlanBudget` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftPlanBudget {
    pub cap: u64,
    pub spent: u64,
    pub exhausted: bool,
}

const _: () = assert!(size_of::<SiftPlanBudget>() == 24);

/// C-ABI mirror of `SiftLookupRouteHdr` (104 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftLookupRouteHdr {
    pub magic: u32,
    pub version: u16,
    pub flags: u16,
    pub npayloads: u32,
    pub payloads_off: u32,
    pub rdep_off: u32,
    pub rdep_len: u32,
    pub spec64: u64,
    pub entity_relid: u32,
    pub entity_jrnl_oid: u32,
    pub lookup_relid: u32,
    pub lookup_jrnl_oid: u32,
    pub locs: [u32; 12],
    pub view_hash: u32,
    pub pad: u32,
}

const _: () = assert!(size_of::<SiftLookupRouteHdr>() == 104);

#[inline]
const fn align8(n: u64) -> u64 {
    (n + 7) & !7
}

/// Charges `bytes` against a refresh planning budget and checks step budget exhaustion.
///
/// # Safety
/// `budget` may be null or a valid writable `SiftPlanBudget`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_plan_budget_charge(budget: *mut SiftPlanBudget, bytes: u64) -> bool {
    // SAFETY: `budget` is null or valid writable pointer.
    let Some(b) = (unsafe { budget.as_mut() }) else {
        return false;
    };
    b.spent = b.spent.wrapping_add(bytes);
    // SAFETY: pure C getters reading backend step budget.
    let step_hit =
        unsafe { sift_maint_step_active() && sift_maint_step_spent(sift_f2_step_budget()) };
    if (b.cap > 0 && b.spent >= b.cap) || step_hit {
        b.exhausted = true;
    }
    b.exhausted
}

/// Validates the header (and optional RDEP header) of a `SEC_LOOKUP_ROUTE` section.
///
/// # Safety
/// `sec` must hold `len` readable bytes when non-null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_lookup_route_validate_header(
    sec: *const c_void,
    len: u64,
) -> *const c_char {
    // SAFETY: `sec` holds `len` readable bytes when non-null.
    let Some(h) = (unsafe { super::read_sec_pod::<SiftLookupRouteHdr>(sec, len) }) else {
        return c"the lookup routing directory header is truncated".as_ptr();
    };
    if h.magic != SIFT_LOOKUP_ROUTE_MAGIC
        || h.version != SIFT_LOOKUP_ROUTE_VERSION
        || h.flags != 0
        || h.payloads_off != size_of::<SiftLookupRouteHdr>() as u32
    {
        return c"the lookup routing directory header has invalid fields".as_ptr();
    }
    if u64::from(h.npayloads) > (len - u64::from(h.payloads_off)) / 8 {
        return c"the lookup routing payload table exceeds the section".as_ptr();
    }
    let gens_end = u64::from(h.payloads_off) + u64::from(h.npayloads) * 8;
    if h.rdep_len > 0 {
        if u64::from(h.rdep_off) < align8(gens_end)
            || u64::from(h.rdep_off) > len
            || u64::from(h.rdep_len) > len - u64::from(h.rdep_off)
        {
            return c"the lookup routing reverse postings lie outside the section".as_ptr();
        }
        // SAFETY: `rdep_off + rdep_len <= len` within `sec`.
        return unsafe {
            sift_rdep_validate_header(
                sec.cast::<u8>().add(h.rdep_off as usize).cast::<c_void>(),
                u64::from(h.rdep_len),
            )
        };
    }
    if h.rdep_off != 0 || gens_end > len {
        return c"the lookup routing directory offsets are invalid".as_ptr();
    }
    ptr::null()
}

/// Fully validates a `SEC_LOOKUP_ROUTE` section including sorted payload table and RDEP.
///
/// # Safety
/// `sec` must hold `len` readable bytes when non-null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_lookup_route_validate(sec: *const c_void, len: u64) -> *const c_char {
    // SAFETY: delegates to `sift_lookup_route_validate_header`.
    let err = unsafe { sift_lookup_route_validate_header(sec, len) };
    if !err.is_null() {
        return err;
    }
    // SAFETY: header length validated above.
    let h: SiftLookupRouteHdr = unsafe { super::read_pod(sec.cast::<u8>()) };
    // SAFETY: `h.payloads_off + h.npayloads * 8 <= len` validated above.
    let gens = unsafe {
        slice::from_raw_parts(
            sec.cast::<u8>().add(h.payloads_off as usize).cast::<u64>(),
            h.npayloads as usize,
        )
    };
    for i in 1..gens.len() {
        if gens[i] <= gens[i - 1] {
            return c"the lookup routing payload table is not strictly sorted".as_ptr();
        }
    }
    if h.rdep_len > 0 {
        // SAFETY: `h.rdep_off + h.rdep_len <= len` validated above.
        return unsafe {
            sift_rdep_validate(
                sec.cast::<u8>().add(h.rdep_off as usize).cast::<c_void>(),
                u64::from(h.rdep_len),
            )
        };
    }
    ptr::null()
}
