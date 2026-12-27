#![forbid(unsafe_code)]

//! Format-neutral column source traits & scan data structures (`src/col/api/source.h`).

/// Source open flags (`SIFT_COLO_*` in `src/col/api/source.h`).
pub const SIFT_COLO_NOWBUF: u32 = 0x0001;
pub const SIFT_COLO_POINTS: u32 = 0x0010;
pub const SIFT_COLO_POINT_TIDS: u32 = 0x0020;
pub const SIFT_COLO_POINT_LAZY: u32 = 0x0080;
