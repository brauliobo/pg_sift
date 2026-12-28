use crate::abi::vec::CSiftGranuleDict;
use crate::consts::SIFT_AGG_MAX_KEYS;
pub use crate::consts::{SIFT_AGG_ELSE_BYTES, SIFT_AGG_MAX_CASE};
use crate::group::cmp::CSiftArena;
pub use crate::shared::exec::CSiftAggBudget;
use core::ffi::c_void;
use sift_abi::HostMemCtx;
pub use sift_pg_base::abi::consts::{SIFT_AGG_MAX_COLS, SIFT_PAR_MAX_THREADS};
pub type CSiftAggCall = crate::abi::spec::CSiftAggCall<ScopeKey>;
pub type CSiftAggSpec = crate::abi::spec::CSiftAggSpec<*const ScopeKey, ScopeKey>;
pub use ScopeKey as CSiftAggCol;
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct ScopeKey {
    pub attno: i32,
    pub typid: u32,
    pub scale: i32,
    pub jleaf: i32,
    pub jmember: i32,
    pub jtype: bool,
    pub jsonb_cast: bool,
    pub jint: bool,
    pub _pad0: u8,
    pub src: u32,
    pub dim: i32,
    pub slot: i32,
    pub derive: i32,
    pub collid: u32,
}
sift_pg_base::from_zeros!(ScopeKey);
/// C-ABI mirror of `SiftAggFunc` (`src/agg/engine.h`, size 132).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggFunc {
    pub nargs: i32,
    pub key: [i32; SIFT_AGG_MAX_KEYS],
}
pub use crate::abi::spec::CSiftAggBin;
pub use crate::group::abi::{CAggDistState, CAggSet};
pub use crate::vexpr::expr_str::CSiftAggDerive;
/// C-ABI mirror of `SiftTextArena` (`src/agg/gen/gen.h`, size 24).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftTextArena {
    pub cx: *mut HostMemCtx,
    pub chunks: *mut HostMemCtx,
    pub cap: u64,
}
pub use crate::group::abi::CSiftAggGroup;
pub use crate::shared::plan::abi_unnest::CSiftAggInCol;
pub use crate::shared::plan::expr_lower::CSiftAggInput;
/// C-ABI mirror of `SiftAggVexpr` (`src/agg/vexpr.h`, size 41616).
#[repr(C)]
#[derive(Debug)]
pub struct CSiftAggVexpr {
    pub _pad0: [u8; 40976],
    pub zone: *mut c_void,
    pub _pad1: [u8; 632],
}
pub use crate::win::stream_abi::CSiftWinFuncSpec;
/// C-ABI mirror of `SiftParThreadArenas` (`src/core/scan_types.h`, size 128, align 128).
#[repr(C, align(128))]
#[derive(Copy, Clone, Debug)]
pub struct CSiftParThreadArenas {
    pub scratch: CSiftArena,
    pub state: CSiftArena,
    pub work: CSiftArena,
}
/// C-ABI mirror of `SiftParArenas` (`src/core/scan_types.h`, size 32896, align 128).
#[repr(C, align(128))]
#[derive(Debug)]
pub struct CSiftParArenas {
    pub n: u32,
    pub w: [CSiftParThreadArenas; SIFT_PAR_MAX_THREADS],
}
impl CSiftParArenas {
    pub(crate) const LEADER: usize = 0;
}
pub use sift_pg_base::abi::sift_types::CAggAcc;
/// C-ABI mirror of `SiftKeyDict` (`src/agg/gen/gen.h`, size 48).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftKeyDict {
    pub d: CSiftGranuleDict,
    pub gen_id: u64,
}
/// C-ABI mirror of `SiftHugeBytes` (`src/agg/planning.h`, size 32).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftHugeBytes {
    pub cx: *mut HostMemCtx,
    pub buf: *mut u8,
    pub len: usize,
    pub cap: usize,
}
/// C-ABI mirror of `SiftDistinctStats` (`src/agg/accumulator.h`, size 40).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftDistinctStats {
    pub in_mem_entries: u64,
    pub spilled_records: u64,
    pub spilled_bytes: u64,
    pub passes: u32,
    pub _pad: u32,
    pub peak_bytes: u64,
}
