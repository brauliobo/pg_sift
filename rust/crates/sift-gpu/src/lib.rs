#![forbid(unsafe_code)]
//! The path of aggregates and top N scans over a device, apart from PostgreSQL and from the device itself: what a scan
//! costs, how it is cut into jobs, what a job is, which chunks stay on the device, and how a job reaches the worker.

pub mod chunk_cache;
pub mod cost;
pub mod emit_ops;
pub mod f2;
pub mod fast_shape;
pub mod gpu_scan_abi_types;
pub mod job;
pub mod job_plan;
pub mod scan_exec;
pub mod scan_plan;
pub mod shm;
pub mod unwrap;
pub mod vk_consts;
pub mod vk_types;
pub mod wire;
pub mod worker_proto;

pub use cost::{GpuCostInput, gpu_cost_cpu_ms, gpu_cost_gpu_ms};
pub use f2::{part_refusal, sift_gpu_chunk_key};
pub use shm::{GpuSlotState, GpuWorkerState, SIFT_GPU_SLOTS, SIFT_GPU_STAGE_BYTES, wire_gran_meta, wire_job_overhead};
pub use vk_types::{
    SIFT_VK_ACT_WORDS, SIFT_VK_CF_ALL_NULL, SIFT_VK_CF_ALL_VALID, SIFT_VK_CF_LZ4, SIFT_VK_CF_NONNULL_SPARSE,
    SIFT_VK_CF_NULL_SPARSE, SIFT_VK_ENC_ALL_NULL, SIFT_VK_ENC_ALP, SIFT_VK_ENC_ALP_RD, SIFT_VK_ENC_BOOL_BITS,
    SIFT_VK_ENC_DICT_CODE, SIFT_VK_ENC_FLOAT_RAW, SIFT_VK_ENC_INT_CONST, SIFT_VK_ENC_INT_DELTA, SIFT_VK_ENC_INT_FOR,
    SIFT_VK_ENC_NUM64, SIFT_VK_ENC_RLE, SIFT_VK_MAXAGGS, SIFT_VK_MAXCOLS, SIFT_VK_MAXKEYS, SIFT_VK_RETRY_WORDS,
    SiftVkKey, SiftVkTabKey, VkFinish, VkMode,
};
