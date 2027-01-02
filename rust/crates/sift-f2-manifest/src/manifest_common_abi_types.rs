//! Pure-Rust C-ABI value types and constants extracted from `sift-pg-f2-storage` (`#![forbid(unsafe_code)]`).

/// C-ABI mirror of `SiftFsmSlabTable` header (`src/core/f2/meta.h`, 8 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CSiftFsmSlabTableHdr {
    pub nslabs: u32,
    pub chain: u32,
}

/// C-ABI mirror of `SiftTailCoarse` (`src/core/f2/meta.h`, 48 bytes).
pub use sift_f2_fsm::quarantine::TailCoarse as CSiftTailCoarse;

pub const SIFT_BLK_SCOPE: u32 = 11;

pub const SIFT_CDENT_FLAG_TAG_BYTE: u8 = 1 << 5;

pub const SIFT_FSM_PAGE_HDR_SIZE: usize = 24;

pub use sift_f2_fsm::wire::SiftFsmPageHeader as CSiftFsmPageHdr;
