//! Live C-ABI exports for `src/agg/par/gsink.h`, replacing `src/agg/par/gsink.c` (101 LOC).

use crate::agg1_exec_ffi::par_group::SIFT_PAR_GROUP_MAX_KEYS;
use core::ffi::{c_int, c_void};
use core::sync::atomic::{AtomicBool, Ordering};

use crate::flip5_agg_exec::par_group_key::{CSiftParGroupSpec, pgk_parse, pgk_put_to};

use super::par_group::CSiftRadixOut;

const SIFT_AGG_GSINK_STR: u64 = 32;

/// Returns estimated bytes per gsink record (`sift_agg_gsink_record_bytes`).
///
/// # Safety
/// `gs` must be a valid `CSiftParGroupSpec *`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_gsink_record_bytes(gs: *const CSiftParGroupSpec) -> u64 {
    // SAFETY: `gs` is valid.
    let s = unsafe { &*gs };
    8 * ((s.nk as u64) + (s.nsum as u64) + 1) + u64::from(s.strs.count_ones()) * SIFT_AGG_GSINK_STR
}

/// Emits one partial group row into worker `worker`'s radix stream (`sift_agg_gsink_emit`).
///
/// # Safety
/// `gs`, `radix_out`, `full_flag`, and `row` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_gsink_emit(
    gs: *const CSiftParGroupSpec,
    radix_out: *mut c_void,
    full_flag: *const AtomicBool,
    row: *const c_void,
) {
    // SAFETY: `pgk_put_to` is pure Rust in `flip5_agg_exec::par_group_key`.
    if !unsafe { pgk_put_to(gs, radix_out.cast(), 0, true, row.cast()) } {
        // SAFETY: `full_flag` is valid.
        unsafe { (*full_flag).store(true, Ordering::Relaxed) };
    }
}

/// Sums record counts across worker radix streams (`sift_agg_gsink_records`).
///
/// # Safety
/// `radix_outs` must cover `nthreads` valid `SiftRadixOut *` pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_gsink_records(
    radix_outs: *const *const c_void,
    nthreads: c_int,
) -> u64 {
    let mut n = 0u64;
    for t in 0..(nthreads as usize) {
        // SAFETY: `radix_outs[t]` is a valid `CSiftRadixOut *`.
        n += unsafe { (*(*radix_outs.add(t)).cast::<CSiftRadixOut>()).st[0].nrec };
    }
    n
}

/// Parses one record from a gsink chunk at `b + *off` (`sift_rs_gsink_parse_next`).
///
/// # Safety
/// `gs`, `b`, `off`, and `row_out` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_gsink_parse_next(
    gs: *const CSiftParGroupSpec,
    b: *const u8,
    len: u32,
    off: *mut u32,
    row_out: *mut c_void,
) -> bool {
    // SAFETY: reads `*off`.
    let cur = unsafe { *off };
    if cur >= len {
        return false;
    }
    let mut h32 = [0u32; SIFT_PAR_GROUP_MAX_KEYS];
    // SAFETY: `pgk_parse` is pure Rust in `flip5_agg_exec::par_group_key`.
    let step = unsafe {
        pgk_parse(
            gs,
            true,
            b.add(cur as usize),
            row_out.cast(),
            h32.as_mut_ptr(),
        )
    };
    // SAFETY: updates `*off`.
    unsafe { *off = cur + step };
    true
}
