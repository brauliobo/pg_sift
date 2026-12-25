//! Pure safe-Rust protocol math and state transitions for the GPU background
//! worker and backend client (`src/agg/gpu/worker.c`, `src/agg/gpu/local.c`).

use crate::shm::{
    GpuSlotState, GpuWorkerState, SIFT_GPU_IDLE_US, SIFT_GPU_RELEASE_US, SIFT_GPU_STAGE_BYTES,
};
use crate::vk_types::{SIFT_VK_HOST_MAX_BYTES, SIFT_VK_HOST_MIN_BYTES};

/// Wire SHM magic written by `shm_init` (`"GPU6"`).
pub const SIFT_GPU_SHM_WIRE_MAGIC: u32 = 0x4750_5536;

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

/// Returns the maximum wire payload accepted by `serve_run`.
#[inline]
pub const fn worker_wire_limit(host_budget: u64, max_alloc: u64) -> u64 {
    let cap = if host_budget > 0 {
        if host_budget > SIFT_VK_HOST_MIN_BYTES {
            host_budget
        } else {
            SIFT_VK_HOST_MIN_BYTES
        }
    } else {
        SIFT_VK_HOST_MAX_BYTES
    };
    if max_alloc < cap { max_alloc } else { cap }
}

/// Returns the clamped per-backend host budget from PostgreSQL `work_mem` (KiB).
#[inline]
pub const fn local_host_budget(work_mem_kb: i32) -> u64 {
    let kb = if work_mem_kb > 1 {
        work_mem_kb as u64
    } else {
        1
    };
    let raw = kb.saturating_mul(1024);
    if raw < SIFT_VK_HOST_MIN_BYTES {
        SIFT_VK_HOST_MIN_BYTES
    } else if raw > SIFT_VK_HOST_MAX_BYTES {
        SIFT_VK_HOST_MAX_BYTES
    } else {
        raw
    }
}

/// Returns how many `SiftVkKey` entries fit into one `REQ_RESIDENT` staging batch.
#[inline]
pub const fn resident_batch_cap(key_size: usize) -> u32 {
    let denom = key_size + 8;
    if denom == 0 {
        return 1;
    }
    (SIFT_GPU_STAGE_BYTES / denom) as u32
}

/// Returns the 8-byte aligned output offset for `nkeys` resident flags in staging.
#[inline]
pub const fn resident_out_off(nkeys: u32, key_size: usize) -> usize {
    let raw = (nkeys as usize).saturating_mul(key_size);
    (raw + 7) & !7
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
    if matches!(state, GpuWorkerState::Failed)
        && now_us.wrapping_sub(failed_at_us) < SIFT_GPU_FAILED_RETRY_US
    {
        return EnsureWorkerAction::FailedCached;
    }
    if !matches!(state, GpuWorkerState::Starting | GpuWorkerState::Stopping) {
        return EnsureWorkerAction::ClaimAndRegister;
    }
    EnsureWorkerAction::WaitSlice
}

/// Returns whether a slot must be marked lost during `worker_exit`.
#[inline]
pub const fn slot_exit_should_lose(state: GpuSlotState, is_cur: bool, stopping: bool) -> bool {
    let in_flight = matches!(
        state,
        GpuSlotState::Running | GpuSlotState::ReqPage | GpuSlotState::Page
    );
    (in_flight && is_cur) || (matches!(state, GpuSlotState::Submitted) && stopping)
}

/// Returns total result bytes (`acc + cand + retry`) for host budget checks.
#[inline]
pub const fn result_total_bytes(acc_bytes: u64, cand_bytes: u64, retry_words: u32) -> u64 {
    acc_bytes
        .saturating_add(cand_bytes)
        .saturating_add((retry_words as u64).saturating_mul(8))
}

/// Returns whether a non-streamed remote result fits `host_budget`.
#[inline]
pub const fn result_fits_host_budget(has_sink: bool, host_budget: u64, res_bytes: u64) -> bool {
    has_sink || host_budget == 0 || res_bytes <= host_budget
}

/// Computes the next slice length when paging a request or response across staging.
#[inline]
pub const fn stage_page_len(off: u64, total: u64, stage_used: u64, stage_cap: u64) -> u64 {
    let rem_src = total.saturating_sub(off);
    let rem_dst = stage_cap.saturating_sub(stage_used);
    if rem_src < rem_dst { rem_src } else { rem_dst }
}

/// Returns whether a `SiftVkStatus` carries result data (`OK` or `PARTIAL`).
#[inline]
pub const fn status_has_data(status: u32) -> bool {
    status == 0 || status == 10
}
