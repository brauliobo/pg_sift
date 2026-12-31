//! Blocked Bloom filters: all bits of a key lie in one block.

use crate::f2::storage::l0::uniq::{
    SIFT_FIB64, SIFT_FOLD64, SIFT_UNIQ_BLOOM_BLOCK_BITS, SIFT_UNIQ_BLOOM_MAX_BYTES, SIFT_UNIQ_BLOOM_PROBES, sift_fmix64,
};

pub(crate) type Block = [u64; 8];

const fn bit(bits: u64, probe: usize) -> (usize, u64) {
    let at = (bits >> (9 * probe)) & 511;
    ((at >> 6) as usize, 1 << (at & 63))
}

pub(super) fn put(block: &mut Block, bits: u64, probes: usize) {
    (0..probes).map(|probe| bit(bits, probe)).for_each(|(word, mask)| block[word] |= mask);
}

pub(super) fn has(block: &Block, bits: u64, probes: usize) -> bool {
    (0..probes).map(|probe| bit(bits, probe)).all(|(word, mask)| block[word] & mask != 0)
}

/// The block of a tag among `blocks`, and its bits there.
fn tag_place(tag: u32, blocks: usize) -> (usize, u64) {
    let hash = sift_fmix64(u64::from(tag).wrapping_mul(SIFT_FIB64));
    ((((hash & 0xffff_ffff) * blocks as u64) >> 32) as usize, sift_fmix64(hash ^ SIFT_FOLD64))
}

/// What the filters of parts keep of a key.
pub(crate) const fn tag(fingerprint: u64) -> u32 {
    let tag = (fingerprint >> 32) as u32;
    if tag != 0 { tag } else { 1 }
}

pub(crate) fn put_tag(blocks: &mut [Block], tag: u32) {
    let (at, bits) = tag_place(tag, blocks.len());
    put(&mut blocks[at], bits, SIFT_UNIQ_BLOOM_PROBES);
}

pub(super) fn has_tag(blocks: &[Block], tag: u32) -> bool {
    let (at, bits) = tag_place(tag, blocks.len());
    blocks.get(at).is_some_and(|block| has(block, bits, SIFT_UNIQ_BLOOM_PROBES))
}

/// How many blocks a filter for `keys` has.
pub(crate) fn blocks_for(keys: u32, bits_per_key: u32) -> usize {
    let blocks = (u64::from(keys) * u64::from(bits_per_key)).div_ceil(SIFT_UNIQ_BLOOM_BLOCK_BITS);
    (blocks as usize).clamp(1, SIFT_UNIQ_BLOOM_MAX_BYTES / size_of::<Block>())
}
