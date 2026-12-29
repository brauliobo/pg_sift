//! Shared Format 2.0–2.5 wire helpers, 40-byte order-preserving key bounds,
//! `SiftL0Bounds`, varint/zigzag codecs, TID utilities, and MVCC visibility traits.

pub use sift_abi::format::{SIFT_KEY_DESC, SIFT_KEY_NULLS_FIRST};
use sift_host::SiftError;

/// Order-preserving partition/row key bound width (`SIFT_BOUND_BYTES`).
pub use sift_abi::format::SIFT_BOUND_BYTES;
/// Maximum integer key components encoded inside a 40-byte bound (`SIFT_BOUND_COMPS`).
pub use sift_abi::format::SIFT_BOUND_COMPS;
/// Maximum payload bytes inside a `SiftBound` (`SIFT_BOUND_PAYLOAD`).
pub use sift_abi::format::SIFT_BOUND_PAYLOAD;
/// Maximum number of sort columns in `key_order` (`SIFT_KEY_ORDER_MAX`).
pub use sift_abi::format::SIFT_KEY_ORDER_MAX;
/// Maximum 48-bit packed TID (`SIFT_BOUND_TID_MAX`).
pub(crate) use sift_abi::range::SIFT_BOUND_TID_MAX;

/// Sentinel invalid PostgreSQL `BlockNumber`.
pub const INVALID_BLOCK_NO: u32 = u32::MAX;
/// First normal `TransactionId`.
pub use sift_abi::pg::FIRST_NORMAL_XID;
/// Frozen `TransactionId` (always visible / settled).
pub use sift_abi::pg::FROZEN_XID;
/// Sentinel invalid 32-bit `TransactionId`.
pub use sift_abi::pg::INVALID_XID;
/// Sentinel invalid 64-bit `FullTransactionId`.
pub const INVALID_FULL_XID: u64 = 0;

#[inline]
pub const fn xid_is_valid(xid: u32) -> bool {
    xid != INVALID_XID
}

pub use sift_abi::xid::xid_is_normal;

/// Packs `(block, offset)` into a 48-bit TID (`(block << 16) | offset`).
#[inline]
pub const fn pack_tid(block: u32, offset: u16) -> u64 {
    ((block as u64) << 16) | (offset as u64)
}

/// Extracts the 32-bit heap block number from a packed 48-bit TID.
#[inline]
pub const fn tid_block(tid: u64) -> u32 {
    ((tid & SIFT_BOUND_TID_MAX) >> 16) as u32
}

/// Extracts the 16-bit item offset from a packed 48-bit TID.
#[inline]
pub const fn tid_offset(tid: u64) -> u16 {
    (tid & 0xFFFF) as u16
}

/// Single-bit 64-bit Bloom signature for the heap block of `tid` (`sift_tid_block_bit`).
#[inline]
pub const fn tid_block_bit(tid: u64) -> u64 {
    let blk = tid_block(tid) as u64;
    let h = blk.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 58;
    1u64 << (h & 63)
}

/// MurmurHash3 64-bit finalizer (`sift_fmix64`).
pub use sift_abi::hash::fmix64;

/// Rounds `n` up to the next multiple of 8 (`MAXALIGN`).
pub use sift_abi::align::align8 as maxalign;

/// Rounds `n` up to the next multiple of 4.
pub use sift_abi::align::align4;

/// Zigzag-encodes a signed 64-bit integer (`sift_zigzag`).
pub use sift_abi::varint::zigzag;

/// Decodes a zigzag-encoded unsigned 64-bit integer (`sift_unzigzag`).
pub use sift_abi::varint::unzigzag;

/// Appends an unsigned LEB128 varint matching `sift_col_put_varint`.
pub use sift_abi::varint::put_varint;

pub(crate) use sift_abi::bytes::{
    put_u16_at as put_u16, put_u32_at as put_u32, put_u64_at as put_u64,
};

#[inline]
pub(crate) fn read_u16(buf: &[u8], off: usize) -> Result<u16, SiftError> {
    sift_abi::bytes::try_u16_at(buf, off).ok_or_else(|| {
        SiftError::corrupt_data("sift: truncated u16")
            .with_detail(format!("off={off}, len={}", buf.len()))
    })
}

#[inline]
pub(crate) fn read_u32(buf: &[u8], off: usize) -> Result<u32, SiftError> {
    sift_abi::bytes::try_u32_at(buf, off).ok_or_else(|| {
        SiftError::corrupt_data("sift: truncated u32")
            .with_detail(format!("off={off}, len={}", buf.len()))
    })
}

#[inline]
pub(crate) fn read_u64(buf: &[u8], off: usize) -> Result<u64, SiftError> {
    sift_abi::bytes::try_u64_at(buf, off).ok_or_else(|| {
        SiftError::corrupt_data("sift: truncated u64")
            .with_detail(format!("off={off}, len={}", buf.len()))
    })
}
