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

pub mod backend;
pub mod cost;
pub mod emit;
pub mod f2;
pub mod guc;
pub mod scan_exec;
pub mod scan_plan;
pub mod shm;
#[cfg(not(feature = "vulkan"))]
pub mod stub;
pub mod unwrap;
pub mod vk_types;
#[cfg(feature = "vulkan")]
pub mod vulkan;
pub mod worker_proto;

pub use backend::{
    GpuAggValue, GpuExecOutcome, GpuGroupAcc, RetryRowMask, SoftwareVkBackend, VkBackend,
    decode_gpu_groups, execute_gpu_job_with_fallback,
};
pub use cost::{
    GpuCostInput, GpuCpuFallbackReason, GpuRouteDecision, SIFT_GPU_MARGIN,
    SIFT_GPU_PCIE_DEFAULT_GBPS, arbitrate_gpu, gpu_cost_cpu_ms, gpu_cost_gpu_ms,
};
pub use emit::{EmitReject, GpuEmitter, SIFT_GPU_EMIT_OPS, SIFT_GPU_EMIT_POOL};
pub use f2::{
    DeadRowMask, GPU_WRAP_LZ4, GPU_WRAP_NONE, GPU_WRAP_ZSTD, GpuChunkCache, GpuVisClass,
    gpu_enc_from_granule, sift_gpu_chunk_key, sift_gpu_granule_eligible, sift_gpu_leaf_ok,
    sift_gpu_part_eligible, tab_granules_sig, unwrap_gpu_chunk_blob, unwrap_gpu_chunk_blob_with,
};
pub use guc::{
    GpuGucConfig, GpuMode, GpuNoticeState, SIFT_GPU_DEFAULT_CACHE_MB, SIFT_GPU_DEFAULT_MIN_ROWS,
    SIFT_VK_RETRY_MS,
};
pub use shm::{
    GpuReqKind, GpuResPart, GpuSlot, GpuSlotState, GpuWorkerState, SIFT_GPU_IDLE_US,
    SIFT_GPU_LOCAL_BATCH_BYTES, SIFT_GPU_NOT_THERE, SIFT_GPU_RELEASE_US, SIFT_GPU_SHM_MAGIC,
    SIFT_GPU_SHM_VERSION, SIFT_GPU_SLOTS, SIFT_GPU_STAGE_BYTES, SIFT_GPU_STALE_US, SiftGpuShm,
    SlotClaim, SlotPayload, estimate_job_wire_bytes, pack_slot_word, slot_word_gen,
    slot_word_state, wire_gran_meta, wire_job_overhead,
};
#[cfg(not(feature = "vulkan"))]
pub use stub::StubVkBackend;
pub use vk_types::{
    SIFT_VK_CACHE_MIN, SIFT_VK_CF_ALL_NULL, SIFT_VK_CF_ALL_VALID, SIFT_VK_CF_LZ4,
    SIFT_VK_CF_NONNULL_SPARSE, SIFT_VK_CF_NULL_SPARSE, SIFT_VK_COUNT_BITS, SIFT_VK_ENC_ALL_NULL,
    SIFT_VK_ENC_ALP, SIFT_VK_ENC_ALP_RD, SIFT_VK_ENC_BOOL_BITS, SIFT_VK_ENC_DICT_CODE,
    SIFT_VK_ENC_FLOAT_RAW, SIFT_VK_ENC_INT_CONST, SIFT_VK_ENC_INT_DELTA, SIFT_VK_ENC_INT_FOR,
    SIFT_VK_ENC_NUM64, SIFT_VK_ENC_RLE, SIFT_VK_GRANULE_ROWS, SIFT_VK_HOST_MAX_BYTES,
    SIFT_VK_HOST_MIN_BYTES, SIFT_VK_MAX_DENSE_WORDS, SIFT_VK_MAXAGGS, SIFT_VK_MAXCOLS,
    SIFT_VK_MAXKEYS, SIFT_VK_NONE8, SIFT_VK_OP_WORDS, SIFT_VK_RETRY_WORDS, SIFT_VK_SHARED_ANY,
    SIFT_VK_SLAB_BYTES, SIFT_VK_VRAM_FIXED, SiftVkKey, SiftVkTabKey, VkAggKind, VkAggSpec, VkCaps,
    VkChunk, VkCmpOp, VkDevInfo, VkFinish, VkGranule, VkJob, VkMode, VkOp, VkOpCode, VkProgErr,
    VkResult, VkStatus, VkTimes, VkTopkSpec, VkValType, vk_dense_groups, vk_job_is_fast,
    vk_job_tables,
};
#[cfg(feature = "vulkan")]
pub use vulkan::{SpvKernel, TransferRing, VkDeviceSeat, VramSlab, VramSlabPool};
