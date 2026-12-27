//! Row-state sentinel constants (`src/table/f2/row/state.h`).

/// Sentinel successor TID meaning a row moved to another partition (`SIFT_MOVED_PARTITIONS_TID`).
pub const SIFT_MOVED_PARTITIONS_TID: u64 = (0xFFFF_FFFF_u64 << 16) | 0xFFFD;
