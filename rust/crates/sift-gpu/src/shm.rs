//! What a session and the worker of the device share: 8 slots, each with a page through which a job and its answer go.
use crate::wire::{CHUNK_BYTES, DEAD_BYTES, GRANULE_BYTES};

pub const SIFT_GPU_SLOTS: usize = 8;
pub const SIFT_GPU_STAGE_BYTES: usize = 4 << 20;
pub(crate) const SIFT_GPU_RELEASE_US: u64 = 15_000_000;
pub(crate) const SIFT_GPU_IDLE_US: u64 = 60_000_000;

/// The bytes of a granule and its columns on the way to the worker, without those of the chunks.
#[inline]
pub const fn wire_gran_meta(ncols: usize, has_dead: bool) -> u64 {
    (GRANULE_BYTES + ncols * CHUNK_BYTES + if has_dead { DEAD_BYTES } else { 0 }) as u64
}

/// The bytes of a program and its constants on the way to the worker.
#[inline]
pub const fn wire_job_overhead(nops: u32, npool: u32) -> u64 {
    let ops_b = ((nops as u64) * 32 + 7) & !7;
    let pool_b = ((npool as u64) * 4 + 7) & !7;
    ops_b + pool_b
}

/// What the worker is doing.
#[repr(u32)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
pub enum GpuWorkerState {
    #[default]
    Stopped = 0,
    Starting = 1,
    Ready = 2,
    Failed = 3,
    Stopping = 4,
}

/// Whose turn it is in a slot.
#[repr(u32)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
pub enum GpuSlotState {
    #[default]
    Free = 0,
    /// A session writes its job.
    Claimed = 1,
    /// The worker has not seen the job yet.
    Submitted = 2,
    Running = 3,
    /// The worker waits for the next page of the job.
    ReqPage = 4,
    /// The session reads a page of the answer, and more follow.
    Page = 5,
    /// The session reads the last page.
    Done = 6,
}
