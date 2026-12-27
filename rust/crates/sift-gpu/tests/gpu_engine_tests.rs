//! Integration & behavioral tests for `sift-gpu`:
//! - `vexpr -> VkOp` & `FilterClause` bytecode emission
//! - Fitted CPU vs GPU cost arbitration
//! - 8-slot 4 MiB DSM `SiftGpuShm` protocol + cancellation handshake
//! - `SiftVkKey` LRU cache, dead-row bitmaps, part/granule eligibility, zstd host unwrap
//! - `SIFT_VK_PARTIAL` CPU continuation and graceful failure fallback
//! - Feature-gated `#[cfg(feature = "vulkan")]` vs default stub behavior

use std::collections::BTreeMap;
use std::sync::Arc;

use sift_agg_vexpr::{VecOpCode, VexprNode, VopFlags, compile_vexpr};
use sift_gpu::{
    DeadRowMask, GpuCostInput, GpuSlotState, SIFT_GPU_SLOTS, VkMode, gpu_cost_cpu_ms,
    gpu_cost_gpu_ms, sift_gpu_chunk_key,
};
use sift_host::SiftError;
use sift_vec::{FilterClause, InSet, PredOp, VecTag};

#[cfg(feature = "vulkan")]
#[test]
fn vulkan_feature_seat_slabs_ring_and_spv_catalog() {
    use sift_gpu::{SIFT_VK_SLAB_BYTES, SpvKernel, VkBackend, VkDeviceSeat};

    assert_eq!(SpvKernel::ALL.len(), 11);
    assert_eq!(SpvKernel::Hash.expected_words(), 16_605);
    let mut seat = VkDeviceSeat::new(512 << 20, 128 << 20);
    assert!(seat.follow("", true, 128 << 20, 1_000));
    assert_eq!(seat.opens, 1);
    assert!(seat.is_usable());

    let (s0, off0) = seat.slabs.alloc(1024).unwrap_or((99, 99));
    assert_eq!((s0, off0), (0, 0));
    assert_eq!(seat.slabs.allocated_bytes(), SIFT_VK_SLAB_BYTES);

    let fitted = seat.slabs.fit_cache_for_tables(300 << 20);
    assert!(fitted >= sift_gpu::SIFT_VK_CACHE_MIN);
    let _ = seat.run_job(&VkJob::default());
    assert_eq!(seat.ring.submissions(), 1);
    seat.release_idle(true);
    assert_eq!(seat.slabs.slab_count(), 0);
}
