use crate::abi::vec::CSiftGranuleDict;
pub use crate::consts::{SIFT_AGG_ELSE_BYTES, SIFT_AGG_MAX_CASE};
pub use crate::group::abi::{CAggDistState, CAggSet};
pub use crate::shared::exec::CSiftAggBudget;
pub use crate::vexpr::expr_str::CSiftAggDerive;
use core::ffi::c_char;
use core::ffi::c_void;
use sift_abi::HostMemCtx;
use sift_abi::PgNode;
use sift_abi::agg::MAX_ELEMENT_COLUMNS;
pub use sift_pg_base::abi::agg_types::{
    CSiftAggBin, CSiftAggCall, CSiftAggCol, CSiftAggFunc, CSiftAggPart, CSiftAggSpec,
};
pub use sift_pg_base::abi::consts::{SIFT_AGG_MAX_COLS, SIFT_PAR_MAX_THREADS};
use sift_pg_sys::pg as sys;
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
sift_pg_base::from_zeros!(CSiftAggVexpr);
pub use crate::win::stream_abi::CSiftWinFuncSpec;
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

#[repr(C)]
#[derive(Debug)]
pub struct CSiftAggRecFn {
    pub flinfo: sys::FmgrInfo,
    pub rsinfo: sys::ReturnSetInfo,
    pub econtext: *mut sys::ExprContext,
    pub desc: sys::TupleDesc,
    pub slot: *mut sys::TupleTableSlot,
    pub ncols: i32,
    pub ord_slot: i32,
    pub kind_slot: i32,
    pub ord: u64,
    pub r#type: [u32; MAX_ELEMENT_COLUMNS],
    pub typlen: [i16; MAX_ELEMENT_COLUMNS],
    pub typbyval: [bool; MAX_ELEMENT_COLUMNS],
    pub present: [bool; MAX_ELEMENT_COLUMNS],
    pub r#fn: u32,
    pub vread: u32,
    pub empty_path: usize,
    pub vtype: u32,
    pub vfn: sys::FmgrInfo,
    pub vin: [sys::FmgrInfo; MAX_ELEMENT_COLUMNS],
    pub vio: [u32; MAX_ELEMENT_COLUMNS],
    pub member: [*mut sys::text; MAX_ELEMENT_COLUMNS],
    pub mkey: [*const c_char; MAX_ELEMENT_COLUMNS],
    pub mkeylen: [i32; MAX_ELEMENT_COLUMNS],
    pub has_late: bool,
    pub need_val: bool,
    pub jb: *mut sys::Jsonb,
    pub jit: *mut PgNode,
    pub jrem: u32,
    pub elem_jbv: *mut sys::JsonbValue,
    pub val: *mut u64,
    pub val_null: *mut bool,
    pub key: *mut u64,
}
