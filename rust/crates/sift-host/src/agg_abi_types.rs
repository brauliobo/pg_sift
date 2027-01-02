//! Pure-Rust C-ABI value structs for aggregate columns and projections (`#![forbid(unsafe_code)]`).

use core::ffi::c_int;

/// C-ABI mirror of `SiftParPartHdr` (`src/core/scan_types.h`, size 16).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftParPartHdr {
    pub ngranules: u32,
    pub flags: u16,
    pub child_idx: u16,
    pub est_work: u64,
}

/// C-ABI mirror of `SiftExecDictStats` (`src/col/dict_stats.h`, size 48).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftExecDictStats {
    pub code_u32_decodes: u64,
    pub code_i64_temps: u64,
    pub str_view_allocs: u64,
    pub group_batches: u64,
    pub dist_batches: u64,
    pub shared_batches: u64,
}

/// C-ABI mirror of `SiftAggTopKItem` (size 16).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggTopKItem {
    pub pos: i32,
    pub sortop: u32,
    pub collid: u32,
    pub nulls_first: bool,
}

/// C-ABI mirror of `SiftProjKey` (`src/col/f2/proj/proj.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CSiftProjKey {
    pub leaf: i16,
    pub desc: bool,
    pub nulls_first: bool,
    pub notnull: bool,
}

/// C-ABI mirror of `SiftProjLayoutCol` (`src/col/f2/proj/proj.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftProjLayoutCol {
    pub role: u8,
    pub kind: u32,
    pub leaf: i16,
}

/// C-ABI mirror of `SiftAggBin` (`src/agg/engine.h`).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct CSiftAggBin {
    pub key: c_int,
    pub stride_us: i64,
    pub origin: i64,
    pub date_source: bool,
    pub out_date: bool,
    pub status: u32,
}

/// C-ABI mirror of `SiftAggRowOut` (`src/agg/engine.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggRowOut {
    pub from: u32,
    pub at: c_int,
}

/// C-ABI mirror of `SiftAggXSeries` (`src/agg/ext.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggXSeries {
    pub lo: c_int,
    pub hi: c_int,
    pub step: i64,
    pub r#type: u32,
    pub left: bool,
}

/// C-ABI mirror of `SiftAggXCmp` (`src/agg/ext.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggXCmp {
    pub op: c_int,
    pub elem: c_int,
    pub outer: c_int,
    pub outer_type: u32,
    pub group: c_int,
}

/// C-ABI mirror of `SiftMaintDiag` (`src/core/maint/sched_step.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CMaintDiag {
    pub mode: u32,
    pub configured_max: c_int,
    pub effective_max: c_int,
    pub other_bgworkers: c_int,
    pub legacy_workers: c_int,
    pub async_on: bool,
    pub _pad: [u8; 3],
}

/// C-ABI mirror of `SiftConjunctInit` (`src/agg/vec.h`).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct SiftConjunctInit {
    pub col: c_int,
    pub barrier_group: u8,
    pub pass_prior: f64,
    pub cpu_ns_row: f64,
    pub io_bytes_row: f64,
}

/// C-ABI mirror of `SiftConjunctState` (`src/agg/vec.h`).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct SiftConjunctState {
    pub col: c_int,
    pub barrier_group: u8,
    pub seen: bool,
    pub seen_cpu: bool,
    pub pass: f64,
    pub cpu: f64,
    pub io: f64,
    pub total_rows_in: u64,
    pub total_rows_out: u64,
    pub total_skipped: u64,
}

impl From<&SiftConjunctState> for SiftConjunctInit {
    fn from(state: &SiftConjunctState) -> Self {
        Self {
            col: state.col,
            barrier_group: state.barrier_group,
            pass_prior: state.pass,
            cpu_ns_row: state.cpu,
            io_bytes_row: state.io,
        }
    }
}
