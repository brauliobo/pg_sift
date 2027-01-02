//! Pure-Rust C-ABI value types and constants extracted from `sift-pg-f2-storage` (`#![forbid(unsafe_code)]`).

use core::mem::size_of;

/// C-ABI mirror of `SiftCompactLineageDict` (`src/col/f2/f2.h`, 16 bytes).
pub use crate::digest::CompactLineageDict as CSiftCompactLineageDict;

/// C-ABI mirror of `SiftTransformPart` (`src/col/f2/journal.h`, 48 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftTransformPart {
    pub r#gen: u64,
    pub rows: u64,
    pub ndead: u64,
    pub dv_gen: u64,
    pub delta_digest: u64,
    pub ngranules: u32,
    pub flags: u32,
}

const _: () = assert!(size_of::<CSiftTransformPart>() == 48);

/// C-ABI mirror of `SiftTransformRun` (`src/col/f2/journal.h`, 24 bytes).
pub use sift_f2_wire::transform_log::SiftTransformRun as CSiftTransformRun;
