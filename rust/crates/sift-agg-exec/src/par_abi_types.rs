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
