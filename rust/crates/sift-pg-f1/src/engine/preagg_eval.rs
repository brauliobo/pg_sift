use core::ffi::c_int;
use sift_f1_col::engine::preagg_eval::IntRangeBound;
pub(crate) fn sift_rs_eng_range_narrow_int(strat: c_int, x: i64, lo_io: &mut i64, hi_io: &mut i64) {
    let mut b = IntRangeBound { lo: *lo_io, hi: *hi_io };
    b.apply(strat, x);
    *lo_io = b.lo;
    *hi_io = b.hi;
}
