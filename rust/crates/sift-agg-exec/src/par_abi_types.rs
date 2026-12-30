//! Pure-Rust C-ABI value structs for parallel aggregate DSM and ring buffers (`#![forbid(unsafe_code)]`).

use core::ffi::c_int;

/// C-ABI mirror of `SiftAggDistRec` (`src/agg/gen/gen.h`, size 32).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggDistRec {
    pub len: u32,
    pub plen: u16,
    pub flags: u16,
    pub hash64: u64,
    pub value: i64,
    pub slot: u16,
    pub pad: u16,
    pub _tail: u32,
}

/// C-ABI mirror of `SiftAggParShape` (`src/agg/gen/gen.h`, size 104).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftAggParShape {
    pub strategy: u32,
    pub nworkers: c_int,
    pub n_parts: u32,
    pub _pad0: u32,
    pub part_ref_bytes: usize,
    pub n_children: u32,
    pub n_staged_dead: u32,
    pub n_aggs: u32,
    pub n_dist: u32,
    pub granules_total: u32,
    pub max_chunks: u32,
    pub radix_nparts: u32,
    pub plain_slot_bytes: u32,
    pub lookup_bytes: usize,
    pub mem_budget: u64,
    pub prefix_bytes: usize,
    pub leader_bytes: usize,
    pub shared_bytes: usize,
    pub consumers: u32,
    pub _pad1: u32,
}

/// C-ABI mirror of `SiftRadixSpillDir` (`src/agg/gen/gen.h`, size 16).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftRadixSpillDir {
    pub r#fn: i32,
    pub pad: u32,
    pub off: i64,
}

/// C-ABI mirror of `SiftMorsel` (`src/core/scan_types.h`, size 16).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftMorsel {
    pub part: u32,
    pub first: u32,
    pub n: u32,
    pub stolen: bool,
    pub _pad: [u8; 3],
}

/// C-ABI mirror of `SiftMorselLanePlan` (`src/core/scan_types.h`, size 168).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftMorselLanePlan {
    pub n_lanes: u32,
    pub total: u32,
    pub total_work: u64,
    pub cum_g: u32,
    pub _pad: u32,
    pub cum_w: u64,
    pub next_lane: u32,
    pub ends: [u32; 32],
    pub _pad2: u32,
}
