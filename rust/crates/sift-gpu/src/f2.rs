//! Format 2.0–2.5 GPU bridge: chunk cache keys (`SiftVkKey`), part/granule
//! snapshot eligibility, 8192-row dead-row bitmaps, zstd-to-raw host unwrapper,
//! and VRAM-bounded LRU chunk cache (`src/col/f2/gpu/{chunk,dead,plan,unwrap}.*`).

use crate::vk_types::{SIFT_VK_RETRY_WORDS, SiftVkKey};

/// Constructs an immutable [`SiftVkKey`] (`sift_gpu_chunk_key`).
///
/// A part is immutable, a rewrite bumps `part_gen`, and TRUNCATE allocates a new
/// `rel` filenode — so a cached chunk keyed by `SiftVkKey` is never stale.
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
    SiftVkKey {
        spc,
        db,
        rel,
        part_id,
        col_id: phys_col,
        part_gen,
        granule_id,
        flags: 0,
    }
}

/// 1024-byte (`128 * u64`) dead-row bitmap for one 8192-row Format 2 granule
/// combining deletion vectors and pending deletes (`col/f2/gpu/dead.{h,c}`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DeadRowMask {
    pub words: [u64; SIFT_VK_RETRY_WORDS],
}

impl Default for DeadRowMask {
    fn default() -> Self {
        Self::EMPTY
    }
}

impl DeadRowMask {
    pub const EMPTY: Self = Self {
        words: [0u64; SIFT_VK_RETRY_WORDS],
    };

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.words.iter().all(|&w| w == 0)
    }
}
