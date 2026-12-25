//! `PartTail`, `ScopeDir`, and `TierDir` wire codecs.

use sift_host::{BlockNo, SiftError};

use super::{
    SIFT_L0_BOUNDS_SIZE, SIFT_PART_TAIL_LEGACY_SIZE, SIFT_PART_TAIL_MAGIC, SIFT_PART_TAIL_SIZE,
    SIFT_PART_TAIL_VER, SIFT_PART_TAIL_VER_LEGACY, SIFT_SCOPEDIR_HDR_SIZE, SIFT_SCOPEREF_SIZE,
    SIFT_TIER_OBJ_V2, SIFT_TIERDIR_HDR_SIZE, SIFT_TIERDIR_KEY_SIZE, SIFT_TIERREF_SIZE,
    SIFT_TIERREF_V2_SIZE, SiftColDeltaAnchor,
};
use crate::bounds::{BoundBytes, ZERO_BOUND};
use crate::le;

// ---------------------------------------------------------------------------
// PartTail (PTAL ver 1/2) structures
// ---------------------------------------------------------------------------

/// 120-byte L0 slab bounds carried in `PTAL` v2 (`SiftL0Bounds`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct SiftL0Bounds {
    pub time_min: [i64; 2],
    pub time_max: [i64; 2],
    pub key_lo: BoundBytes,
    pub key_hi: BoundBytes,
    pub flags: u32,
    pub key_sig: u32,
}

impl Default for SiftL0Bounds {
    fn default() -> Self {
        Self::empty()
    }
}

impl SiftL0Bounds {
    pub const WIRE_SIZE: usize = SIFT_L0_BOUNDS_SIZE;

    #[inline]
    pub const fn empty() -> Self {
        Self {
            time_min: [i64::MAX, i64::MAX],
            time_max: [i64::MIN, i64::MIN],
            key_lo: ZERO_BOUND,
            key_hi: ZERO_BOUND,
            flags: 0,
            key_sig: 0,
        }
    }
}

le::impl_wire_codec!(SiftL0Bounds, SiftL0Bounds::WIRE_SIZE, {
    time_min,
    time_max,
    key_lo,
    key_hi,
    flags,
    key_sig,
});

/// 208-byte `PTAL` v2 (88-byte v1 prefix) mutable partition tail payload.
#[repr(C)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct SiftPartTailPageData {
    pub magic: u32,
    pub version: u16,
    pub flags: u16,
    pub crc32c: u32,
    pub reserved: u32,
    pub tail_seq: u64,
    pub l0_head: u32,
    pub l0_pages: u32,
    pub l0_rows: u64,
    pub pd_head: u32,
    pub pd_pages: u32,
    pub pd_recs: u64,
    pub col_delta: SiftColDeltaAnchor,
    pub l0_bounds: SiftL0Bounds,
}

impl Default for SiftPartTailPageData {
    fn default() -> Self {
        Self::new_v2()
    }
}

impl SiftPartTailPageData {
    pub const LEGACY_WIRE_SIZE: usize = SIFT_PART_TAIL_LEGACY_SIZE;
    pub const WIRE_SIZE: usize = SIFT_PART_TAIL_SIZE;

    pub fn new_v2() -> Self {
        Self {
            magic: SIFT_PART_TAIL_MAGIC,
            version: SIFT_PART_TAIL_VER,
            flags: 0,
            crc32c: 0,
            reserved: 0,
            tail_seq: 1,
            l0_head: BlockNo::INVALID.as_u32(),
            l0_pages: 0,
            l0_rows: 0,
            pd_head: BlockNo::INVALID.as_u32(),
            pd_pages: 0,
            pd_recs: 0,
            col_delta: SiftColDeltaAnchor::none(),
            l0_bounds: SiftL0Bounds::empty(),
        }
    }

    pub fn new_base() -> Self {
        let mut s = Self::new_v2();
        s.version = SIFT_PART_TAIL_VER_LEGACY;
        s
    }

    #[inline]
    pub const fn wire_size(&self) -> usize {
        if self.version == SIFT_PART_TAIL_VER_LEGACY {
            Self::LEGACY_WIRE_SIZE
        } else {
            Self::WIRE_SIZE
        }
    }

    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.l0_head == BlockNo::INVALID.as_u32()
            && self.pd_head == BlockNo::INVALID.as_u32()
            && !self.col_delta.has_chain()
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, SiftError> {
        if bytes.len() < Self::LEGACY_WIRE_SIZE {
            return Err(SiftError::CorruptIndex {
                msg: "SiftPartTailPageData truncated".to_owned(),
                detail: format!("len={}", bytes.len()),
            });
        }
        let version = le::u16_at(bytes, 4);
        let l0_bounds = if version >= SIFT_PART_TAIL_VER {
            if bytes.len() < Self::WIRE_SIZE {
                return Err(SiftError::CorruptIndex {
                    msg: "PTAL v2 payload truncated".to_owned(),
                    detail: format!("len={} < {}", bytes.len(), Self::WIRE_SIZE),
                });
            }
            SiftL0Bounds::decode(&bytes[88..208])?
        } else {
            SiftL0Bounds::empty()
        };
        Ok(Self {
            magic: le::u32_at(bytes, 0),
            version,
            flags: le::u16_at(bytes, 6),
            crc32c: le::u32_at(bytes, 8),
            reserved: le::u32_at(bytes, 12),
            tail_seq: le::u64_at(bytes, 16),
            l0_head: le::u32_at(bytes, 24),
            l0_pages: le::u32_at(bytes, 28),
            l0_rows: le::u64_at(bytes, 32),
            pd_head: le::u32_at(bytes, 40),
            pd_pages: le::u32_at(bytes, 44),
            pd_recs: le::u64_at(bytes, 48),
            col_delta: SiftColDeltaAnchor::decode(&bytes[56..88])?,
            l0_bounds,
        })
    }

    pub fn encode(&self, dst: &mut [u8]) -> Result<usize, SiftError> {
        let need = self.wire_size();
        if dst.len() < need {
            return Err(SiftError::InvalidParam {
                msg: "SiftPartTailPageData buffer too short".to_owned(),
            });
        }
        le::put_u32_at(dst, 0, self.magic);
        le::put_u16_at(dst, 4, self.version);
        le::put_u16_at(dst, 6, self.flags);
        le::put_u32_at(dst, 8, self.crc32c);
        le::put_u32_at(dst, 12, self.reserved);
        le::put_u64_at(dst, 16, self.tail_seq);
        le::put_u32_at(dst, 24, self.l0_head);
        le::put_u32_at(dst, 28, self.l0_pages);
        le::put_u64_at(dst, 32, self.l0_rows);
        le::put_u32_at(dst, 40, self.pd_head);
        le::put_u32_at(dst, 44, self.pd_pages);
        le::put_u64_at(dst, 48, self.pd_recs);
        self.col_delta.encode(&mut dst[56..88])?;
        if self.version >= SIFT_PART_TAIL_VER {
            self.l0_bounds.encode(&mut dst[88..208])?;
        }
        Ok(need)
    }
}

// ---------------------------------------------------------------------------
// ScopeDir (SCPD) & TierDir (TRDR / TRDI) structures
// ---------------------------------------------------------------------------

/// 16-byte scope summary reference in `SCPD` pages.
#[repr(C)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct SiftManifestScopeRef {
    pub scope_ord: u16,
    pub flags: u8,
    pub pad: u8,
    pub header_blk: u32,
    pub meta_gen: u64,
}

impl Default for SiftManifestScopeRef {
    fn default() -> Self {
        Self {
            scope_ord: 0,
            flags: 0,
            pad: 0,
            header_blk: BlockNo::INVALID.as_u32(),
            meta_gen: 0,
        }
    }
}

impl SiftManifestScopeRef {
    pub const WIRE_SIZE: usize = SIFT_SCOPEREF_SIZE;
}

le::impl_wire_codec!(SiftManifestScopeRef, SiftManifestScopeRef::WIRE_SIZE, {
    scope_ord,
    flags,
    pad,
    header_blk,
    meta_gen,
});

/// 32-byte `SCPD` header.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftScopeDirPageData {
    pub magic: u32,
    pub nentries: u16,
    pub flags: u16,
    pub crc32c: u32,
    pub next_blk: u32,
    pub manifest_version: u64,
    pub scope_dir_gen: u64,
}

impl SiftScopeDirPageData {
    pub const WIRE_SIZE: usize = SIFT_SCOPEDIR_HDR_SIZE;
}

le::impl_wire_codec!(SiftScopeDirPageData, SiftScopeDirPageData::WIRE_SIZE, {
    magic,
    nentries,
    flags,
    crc32c,
    next_blk,
    manifest_version,
    scope_dir_gen,
});

/// 24-byte Format 2.4 remote object v2 bounded root locator (`SiftTierRefV2`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftTierRefV2 {
    pub root_off: u64,
    pub root_len: u32,
    pub root_crc32c: u32,
    pub root_digest: u64,
}

impl SiftTierRefV2 {
    pub const WIRE_SIZE: usize = SIFT_TIERREF_V2_SIZE;
}

le::impl_wire_codec!(SiftTierRefV2, SiftTierRefV2::WIRE_SIZE, {
    root_off,
    root_len,
    root_crc32c,
    root_digest,
});

/// 96-byte cold-tiered `.siftpart` descriptor (`SiftTierPartRef`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftTierPartRef {
    pub part_gen: u64,
    pub part_id: u32,
    pub flags: u32,
    pub byte_len: u64,
    pub header_len: u32,
    pub stream_crc32c: u32,
    pub obj_hash: [u64; 2],
    pub policy_id: u32,
    pub rel_number: u32,
    pub tiered_at: i64,
    pub expires_at: i64,
    /// Raw 24-byte union payload: v1 ETag or v2 `SiftTierRefV2` when `SIFT_TIER_OBJ_V2` is set.
    pub tail: [u8; 24],
}

impl SiftTierPartRef {
    pub const WIRE_SIZE: usize = SIFT_TIERREF_SIZE;

    pub fn v2_locator(&self) -> Option<SiftTierRefV2> {
        if (self.flags & SIFT_TIER_OBJ_V2) != 0 {
            SiftTierRefV2::decode(&self.tail).ok()
        } else {
            None
        }
    }

    pub fn set_v2_locator(&mut self, v2: &SiftTierRefV2) {
        self.flags |= SIFT_TIER_OBJ_V2;
        let _ = v2.encode(&mut self.tail);
    }
}

le::impl_wire_codec!(SiftTierPartRef, SiftTierPartRef::WIRE_SIZE, {
    part_gen,
    part_id,
    flags,
    byte_len,
    header_len,
    stream_crc32c,
    obj_hash,
    policy_id,
    rel_number,
    tiered_at,
    expires_at,
    tail,
});

/// 32-byte `TRDR` tier directory leaf header.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftTierDirPageData {
    pub magic: u32,
    pub nentries: u16,
    pub version: u16,
    pub crc32c: u32,
    pub next_blk: u32,
    pub manifest_version: u64,
    pub tier_dir_gen: u64,
}

impl SiftTierDirPageData {
    pub const WIRE_SIZE: usize = SIFT_TIERDIR_HDR_SIZE;
}

le::impl_wire_codec!(SiftTierDirPageData, SiftTierDirPageData::WIRE_SIZE, {
    magic,
    nentries,
    version,
    crc32c,
    next_blk,
    manifest_version,
    tier_dir_gen,
});

/// 24-byte `TRDI` interior tier directory key.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftTierDirKey {
    pub min_gen: u64,
    pub max_gen: u64,
    pub child_blk: u32,
    pub nrefs: u32,
}

impl SiftTierDirKey {
    pub const WIRE_SIZE: usize = SIFT_TIERDIR_KEY_SIZE;
}

le::impl_wire_codec!(SiftTierDirKey, SiftTierDirKey::WIRE_SIZE, {
    min_gen,
    max_gen,
    child_blk,
    nrefs,
});

/// 32-byte `TRDI` interior tier directory page header.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftTierDirIntPageData {
    pub magic: u32,
    pub nentries: u16,
    pub level: u16,
    pub crc32c: u32,
    pub nrefs: u32,
    pub manifest_version: u64,
    pub tier_dir_gen: u64,
}

impl SiftTierDirIntPageData {
    pub const WIRE_SIZE: usize = SIFT_TIERDIR_HDR_SIZE;
}

le::impl_wire_codec!(SiftTierDirIntPageData, SiftTierDirIntPageData::WIRE_SIZE, {
    magic,
    nentries,
    level,
    crc32c,
    nrefs,
    manifest_version,
    tier_dir_gen,
});
