use super::*;

pub use sift_pg_f2_storage::host::CSiftF2PullGroup;

pub use sift_pg_f2_storage::host::CSiftF2ElemStream;

pub use sift_pg_f2_storage::host::CSiftF2PullCol;

pub use sift_pg_f2_storage::host::CSiftF2PullMask;

pub use sift_pg_f2_storage::host::CSiftF2ExtBatch;

pub use sift_pg_agg_plan::plan::abi::unnest::{
    CPgInterval as CInterval, CSiftTwoDeadLookup, CSiftTwoDeadLookupPlan, CSiftTwoExtPlan,
    CSiftTwoKeyPlan,
};

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CUnnestCoverage {
    pub cx: *mut HostMemCtx,
    pub date_leaf: c_int,
    pub any_covered: bool,
    pub any_uncovered: bool,
    pub _pad0: [u8; 2],
    pub all_arms_mask: u32,
    pub partial_arms: bool,
    pub _pad1: [u8; 3],
    pub entries: *mut CSiftTwoGranCov,
    pub nentries: c_int,
    pub cap: c_int,
    pub ht: *mut u32,
    pub hmask: u32,
    pub _pad2: u32,
}

pub use self::CUnnestCoverage as CSiftTwoCoverage;
