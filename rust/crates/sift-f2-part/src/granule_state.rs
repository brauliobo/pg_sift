//! `SEC_GRANULE_STATE` (`0x021A`, `GST1` ver 1/2), per-granule visibility /
//! liveness bitmaps (`vis.{h,c}`), and deletion-vector join helpers (`dv_join.{h,c}`).

use sift_host::SiftError;

use crate::{corrupt, invalid, le};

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
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct GranuleState {
    pub slot: u32,
    pub flags: u32,
    pub dv_gen: u64,
    pub delta_cut: u64,
    pub hash_lo: u64,
    pub hash_hi: u64,
    pub ndead: u32,
    pub dv_slice: u32,
    pub col_off: u32,
    pub col_count: u32,
}

const _: () = assert!(core::mem::size_of::<GranuleState>() == 56);

impl GranuleState {
    pub(crate) const WIRE_SIZE_BASE: usize = 48;
    pub const WIRE_SIZE: usize = 56;

    pub(crate) fn decode_v2(b: &[u8]) -> Result<Self, SiftError> {
        if b.len() < Self::WIRE_SIZE {
            return Err(corrupt("SiftGranuleState v2 truncated"));
        }
        Ok(Self {
            slot: le::u32_at(b, 0),
            flags: le::u32_at(b, 4),
            dv_gen: le::u64_at(b, 8),
            delta_cut: le::u64_at(b, 16),
            hash_lo: le::u64_at(b, 24),
            hash_hi: le::u64_at(b, 32),
            ndead: le::u32_at(b, 40),
            dv_slice: le::u32_at(b, 44),
            col_off: le::u32_at(b, 48),
            col_count: le::u32_at(b, 52),
        })
    }

    pub(crate) fn decode_base(b: &[u8]) -> Result<Self, SiftError> {
        if b.len() < Self::WIRE_SIZE_BASE {
            return Err(corrupt("SiftGranuleState v1 truncated"));
        }
        Ok(Self {
            slot: le::u32_at(b, 0),
            flags: le::u32_at(b, 4) & !SIFT_GSTATE_EXACT_DIGEST,
            dv_gen: le::u64_at(b, 8),
            delta_cut: le::u64_at(b, 16),
            hash_lo: le::u64_at(b, 24),
            hash_hi: le::u64_at(b, 32),
            ndead: le::u32_at(b, 40),
            dv_slice: le::u32_at(b, 44),
            col_off: 0,
            col_count: 0,
        })
    }

    pub fn encode_v2(&self, dst: &mut [u8]) {
        le::put_u32_at(dst, 0, self.slot);
        le::put_u32_at(dst, 4, self.flags);
        le::put_u64_at(dst, 8, self.dv_gen);
        le::put_u64_at(dst, 16, self.delta_cut);
        le::put_u64_at(dst, 24, self.hash_lo);
        le::put_u64_at(dst, 32, self.hash_hi);
        le::put_u32_at(dst, 40, self.ndead);
        le::put_u32_at(dst, 44, self.dv_slice);
        le::put_u32_at(dst, 48, self.col_off);
        le::put_u32_at(dst, 52, self.col_count);
    }
}

/// Decoded `SEC_GRANULE_STATE` section (`SiftGranuleStateSec`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GranuleStateSec {
    pub hdr: GranuleStateHeader,
    pub entries: Vec<GranuleState>,
    pub cols: Vec<GranuleColDigest>,
}

impl GranuleStateSec {
    /// Serializes a v2 `SEC_GRANULE_STATE` section (`sift_granule_state_serialize_cols`).
    pub fn serialize(
        entries: &[GranuleState],
        cols: &[GranuleColDigest],
        hdr_flags: u16,
    ) -> Result<Vec<u8>, SiftError> {
        if entries.is_empty() {
            return Err(invalid("SEC_GRANULE_STATE requires at least one entry"));
        }
        if (hdr_flags & !SIFT_GSTATE_HDR_KNOWN) != 0 {
            return Err(invalid("SEC_GRANULE_STATE unknown header flags"));
        }
        for (i, e) in entries.iter().enumerate() {
            if (e.flags & !SIFT_GSTATE_KNOWN) != 0
                || (i > 0 && e.slot <= entries[i - 1].slot)
                || (e.col_off as usize) + (e.col_count as usize) > cols.len()
            {
                return Err(invalid("SEC_GRANULE_STATE entries invalid or unsorted"));
            }
        }
        let entry_bytes = entries.len() * GranuleState::WIRE_SIZE;
        let col_bytes = cols.len() * GranuleColDigest::WIRE_SIZE;
        let mut out = vec![0u8; GranuleStateHeader::WIRE_SIZE + entry_bytes + col_bytes];
        GranuleStateHeader {
            magic: SIFT_GRANULE_STATE_MAGIC,
            version: SIFT_GRANULE_STATE_VERSION,
            flags: hdr_flags,
            count: entries.len() as u32,
            col_count: cols.len() as u32,
        }
        .encode(&mut out[..GranuleStateHeader::WIRE_SIZE]);

        for (i, e) in entries.iter().enumerate() {
            let off = GranuleStateHeader::WIRE_SIZE + i * GranuleState::WIRE_SIZE;
            e.encode_v2(&mut out[off..off + GranuleState::WIRE_SIZE]);
        }
        let col_base = GranuleStateHeader::WIRE_SIZE + entry_bytes;
        for (i, c) in cols.iter().enumerate() {
            let off = col_base + i * GranuleColDigest::WIRE_SIZE;
            c.encode(&mut out[off..off + GranuleColDigest::WIRE_SIZE]);
        }
        Ok(out)
    }

    /// Decodes and validates a v1 or v2 `SEC_GRANULE_STATE` section (`sift_granule_state_read`).
    pub fn decode(bytes: &[u8]) -> Result<Self, SiftError> {
        let mut hdr = GranuleStateHeader::decode(bytes)?;
        if hdr.magic != SIFT_GRANULE_STATE_MAGIC || (hdr.flags & !SIFT_GSTATE_HDR_KNOWN) != 0 {
            return Err(corrupt("SEC_GRANULE_STATE header magic or flags invalid"));
        }
        let body = &bytes[GranuleStateHeader::WIRE_SIZE..];
        let count = hdr.count as usize;
        let mut entries = Vec::with_capacity(count);
        let mut cols = Vec::new();

        if hdr.version == SIFT_GRANULE_STATE_VERSION_LEGACY {
            if hdr.col_count != 0 || body.len() != count * GranuleState::WIRE_SIZE_BASE {
                return Err(corrupt("SEC_GRANULE_STATE v1 length invalid"));
            }
            for i in 0..count {
                let off = i * GranuleState::WIRE_SIZE_BASE;
                entries.push(GranuleState::decode_base(
                    &body[off..off + GranuleState::WIRE_SIZE_BASE],
                )?);
            }
            hdr.version = SIFT_GRANULE_STATE_VERSION;
        } else if hdr.version == SIFT_GRANULE_STATE_VERSION {
            let col_count = hdr.col_count as usize;
            let entry_bytes = count
                .checked_mul(GranuleState::WIRE_SIZE)
                .ok_or_else(|| corrupt("SEC_GRANULE_STATE entry size overflow"))?;
            let col_bytes = col_count
                .checked_mul(GranuleColDigest::WIRE_SIZE)
                .ok_or_else(|| corrupt("SEC_GRANULE_STATE col digest size overflow"))?;
            if body.len() != entry_bytes + col_bytes {
                return Err(corrupt("SEC_GRANULE_STATE v2 length invalid"));
            }
            for i in 0..count {
                let off = i * GranuleState::WIRE_SIZE;
                entries.push(GranuleState::decode_v2(
                    &body[off..off + GranuleState::WIRE_SIZE],
                )?);
            }
            cols.reserve(col_count);
            for i in 0..col_count {
                let off = entry_bytes + i * GranuleColDigest::WIRE_SIZE;
                cols.push(GranuleColDigest::decode(
                    &body[off..off + GranuleColDigest::WIRE_SIZE],
                )?);
            }
        } else {
            return Err(corrupt(format!(
                "SEC_GRANULE_STATE unknown version {}",
                hdr.version
            )));
        }

        for (i, e) in entries.iter().enumerate() {
            if (e.flags & !SIFT_GSTATE_KNOWN) != 0
                || (i > 0 && e.slot <= entries[i - 1].slot)
                || u64::from(e.col_off) + u64::from(e.col_count) > u64::from(hdr.col_count)
            {
                return Err(corrupt("SEC_GRANULE_STATE entries are invalid"));
            }
        }

        Ok(Self { hdr, entries, cols })
    }

    /// Binary-searches for granule slot `slot` (`sift_granule_state_find`).
    pub fn find(&self, slot: u32) -> Option<&GranuleState> {
        self.entries
            .binary_search_by_key(&slot, |e| e.slot)
            .ok()
            .map(|idx| &self.entries[idx])
    }
}

// ---------------------------------------------------------------------------
// Granule Liveness Bitmap (AllVisible / AllDead / Mixed) + Part Visibility
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// Deletion-Vector Join Helper (`src/col/f2/dv_join.{h,c}`)
// ---------------------------------------------------------------------------
