use core::ffi::{c_char, c_int};
use core::ptr;
use sift_cost::hybrid_cost::{
    HybridCosts, HybridDir, HybridEst, hybrid_beats, hybrid_choose, hybrid_pick,
};
pub use sift_cost::hybrid_chooser_abi_types::{SiftHybridCosts, SiftHybridEst};
#[inline]
const fn dir_to_c(dir: HybridDir) -> c_int {
    match dir {
        HybridDir::None => 0,
        HybridDir::ColToBm25 => 1,
        HybridDir::Bm25ToCol => 2,
        HybridDir::Adaptive => 3,
        HybridDir::Or => 4,
    }
}
pub unsafe fn sift_hybrid_beats(cost: f64, costs: *const SiftHybridCosts) -> bool {
    let Some(c) = (unsafe { costs.as_ref() }) else {
        return false;
    };
    hybrid_beats(
        cost,
        &HybridCosts {
            col_to_bm25: c.col_to_bm25,
            bm25_to_col: c.bm25_to_col,
            standard: c.standard,
        },
    )
}
pub unsafe fn sift_hybrid_choose(est: *const SiftHybridEst, costs: *mut SiftHybridCosts) -> c_int {
    unsafe {
        let Some(e) = est.as_ref() else {
            return 0;
        };
        let d = hybrid_choose(&HybridEst::from(*e));
        if let Some(out) = costs.as_mut() {
            *out = SiftHybridCosts {
                col_to_bm25: d.costs.col_to_bm25,
                bm25_to_col: d.costs.bm25_to_col,
                standard: d.costs.standard,
            };
        }
        dir_to_c(d.dir)
    }
}
pub unsafe fn sift_hybrid_pick(est: *const SiftHybridEst) -> c_int {
    let Some(e) = (unsafe { est.as_ref() }) else {
        return 0;
    };
    dir_to_c(hybrid_pick(&HybridEst::from(*e)))
}
pub fn sift_hybrid_dir_name(dir: c_int) -> *const c_char {
    match dir {
        1 => c"Columnar filter first".as_ptr(),
        2 => c"BM25 search first".as_ptr(),
        4 => c"Union of matches".as_ptr(),
        _ => ptr::null(),
    }
}
