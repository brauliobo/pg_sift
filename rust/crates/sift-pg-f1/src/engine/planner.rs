use core::ffi::{c_int, c_void};
pub use sift_pg_agg_exec::abi::spec::{CSiftAggScanArm as ScanArm, CSiftHybridScan as HybridScan};
pub use sift_pg_agg_exec::consts::SIFT_AGG_XFLAG_VATT;
use sift_pg_agg_exec::expr_str::CSiftAggCol;
pub const ELEM_UNNEST: u32 = 0;
pub const ELEM_PATH: u32 = 2;
pub const ELEM_INT_ARRAY: u32 = 5;
pub const ELEM_MEMBERS: u32 = 6;
pub const ELEM_EACH: u32 = 7;
pub const ELEM_EACH_TEXT: u32 = 8;
pub const UNNEST_JOIN: u32 = 0;
pub const UNNEST_EXISTS: u32 = 1;
pub const UNNEST_GROUPS: u32 = 2;
pub const NO_GATHER: u32 = u32::MAX;
pub const INNER_VARNO: u32 = u32::MAX;
pub const DEFAULT_COLLATION: u32 = 100;
#[repr(C)]
#[derive(Debug)]
pub struct PathBound {
    pub stream: c_int,
    pub slot: c_int,
    pub value: f64,
}
#[repr(C)]
#[derive(Debug)]
pub struct UnnestColumn {
    pub r#type: u32,
    pub month: bool,
    pub nan_refused: bool,
}
#[repr(C)]
#[derive(Debug)]
pub struct UnnestLayout {
    pub cols: *const UnnestColumn,
    pub etype: *const u32,
    pub ndims: c_int,
    pub index: Option<unsafe extern "C" fn(*mut c_void, *const CSiftAggCol, bool) -> c_int>,
    pub arg: *mut c_void,
}
