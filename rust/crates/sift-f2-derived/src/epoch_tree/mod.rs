//! CoW `EpochTree` (`PGE3`, Format 2.5 bit 59) and legacy epoch chains (`PGE1`/`PGE2`)
//! matching `src/col/f2/derived/ledger_epochs.c`.
//!
//! Eliminates the `rc18-1` multi-partition `EpochTree` corruption bug by construction
//! (Blueprint Section 3.2): EVERY layout fence, binary search, range scan, and leaf
//! monotonicity validator operates strictly on `EpochKey { part_id: u32, src_gen: u64 }`
//! and `SortedEpochs<'_>`, making single-`src_gen` ordering errors a compile-time error.

use sift_f2_wire::epoch_wire::{SiftDerivedEpoch, SiftDerivedWatermark};

use crate::record::INVALID_BLOCK_NUMBER;

/// Byte size of inline epochs inside a directory root page (0 if stored out-of-line).
#[inline]
pub(crate) const fn inline_epoch_bytes(mark: &SiftDerivedWatermark) -> usize {
    if mark.head != INVALID_BLOCK_NUMBER {
        0
    } else {
        (mark.count as usize) * SiftDerivedEpoch::WIRE_SIZE
    }
}
