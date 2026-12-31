//! Types the table code shares with the f2 layer of `sift-ffi`.

#[cfg(feature = "host-pg")]
use sift_abi::HostMemCtx;

#[cfg(feature = "host-pg")]
/// C-ABI mirror of `SiftF2Bound` (`src/core/scan_types.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftF2F2Bound {
    pub active: bool,
    pub desc: bool,
    pub nulls_first: bool,
    pub ties: bool,
    pub worst_null: bool,
    pub value: i64,
}

#[cfg(feature = "host-pg")]
impl crate::types::CSiftF2F2Bound {
    #[inline]
    pub const fn to_frontier(self) -> sift_f2_agg::scan::FrontierBound {
        sift_f2_agg::scan::FrontierBound {
            active: self.active,
            desc: self.desc,
            nulls_first: self.nulls_first,
            ties: self.ties,
            worst_null: self.worst_null,
            value: self.value,
        }
    }
}

#[cfg(feature = "host-pg")]
pub use sift_pg_base::abi::shared_types::CColView;

#[cfg(feature = "host-pg")]
pub use sift_pg_col::host::types::CSiftLikeNeedle;

#[cfg(feature = "host-pg")]
/// C-ABI mirror of `SiftPredSet` (`src/col/f2/pred/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPredSet {
    pub cx: *mut HostMemCtx,
    pub remaining: *mut usize,
    pub sorted: bool,
    pub built: bool,
    pub has_nan: bool,
    pub needle_built: bool,
    pub mask: u32,
    pub ivals: *mut i64,
    pub nivals: u32,
    pub slots: *mut u32,
    pub iin: *mut crate::types::SiftIinSet,
    pub needle: crate::types::CSiftLikeNeedle,
}
#[cfg(feature = "host-pg")]
sift_pg_base::from_zeros!(CSiftPredSet);

#[cfg(feature = "host-pg")]
/// Opaque C struct `SiftIinSet` (`src/col/f2/pred/ffi.h`).
#[repr(C)]
#[derive(Debug)]
pub struct SiftIinSet {
    pub has_high: bool,
    pub n: u32,
    pub ptr: *mut *const u8,
    pub len: *mut u32,
    pub min_len: u32,
    pub max_len: u32,
    pub len_mask: u64,
    pub has_long: bool,
    pub nslots: u32,
    pub slots: *mut u32,
}

pub const SIFT_PARTENTRY_TAIL_BACKED: u32 = 0x100;

#[cfg(feature = "host-pg")]
pub use sift_pg_col::host::types::CSiftPart as CPart;

#[cfg(feature = "host-pg")]
pub use sift_pg_col::host::types::SIFT_PREAGG_MAX_RLEAVES;

#[cfg(feature = "host-pg")]
pub use sift_pg_col::host::types::SiftPreaggDecl;
