//! Visibility-map dirty-block set (`vacuum/vm.{h,c}`) and hoisted sparse VACUUM
//! discovery + hash-bucket ordered `SEC_TID_HASH` probing (`vac_sparse.{h,c}`).

pub const SIFT_VM_BLOCKS_PER_WORD: u32 = 32;
pub const SIFT_VM_ALL_VISIBLE_BITS: u64 = 0x5555_5555_5555_5555;

/// 64-bit Bloom bit for a heap block (`sift_vm_blk_bit`).
#[inline]
pub const fn vm_blk_bit(blk: u32) -> u64 {
    1u64 << (((blk as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15)) >> 58)
}

// ---------------------------------------------------------------------------
// Hoisted Global Sparse VACUUM (`vac_sparse.{h,c}`)
// ---------------------------------------------------------------------------
