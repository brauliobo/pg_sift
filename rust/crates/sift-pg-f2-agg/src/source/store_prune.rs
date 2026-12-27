use core::ffi::c_int;
use core::slice;
pub use sift_pg_f2_storage::host::CSiftStoreTimeWindow;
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
    let wr = unsafe { &*w };
    if !wr.r#use || dirty || !bounds_valid {
        return true;
    }
    tmin <= tmax && wr.lo <= tmax && wr.hi >= tmin
}
pub unsafe extern "C" fn sift_store_gen_skipped(gens: *const u64, n: c_int, part_gen: u64) -> bool {
    if gens.is_null() || n <= 0 {
        return false;
    }
    let sl = unsafe { slice::from_raw_parts(gens, n as usize) };
    sl.binary_search(&part_gen).is_ok()
}
