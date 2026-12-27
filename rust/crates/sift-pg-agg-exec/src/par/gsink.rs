use crate::par::group::CSiftRadixOut;
use crate::par::group::SIFT_PAR_GROUP_MAX_KEYS;
use crate::par::group_key::{CSiftParGroupSpec, pgk_parse, pgk_put_to};
use core::ffi::{c_int, c_void};
use core::sync::atomic::{AtomicBool, Ordering};
const SIFT_AGG_GSINK_STR: u64 = 32;
pub unsafe fn sift_agg_gsink_record_bytes(gs: *const CSiftParGroupSpec) -> u64 {
    let s = unsafe { &*gs };
    8 * ((s.nk as u64) + (s.nsum as u64) + 1) + u64::from(s.strs.count_ones()) * SIFT_AGG_GSINK_STR
}
pub unsafe fn sift_rs_gsink_emit(
    gs: *const CSiftParGroupSpec,
    radix_out: *mut c_void,
    full_flag: *const AtomicBool,
    row: *const c_void,
) {
    unsafe {
        if !pgk_put_to(gs, radix_out, 0, true, row.cast()) {
            (*full_flag).store(true, Ordering::Relaxed);
        }
    }
}
pub unsafe fn sift_rs_gsink_records(radix_outs: *const *const c_void, nthreads: c_int) -> u64 {
    let mut n = 0u64;
    for t in 0..(nthreads as usize) {
        n += unsafe { (*(*radix_outs.add(t)).cast::<CSiftRadixOut>()).st[0].nrec };
    }
    n
}
pub unsafe fn sift_rs_gsink_parse_next(
    gs: *const CSiftParGroupSpec,
    b: *const u8,
    len: u32,
    off: *mut u32,
    row_out: *mut c_void,
) -> bool {
    unsafe {
        let cur = *off;
        if cur >= len {
            return false;
        }
        let mut h32 = [0u32; SIFT_PAR_GROUP_MAX_KEYS];
        let step = pgk_parse(
            gs,
            true,
            b.add(cur as usize),
            row_out.cast(),
            h32.as_mut_ptr(),
        );
        *off = cur + step;
        true
    }
}
