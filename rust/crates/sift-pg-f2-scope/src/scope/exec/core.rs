pub use crate::f2::scope::common::SiftScopeDimSetC;
use crate::guard::opt_slice;
use sift_f2_agg::two_scope::{DimFilterMatch, DimSetSpec, dim_set_match};
pub unsafe fn sift_f2_scope_dim_set_match(
    set: *const SiftScopeDimSetC,
    neg: bool,
    kind: u32,
    v: i64,
    inexact: *mut bool,
) -> bool {
    unsafe {
        if set.is_null() {
            return false;
        }
        let s = &*set;
        let vals = opt_slice(s.vals, s.n as usize);
        let spec = DimSetSpec { vals, has_null: s.has_null, missing: s.missing, empty: s.empty };
        match dim_set_match(&spec, neg, kind == 1, v) {
            DimFilterMatch::Match => true,
            DimFilterMatch::NoMatch => false,
            DimFilterMatch::Inexact => {
                sift_pg_base::guard::write_opt(inexact, true);
                false
            }
        }
    }
}
