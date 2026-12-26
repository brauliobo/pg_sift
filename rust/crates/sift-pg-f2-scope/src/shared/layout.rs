use super::*;

pub const F2_XELEM_COLS: usize = 16;

pub const MAP_REQ_CAP: usize = crate::consts::SIFT_AGG_MAX_KEYS * 2 + 1;

pub const TWO_MAX_KEYS: usize = 32;

pub const TWO_STAR_MAX_KEYS: usize = 8;

pub const TWO_STAR_MAX_DIMS: usize = 16;

pub const TWO_STAR_MAX_PAY: usize = 16;

pub const TWO_MAX_AGGS: usize = 64;

pub const TWO_XELEM_COLS: usize = 16;

pub type FeedSlotFn = unsafe extern "C" fn(*mut c_void, u32) -> bool;

pub type ReleaseSlotFn = unsafe extern "C" fn(*mut c_void, u32);

pub type MayFeedFn = unsafe extern "C" fn(*mut c_void) -> bool;

pub type FallbackItemFn = unsafe extern "C" fn(*mut c_void, u32);

pub type Phase1Fn = unsafe extern "C" fn(
    *mut c_void,
    c_int,
    u32,
    u32,
    *mut sift_pg_core::sys::runtime::shm_par::CShmArena,
    *mut u32,
    *mut sift_pg_core::sys::runtime::shm_par::CShmErr,
) -> bool;

pub type PrepareFn = unsafe extern "C" fn(
    *mut c_void,
    c_int,
    *mut sift_pg_core::sys::runtime::shm_par::CShmErr,
) -> bool;

pub type SealFn = unsafe extern "C" fn(
    *mut c_void,
    *mut u32,
    *mut sift_pg_core::sys::runtime::shm_par::CShmErr,
) -> bool;

pub type Phase2Fn = unsafe extern "C" fn(
    *mut c_void,
    c_int,
    u32,
    *mut sift_pg_core::sys::runtime::shm_par::CShmArena,
    *mut sift_pg_core::sys::runtime::shm_par::CShmErr,
) -> bool;

pub type FinishFn = unsafe extern "C" fn(*mut c_void);

pub type OverflowDrainFn = unsafe extern "C" fn(*mut c_void, *const CParRange, u32);
