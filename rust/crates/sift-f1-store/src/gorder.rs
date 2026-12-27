#![forbid(unsafe_code)]

//! Format 1 global order blocks (`COGD` versions `1..=6`).
//!
//! Mirrors `src/col/f1/gorder/{gorder.h,gorder.c,seek.c,read.c,text.c}`:
//! - v1 (`SIFT_CGORD_VERSION = 1`): plain sorted `(key, addr)` chunks (1024 or fine 512 minor 30),
//!   ends-only minor 40 (`head`, `vtotal`), gap-packed addresses (`SIFT_CGORD_GAPS` minor 38).
//! - v2 (`SIFT_CGORD_VERSION_GROUP = 2`): grouped by `(group, key, addr)` with 24-byte
//!   `SiftCGOrdGrp` table, `SIFT_CGORD_GRP_PACKED` packed table, and `SIFT_CGORD_POS` chunks.
//! - v3 (`SIFT_CGORD_VERSION_TEXT = 3`): text rank order + front-coded 16-string blocks.
//! - v4 (`SIFT_CGORD_VERSION_COMPACT = 4`): compact quantized buckets (`SIFT_CGORD_COMPACT` minor 41).
//! - v5 (`SIFT_CGORD_VERSION_TEXTPERM = 5`): text rank permutation (bit-packed dict codes minor 42).
//! - ver 6 (`SIFT_CGORD_VERSION_GROUPQ = 6`): grouped + compact quantized chunks with anchors.
//! - Seekable 32-entry sub-blocks (`SIFT_CGORD_SEEK` minor 44) across any version.

pub(crate) const SIFT_CGORD_RUNS_SHIFT: u32 = 16;

#[inline]
pub const fn cgord_anchors(pad: u32) -> u32 {
    (pad >> SIFT_CGORD_RUNS_SHIFT) & 0xFF
}

// ============================================================================
// High-level COGD Block Builder & Reader (ver 1..6)
// ============================================================================
