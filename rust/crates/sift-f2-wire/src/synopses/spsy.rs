//! `SPSY` v1 scope planner summary synopsis (`src/col/f2/scope/plan_synopsis.{h,c}`).

use sift_host::SiftError;

use crate::caps::{SIFT_F25_SCOPE_SYNOPSIS, SiftDerivedLinkHeader};
use crate::le;
use crate::page::crc32c;

// ===========================================================================
// 3. SPSY — Scope Planner Summary Synopsis (bit 61, v1)
// ===========================================================================

pub const SIFT_SCOPE_SYNOPSIS_MAGIC: u32 = 0x5350_5359; // "SPSY"
pub const SIFT_SCOPE_SYNOPSIS_VERSION: u16 = 1;
pub const SIFT_SCOPE_SYNOPSIS_MAX_TOP_KEYS: usize = 64;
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

pub const SPSY_CRC_OFF: usize = 12;
pub const SPSY_CRC_FROM: usize = 16;

/// 24-byte journal stamp image mirroring `SiftScopeStampImage` in `src/col/f2/cube/record.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftScopeStampImage {
    pub raw: [u8; 24],
}

/// 4-byte rollup descriptor mirroring `SiftScopeLayoutRollup` in `src/core/store/ops.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftScopeLayoutRollup {
    pub nd: u8,
    pub dim: [u8; 3],
}

/// 496-byte header mirroring `SiftScopePlanSynopsisHdr` in `src/col/f2/scope/plan_synopsis.h`.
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

    pub fn decode(bytes: &[u8]) -> Result<Self, SiftError> {
        if bytes.len() < Self::WIRE_SIZE {
            return Err(SiftError::CorruptIndex {
                msg: "SiftScopePlanSynopsisHdr truncated".to_owned(),
                detail: format!("need {} bytes, got {}", Self::WIRE_SIZE, bytes.len()),
            });
        }
        let mut stamps = [SiftScopeStampImage::default(); 3];
        for (i, st) in stamps.iter_mut().enumerate() {
            st.raw
                .copy_from_slice(&bytes[168 + i * 24..168 + (i + 1) * 24]);
        }
        let mut key_bloom = [0u64; 8];
        for (i, w) in key_bloom.iter_mut().enumerate() {
            *w = le::u64_at(bytes, 240 + i * 8);
        }
        let ring_leaf = [
            le::i16_at(bytes, 312),
            le::i16_at(bytes, 314),
            le::i16_at(bytes, 316),
        ];
        let mut dim_leaf = [0i16; SIFT_SCOPE_LAYOUT_DIMS];
        for (i, d) in dim_leaf.iter_mut().enumerate() {
            *d = le::i16_at(bytes, 320 + i * 2);
        }
        let mut dim_kind = [0u8; SIFT_SCOPE_LAYOUT_DIMS];
        dim_kind.copy_from_slice(&bytes[336..344]);
        let mut rollups = [SiftScopeLayoutRollup::default(); SIFT_SCOPE_LAYOUT_ROLLUPS];
        for (i, r) in rollups.iter_mut().enumerate() {
            let base = 344 + i * 4;
            r.nd = bytes[base];
            r.dim.copy_from_slice(&bytes[base + 1..base + 4]);
        }
        let mut base_bin_cut = [[0.0f64; 2]; SIFT_SCOPE_SYNOPSIS_MAX_BASE_BINS];
        for (i, pair) in base_bin_cut.iter_mut().enumerate() {
            let base = 368 + i * 16;
            pair[0] = le::f64_at(bytes, base);
            pair[1] = le::f64_at(bytes, base + 8);
        }

        Ok(Self {
            magic: le::u32_at(bytes, 0),
            version: le::u16_at(bytes, 4),
            ntop_keys: le::u16_at(bytes, 6),
            flags: le::u32_at(bytes, 8),
            crc32c: le::u32_at(bytes, 12),
            derived_link_gen: le::u64_at(bytes, 16),
            derived_link_blk: le::u32_at(bytes, 24),
            nderived_links: le::u32_at(bytes, 28),
            link_hdr: SiftDerivedLinkHeader::decode(&bytes[32..80])?,
            summary_gen: le::u64_at(bytes, 80),
            covered_base_rows: le::u64_at(bytes, 88),
            schema_hash: le::u64_at(bytes, 96),
            total_granules: le::u64_at(bytes, 104),
            total_keys: le::u64_at(bytes, 112),
            median_key_rows: le::u64_at(bytes, 120),
            p90_key_rows: le::u64_at(bytes, 128),
            key_min: le::i64_at(bytes, 136),
            key_max: le::i64_at(bytes, 144),
            day_min: le::i64_at(bytes, 152),
            day_max: le::i64_at(bytes, 160),
            stamps,
            key_bloom,
            ndims: bytes[304],
            nrollups: bytes[305],
            nrings: bytes[306],
            njournals: bytes[307],
            topk: le::u16_at(bytes, 308),
            time_leaf: le::i16_at(bytes, 310),
            ring_leaf,
            pad0: le::u16_at(bytes, 318),
            dim_leaf,
            dim_kind,
            rollups,
            base_bin_meas: le::u32_at(bytes, 360),
            pad1: le::u32_at(bytes, 364),
            base_bin_cut,
        })
    }

    pub fn encode(&self, dst: &mut [u8]) -> Result<(), SiftError> {
        if dst.len() < Self::WIRE_SIZE {
            return Err(SiftError::InvalidParam {
                msg: "SiftScopePlanSynopsisHdr output buffer too short".to_owned(),
            });
        }
        le::put_u32_at(dst, 0, self.magic);
        le::put_u16_at(dst, 4, self.version);
        le::put_u16_at(dst, 6, self.ntop_keys);
        le::put_u32_at(dst, 8, self.flags);
        le::put_u32_at(dst, 12, self.crc32c);
        le::put_u64_at(dst, 16, self.derived_link_gen);
        le::put_u32_at(dst, 24, self.derived_link_blk);
        le::put_u32_at(dst, 28, self.nderived_links);
        self.link_hdr.encode(&mut dst[32..80])?;
        le::put_u64_at(dst, 80, self.summary_gen);
        le::put_u64_at(dst, 88, self.covered_base_rows);
        le::put_u64_at(dst, 96, self.schema_hash);
        le::put_u64_at(dst, 104, self.total_granules);
        le::put_u64_at(dst, 112, self.total_keys);
        le::put_u64_at(dst, 120, self.median_key_rows);
        le::put_u64_at(dst, 128, self.p90_key_rows);
        le::put_i64_at(dst, 136, self.key_min);
        le::put_i64_at(dst, 144, self.key_max);
        le::put_i64_at(dst, 152, self.day_min);
        le::put_i64_at(dst, 160, self.day_max);
        for (i, st) in self.stamps.iter().enumerate() {
            dst[168 + i * 24..168 + (i + 1) * 24].copy_from_slice(&st.raw);
        }
        for (i, &w) in self.key_bloom.iter().enumerate() {
            le::put_u64_at(dst, 240 + i * 8, w);
        }
        dst[304] = self.ndims;
        dst[305] = self.nrollups;
        dst[306] = self.nrings;
        dst[307] = self.njournals;
        le::put_u16_at(dst, 308, self.topk);
        le::put_i16_at(dst, 310, self.time_leaf);
        le::put_i16_at(dst, 312, self.ring_leaf[0]);
        le::put_i16_at(dst, 314, self.ring_leaf[1]);
        le::put_i16_at(dst, 316, self.ring_leaf[2]);
        le::put_u16_at(dst, 318, self.pad0);
        for (i, &d) in self.dim_leaf.iter().enumerate() {
            le::put_i16_at(dst, 320 + i * 2, d);
        }
        dst[336..344].copy_from_slice(&self.dim_kind);
        for (i, r) in self.rollups.iter().enumerate() {
            let base = 344 + i * 4;
            dst[base] = r.nd;
            dst[base + 1..base + 4].copy_from_slice(&r.dim);
        }
        le::put_u32_at(dst, 360, self.base_bin_meas);
        le::put_u32_at(dst, 364, self.pad1);
        for (i, pair) in self.base_bin_cut.iter().enumerate() {
            let base = 368 + i * 16;
            le::put_f64_at(dst, base, pair[0]);
            le::put_f64_at(dst, base + 8, pair[1]);
        }
        Ok(())
    }
}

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

/// MurmurHash3 `fmix64` matching `sift_fmix64` in `src/core/hash.h`.
#[inline]
pub const fn sift_fmix64(mut x: u64) -> u64 {
    x ^= x >> 33;
    x = x.wrapping_mul(0xFF51_AFD7_ED55_8CCD);
    x ^= x >> 33;
    x = x.wrapping_mul(0xC4CE_B9FE_1A85_EC53);
    x ^ (x >> 33)
}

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
        SiftScopePlanSynopsisHdr::WIRE_SIZE
            + (ntop_keys as usize) * SiftScopePlanSynopsisKey::WIRE_SIZE
    }

    /// Encodes `SPSY` v1 and computes/stores CRC32C over `[16..end)`.
    pub fn encode(&self) -> Result<Vec<u8>, SiftError> {
        if self.top_keys.len() > SIFT_SCOPE_SYNOPSIS_MAX_TOP_KEYS
            || usize::from(self.hdr.ndims) > SIFT_SCOPE_LAYOUT_DIMS
            || usize::from(self.hdr.nrollups) > SIFT_SCOPE_LAYOUT_ROLLUPS
            || self.hdr.nrings > SIFT_SCOPE_TOPK_RINGS_CAP
        {
            return Err(SiftError::InvalidParam {
                msg: "SPSY header counts exceed wire limits".to_owned(),
            });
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
            || usize::from(hdr.ntop_keys) > SIFT_SCOPE_SYNOPSIS_MAX_TOP_KEYS
            || usize::from(hdr.ndims) > SIFT_SCOPE_LAYOUT_DIMS
            || usize::from(hdr.nrollups) > SIFT_SCOPE_LAYOUT_ROLLUPS
            || hdr.nrings > SIFT_SCOPE_TOPK_RINGS_CAP
        {
            return Err(SiftError::CorruptIndex {
                msg: "invalid SPSY header".to_owned(),
                detail: format!(
                    "magic=0x{:08x} version={} ntop_keys={}",
                    hdr.magic, hdr.version, hdr.ntop_keys
                ),
            });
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
        super::decode_linked(
            tail,
            compat_flags,
            (derived_link_gen, derived_link_blk, nderived_links),
        )
    }

    /// Binary search in sorted `top_keys` (`sift_scope_plan_synopsis_find_key`).
    pub fn find_key(&self, scope_key: i64) -> Option<&SiftScopePlanSynopsisKey> {
        self.top_keys
            .binary_search_by_key(&scope_key, |k| k.scope_key)
            .ok()
            .map(|idx| &self.top_keys[idx])
    }

    /// Cost-only membership probe (`sift_scope_plan_synopsis_may_have_key`).
    pub fn may_have_key(&self, scope_key: i64) -> bool {
        if self.hdr.total_keys == 0 {
            return false;
        }
        if self.find_key(scope_key).is_some() {
            return true;
        }
        if self.hdr.total_keys <= u64::from(self.hdr.ntop_keys) {
            return false;
        }
        if scope_key < self.hdr.key_min || scope_key > self.hdr.key_max {
            return false;
        }
        scope_synopsis_bloom_test(&self.hdr.key_bloom, scope_key)
    }

    /// True if `SIFT_SSYN_HAS_LIST_CUBE` is set on this synopsis.
    #[inline]
    pub const fn has_list_cube(&self) -> bool {
        (self.hdr.flags & SIFT_SSYN_HAS_LIST_CUBE) != 0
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
        (
            self.hdr.derived_link_gen,
            self.hdr.derived_link_blk,
            self.hdr.nderived_links,
        )
    }
}
