use crate::sys::runtime::shm_par::{CShmArena, CShmErr};
use core::ffi::{c_int, c_void};
pub type FeedSlotFn = unsafe extern "C" fn(*mut c_void, u32) -> bool;
pub type ReleaseSlotFn = unsafe extern "C" fn(*mut c_void, u32);
pub type MayFeedFn = unsafe extern "C" fn(*mut c_void) -> bool;
pub type FallbackItemFn = unsafe extern "C" fn(*mut c_void, u32);
pub type Phase1Fn = unsafe extern "C" fn(*mut c_void, c_int, u32, u32, *mut CShmArena, *mut u32, *mut CShmErr) -> bool;
pub type PrepareFn = unsafe extern "C" fn(*mut c_void, c_int, *mut CShmErr) -> bool;
pub type SealFn = unsafe extern "C" fn(*mut c_void, *mut u32, *mut CShmErr) -> bool;
pub type Phase2Fn = unsafe extern "C" fn(*mut c_void, c_int, u32, *mut CShmArena, *mut CShmErr) -> bool;
pub type FinishFn = unsafe extern "C" fn(*mut c_void);
pub type OverflowDrainFn = unsafe extern "C" fn(*mut c_void, *const CParRange, u32);
/// C-ABI mirror of `SiftParThreadArenas` in `postgres/include/core/scan_types.h`.
#[repr(C, align(128))]
#[derive(Debug)]
pub struct CParThreadArenas {
    pub scratch: CShmArena,
    pub state: CShmArena,
    pub work: CShmArena,
}
/// C-ABI mirror of `SiftParArenas` in `postgres/include/core/scan_types.h`.
#[repr(C)]
#[derive(Debug)]
pub struct CParArenas {
    pub n: u32,
    pub w: [CParThreadArenas; sift_pg_base::abi::consts::SIFT_PAR_MAX_THREADS],
}
impl CParArenas {
    pub const LEADER: usize = 0;
}
/// C-ABI mirror of `SiftParRange` in `postgres/include/core/scan_types.h`.
#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct CParRange {
    pub lo: u32,
    pub hi: u32,
}
/// C-ABI mirror of `SiftParCfg` in `postgres/include/core/scan_types.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CParCfg {
    pub mode: u32,
    pub nthreads: u32,
    pub items: u32,
    pub ring_slots: u32,
}
/// C-ABI mirror of `SiftParOps` in `postgres/include/core/scan_types.h`.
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
