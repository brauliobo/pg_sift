use super::*;
/// Exact C-ABI mirror of `SiftParThreadArenas` in `src/core/scan_types.h`.
#[repr(C, align(128))]
#[derive(Debug)]
pub struct CParThreadArenas {
    pub scratch: sift_pg_core::sys::runtime::shm_par::CShmArena,
    pub state: sift_pg_core::sys::runtime::shm_par::CShmArena,
    pub work: sift_pg_core::sys::runtime::shm_par::CShmArena,
}
/// Exact C-ABI mirror of `SiftParArenas` in `src/core/scan_types.h`.
#[repr(C)]
#[derive(Debug)]
pub struct CParArenas {
    pub n: u32,
    pub w: [CParThreadArenas; sift_pg_base::abi::consts::SIFT_PAR_MAX_THREADS],
}
/// Exact C-ABI mirror of `SiftParRange` in `src/core/scan_types.h`.
#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct CParRange {
    pub lo: u32,
    pub hi: u32,
}
/// How a parallel job ended.
#[derive(Copy, Clone, Debug)]
pub enum ParEnd {
    Whole,
    /// The memory was too small, and the job did the rest with one thread.
    Drained,
    /// A thread could not go on.
    Refused(sift_pg_core::sys::runtime::shm_par::CShmErr),
}
/// Exact C-ABI mirror of `SiftParCfg` in `src/core/scan_types.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CParCfg {
    pub mode: u32,
    pub nthreads: u32,
    pub items: u32,
    pub ring_slots: u32,
}
/// Exact C-ABI mirror of `SiftParOps` in `src/core/scan_types.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CParOps {
    pub feed_slot: Option<FeedSlotFn>,
    pub release_slot: Option<ReleaseSlotFn>,
    pub may_feed: Option<MayFeedFn>,
    pub release_emits: bool,
    pub fallback_item: Option<FallbackItemFn>,
    pub phase1: Option<Phase1Fn>,
    pub prepare: Option<PrepareFn>,
    pub seal: Option<SealFn>,
    pub phase2: Option<Phase2Fn>,
    pub finish: Option<FinishFn>,
    pub overflow_drain: Option<OverflowDrainFn>,
}
pub type SiftParJobFn = unsafe extern "C" fn(worker: c_int, ctx: *mut c_void);
pub type SiftParStopFn = unsafe extern "C" fn(ctx: *mut c_void);
