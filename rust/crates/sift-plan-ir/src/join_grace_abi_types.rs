//! Pure-Rust C-ABI value types and constants extracted from `sift-pg-agg-plan` (`#![forbid(unsafe_code)]`).

use core::ffi::c_int;

pub const SIFT_GJOIN_MAX_LEVEL: u32 = 4;

pub const SGJ_INNER: u32 = 0;

pub const SGJ_LEFT: u32 = 1;

pub const SGJ_SEMI: u32 = 2;

pub const SGJ_ANTI: u32 = 3;

pub const SGJ_RIGHT: u32 = 4;

pub const SGJ_FULL: u32 = 5;

pub const GJ_ACT_NONE: c_int = 0;

pub const GJ_ACT_EMIT: c_int = 1;

pub const GJ_ACT_EVAL_MATCH: c_int = 2;

pub const GJ_ACT_ERR: c_int = -1;

/// C-ABI mirror of `SiftGraceStats` (`src/agg/expr/pg.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftGraceStats {
    pub build_rows: u64,
    pub probe_rows: u64,
    pub spilled_bytes: u64,
    pub partitions: u32,
    pub max_level: u32,
    pub chunk_passes: u32,
    pub peak_bytes: u64,
}

#[derive(Copy, Clone, Default, Debug)]
pub struct GjRecHdr {
    pub klen: u32,
    pub plen: u32,
}

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum GjStep {
    Parts,
    Probe,
    BuildTail,
    BuildOnly,
    ChunkLoad,
    ChunkProbe,
    ChunkBuildTail,
    Tail,
}
