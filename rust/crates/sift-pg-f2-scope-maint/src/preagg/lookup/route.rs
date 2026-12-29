use crate::host::{
    sift_f2_step_budget, sift_maint_step_active, sift_maint_step_spent, sift_rdep_validate,
    sift_rdep_validate_header,
};
use core::ffi::{c_char, c_void};
use core::mem::size_of;
use core::ptr;
const SIFT_LOOKUP_ROUTE_MAGIC: u32 = 0x5452_4B4C; // "LKRT"
const SIFT_LOOKUP_ROUTE_VERSION: u16 = 1;
pub use sift_pg_f2_storage::host::SiftPlanBudget;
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
use crate::host::maxalign64 as align8;
pub unsafe fn sift_plan_budget_charge(budget: *mut SiftPlanBudget, bytes: u64) -> bool {
    let Some(b) = (unsafe { budget.as_mut() }) else {
        return false;
    };
    b.spent = b.spent.wrapping_add(bytes);
    let step_hit = sift_maint_step_active() && sift_maint_step_spent(sift_f2_step_budget());
    if (b.cap > 0 && b.spent >= b.cap) || step_hit {
        b.exhausted = true;
    }
    b.exhausted
}
pub unsafe fn sift_lookup_route_validate_header(sec: *const c_void, len: u64) -> *const c_char {
    unsafe {
        let Some(h) = crate::preagg::read_sec_pod::<SiftLookupRouteHdr>(sec, len) else {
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
            return {
                sift_rdep_validate_header(
                    (sec.byte_add(h.rdep_off as usize)).cast(),
                    u64::from(h.rdep_len),
                )
            };
        }
        if h.rdep_off != 0 || gens_end > len {
            return c"the lookup routing directory offsets are invalid".as_ptr();
        }
        ptr::null()
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_lookup_route_validate(sec: *const c_void, len: u64) -> *const c_char {
    unsafe {
        let err = sift_lookup_route_validate_header(sec, len);
        if !err.is_null() {
            return err;
        }
        let h: SiftLookupRouteHdr = crate::preagg::read_pod(sec.cast::<u8>());
        let base = sec.byte_add(h.payloads_off as usize).cast::<u64>();
        let mut prev = 0u64;
        for i in 0..(h.npayloads as usize) {
            let cur = ptr::read_unaligned(base.add(i));
            if i > 0 && cur <= prev {
                return c"the lookup routing payload table is not strictly sorted".as_ptr();
            }
            prev = cur;
        }
        if h.rdep_len > 0 {
            return sift_rdep_validate(
                (sec.byte_add(h.rdep_off as usize)).cast(),
                u64::from(h.rdep_len),
            );
        }
        ptr::null()
    }
}
