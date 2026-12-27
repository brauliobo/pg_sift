//! C-ABI data shared by aggregate execution and `sift-ffi` (plan fuse scope).

use crate::shared::plan::consts::SIFT_FUSE_MAX_SPANS;
use core::ffi::c_int;
use core::ffi::c_void;

pub const SIFT_SCAN_TIME_COLS: usize = 2;

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftScanSpan {
    pub lo: i64,
    pub hi: i64,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftScanSpans {
    pub n: c_int,
    pub _pad: c_int,
    pub span: [CSiftScanSpan; SIFT_FUSE_MAX_SPANS],
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftF2TimeWin {
    pub use_col: [bool; SIFT_SCAN_TIME_COLS],
    pub _pad: [u8; 6],
    pub lo: [i64; SIFT_SCAN_TIME_COLS],
    pub hi: [i64; SIFT_SCAN_TIME_COLS],
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggFuseArm {
    pub owner: *mut c_void,
    pub indexoid: u32,
    pub is_table: bool,
    pub _pad0: [u8; 3],
    pub nparts: c_int,
    pub _pad1: c_int,
    pub parts_sig: u64,
    pub snap: *const sift_abi::HostSnap,
    pub scan_sig: u64,
    pub ordered: bool,
    pub unnest: bool,
    pub parallel: bool,
    pub param_exec: bool,
    pub cube_served: bool,
    pub dependency: bool,
    pub started: bool,
    pub detached: bool,
    pub raise_mask: u8,
    pub _pad2: [u8; 7],
    pub key_set: CSiftScanSpans,
    pub time_win: CSiftF2TimeWin,
    pub lead_att: c_int,
    pub _pad3: c_int,
    pub quals: *mut c_void,
    pub jsonqual: *mut c_void,
    pub qset: *mut c_void,
    pub spec: *const c_void,
    pub may_union: *const c_void,
    pub cohort: *mut CSiftAggFuseCohort,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggFuseCohort {
    pub narms: c_int,
    pub same_keys: bool,
    pub _pad0: [u8; 3],
    pub union_keys: CSiftScanSpans,
    pub union_time: CSiftF2TimeWin,
    pub granules_scanned: u64,
    pub granules_pruned: u64,
    pub rows_shared_vetted: u64,
    pub budget: crate::shared::exec::CSiftAggBudget,
    pub ran: bool,
    pub _pad1: [u8; 7],
}
