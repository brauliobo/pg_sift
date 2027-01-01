//! What the storage and the device agree on: the names of chunks, and which parts the device reads.
use crate::vk_types::SiftVkKey;

/// The name of a chunk. A part never changes, a rewrite gives it another generation, and TRUNCATE another relation file,
/// so a chunk that the device keeps under its name is never stale.
#[inline]
pub const fn sift_gpu_chunk_key(
    spc: u32,
    db: u32,
    rel: u64,
    part_id: u32,
    part_gen: u64,
    phys_col: u32,
    granule_id: u32,
) -> SiftVkKey {
    SiftVkKey { spc, db, rel, part_id, col_id: phys_col, part_gen, granule_id, flags: 0 }
}

/// Why the CPU reads a part of this level. It streams a part in object storage through the cache of the tier, so that
/// planning for the device never waits for a remote read.
pub const fn part_refusal(level: u8, is_remote: bool) -> Option<&'static str> {
    if level == 0 {
        Some("a level 0 part is read on the CPU")
    } else if is_remote {
        Some("a part in object storage is read on the CPU")
    } else {
        None
    }
}
