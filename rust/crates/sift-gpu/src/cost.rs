//! Fitted CPU vs Vulkan GPU cost arbitration mirroring `src/agg/gpu/cost.{h,c}`.
//!
//! Zero `f32::mul_add` / `f64::mul_add`.

use crate::guc::{GpuGucConfig, GpuMode};
use crate::vk_types::{VkFinish, VkMode};

/// Default PCIe 3.0 x16 effective transfer bandwidth (GB/s) when device cannot report.
pub const SIFT_GPU_PCIE_DEFAULT_GBPS: f64 = 12.3;
/// Device must beat CPU by at least this speedup factor in `sift.gpu = auto`.
pub const SIFT_GPU_MARGIN: f64 = 1.25;

const GPU_VM_NS_ROW_BASE: f64 = 0.03;
const GPU_VM_NS_ROW_COL: f64 = 0.146;
const GPU_VM_NS_ROW_OP: f64 = 0.054;
const GPU_VM_NS_ROW_HASH_1M: f64 = 4.8;

const GPU_FAST_NS_ROW_BASE: f64 = 0.003;
const GPU_FAST_NS_ROW_COL: f64 = 0.014;
const GPU_FAST_NS_ROW_DENSE: f64 = 0.065;
const GPU_FAST_NS_ROW_HASH_100: f64 = 0.92;
const GPU_FAST_NS_ROW_HASH_1M: f64 = 1.4;
const GPU_CACHE_BYTES: f64 = 4e6;
const GPU_MISS_BYTES: f64 = 64e6;
const GPU_HASH_REF_GROUPS: f64 = 1e6;
const GPU_NS_ROW_TOPN: f64 = 0.45;

const GPU_FIXED_MS: f64 = 0.45;
const GPU_VM_GRANULE_MS: f64 = 5.0;
const GPU_NS_ROW_HOST: f64 = 0.002;
const GPU_NS_TABLE_WORD: f64 = 0.4;
const GPU_TOPK_GROUPS: f64 = 4096.0;
const GPU_NS_GROUP: f64 = 12.0;
const GPU_STAGE_GBPS: f64 = 2.0;
const GPU_DECODE_GBPS: f64 = 5.5;

const CPU_NS_ROW_BASE: f64 = 1.0;
const CPU_NS_ROW_COL: f64 = 2.2;
const CPU_NS_ROW_OP: f64 = 0.11;
const CPU_PAR_MAX: f64 = 8.0;
const CPU_CACHE_BYTES: f64 = 1e6;
const CPU_MISS_BYTES: f64 = 64e6;
const CPU_NS_ROW_MISS_WORD: f64 = 11.0;

/// Input shape & data statistics for `sift.gpu = auto` cost arbitration (`SiftGpuCostIn`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GpuCostInput {
    pub mode: VkMode,
    pub finish: VkFinish,
    pub fast: bool,
    pub rows: f64,
    pub scan_rows: f64,
    pub enc_bytes: f64,
    pub cold_share: f64,
    pub pcie_gbps: f64,
    pub groups: f64,
    pub table_words: f64,
    pub dist_pairs: f64,
    pub ncols: u32,
    pub nops: u32,
    pub nkeys: u32,
    pub naggs: u32,
    pub njobs: u32,
    pub parallel_workers: u32,
}

impl Default for GpuCostInput {
    fn default() -> Self {
        Self {
            mode: VkMode::Ungrouped,
            finish: VkFinish::Groups,
            fast: true,
            rows: 0.0,
            scan_rows: 0.0,
            enc_bytes: 0.0,
            cold_share: 1.0,
            pcie_gbps: SIFT_GPU_PCIE_DEFAULT_GBPS,
            groups: 1.0,
            table_words: 0.0,
            dist_pairs: 0.0,
            ncols: 1,
            nops: 1,
            nkeys: 0,
            naggs: 1,
            njobs: 1,
            parallel_workers: 0,
        }
    }
}

#[inline]
fn miss_share(bytes: f64, cache: f64, miss: f64) -> f64 {
    if bytes <= cache {
        0.0
    } else {
        let ratio = (bytes / cache).log10() / (miss / cache).log10();
        ratio.min(1.0)
    }
}

#[inline]
fn slot_words(input: &GpuCostInput) -> f64 {
    f64::from(input.nkeys + 3 + 3 * input.naggs)
}

#[inline]
fn pair_words(input: &GpuCostInput) -> f64 {
    f64::from(input.nkeys + 4)
}

/// Estimated CPU scan wall time in milliseconds (`sift_gpu_cost_cpu_ms`).
pub fn gpu_cost_cpu_ms(input: &GpuCostInput) -> f64 {
    let extra_ops = input.nops.saturating_sub(input.ncols);
    let mut ns = CPU_NS_ROW_BASE
        + CPU_NS_ROW_COL * f64::from(input.ncols)
        + CPU_NS_ROW_OP * f64::from(extra_ops);
    let par = CPU_PAR_MAX.min(f64::from(input.parallel_workers) + 1.0);
    let sw = slot_words(input);
    let pw = pair_words(input);
    ns += CPU_NS_ROW_MISS_WORD
        * (sw * miss_share(input.groups * sw * 8.0, CPU_CACHE_BYTES, CPU_MISS_BYTES)
            + pw * miss_share(input.dist_pairs * pw * 8.0, CPU_CACHE_BYTES, CPU_MISS_BYTES));
    input.scan_rows * ns / par / 1e6
}

fn kernel_ns(input: &GpuCostInput) -> f64 {
    let share = (input.groups / GPU_HASH_REF_GROUPS).min(1.0);
    if matches!(input.mode, VkMode::TopN) {
        return GPU_NS_ROW_TOPN;
    }
    let extra_ops = input.nops.saturating_sub(input.ncols);
    let mut ns = if !input.fast {
        GPU_VM_NS_ROW_BASE
            + GPU_VM_NS_ROW_COL * f64::from(input.ncols)
            + GPU_VM_NS_ROW_OP * f64::from(extra_ops)
    } else {
        GPU_FAST_NS_ROW_BASE + GPU_FAST_NS_ROW_COL * f64::from(input.ncols)
    };
    if matches!(input.mode, VkMode::Dense) && input.fast {
        ns += GPU_FAST_NS_ROW_DENSE;
    } else if matches!(input.mode, VkMode::Hash) {
        let sw = slot_words(input);
        ns += if input.fast {
            GPU_FAST_NS_ROW_HASH_100
                + GPU_FAST_NS_ROW_HASH_1M
                    * miss_share(input.groups * sw * 8.0, GPU_CACHE_BYTES, GPU_MISS_BYTES)
        } else {
            GPU_VM_NS_ROW_HASH_1M * share
        };
    }
    ns
}

/// Estimated Vulkan device scan wall time in milliseconds (`sift_gpu_cost_gpu_ms`).
pub fn gpu_cost_gpu_ms(input: &GpuCostInput) -> f64 {
    let pcie = if input.pcie_gbps > 0.0 {
        input.pcie_gbps
    } else {
        SIFT_GPU_PCIE_DEFAULT_GBPS
    };
    let cold = input.enc_bytes * input.cold_share.clamp(0.0, 1.0);
    let ns = kernel_ns(input)
        + if matches!(input.mode, VkMode::TopN) {
            0.0
        } else {
            GPU_NS_ROW_HOST
        };
    let jobs = f64::from(input.njobs.max(1));
    let mut ms = GPU_FIXED_MS * jobs + input.rows * ns / 1e6;

    if !input.fast && !matches!(input.mode, VkMode::TopN) && ms < GPU_FIXED_MS + GPU_VM_GRANULE_MS {
        ms = GPU_FIXED_MS + GPU_VM_GRANULE_MS;
    }

    let mut readback = 0.0;
    if matches!(input.mode, VkMode::Hash) {
        let read = match input.finish {
            VkFinish::Groups => input.groups,
            VkFinish::TopK => GPU_TOPK_GROUPS,
            VkFinish::Count | VkFinish::DenseCount => 0.0,
        };
        readback = read * f64::from(input.nkeys + 2 + 3 * input.naggs) * 8.0;
        ms += read * GPU_NS_GROUP / 1e6 + input.table_words * GPU_NS_TABLE_WORD / 1e6;
    }

    ms + (readback + cold) / (pcie * 1e6)
        + cold / (GPU_STAGE_GBPS * 1e6)
        + cold / (GPU_DECODE_GBPS * 1e6)
}

/// Arbitration outcome for choosing GPU vs CPU execution.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum GpuRouteDecision {
    UseGpu {
        cpu_ms: f64,
        gpu_ms: f64,
    },
    UseCpu {
        reason: GpuCpuFallbackReason,
        cpu_ms: f64,
        gpu_ms: f64,
    },
}

/// Why `arbitrate_gpu` routed a scan to CPU.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum GpuCpuFallbackReason {
    Disabled,
    BelowMinRows,
    CpuFaster,
}

/// Decides whether to offload to GPU or stay on CPU based on GUC settings and cost model.
pub fn arbitrate_gpu(cfg: &GpuGucConfig, input: &GpuCostInput) -> GpuRouteDecision {
    let cpu_ms = gpu_cost_cpu_ms(input);
    let gpu_ms = gpu_cost_gpu_ms(input);
    match cfg.mode {
        GpuMode::Off => GpuRouteDecision::UseCpu {
            reason: GpuCpuFallbackReason::Disabled,
            cpu_ms,
            gpu_ms,
        },
        GpuMode::On => GpuRouteDecision::UseGpu { cpu_ms, gpu_ms },
        GpuMode::Auto => {
            if input.rows < cfg.min_rows as f64 {
                return GpuRouteDecision::UseCpu {
                    reason: GpuCpuFallbackReason::BelowMinRows,
                    cpu_ms,
                    gpu_ms,
                };
            }
            if gpu_ms * SIFT_GPU_MARGIN <= cpu_ms {
                GpuRouteDecision::UseGpu { cpu_ms, gpu_ms }
            } else {
                GpuRouteDecision::UseCpu {
                    reason: GpuCpuFallbackReason::CpuFaster,
                    cpu_ms,
                    gpu_ms,
                }
            }
        }
    }
}
