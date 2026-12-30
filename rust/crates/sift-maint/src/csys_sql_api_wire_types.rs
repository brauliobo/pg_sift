//! Pure-Rust C-ABI wire types and constants extracted from `sift-pg-runtime` (`#![forbid(unsafe_code)]`).

pub const SPC_AM: usize = 0;

pub const SPC_RELATION_BLOCKS: usize = 1;

pub const SPC_HIGH_WATER: usize = 2;

pub const SPC_USED_BLOCKS: usize = 3;

pub const SPC_FREE_BLOCKS: usize = 4;

pub const SPC_REUSABLE_BLOCKS: usize = 5;

pub const SPC_PENDING_BLOCKS: usize = 6;

pub const SPC_FREE_EXTENTS: usize = 7;

pub const SPC_LARGEST_FREE_EXTENT: usize = 8;

pub const SPC_PARTS: usize = 9;

pub const SPC_ROWS: usize = 10;

pub const SPC_DEAD_ROWS: usize = 11;

pub const SPC_BYTES: usize = 12;

pub const SPC_MAINTENANCE_BUSY: usize = 13;

pub const SPC_LAST_SHRINK: usize = 14;

pub const SPC_SHRINK_BLOCKED_BY: usize = 15;

pub const SPC_VBLOCKS_LEFT: usize = 16;

pub const SPC_TAIL_BLOCKS: usize = 17;

pub const SPC_NCOLS: usize = 18;
