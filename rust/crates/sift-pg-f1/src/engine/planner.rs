use core::ffi::{c_int, c_void};
pub use sift_f1_store::engine_planner_wire_types::{
    DEFAULT_COLLATION, ELEM_EACH, ELEM_EACH_TEXT, ELEM_INT_ARRAY, ELEM_MEMBERS, ELEM_PATH, ELEM_UNNEST, PathBound,
    UNNEST_EXISTS, UNNEST_GROUPS, UNNEST_JOIN, UnnestColumn,
};
pub use sift_pg_agg_exec::abi::spec::{CSiftAggScanArm as ScanArm, CSiftHybridScan as HybridScan};
pub use sift_pg_agg_exec::consts::SIFT_AGG_XFLAG_VATT;
use sift_pg_agg_exec::expr_str::CSiftAggCol;
pub const NO_GATHER: u32 = u32::MAX;
pub const INNER_VARNO: u32 = u32::MAX;
#[repr(C)]
#[derive(Debug)]
pub struct UnnestLayout {
    pub cols: *const UnnestColumn,
    pub etype: *const u32,
    pub ndims: c_int,
    pub index: Option<unsafe extern "C" fn(*mut c_void, *const CSiftAggCol, bool) -> c_int>,
    pub arg: *mut c_void,
}
