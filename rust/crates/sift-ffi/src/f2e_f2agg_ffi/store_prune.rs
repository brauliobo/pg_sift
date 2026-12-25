//! C-ABI FFI cutover for `src/col/f2/store/prune.c` (`col/f2/store/scan.h`):
//! - `sift_store_time_may_hold`
//! - `sift_store_gen_skipped`

use core::ffi::c_int;
use core::slice;

/// C-ABI mirror of `SiftStoreTimeWindow` (`src/col/f2/store/scan.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftStoreTimeWindow {
    pub r#use: bool,
    pub lo: i64,
    pub hi: i64,
}

/// Returns whether a partition or part with time bounds `[tmin, tmax]` may hold rows
/// matching `w` (`sift_store_time_may_hold`).
///
/// # Safety
/// `w` must be a valid `CSiftStoreTimeWindow` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_store_time_may_hold(
    w: *const CSiftStoreTimeWindow,
    bounds_valid: bool,
    tmin: i64,
    tmax: i64,
    dirty: bool,
) -> bool {
    if w.is_null() {
        return true;
    }
    // SAFETY: `w` is non-null and valid.
    let wr = unsafe { &*w };
    if !wr.r#use || dirty || !bounds_valid {
        return true;
    }
    tmin <= tmax && wr.lo <= tmax && wr.hi >= tmin
}

/// Binary searches ascending generation list `gens[0..n]` for `gen` (`sift_store_gen_skipped`).
///
/// # Safety
/// When `n > 0`, `gens` must point to `n` sorted `u64` entries.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_store_gen_skipped(gens: *const u64, n: c_int, part_gen: u64) -> bool {
    if gens.is_null() || n <= 0 {
        return false;
    }
    // SAFETY: caller guarantees `gens` holds `n` valid sorted `u64` entries.
    let sl = unsafe { slice::from_raw_parts(gens, n as usize) };
    sl.binary_search(&part_gen).is_ok()
}
