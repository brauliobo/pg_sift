//! When the worker of the device starts, idles and ends, and what it takes.
use sift_gpu::shm::{GpuSlotState, GpuWorkerState};
use sift_gpu::worker_proto::{
    EnsureWorkerAction, SIFT_GPU_FAILED_RETRY_US, SIFT_GPU_START_WAIT_MS, WorkerIdleAction, ensure_worker_action,
    is_unanswered, local_host_budget, worker_idle_action, worker_wire_limit,
};

#[test]
fn wire_limit_and_local_budget() {
    assert!(worker_wire_limit(0, 1 << 30) > 0);
    assert_eq!(worker_wire_limit(64 << 20, 1 << 30), 64 << 20);
    assert!(local_host_budget(0) > 0);
    assert!(local_host_budget(512 * 1024) >= local_host_budget(0));
}

#[test]
fn idle_and_ensure_worker_transitions() {
    assert_eq!(worker_idle_action(10_000_000, 0, false), WorkerIdleAction::Wait);
    assert_eq!(worker_idle_action(40_000_000, 0, false), WorkerIdleAction::ReleaseDevice);
    assert_eq!(worker_idle_action(40_000_000, 0, true), WorkerIdleAction::Wait);
    assert_eq!(worker_idle_action(700_000_000, 0, true), WorkerIdleAction::Exit);

    assert_eq!(ensure_worker_action(GpuWorkerState::Ready, true, 0, 100, 0), EnsureWorkerAction::Ready);
    assert_eq!(ensure_worker_action(GpuWorkerState::Stopped, false, 0, 100, 0), EnsureWorkerAction::ClaimAndRegister);
    assert_eq!(ensure_worker_action(GpuWorkerState::Starting, false, 0, 100, 10), EnsureWorkerAction::WaitSlice);
    assert_eq!(
        ensure_worker_action(GpuWorkerState::Starting, false, 0, 100, SIFT_GPU_START_WAIT_MS + 1),
        EnsureWorkerAction::Timeout
    );
    assert_eq!(ensure_worker_action(GpuWorkerState::Failed, false, 500, 1_000, 0), EnsureWorkerAction::FailedCached);
    assert_eq!(
        ensure_worker_action(GpuWorkerState::Failed, false, 0, SIFT_GPU_FAILED_RETRY_US + 100, 0),
        EnsureWorkerAction::ClaimAndRegister
    );
}

#[test]
fn an_ending_worker_answers_the_jobs_it_has() {
    let waiting = [GpuSlotState::Submitted, GpuSlotState::Running, GpuSlotState::ReqPage, GpuSlotState::Page];
    assert!(waiting.into_iter().all(is_unanswered));
    assert!(![GpuSlotState::Free, GpuSlotState::Claimed, GpuSlotState::Done].into_iter().any(is_unanswered));
}
