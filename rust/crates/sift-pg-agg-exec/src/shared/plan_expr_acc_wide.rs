//! C-ABI data shared by aggregate execution and `sift-ffi` (plan expr acc wide).

use sift_vec::acc_wide::AccWide;
use sift_vec::fsum::RawAcc32;

/// C-ABI mirror of `AggAcc` (`src/agg/acc_type.h`, 32 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct SiftAggAcc {
    pub n: i64,
    pub v0: u64,
    pub v1: i64,
    pub aux: i64,
}

impl SiftAggAcc {
    #[inline]
    pub const fn to_wide(self) -> AccWide {
        sift_vec::acc_wide::AccWide::from_raw32(RawAcc32 {
            n: self.n,
            v0: self.v0,
            v1: self.v1,
            aux: self.aux,
        })
    }

    #[inline]
    pub const fn from_wide(w: AccWide) -> Self {
        let r = w.to_raw32();
        Self {
            n: r.n,
            v0: r.v0,
            v1: r.v1,
            aux: r.aux,
        }
    }
}
