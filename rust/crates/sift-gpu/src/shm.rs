//! 8-slot 4 MiB DSM bgworker protocol (`SiftGpuShm`) mirroring
//! `src/agg/gpu/scan.h` and `src/agg/gpu/slot.{h,c}`.
//!
//! Uses safe `AtomicU64` (`gen << 32 | state`) CAS transitions and exact
//! backend/worker cancellation handshake so neither side leaks a slot.

pub const SIFT_GPU_SHM_VERSION: u32 = 8;
pub const SIFT_GPU_SLOTS: usize = 8;
pub const SIFT_GPU_STAGE_BYTES: usize = 4 << 20;
pub(crate) const SIFT_GPU_RELEASE_US: u64 = 15_000_000;
pub(crate) const SIFT_GPU_IDLE_US: u64 = 60_000_000;
pub const SIFT_GPU_STALE_US: u64 = 10_000_000;
pub const SIFT_GPU_NOT_THERE: u64 = u64::MAX;

/// Wire size of `SiftGpuWireGran` (80 B) + `ncols * SiftGpuWireChunk` (88 B) + optional dead bitmap (1024 B).
#[inline]
pub const fn wire_gran_meta(ncols: u32, has_dead: bool) -> u64 {
    80 + (ncols as u64) * 88 + if has_dead { 1024 } else { 0 }
}

/// Wire size of ops (`nops * 32`) + constant pool (`npool * 4`), 8-byte aligned.
#[inline]
pub const fn wire_job_overhead(nops: u32, npool: u32) -> u64 {
    let ops_b = ((nops as u64) * 32 + 7) & !7;
    let pool_b = ((npool as u64) * 4 + 7) & !7;
    ops_b + pool_b
}

/// Persistent GPU background worker lifecycle state (`SiftGpuWorkerState`).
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

impl GpuWorkerState {
    pub const fn from_u32(v: u32) -> Self {
        match v {
            1 => Self::Starting,
            2 => Self::Ready,
            3 => Self::Failed,
            4 => Self::Stopping,
            _ => Self::Stopped,
        }
    }
}

/// State of one DSM slot (`SiftGpuSlotState`).
#[repr(u32)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
pub enum GpuSlotState {
    #[default]
    Free = 0,
    Claimed = 1,
    Submitted = 2,
    Running = 3,
    ReqPage = 4,
    Page = 5,
    Done = 6,
}

impl GpuSlotState {
    pub const fn from_u32(v: u32) -> Self {
        match v {
            1 => Self::Claimed,
            2 => Self::Submitted,
            3 => Self::Running,
            4 => Self::ReqPage,
            5 => Self::Page,
            6 => Self::Done,
            _ => Self::Free,
        }
    }
}

#[inline]
pub const fn pack_slot_word(slot_gen: u32, st: GpuSlotState) -> u64 {
    ((slot_gen as u64) << 32) | (st as u64)
}

#[inline]
pub const fn slot_word_gen(word: u64) -> u32 {
    (word >> 32) as u32
}

#[inline]
pub const fn slot_word_state(word: u64) -> GpuSlotState {
    GpuSlotState::from_u32(word as u32)
}
