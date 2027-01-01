//! When the worker of the device starts, idles and ends, and what it takes.

use crate::shm::{GpuSlotState, GpuWorkerState, SIFT_GPU_IDLE_US, SIFT_GPU_RELEASE_US};
use crate::vk_types::{SIFT_VK_HOST_MAX_BYTES, SIFT_VK_HOST_MIN_BYTES};

/// Worker startup wait budget in milliseconds (`START_WAIT_MS`).
pub const SIFT_GPU_START_WAIT_MS: i32 = 2000;

/// Retry backoff after worker open failure in microseconds (`FAILED_RETRY_US`).
pub const SIFT_GPU_FAILED_RETRY_US: u64 = 30_000_000;

/// Idle loop step decision for the GPU background worker.
#[repr(u32)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WorkerIdleAction {
    Wait = 0,
    ReleaseDevice = 1,
    Exit = 2,
}

/// Action taken by `ensure_worker` on one poll iteration.
#[repr(u32)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EnsureWorkerAction {
    Ready = 0,
    FailedCached = 1,
    ClaimAndRegister = 2,
    WaitSlice = 3,
    Timeout = 4,
}

/// The largest job that the worker takes.
#[inline]
pub const fn worker_wire_limit(host_budget: u64, max_alloc: u64) -> u64 {
    let cap = if host_budget > 0 {
        if host_budget > SIFT_VK_HOST_MIN_BYTES { host_budget } else { SIFT_VK_HOST_MIN_BYTES }
    } else {
        SIFT_VK_HOST_MAX_BYTES
    };
    if max_alloc < cap { max_alloc } else { cap }
}

/// Returns the clamped per-backend host budget from PostgreSQL `work_mem` (KiB).
#[inline]
pub const fn local_host_budget(work_mem_kb: i32) -> u64 {
    let kb = if work_mem_kb > 1 { work_mem_kb as u64 } else { 1 };
    let raw = kb.saturating_mul(1024);
    if raw < SIFT_VK_HOST_MIN_BYTES {
        SIFT_VK_HOST_MIN_BYTES
    } else if raw > SIFT_VK_HOST_MAX_BYTES {
        SIFT_VK_HOST_MAX_BYTES
    } else {
        raw
    }
}

/// Evaluates whether the idle GPU worker should wait, release the device, or exit.
#[inline]
pub const fn worker_idle_action(now_us: i64, last_job_us: i64, released: bool) -> WorkerIdleAction {
    let elapsed = now_us.saturating_sub(last_job_us);
    if elapsed > SIFT_GPU_IDLE_US as i64 {
        WorkerIdleAction::Exit
    } else if !released && elapsed > SIFT_GPU_RELEASE_US as i64 {
        WorkerIdleAction::ReleaseDevice
    } else {
        WorkerIdleAction::Wait
    }
}

/// Evaluates one step of `ensure_worker` based on shared worker state and timestamps.
#[inline]
pub const fn ensure_worker_action(
    state: GpuWorkerState,
    fresh: bool,
    failed_at_us: u64,
    now_us: u64,
    waited_ms: i32,
) -> EnsureWorkerAction {
    if waited_ms > SIFT_GPU_START_WAIT_MS {
        return EnsureWorkerAction::Timeout;
    }
    if matches!(state, GpuWorkerState::Ready) && fresh {
        return EnsureWorkerAction::Ready;
    }
    if matches!(state, GpuWorkerState::Failed) && now_us.wrapping_sub(failed_at_us) < SIFT_GPU_FAILED_RETRY_US {
        return EnsureWorkerAction::FailedCached;
    }
    if !matches!(state, GpuWorkerState::Starting | GpuWorkerState::Stopping) {
        return EnsureWorkerAction::ClaimAndRegister;
    }
    EnsureWorkerAction::WaitSlice
}

/// Whether the worker still has to answer a slot when it ends.
#[inline]
pub const fn is_unanswered(state: GpuSlotState) -> bool {
    matches!(state, GpuSlotState::Submitted | GpuSlotState::Running | GpuSlotState::ReqPage | GpuSlotState::Page)
}
