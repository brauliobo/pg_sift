//! C-ABI data shared by the aggregate planner and `sift-ffi` (sys shm maint).

pub const SIFT_MAINT_OUTCOMES: usize = 7;

pub const SIFT_MAINT_DEFER_STARVE_US: i64 = 300 * 1_000_000;

pub const SIFT_SLOT_QUEUED: u8 = 1;

pub const MAINT_TIER_P2: u32 = sift_pg_base::abi::consts::SIFT_TIER_P2 as u32;
pub use MAINT_TIER_P2 as SIFT_TIER_P2;
