//! C-ABI data shared by aggregate execution and `sift-ffi` (f1 abi src).

use crate::shared::f1_abi_ws::SIFT_AGG_MAX_MASKS;
use core::ffi::c_char;
use core::ffi::c_int;
use core::ffi::c_void;
use sift_pg_base::abi::consts_shared::INDEX_MAX_KEYS;
use sift_pg_base::abi::consts_shared::SIFT_AGG_MAX_COLS;

/// C-ABI mirror of `SiftAggInCol` (`src/agg/planning.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftAggInColC {
    pub attno: i16,
    pub typid: u32,
    pub r#type: c_int,
    pub scale: i16,
    pub prec: u8,
    pub path: *const c_void,
    pub numeric_match: *const c_void,
    pub jsonb_cast: bool,
    pub jint: bool,
}

/// C-ABI mirror of `SiftAggInMask` (`src/agg/planning.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftAggInMaskC {
    pub attno: i16,
    pub key: *mut c_char,
}

/// C-ABI mirror of `SiftAggInput` (`src/agg/planning.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftAggInputC {
    pub indexoid: u32,
    pub is_table: bool,
    pub nkeys: c_int,
    pub keys: [i16; INDEX_MAX_KEYS],
    pub ncols: c_int,
    pub col: [SiftAggInColC; SIFT_AGG_MAX_COLS],
    pub nmasks: c_int,
    pub mask: [SiftAggInMaskC; SIFT_AGG_MAX_MASKS],
    pub estate: *mut sift_abi::PgExecutorState,
    pub part_att: *const i16,
    pub sip: *const c_void,
    pub sip_slot: c_int,
    pub sip_stats: *mut c_void,
    pub par: *const c_void,
}
