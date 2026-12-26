//! C-ABI data shared by the aggregate planner and `sift-ffi` (sys root nan fold).

use core::sync::atomic::AtomicU8;

pub const SIFT_NAN_NOPS: usize = 4;

/// Per-op bitmask indicating when `prev + next` keeps `next` (`src/core/nan_fold.h`).
#[unsafe(no_mangle)]
pub static sift_nan_next: [AtomicU8; SIFT_NAN_NOPS] =
    [const { core::sync::atomic::AtomicU8::new(0) }; SIFT_NAN_NOPS];
