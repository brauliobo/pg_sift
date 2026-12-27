/// Default VACUUM truncation thresholds (`src/core/f1/space/space.c`).
pub const TRUNCATE_MIN_BLOCKS: u32 = 1000;
pub const TRUNCATE_FRACTION: u32 = 16;

/// Returns whether reclaiming `blocks` from a relation of `nblocks` is worthwhile.
#[inline]
pub const fn space_worth(blocks: u64, nblocks: u32) -> bool {
    blocks >= TRUNCATE_MIN_BLOCKS as u64
        || blocks.saturating_mul(TRUNCATE_FRACTION as u64) >= nblocks as u64
}
