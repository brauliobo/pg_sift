//! C-ABI FFI exports for Vulkan GPU cost model (`src/agg/gpu/cost.h`) and
//! Format 2 dead-row bitmask counting (`src/col/f2/gpu/dead.h`), replacing
//! `src/agg/gpu/cost.c` and `src/col/f2/gpu/dead.c` and backed by `sift-gpu`.

use core::ffi::c_int;
use core::slice;

use sift_gpu::{DeadRowMask, GpuCostInput, VkFinish, VkMode, gpu_cost_cpu_ms, gpu_cost_gpu_ms};

const DV_MASK_WORDS: usize = 128;

/// C-ABI mirror of `SiftGpuCostIn` in `src/agg/gpu/cost.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftGpuCostIn {
    pub mode: u32,
    pub finish: u32,
    pub fast: bool,
    pub rows: f64,
    pub scan_rows: f64,
    pub enc_bytes: f64,
    pub cold_share: f64,
    pub pcie_gbps: f64,
    pub groups: f64,
    pub table_words: f64,
    pub dist_pairs: f64,
    pub ncols: c_int,
    pub nops: c_int,
    pub nkeys: c_int,
    pub naggs: c_int,
    pub njobs: c_int,
    pub parallel_workers: c_int,
}

#[inline]
const fn vk_mode_from_c(mode: u32) -> VkMode {
    match mode {
        0 => VkMode::Ungrouped,
        1 => VkMode::Dense,
        2 => VkMode::Hash,
        _ => VkMode::TopN,
    }
}

#[inline]
const fn vk_finish_from_c(finish: u32) -> VkFinish {
    match finish {
        0 => VkFinish::Groups,
        1 => VkFinish::Count,
        2 => VkFinish::DenseCount,
        _ => VkFinish::TopK,
    }
}

#[inline]
fn to_rust_cost_input(c: &CSiftGpuCostIn) -> GpuCostInput {
    GpuCostInput {
        mode: vk_mode_from_c(c.mode),
        finish: vk_finish_from_c(c.finish),
        fast: c.fast,
        rows: c.rows,
        scan_rows: c.scan_rows,
        enc_bytes: c.enc_bytes,
        cold_share: c.cold_share,
        pcie_gbps: c.pcie_gbps,
        groups: c.groups,
        table_words: c.table_words,
        dist_pairs: c.dist_pairs,
        ncols: c.ncols.max(0) as u32,
        nops: c.nops.max(0) as u32,
        nkeys: c.nkeys.max(0) as u32,
        naggs: c.naggs.max(0) as u32,
        njobs: c.njobs.max(0) as u32,
        parallel_workers: c.parallel_workers.max(0) as u32,
    }
}

/// Estimated CPU scan wall time in milliseconds (`sift_gpu_cost_cpu_ms`).
///
/// # Safety
/// `input` must be a valid readable pointer to `CSiftGpuCostIn`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_gpu_cost_cpu_ms(input: *const CSiftGpuCostIn) -> f64 {
    if input.is_null() {
        return 0.0;
    }
    // SAFETY: caller guarantees `input` points to a valid `CSiftGpuCostIn`.
    let rs = to_rust_cost_input(unsafe { &*input });
    gpu_cost_cpu_ms(&rs)
}

/// Estimated Vulkan GPU scan wall time in milliseconds (`sift_gpu_cost_gpu_ms`).
///
/// # Safety
/// `input` must be a valid readable pointer to `CSiftGpuCostIn`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_gpu_cost_gpu_ms(input: *const CSiftGpuCostIn) -> f64 {
    if input.is_null() {
        return 0.0;
    }
    // SAFETY: caller guarantees `input` points to a valid `CSiftGpuCostIn`.
    let rs = to_rust_cost_input(unsafe { &*input });
    gpu_cost_gpu_ms(&rs)
}

/// Counts set dead-row bits in a 128-word (`8192`-row) granule mask (`sift_gpu_dead_count`).
///
/// # Safety
/// `mask` must point to at least `128` readable `u64` words.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_gpu_dead_count(mask: *const u64) -> u32 {
    if mask.is_null() {
        return 0;
    }
    // SAFETY: caller guarantees `mask` points to `DV_MASK_WORDS` readable `u64`s.
    let words = unsafe { slice::from_raw_parts(mask, DV_MASK_WORDS) };
    let mut dm = DeadRowMask::default();
    dm.words.copy_from_slice(words);
    let mut n = 0u32;
    for &w in &dm.words {
        n += w.count_ones();
    }
    n
}
