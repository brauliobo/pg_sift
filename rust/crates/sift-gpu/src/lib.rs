#![forbid(unsafe_code)]
//! Opt-in Vulkan Compute Engine (`sift-gpu`).
//!
//! Provides:
//! - Always-available `sift.gpu*` GUC settings & once-per-session NOTICE throttling ([`guc`])
//! - Pure-Rust Vulkan compute ABI types, chunk/table cache keys, and fast-kernel detection ([`vk_types`])
//! - Fitted CPU vs GPU cost arbitration ([`cost`])
//! - `sift-agg-vexpr::VexprProg` & `FilterClause` -> [`VkOp`] bytecode emitter ([`emit`])
//! - 8-slot 4 MiB DSM background worker protocol ([`shm`])
//! - Format 2 chunk eligibility, dead-row bitmaps, zstd host unwrapper, and LRU chunk cache ([`f2`])
//! - [`VkBackend`] trait, safe CPU-emulated test backend, and `SIFT_VK_PARTIAL` continuation ([`backend`])
//! - Feature-gated `#[cfg(feature = "vulkan")]` device seat, 4 MiB VRAM slab pool, transfer ring,
//!   and SPIR-V shader catalog ([`vulkan`]), or zero-overhead [`stub`] when disabled.

pub mod cost;
pub mod f2;
pub mod scan_exec;
pub mod scan_plan;
pub mod shm;
#[cfg(not(feature = "vulkan"))]
pub mod unwrap;
pub mod vk_types;
#[cfg(feature = "vulkan")]
pub mod vulkan;
pub mod worker_proto;

pub use cost::{GpuCostInput, gpu_cost_cpu_ms, gpu_cost_gpu_ms};
pub use f2::{DeadRowMask, sift_gpu_chunk_key};
pub use shm::{
    GpuSlotState, GpuWorkerState, SIFT_GPU_NOT_THERE, SIFT_GPU_SHM_VERSION, SIFT_GPU_SLOTS,
    SIFT_GPU_STAGE_BYTES, SIFT_GPU_STALE_US, pack_slot_word, slot_word_gen, slot_word_state,
    wire_gran_meta, wire_job_overhead,
};
#[cfg(not(feature = "vulkan"))]
pub use vk_types::{
    SIFT_VK_CF_ALL_NULL, SIFT_VK_CF_ALL_VALID, SIFT_VK_CF_LZ4, SIFT_VK_CF_NONNULL_SPARSE,
    SIFT_VK_CF_NULL_SPARSE, SIFT_VK_ENC_ALL_NULL, SIFT_VK_ENC_ALP, SIFT_VK_ENC_ALP_RD,
    SIFT_VK_ENC_BOOL_BITS, SIFT_VK_ENC_DICT_CODE, SIFT_VK_ENC_FLOAT_RAW, SIFT_VK_ENC_INT_CONST,
    SIFT_VK_ENC_INT_DELTA, SIFT_VK_ENC_INT_FOR, SIFT_VK_ENC_NUM64, SIFT_VK_ENC_RLE,
    SIFT_VK_MAXAGGS, SIFT_VK_MAXCOLS, SIFT_VK_MAXKEYS, SIFT_VK_OP_WORDS, SIFT_VK_RETRY_WORDS,
    SiftVkKey, SiftVkTabKey, VkFinish, VkMode,
};
#[cfg(feature = "vulkan")]
pub use vulkan::{SpvKernel, TransferRing, VkDeviceSeat, VramSlab, VramSlabPool};
