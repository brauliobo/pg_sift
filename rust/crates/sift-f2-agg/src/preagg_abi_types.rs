//! Pure-Rust C-ABI value structs for Format 2 pre-aggregate planning statistics (`#![forbid(unsafe_code)]`).

use core::ffi::c_int;

#[repr(C, align(8))]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftPreaggReads {
    pub meas: u32,
    pub minmax: u32,
    pub float_sum: u32,
    pub dist: u32,
    pub per_fact: bool,
    pub _pad0: [u8; 31],
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftDerivedPreaggCost {
    pub rows: f64,
    pub rank: f64,
    pub cube: c_int,
    pub cube_ordinal: c_int,
    pub coverage: f64,
    pub linked_ratio: f64,
    pub cost_veto: bool,
    pub shape_veto: bool,
    pub _pad0: [u8; 6],
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftRefusalCandidate {
    pub indexoid: u32,
    pub amoid: u32,
    pub cube_ordinal: c_int,
    pub _pad0: u32,
    pub coverage: f64,
    pub linked_ratio: f64,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftMapCubeCoverage {
    pub dim_direct: bool,
    pub cal_aligned: bool,
    pub _pad0: [u8; 2],
    pub refuse: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftPreaggCubeStats {
    pub bytes: u64,
    pub est_cells: f64,
    pub cell_size: u32,
    pub ndims: u8,
    pub _pad0: [u8; 3],
}

#[derive(Copy, Clone, Debug, Default)]
pub struct CPgEnvState {
    pub inval: u64,
    pub cid: u32,
    pub dbid: u32,
    pub preagg_am: u32,
    pub gran_rows: u32,
    pub point_max_vals: u32,
    pub work_mem_bytes: usize,
    pub enable_scan: bool,
    pub agg_force: bool,
    pub arms_noted: bool,
    pub serializable: bool,
    pub in_recovery: bool,
}

#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftPreaggCostInput {
    pub cube_bytes: f64,
    pub est_cells: f64,
    pub uncovered_rows: f64,
    pub boundary_rows: f64,
    pub fallback_work: f64,
    pub cell_size: u32,
    pub ndims: u8,
}
