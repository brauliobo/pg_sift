//! Unit tests for `sift_gpu::worker_proto`.

use sift_gpu::shm::{GpuSlotState, GpuWorkerState};
use sift_gpu::worker_proto::{
    EnsureWorkerAction, SIFT_GPU_FAILED_RETRY_US, SIFT_GPU_SHM_WIRE_MAGIC, SIFT_GPU_START_WAIT_MS,
    WorkerIdleAction, ensure_worker_action, local_host_budget, resident_batch_cap,
    resident_out_off, result_fits_host_budget, result_total_bytes, slot_exit_should_lose,
    stage_page_len, status_has_data, worker_idle_action, worker_wire_limit,
};

#[test]
fn wire_limit_and_local_budget() {
    assert_eq!(SIFT_GPU_SHM_WIRE_MAGIC, 0x4750_5536);
    assert!(worker_wire_limit(0, 1 << 30) > 0);
    assert_eq!(worker_wire_limit(64 << 20, 1 << 30), 64 << 20);
    assert!(local_host_budget(0) > 0);
    assert!(local_host_budget(512 * 1024) >= local_host_budget(0));
}

#[test]
fn resident_batch_and_stage_paging() {
    let cap = resident_batch_cap(16);
    assert!(cap > 0);
    assert_eq!(resident_out_off(10, 16), 160);
    assert_eq!(stage_page_len(0, 1000, 0, 256), 256);
    assert_eq!(stage_page_len(900, 1000, 128, 256), 100);
    assert_eq!(stage_page_len(1000, 1000, 0, 256), 0);
}

#[test]
fn idle_and_ensure_worker_transitions() {
    assert_eq!(
        worker_idle_action(10_000_000, 0, false),
        WorkerIdleAction::Wait
    );
    assert_eq!(
        worker_idle_action(40_000_000, 0, false),
        WorkerIdleAction::ReleaseDevice
    );
    assert_eq!(
        worker_idle_action(40_000_000, 0, true),
        WorkerIdleAction::Wait
    );
    assert_eq!(
        worker_idle_action(700_000_000, 0, true),
        WorkerIdleAction::Exit
    );

    assert_eq!(
        ensure_worker_action(GpuWorkerState::Ready, true, 0, 100, 0),
        EnsureWorkerAction::Ready
    );
    assert_eq!(
        ensure_worker_action(GpuWorkerState::Stopped, false, 0, 100, 0),
        EnsureWorkerAction::ClaimAndRegister
    );
    assert_eq!(
        ensure_worker_action(GpuWorkerState::Starting, false, 0, 100, 10),
        EnsureWorkerAction::WaitSlice
    );
    assert_eq!(
        ensure_worker_action(
            GpuWorkerState::Starting,
            false,
            0,
            100,
            SIFT_GPU_START_WAIT_MS + 1
        ),
        EnsureWorkerAction::Timeout
    );
    assert_eq!(
        ensure_worker_action(GpuWorkerState::Failed, false, 500, 1_000, 0),
        EnsureWorkerAction::FailedCached
    );
    assert_eq!(
        ensure_worker_action(
            GpuWorkerState::Failed,
            false,
            0,
            SIFT_GPU_FAILED_RETRY_US + 100,
            0
        ),
        EnsureWorkerAction::ClaimAndRegister
    );
}

#[test]
fn exit_and_result_budget_checks() {
    assert!(slot_exit_should_lose(GpuSlotState::Running, true, false));
    assert!(!slot_exit_should_lose(GpuSlotState::Free, false, true));
    assert!(slot_exit_should_lose(GpuSlotState::Submitted, false, true));
    assert_eq!(result_total_bytes(100, 200, 4), 332);
    assert!(result_fits_host_budget(true, 10, 1_000_000));
    assert!(result_fits_host_budget(false, 1000, 1000));
    assert!(!result_fits_host_budget(false, 1000, 1001));
    assert!(status_has_data(0));
    assert!(status_has_data(10));
    assert!(!status_has_data(3));
}
