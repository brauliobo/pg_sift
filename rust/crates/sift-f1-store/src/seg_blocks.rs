#![forbid(unsafe_code)]

//! Format 1 segment auxiliary blocks: `MRR1` mirror, `COLV` version vectors, and `LST1` leaf stats.

/// Exact multiplicative hash matching `seg_mirror_sum` in `src/col/f1/seg/mirror.c`.
pub fn seg_mirror_sum(data: &[u8]) -> u64 {
    let mut h = 0xCBF2_9CE4_8422_2325u64;
    let chunks = data.chunks_exact(8);
    let rem = chunks.remainder();
    for c in chunks {
        let w = u64::from_le_bytes([c[0], c[1], c[2], c[3], c[4], c[5], c[6], c[7]]);
        h = (h ^ w).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        h ^= h >> 29;
    }
    let mut tail = [0u8; 8];
    tail[..rem.len()].copy_from_slice(rem);
    let w = u64::from_le_bytes(tail);
    (h ^ w).wrapping_mul(0x9E37_79B9_7F4A_7C15)
}

// ============================================================================
// Version vector codec (`COLV`, `src/col/f1/ver.c`)
// ============================================================================
