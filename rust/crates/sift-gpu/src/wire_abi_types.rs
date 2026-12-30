//! Pure-Rust C-ABI value structs for Vulkan GPU job and telemetry wire layout (`#![forbid(unsafe_code)]`).

/// C-ABI mirror of `SiftVkTabKey` (`src/agg/vk/vk.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftVkTabKey {
    pub spc: u32,
    pub db: u32,
    pub rel: u64,
    pub manifest_gen: u64,
    pub col_mask: [u64; 4],
    pub granules: u64,
    pub strided: u64,
}

/// C-ABI mirror of `SiftVkAgg` (`src/agg/vk/vk.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftVkAgg {
    pub kind: u8,
    pub vreg: u8,
    pub freg: u8,
}

/// C-ABI mirror of `SiftVkTimes` (`src/agg/vk/vk.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftVkTimes {
    pub stage_ms: f64,
    pub decode_ms: f64,
    pub kernel_ms: f64,
    pub readback_ms: f64,
    pub wall_ms: f64,
    pub compile_ms: f64,
}
