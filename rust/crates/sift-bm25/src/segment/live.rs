use crate::SIFT_BLKS_PER_SB;
use crate::varint::fnv1a_32;

/// Persisted dirty-block bound override entry (`SiftLive2BoundEntry`),
/// sorted strictly by `(post_off, sb)`.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Ord, PartialOrd)]
pub struct Live2BoundEntry {
    pub post_off: u64,
    pub sb: u32,
    pub pad: u32,
    pub blk: [u8; SIFT_BLKS_PER_SB],
}

impl Live2BoundEntry {
    pub const WIRE_SIZE: usize = (16 + SIFT_BLKS_PER_SB).next_multiple_of(8);

    pub fn to_le_bytes(self) -> [u8; Self::WIRE_SIZE] {
        let mut out = [0u8; Self::WIRE_SIZE];
        out[0..8].copy_from_slice(&self.post_off.to_le_bytes());
        out[8..12].copy_from_slice(&self.sb.to_le_bytes());
        out[12..16].copy_from_slice(&self.pad.to_le_bytes());
        out[16..16 + SIFT_BLKS_PER_SB].copy_from_slice(&self.blk);
        out
    }

    pub fn from_le_bytes(src: [u8; Self::WIRE_SIZE]) -> Self {
        let mut blk = [0u8; SIFT_BLKS_PER_SB];
        blk.copy_from_slice(&src[16..16 + SIFT_BLKS_PER_SB]);
        Self {
            post_off: u64::from_le_bytes([src[0], src[1], src[2], src[3], src[4], src[5], src[6], src[7]]),
            sb: u32::from_le_bytes([src[8], src[9], src[10], src[11]]),
            pad: u32::from_le_bytes([src[12], src[13], src[14], src[15]]),
            blk,
        }
    }
}

/// Computes the exact FNV-1a 32-bit checksum over serialized `Live2BoundEntry` bytes
/// (`sift_live2_bounds_checksum`).
pub fn live2_bounds_checksum(entries: &[Live2BoundEntry]) -> u32 {
    let mut raw = Vec::with_capacity(entries.len() * Live2BoundEntry::WIRE_SIZE);
    for e in entries {
        raw.extend_from_slice(&e.to_le_bytes());
    }
    fnv1a_32(&raw)
}
