//! Safe write-buffer facet ordering record codec and cutoff dispatch
//! (`src/bm25/facet/buffer.c`).

use crate::{SIFT_MAX_TERM_BYTES, SIFT_SB_SHIFT};

/// Packs a heap `(block, offset)` pair into a `SiftKey` (`sift_key_from_tid`).
#[inline]
#[must_use]
pub const fn facet_buf_key(blk: u32, off: u16) -> u64 {
    ((blk as u64) << 16) | (off as u64)
}

/// Superblock number of a `SiftKey` (`sift_block_sb(sift_key_block(key))`).
#[inline]
#[must_use]
pub const fn facet_buf_key_sb(key: u64) -> u32 {
    ((key >> 16) as u32) >> SIFT_SB_SHIFT
}

/// Encodes a write-buffer document for ordered spooling if its superblock is at or past
/// `cutoff`, writing `[be64(key) || term]` into `dst` and returning `Some(8 + term.len())`.
/// Returns `None` when `sb < cutoff` (caller visits immediately).
#[must_use]
pub fn facet_buf_encode_rec(
    blk: u32,
    off: u16,
    term: &[u8],
    cutoff: u32,
    dst: &mut [u8],
) -> (u64, Option<usize>) {
    let key = facet_buf_key(blk, off);
    if facet_buf_key_sb(key) < cutoff {
        return (key, None);
    }
    let total = 8 + term.len();
    if term.len() > SIFT_MAX_TERM_BYTES || dst.len() < total {
        return (key, None);
    }
    dst[..8].copy_from_slice(&key.to_be_bytes());
    dst[8..total].copy_from_slice(term);
    (key, Some(total))
}

/// Decodes one `[be64(key) || term]` record from `tuplesort`, returning `Some((key, term))`
/// when `sb < cutoff`, or `None` when `sb >= cutoff` (stop draining for this chunk).
#[must_use]
pub fn facet_buf_decode_rec(rec: &[u8], cutoff: u32) -> Option<(u64, &[u8])> {
    if rec.len() < 8 {
        return None;
    }
    let mut kb = [0u8; 8];
    kb.copy_from_slice(&rec[..8]);
    let key = u64::from_be_bytes(kb);
    if facet_buf_key_sb(key) >= cutoff {
        return None;
    }
    Some((key, &rec[8..]))
}

/// Clamps the facet buffer tuplesort workMem in kB (`Min(256, kb)`).
#[inline]
#[must_use]
pub const fn facet_buf_sort_kb(kb: i32) -> i32 {
    if kb < 256 { kb } else { 256 }
}
