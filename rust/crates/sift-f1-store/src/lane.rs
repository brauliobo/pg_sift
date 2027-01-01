//! The lanes of a write buffer: the page chains that its writers fill side by side.

use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_host::pg_consts::SIFT_LANES;

/// The open write buffer of an index, as a writer keeps it.
#[derive(Debug, Default)]
pub struct OpenLanes {
    pub generation: u64,
    pub header_blk: u32,
    pub format: u16,
    pub tails: [u32; SIFT_LANES],
}

/// Where a reader is in the lanes of a write buffer, one lane after the other.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct LaneCursor {
    heads: [u32; SIFT_LANES],
    lane: u32,
    next: u32,
    block: u32,
}

impl LaneCursor {
    #[must_use]
    pub const fn new(heads: [u32; SIFT_LANES]) -> Self {
        Self { heads, lane: 0, next: INVALID_BLOCK_NUMBER, block: 0 }
    }

    /// The first page of each lane, `INVALID_BLOCK_NUMBER` for one that is not known.
    #[must_use]
    pub const fn heads(&self) -> &[u32; SIFT_LANES] {
        &self.heads
    }

    /// Reads only the chain that starts at `block` from here on.
    pub const fn follow(&mut self, block: u32) {
        self.lane = SIFT_LANES as u32;
        self.next = block;
    }

    /// The page to read next, `None` after the last lane.
    pub fn next_block(&mut self) -> Option<u32> {
        while self.next == INVALID_BLOCK_NUMBER {
            self.next = *self.heads.get(self.lane as usize)?;
            self.lane += 1;
        }
        Some(self.next)
    }

    /// Notes that the page `block` was read, and the page its header names as the next one.
    pub const fn passed(&mut self, block: u32, next: u32) {
        self.block = block;
        self.next = next;
    }

    /// The page read last.
    #[must_use]
    pub const fn block(&self) -> u32 {
        self.block
    }

    /// Whether the lane goes on after the page read last.
    #[must_use]
    pub const fn has_next(&self) -> bool {
        self.next != INVALID_BLOCK_NUMBER
    }
}
