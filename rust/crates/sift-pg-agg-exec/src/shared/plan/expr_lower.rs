//! C-ABI data shared by aggregate execution and `sift-ffi` (plan expr lower).

use crate::shared::plan::abi_unnest::CSiftAggInCol;
use core::ffi::c_char;
use core::ffi::c_int;
use core::ffi::c_void;
use sift_pg_base::abi::consts::INDEX_MAX_KEYS;
use sift_pg_base::abi::consts::SIFT_AGG_MAX_COLS;

pub use crate::shared::f1_abi_ws::SIFT_AGG_MAX_MASKS;

/// C-ABI mirror of `SiftAggInMask` (`src/agg/planning.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggInMask {
    pub attno: i16,
    pub key: *mut c_char,
}

/// C-ABI mirror of `SiftAggInput` (`src/agg/planning.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggInput {
    pub indexoid: u32,
    pub is_table: bool,
    pub nkeys: c_int,
    pub keys: [i16; INDEX_MAX_KEYS],
    pub ncols: c_int,
    pub col: [CSiftAggInCol; SIFT_AGG_MAX_COLS],
    pub nmasks: c_int,
    pub mask: [CSiftAggInMask; SIFT_AGG_MAX_MASKS],
    pub estate: *mut sift_abi::PgExecutorState,
    pub part_att: *const i16,
    pub sip: *const c_void,
    pub sip_slot: c_int,
    pub sip_stats: *mut c_void,
    pub par: *const c_void,
}
