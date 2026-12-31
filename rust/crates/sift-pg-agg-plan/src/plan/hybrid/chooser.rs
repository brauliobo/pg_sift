use core::ffi::{CStr, c_int};
pub use sift_cost::hybrid_chooser_abi_types::{SiftHybridCosts, SiftHybridEst};
use sift_cost::hybrid_cost::{HybridCosts, HybridDir, HybridEst, hybrid_beats, hybrid_choose, hybrid_pick};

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

pub fn sift_hybrid_beats(cost: f64, costs: &SiftHybridCosts) -> bool {
    hybrid_beats(
        cost,
        &HybridCosts { col_to_bm25: costs.col_to_bm25, bm25_to_col: costs.bm25_to_col, standard: costs.standard },
    )
}

pub fn sift_hybrid_choose(est: &SiftHybridEst, costs: Option<&mut SiftHybridCosts>) -> c_int {
    let d = hybrid_choose(&HybridEst::from(*est));
    if let Some(out) = costs {
        *out = SiftHybridCosts {
            col_to_bm25: d.costs.col_to_bm25,
            bm25_to_col: d.costs.bm25_to_col,
            standard: d.costs.standard,
        };
    }
    dir_to_c(d.dir)
}

pub fn sift_hybrid_pick(est: &SiftHybridEst) -> c_int {
    dir_to_c(hybrid_pick(&HybridEst::from(*est)))
}

pub const fn sift_hybrid_dir_name(dir: c_int) -> Option<&'static CStr> {
    match dir {
        1 => Some(c"Columnar filter first"),
        2 => Some(c"BM25 search first"),
        4 => Some(c"Union of matches"),
        _ => None,
    }
}
