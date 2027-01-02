//! `SPSY` v1 scope planner summary synopsis (`src/col/f2/scope/plan_synopsis.{h,c}`).

use sift_host::SiftError;

use crate::caps::{SIFT_F25_SCOPE_SYNOPSIS, SiftDerivedLinkHeader};
use crate::le::{self, WireReader, WireSeqField, WireWriter};
use crate::page::crc32c;

// ===========================================================================
// 3. SPSY — Scope Planner Summary Synopsis (bit 61, v1)
// ===========================================================================

pub const SIFT_SCOPE_SYNOPSIS_MAGIC: u32 = 0x5350_5359; // "SPSY"
pub const SIFT_SCOPE_SYNOPSIS_VERSION: u16 = 1;
pub const SIFT_SCOPE_SYNOPSIS_MAX_HOT_KEYS: usize = 64;
pub const SIFT_SCOPE_SYNOPSIS_MAX_BASE_BINS: usize = 8;
pub const SIFT_SCOPE_LAYOUT_DIMS: usize = 8;
pub const SIFT_SCOPE_LAYOUT_ROLLUPS: usize = 4;
pub const SIFT_SCOPE_TOPK_RINGS_CAP: u8 = 4;

pub const SIFT_SSYN_HAS_SUMMARY: u32 = 1u32 << 0;
pub const SIFT_SSYN_HAS_LAYOUT: u32 = 1u32 << 1;
pub const SIFT_SSYN_HAS_ENTITY_MONTH: u32 = 1u32 << 2;
pub const SIFT_SSYN_HAS_EM_DAY_MASKS: u32 = 1u32 << 3;
pub const SIFT_SSYN_HAS_DSETS: u32 = 1u32 << 4;
pub const SIFT_SSYN_HAS_MAP_MEAS: u32 = 1u32 << 5;
pub const SIFT_SSYN_HAS_LIST_MEAS: u32 = 1u32 << 6;
pub const SIFT_SSYN_HAS_BASE_BINS: u32 = 1u32 << 7;
pub const SIFT_SSYN_MULTI_TOPK: u32 = 1u32 << 8;
pub const SIFT_SSYN_CLUSTERED: u32 = 1u32 << 9;
pub const SIFT_SSYN_HAS_LIST_CUBE: u32 = 1u32 << 10;

pub(crate) const SPSY_CRC_OFF: usize = 12;
pub(crate) const SPSY_CRC_FROM: usize = 16;

/// 24-byte journal stamp image mirroring `SiftScopeStampImage` in `src/col/f2/cube/record.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftScopeStampImage {
    pub raw: [u8; 24],
}

impl WireSeqField for [SiftScopeStampImage; 3] {
    #[inline]
    fn read_seq(r: &mut WireReader<'_>) -> Result<Self, SiftError> {
        Ok([
            SiftScopeStampImage { raw: r.read()? },
            SiftScopeStampImage { raw: r.read()? },
            SiftScopeStampImage { raw: r.read()? },
        ])
    }
    #[inline]
    fn write_seq(&self, w: &mut WireWriter<'_>) -> Result<(), SiftError> {
        for st in self {
            w.write(&st.raw)?;
        }
        Ok(())
    }
}

/// 4-byte rollup descriptor mirroring `SiftScopeLayoutRollup` in `src/core/store/ops.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftScopeLayoutRollup {
    pub nd: u8,
    pub dim: [u8; 3],
}

impl WireSeqField for [SiftScopeLayoutRollup; SIFT_SCOPE_LAYOUT_ROLLUPS] {
    #[inline]
    fn read_seq(r: &mut WireReader<'_>) -> Result<Self, SiftError> {
        let mut out = [SiftScopeLayoutRollup::default(); SIFT_SCOPE_LAYOUT_ROLLUPS];
        for slot in &mut out {
            slot.nd = r.read()?;
            slot.dim = r.read()?;
        }
        Ok(out)
    }
    #[inline]
    fn write_seq(&self, w: &mut WireWriter<'_>) -> Result<(), SiftError> {
        for r in self {
            w.write(&r.nd)?;
            w.write(&r.dim)?;
        }
        Ok(())
    }
}

/// 496-byte header mirroring `SiftScopePlanSynopsisHdr` in `src/col/skip/skip.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq)]
pub struct SiftScopePlanSynopsisHdr {
    pub magic: u32,
    pub version: u16,
    pub ntop_keys: u16,
    pub flags: u32,
    pub crc32c: u32,
    pub derived_link_gen: u64,
    pub derived_link_blk: u32,
    pub nderived_links: u32,
    pub link_hdr: SiftDerivedLinkHeader,
    pub summary_gen: u64,
    pub covered_base_rows: u64,
    pub schema_hash: u64,
    pub total_granules: u64,
    pub total_keys: u64,
    pub median_key_rows: u64,
    pub p90_key_rows: u64,
    pub key_min: i64,
    pub key_max: i64,
    pub day_min: i64,
    pub day_max: i64,
    pub stamps: [SiftScopeStampImage; 3],
    pub key_bloom: [u64; 8],
    pub ndims: u8,
    pub nrollups: u8,
    pub nrings: u8,
    pub njournals: u8,
    pub topk: u16,
    pub time_leaf: i16,
    pub ring_leaf: [i16; 3],
    pub pad0: u16,
    pub dim_leaf: [i16; SIFT_SCOPE_LAYOUT_DIMS],
    pub dim_kind: [u8; SIFT_SCOPE_LAYOUT_DIMS],
    pub rollups: [SiftScopeLayoutRollup; SIFT_SCOPE_LAYOUT_ROLLUPS],
    pub base_bin_meas: u32,
    pub pad1: u32,
    pub base_bin_cut: [[f64; 2]; SIFT_SCOPE_SYNOPSIS_MAX_BASE_BINS],
}

impl SiftScopePlanSynopsisHdr {
    pub const WIRE_SIZE: usize = 496;
}

crate::impl_seq_wire_codec!(
    custom SiftScopePlanSynopsisHdr,
    size = SiftScopePlanSynopsisHdr::WIRE_SIZE,
    trunc = "SiftScopePlanSynopsisHdr truncated",
    detail = true,
    short = "SiftScopePlanSynopsisHdr output buffer too short",
    {
        magic,
        version,
        ntop_keys,
        flags,
        crc32c,
        derived_link_gen,
        derived_link_blk,
        nderived_links,
        link_hdr,
        summary_gen,
        covered_base_rows,
        schema_hash,
        total_granules,
        total_keys,
        median_key_rows,
        p90_key_rows,
        key_min,
        key_max,
        day_min,
        day_max,
        stamps,
        key_bloom,
        ndims,
        nrollups,
        nrings,
        njournals,
        topk,
        time_leaf,
        ring_leaf,
        pad0,
        dim_leaf,
        dim_kind,
        rollups,
        base_bin_meas,
        pad1,
        base_bin_cut,
    }
);

/// 24-byte top-key record mirroring `SiftScopePlanSynopsisKey`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftScopePlanSynopsisKey {
    pub scope_key: i64,
    pub row_count: u64,
    pub granule_count: u32,
    pub member_count: u32,
}

crate::impl_wire_codec!(
    SiftScopePlanSynopsisKey,
    size = 24,
    fields = [
        scope_key: i64 => 0,
        row_count: u64 => 8,
        granule_count: u32 => 16,
        member_count: u32 => 20,
    ]
);

pub(crate) use sift_abi::hash::fmix64 as sift_fmix64;

/// Adds `key` to a 512-bit SPSY key Bloom filter (`bloom_add` in `plan_synopsis.c`).
#[inline]
pub fn scope_synopsis_bloom_add(bloom: &mut [u64; 8], key: i64) {
    let h1 = sift_fmix64(key as u64);
    let h2 = sift_fmix64(h1 ^ 0x9E37_79B9_7F4A_7C15);
    let b1 = (h1 & 511) as usize;
    let b2 = (h2 & 511) as usize;
    bloom[b1 >> 6] |= 1u64 << (b1 & 63);
    bloom[b2 >> 6] |= 1u64 << (b2 & 63);
}

/// Tests `key` against a 512-bit SPSY key Bloom filter (`bloom_test` in `plan_synopsis.c`).
#[inline]
pub const fn scope_synopsis_bloom_test(bloom: &[u64; 8], key: i64) -> bool {
    let h1 = sift_fmix64(key as u64);
    let h2 = sift_fmix64(h1 ^ 0x9E37_79B9_7F4A_7C15);
    let b1 = (h1 & 511) as usize;
    let b2 = (h2 & 511) as usize;
    ((bloom[b1 >> 6] >> (b1 & 63)) & 1) != 0 && ((bloom[b2 >> 6] >> (b2 & 63)) & 1) != 0
}

/// Decoded `SPSY` Block 0 tail synopsis (`SiftScopePlanSynopsis`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SiftScopePlanSynopsis {
    pub hdr: SiftScopePlanSynopsisHdr,
    pub top_keys: Vec<SiftScopePlanSynopsisKey>,
}

impl SiftScopePlanSynopsis {
    #[inline]
    pub const fn wire_bytes(ntop_keys: u16) -> usize {
        SiftScopePlanSynopsisHdr::WIRE_SIZE + (ntop_keys as usize) * SiftScopePlanSynopsisKey::WIRE_SIZE
    }

    /// Encodes `SPSY` v1 and computes/stores CRC32C over `[16..end)`.
    pub fn encode(&self) -> Result<Vec<u8>, SiftError> {
        if self.top_keys.len() > SIFT_SCOPE_SYNOPSIS_MAX_HOT_KEYS
            || usize::from(self.hdr.ndims) > SIFT_SCOPE_LAYOUT_DIMS
            || usize::from(self.hdr.nrollups) > SIFT_SCOPE_LAYOUT_ROLLUPS
            || self.hdr.nrings > SIFT_SCOPE_TOPK_RINGS_CAP
        {
            return Err(SiftError::invalid("SPSY header counts exceed wire limits"));
        }
        let total = Self::wire_bytes(self.top_keys.len() as u16);
        let mut out = vec![0u8; total];
        let mut hdr = self.hdr;
        hdr.magic = SIFT_SCOPE_SYNOPSIS_MAGIC;
        hdr.version = SIFT_SCOPE_SYNOPSIS_VERSION;
        hdr.ntop_keys = self.top_keys.len() as u16;
        hdr.crc32c = 0;
        hdr.encode(&mut out)?;

        let mut at = SiftScopePlanSynopsisHdr::WIRE_SIZE;
        le::encode_slice(&self.top_keys, &mut out, &mut at)?;
        let crc = crc32c(&out[SPSY_CRC_FROM..]);
        le::put_u32_at(&mut out, SPSY_CRC_OFF, crc);
        Ok(out)
    }

    /// Decodes and CRC-verifies an `SPSY` v1 payload without metapage binding checks.
    pub fn decode_raw(tail: &[u8]) -> Result<Self, SiftError> {
        let hdr = SiftScopePlanSynopsisHdr::decode(tail)?;
        if hdr.magic != SIFT_SCOPE_SYNOPSIS_MAGIC
            || hdr.version != SIFT_SCOPE_SYNOPSIS_VERSION
            || usize::from(hdr.ntop_keys) > SIFT_SCOPE_SYNOPSIS_MAX_HOT_KEYS
            || usize::from(hdr.ndims) > SIFT_SCOPE_LAYOUT_DIMS
            || usize::from(hdr.nrollups) > SIFT_SCOPE_LAYOUT_ROLLUPS
            || hdr.nrings > SIFT_SCOPE_TOPK_RINGS_CAP
        {
            return Err(SiftError::corrupt_index("invalid SPSY header").with_detail(format!(
                "magic=0x{:08x} version={} ntop_keys={}",
                hdr.magic, hdr.version, hdr.ntop_keys
            )));
        }
        super::check_synopsis_len("SPSY", tail.len(), Self::wire_bytes(hdr.ntop_keys))?;
        super::check_synopsis_crc("SPSY", tail, SPSY_CRC_FROM, hdr.crc32c)?;
        let mut at = SiftScopePlanSynopsisHdr::WIRE_SIZE;
        let top_keys = le::decode_vec(tail, &mut at, usize::from(hdr.ntop_keys))?;
        Ok(Self { hdr, top_keys })
    }

    /// Full decode matching `sift_scope_plan_synopsis_decode`: checks bit 61, link tuple, and CRC32C.
    pub fn decode(
        tail: &[u8],
        compat_flags: u64,
        derived_link_gen: u64,
        derived_link_blk: u32,
        nderived_links: u32,
    ) -> Result<Self, SiftError> {
        super::decode_linked(tail, compat_flags, (derived_link_gen, derived_link_blk, nderived_links))
    }
}

impl super::LinkedSynopsis for SiftScopePlanSynopsis {
    const TAG: &'static str = "SPSY";
    const CAP_BIT: u64 = SIFT_F25_SCOPE_SYNOPSIS;
    const BIT_NUM: u32 = 61;

    fn decode_raw_tail(tail: &[u8]) -> Result<Self, SiftError> {
        Self::decode_raw(tail)
    }

    fn link_anchor(&self) -> (u64, u32, u32) {
        (self.hdr.derived_link_gen, self.hdr.derived_link_blk, self.hdr.nderived_links)
    }
}
