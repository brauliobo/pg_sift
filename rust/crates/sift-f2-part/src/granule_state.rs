//! `SEC_GRANULE_STATE` (`0x021A`, `GST1` ver 1/2), per-granule visibility /
//! liveness bitmaps (`vis.{h,c}`), and deletion-vector join helpers (`dv_join.{h,c}`).

use sift_host::SiftError;

use crate::{corrupt, le};

pub const SIFT_GRANULE_STATE_MAGIC: u32 = 0x4753_5431; // "GST1"
pub const SIFT_GRANULE_STATE_VERSION_LEGACY: u16 = 1;
pub const SIFT_GRANULE_STATE_VERSION: u16 = 2;

pub const SIFT_GSTATE_HDR_FOLDED: u16 = 1u16 << 0;
pub(crate) const SIFT_GSTATE_HDR_APPLIED: u16 = 1u16 << 1;
pub const SIFT_GSTATE_HDR_KNOWN: u16 = SIFT_GSTATE_HDR_FOLDED | SIFT_GSTATE_HDR_APPLIED;

pub const SIFT_GSTATE_HAS_DV: u32 = 1u32 << 0;
pub const SIFT_GSTATE_HAS_DELTA: u32 = 1u32 << 1;
pub const SIFT_GSTATE_DV_SETTLED: u32 = 1u32 << 2;
pub const SIFT_GSTATE_EXACT_DIGEST: u32 = 1u32 << 3;
pub const SIFT_GSTATE_KNOWN: u32 =
    SIFT_GSTATE_HAS_DV | SIFT_GSTATE_HAS_DELTA | SIFT_GSTATE_DV_SETTLED | SIFT_GSTATE_EXACT_DIGEST;

pub const SIFT_GSTATE_NO_DV_SLICE: u32 = u32::MAX;
pub const SIFT_GSTATE_HASH_SEED0: u64 = 0x9E37_79B9_7F4A_7C15;
pub const SIFT_GSTATE_HASH_SEED1: u64 = 0xBF58_476D_1CE4_E5B9;

/// 16-byte `SEC_GRANULE_STATE` header (`SiftGranuleStateHeader`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct GranuleStateHeader {
    pub magic: u32,
    pub version: u16,
    pub flags: u16,
    pub count: u32,
    pub col_count: u32,
}

const _: () = assert!(core::mem::size_of::<GranuleStateHeader>() == 16);

impl GranuleStateHeader {
    pub const WIRE_SIZE: usize = 16;

    pub fn decode(b: &[u8]) -> Result<Self, SiftError> {
        if b.len() < Self::WIRE_SIZE {
            return Err(corrupt("SEC_GRANULE_STATE header truncated"));
        }
        Ok(Self {
            magic: le::u32_at(b, 0),
            version: le::u16_at(b, 4),
            flags: le::u16_at(b, 6),
            count: le::u32_at(b, 8),
            col_count: le::u32_at(b, 12),
        })
    }

    pub fn encode(&self, dst: &mut [u8]) {
        le::put_u32_at(dst, 0, self.magic);
        le::put_u16_at(dst, 4, self.version);
        le::put_u16_at(dst, 6, self.flags);
        le::put_u32_at(dst, 8, self.count);
        le::put_u32_at(dst, 12, self.col_count);
    }
}

/// 24-byte per-column digest entry (`SiftGranuleColDigest`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct GranuleColDigest {
    pub attnum: i16,
    pub reserved: [u16; 3],
    pub hash_lo: u64,
    pub hash_hi: u64,
}

const _: () = assert!(core::mem::size_of::<GranuleColDigest>() == 24);

impl GranuleColDigest {
    pub const WIRE_SIZE: usize = 24;

    pub fn decode(b: &[u8]) -> Result<Self, SiftError> {
        if b.len() < Self::WIRE_SIZE {
            return Err(corrupt("SiftGranuleColDigest truncated"));
        }
        Ok(Self {
            attnum: le::i16_at(b, 0),
            reserved: [le::u16_at(b, 2), le::u16_at(b, 4), le::u16_at(b, 6)],
            hash_lo: le::u64_at(b, 8),
            hash_hi: le::u64_at(b, 16),
        })
    }

    pub fn encode(&self, dst: &mut [u8]) {
        le::put_i16_at(dst, 0, self.attnum);
        le::put_u16_at(dst, 2, self.reserved[0]);
        le::put_u16_at(dst, 4, self.reserved[1]);
        le::put_u16_at(dst, 6, self.reserved[2]);
        le::put_u64_at(dst, 8, self.hash_lo);
        le::put_u64_at(dst, 16, self.hash_hi);
    }
}

/// 56-byte per-granule state record (`SiftGranuleState`; legacy v1 = first 48 B).
pub use sift_abi::ffi::CSiftGranuleState as GranuleState;

pub const LEGACY_ENTRY_SIZE: usize = core::mem::offset_of!(GranuleState, col_off);
const _: () = assert!(LEGACY_ENTRY_SIZE == 48);

pub fn decode_legacy_entry(bytes: &[u8; LEGACY_ENTRY_SIZE]) -> GranuleState {
    GranuleState {
        slot: le::u32_at(bytes, 0),
        flags: le::u32_at(bytes, 4) & !SIFT_GSTATE_EXACT_DIGEST,
        dv_gen: le::u64_at(bytes, 8),
        delta_cut: le::u64_at(bytes, 16),
        hash_lo: le::u64_at(bytes, 24),
        hash_hi: le::u64_at(bytes, 32),
        ndead: le::u32_at(bytes, 40),
        dv_slice: le::u32_at(bytes, 44),
        col_off: 0,
        col_count: 0,
    }
}

pub fn valid_entries(entries: &[GranuleState], col_count: u32) -> bool {
    entries.windows(2).all(|pair| pair[0].slot < pair[1].slot)
        && entries.iter().all(|e| {
            e.flags & !SIFT_GSTATE_KNOWN == 0
                && u64::from(e.col_off) + u64::from(e.col_count) <= u64::from(col_count)
        })
}

pub const fn cd_att_bit(attnum: i16) -> u64 {
    1u64 << ((attnum as u32) & 63)
}

pub fn finish_digest(hash: (u64, u64)) -> (u64, u64) {
    if hash == (0, 0) { (1, 0) } else { hash }
}

pub fn project_digest(cols: &[GranuleColDigest], att_bloom: u64) -> Option<(u64, u64)> {
    cols.iter()
        .filter(|c| cd_att_bit(c.attnum) & att_bloom != 0)
        .map(|c| (c.hash_lo, c.hash_hi))
        .reduce(|(a, b), (x, y)| (a ^ x, b ^ y))
        .map(finish_digest)
}

pub fn reserve_digest_slot<E>(
    len: u32,
    capacity: &mut u32,
    grow: impl FnOnce(usize) -> Result<(), E>,
) -> Result<(), E> {
    if len == *capacity {
        let next = if len == 0 { 8 } else { len * 2 };
        grow(next as usize)?;
        *capacity = next;
    }
    Ok(())
}
