//! Lookup Dependency Engine (`src/col/f2/lookup/*`):
//! - `LDEP` ver 1/2 (`SEC_LOOKUP_DEPS` 0x021B): fixed64, bit-packed offset FK sets,
//!   bloom-only fallback, pooled string-table ref records, embedded `RDEP`
//! - `SEC_LOOKUP_ROUTE` (`0x0222`, `LKRT` v1): multi-leaf reverse routing directory
//! - `SEC_LOOKUP_RAW_CUBE` (`0x021C`, `RAWC` v1): lookup-independent intermediate cubes
//!   and zero-base-decode remap engine
//! - Dependency graph impact propagation (`impact`, `probe`, `route`, `read_rdep`, `cache`)

pub mod deps_read;
pub mod route;

pub use deps_read::LookupDepsReader;
pub use route::{
    LookupProbeCache, LookupRawCube, LookupRawHdr, LookupRouteHdr, LookupRouteReader,
    SIFT_LOOKUP_RAW_MAGIC, SIFT_LOOKUP_RAW_VERSION, SIFT_LOOKUP_ROUTE_MAGIC,
    SIFT_LOOKUP_ROUTE_VERSION, compute_route_view_hash, decode_lookup_raw_cube, decode_sorted_dict,
    encode_lookup_raw_cube, encode_lookup_route, encode_sorted_dict,
};

use std::collections::HashMap;

use sift_f2_wire::epoch_wire::SiftConnStamp;
use sift_host::{Host, SiftError};

use crate::rdep::{
    RdepBuilder, SIFT_RDEP_DOMAIN_CANDIDATE_ONLY, SIFT_RDEP_DOMAIN_LOOKUP_ENTITY,
    SIFT_RDEP_DOMAIN_LOOKUP_MAP, align8, svarint_put, varint_put,
};

// ---------------------------------------------------------------------------
// Magics, Versions & Flags (`src/col/f2/lookup/{deps,sec,impact}.h`)
// ---------------------------------------------------------------------------

pub const SIFT_LOOKUP_DEPS_MAGIC: u32 = 0x5045_444C; // "LDEP"
pub const SIFT_LOOKUP_DEPS_VERSION: u16 = 1;
pub const SIFT_LOOKUP_DEPS_VERSION_V2: u16 = 2;

pub const SIFT_LDEP_HDR_BYPASS_ONLY: u16 = 1;
pub const SIFT_LDEP_HDR_HAS_REFS: u16 = 2;
pub const SIFT_LDEP_HDR_HAS_RDEP: u16 = 4;
pub const SIFT_LDEP_HDR_REFS_POOLED: u16 = 8;
pub const SIFT_LDEP_HDR_KNOWN_FLAGS: u16 = SIFT_LDEP_HDR_BYPASS_ONLY
    | SIFT_LDEP_HDR_HAS_REFS
    | SIFT_LDEP_HDR_HAS_RDEP
    | SIFT_LDEP_HDR_REFS_POOLED;

pub const SIFT_LDEP_CODEC_NONE: u16 = 0;
pub const SIFT_LDEP_CODEC_FIXED64: u16 = 1;
pub const SIFT_LDEP_CODEC_PACKED_OFF: u16 = 2;
pub const SIFT_LDEP_CODEC_BLOOM_ONLY: u16 = 3;

pub const SIFT_LDEP_SLOT_BYPASS: u32 = 1;
pub const SIFT_LDEP_SLOT_FK_COMPLETE: u32 = 2;
pub const SIFT_LDEP_SLOT_MAP_COMPLETE: u32 = 4;
pub const SIFT_LDEP_SLOT_HAS_REFS: u32 = 8;
pub const SIFT_LDEP_SLOT_CANDIDATE_ONLY: u32 = 16;
pub const SIFT_LDEP_SLOT_KNOWN_FLAGS: u32 = SIFT_LDEP_SLOT_BYPASS
    | SIFT_LDEP_SLOT_FK_COMPLETE
    | SIFT_LDEP_SLOT_MAP_COMPLETE
    | SIFT_LDEP_SLOT_HAS_REFS
    | SIFT_LDEP_SLOT_CANDIDATE_ONLY;

pub const SIFT_KJ_SPEC_ENC_TAG: u64 = 1;
pub const SIFT_KJ_SPEC_MASK: u32 = 0x00FF_FFFF;
pub const SIFT_KJ_MULTI_SPEC: u32 = 0x00FF_FFFF;

pub const SIFT_LOOKUP_IMPACT_NONE: u32 = 0;
pub const SIFT_LOOKUP_IMPACT_UNUSED: u32 = 1 << 0;
pub const SIFT_LOOKUP_IMPACT_ENTITY: u32 = 1 << 1;
pub const SIFT_LOOKUP_IMPACT_MAPPING: u32 = 1 << 2;
pub const SIFT_LOOKUP_IMPACT_ROUTE_ONLY: u32 = 1 << 3;
pub const SIFT_LOOKUP_IMPACT_FULL: u32 = 1 << 4;

/// Encodes `(lk_attr, key0, key1)` into the 64-bit journal/LDEP spec (`sift_kj_make_spec`).
#[inline]
pub const fn make_lookup_spec(lk_attr: i16, key0: i16, key1: i16) -> u64 {
    (SIFT_KJ_SPEC_ENC_TAG << 48)
        | (((lk_attr as u16) as u64) << 32)
        | (((key0 as u16) as u64) << 16)
        | ((key1 as u16) as u64)
}

#[inline]
pub const fn lookup_spec_valid(spec: u64) -> bool {
    (spec >> 48) == SIFT_KJ_SPEC_ENC_TAG
        && ((spec >> 32) & 0xFFFF) != 0
        && ((spec >> 16) & 0xFFFF) != 0
}

/// Deterministic 24-bit signature of mapping lookup columns (`sift_lookup_spec_sig`).
pub fn lookup_spec_sig<H: Host>(host: &H, lk_attr: i16, key0: i16, key1: i16) -> u32 {
    let mut raw = [0u8; 6];
    raw[0..2].copy_from_slice(&lk_attr.to_le_bytes());
    raw[2..4].copy_from_slice(&key0.to_le_bytes());
    raw[4..6].copy_from_slice(&key1.to_le_bytes());
    let sig = (host.hash_bytes_ext(&raw, 0) as u32) & SIFT_KJ_SPEC_MASK;
    if sig == 0 || sig == SIFT_KJ_MULTI_SPEC {
        1
    } else {
        sig
    }
}

/// Deterministic 64-bit hash of a composite mapping probe key (`sift_map_key_hash`).
pub fn map_key_hash<H: Host>(host: &H, spec_sig: u32, parts: [Option<&[u8]>; 3]) -> u64 {
    let mut h = host.hash_bytes_ext(&spec_sig.to_le_bytes(), 0x9E37_79B9_7F4A_7C15);
    for part in parts {
        let tag = part.map_or(u32::MAX, |p| p.len() as u32);
        h = host.hash_bytes_ext(&tag.to_le_bytes(), h);
        if let Some(bytes) = part
            && !bytes.is_empty()
        {
            h = host.hash_bytes_ext(bytes, h);
        }
    }
    h
}

/// 64-bit 2-hash Bloom bitmask matching `sift_lookup_bloom_mask()` in `deps.c`.
#[inline]
pub const fn lookup_bloom_mask(val: u64) -> u64 {
    let mut h1 = val ^ (val >> 33);
    h1 = h1.wrapping_mul(0xFF51_AFD7_ED55_8CCD);
    h1 ^= h1 >> 33;
    let mut h2 = h1.wrapping_mul(0xC4CE_B9FE_1A85_EC53);
    h2 ^= h2 >> 33;
    (1u64 << (h1 & 63)) | (1u64 << (h2 & 63))
}

// ---------------------------------------------------------------------------
// Bit-packed FK Offset Helpers (`deps.h`)
// ---------------------------------------------------------------------------

#[inline]
pub const fn ldep_fk_bit_width(fk_min: i64, fk_max: i64) -> u8 {
    let span = (fk_max as u64).wrapping_sub(fk_min as u64);
    if span == 0 {
        0
    } else {
        (64 - span.leading_zeros()) as u8
    }
}

#[inline]
pub const fn ldep_packed_bytes(nfks: u32, bw: u8) -> usize {
    1 + (nfks as usize * bw as usize).div_ceil(8)
}

pub fn ldep_pack_bits(dst: &mut [u8], bit_pos: usize, bw: u8, mut val: u64) {
    let mut byte_idx = bit_pos >> 3;
    let mut bit_off = bit_pos & 7;
    let mut rem = usize::from(bw);
    while rem > 0 {
        let take = rem.min(8 - bit_off);
        let chunk = (val & ((1u64 << take) - 1)) as u8;
        dst[byte_idx] |= chunk << bit_off;
        byte_idx += 1;
        val >>= take;
        rem -= take;
        bit_off = 0;
    }
}

pub fn ldep_unpack_bits(src: &[u8], bit_pos: usize, bw: u8) -> u64 {
    let mut byte_idx = bit_pos >> 3;
    let mut bit_off = bit_pos & 7;
    let mut rem = usize::from(bw);
    let mut shift = 0usize;
    let mut out = 0u64;
    while rem > 0 {
        let take = rem.min(8 - bit_off);
        let chunk = u64::from((src[byte_idx] >> bit_off) & (((1u16 << take) - 1) as u8));
        byte_idx += 1;
        out |= chunk << shift;
        shift += take;
        rem -= take;
        bit_off = 0;
    }
    out
}

pub fn encode_packed_fks(fks: &[i64]) -> Vec<u8> {
    if fks.is_empty() {
        return Vec::new();
    }
    let fk_min = fks[0];
    let fk_max = fks[fks.len() - 1];
    let bw = ldep_fk_bit_width(fk_min, fk_max);
    let total = ldep_packed_bytes(fks.len() as u32, bw);
    let mut out = vec![0u8; total];
    out[0] = bw;
    if bw > 0 {
        for (idx, &fk) in fks.iter().enumerate() {
            let delta = (fk as u64).wrapping_sub(fk_min as u64);
            ldep_pack_bits(&mut out[1..], idx * usize::from(bw), bw, delta);
        }
    }
    out
}

pub fn decode_packed_fk(packed: &[u8], fk_min: i64, idx: usize) -> i64 {
    let bw = packed[0];
    let delta = if bw == 0 {
        0
    } else {
        ldep_unpack_bits(&packed[1..], idx * usize::from(bw), bw)
    };
    (fk_min as u64).wrapping_add(delta) as i64
}

// ---------------------------------------------------------------------------
// `LDEP` ver 1/2 Wire Headers, Writer & Dirty View
// ---------------------------------------------------------------------------

/// 32-byte `SiftLookupDepsHdr`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct LookupDepsHdr {
    pub magic: u32,
    pub version: u16,
    pub flags: u16,
    pub ngranules: u32,
    pub directory_off: u32,
    pub spec: u64,
    pub data_bytes: u64,
}

const _: () = assert!(core::mem::size_of::<LookupDepsHdr>() == 32);

impl LookupDepsHdr {
    pub const WIRE_SIZE: usize = 32;
}

crate::wire_io::impl_le_codec!(LookupDepsHdr, LookupDepsHdr::WIRE_SIZE, {
    magic,
    version,
    flags,
    ngranules,
    directory_off,
    spec,
    data_bytes,
});

/// 64-byte `SiftLookupDepsSlot`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct LookupDepsSlot {
    pub fk_min: i64,
    pub fk_max: i64,
    pub fk_bloom: u64,
    pub map_bloom: u64,
    pub nfks: u32,
    pub nmaps: u32,
    pub fk_off: u32,
    pub map_off: u32,
    pub refs_off: u32,
    pub refs_len: u32,
    pub fk_codec: u16,
    pub map_codec: u16,
    pub flags: u32,
}

const _: () = assert!(core::mem::size_of::<LookupDepsSlot>() == 64);

impl LookupDepsSlot {
    pub const WIRE_SIZE: usize = 64;
}

crate::wire_io::impl_le_codec!(LookupDepsSlot, LookupDepsSlot::WIRE_SIZE, {
    fk_min,
    fk_max,
    fk_bloom,
    map_bloom,
    nfks,
    nmaps,
    fk_off,
    map_off,
    refs_off,
    refs_len,
    fk_codec,
    map_codec,
    flags,
});

/// 16-byte `SiftLookupDepsPoolTrailer`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct LookupDepsPoolTrailer {
    pub pool_off: u64,
    pub pool_len: u64,
}

const _: () = assert!(core::mem::size_of::<LookupDepsPoolTrailer>() == 16);

/// Exact lookup probe reference record (`SiftDepsRefRec`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct DepsRefRec {
    pub fk: i64,
    pub keys: [Option<Vec<u8>>; 2],
    pub outs: [Option<Vec<u8>>; 2],
}

/// Per-granule input handed into [`LookupDepsWriter`].
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct GranuleDepsInput {
    pub bypass: bool,
    pub candidate_only: bool,
    pub fks: Vec<i64>,
    pub map_hashes: Vec<i64>,
    pub refs: Vec<DepsRefRec>,
}

/// Encoder for `SEC_LOOKUP_DEPS` (`LDEP` v1 and v2 with packed FKs, pooled
/// string refs, and embedded `RDEP` postings).
#[derive(Clone, Debug)]
pub struct LookupDepsWriter {
    version: u16,
    spec: u64,
    ngranules: u32,
    use_pool: bool,
    embed_rdep: bool,
    granules: Vec<GranuleDepsInput>,
}

impl LookupDepsWriter {
    pub fn new(version: u16, spec: u64, ngranules: u32, use_pool: bool, embed_rdep: bool) -> Self {
        Self {
            version,
            spec,
            ngranules,
            use_pool: version >= SIFT_LOOKUP_DEPS_VERSION_V2 && use_pool,
            embed_rdep: version >= SIFT_LOOKUP_DEPS_VERSION_V2 && embed_rdep,
            granules: vec![GranuleDepsInput::default(); ngranules as usize],
        }
    }

    pub fn set_granule(&mut self, g: u32, input: GranuleDepsInput) -> Result<(), SiftError> {
        let slot = self
            .granules
            .get_mut(g as usize)
            .ok_or_else(|| SiftError::InvalidParam {
                msg: format!("granule {g} out of bounds (ngranules={})", self.ngranules),
            })?;
        *slot = input;
        Ok(())
    }

    pub fn finish(&self) -> Result<Vec<u8>, SiftError> {
        if !lookup_spec_valid(self.spec) {
            return Err(SiftError::InvalidParam {
                msg: format!("invalid LDEP spec 0x{:016x}", self.spec),
            });
        }
        let dir_end =
            LookupDepsHdr::WIRE_SIZE + (self.ngranules as usize) * LookupDepsSlot::WIRE_SIZE;
        let mut slots = vec![LookupDepsSlot::default(); self.ngranules as usize];
        let mut payload = Vec::<u8>::new();
        let mut pool_strings: Vec<Vec<u8>> = Vec::new();
        let mut pool_map: HashMap<Vec<u8>, u32> = HashMap::new();
        let mut rdep = RdepBuilder::new(0);
        let mut all_bypass = !self.granules.is_empty();
        let mut any_refs = false;

        for (g_idx, input) in self.granules.iter().enumerate() {
            let g = g_idx as u32;
            if input.bypass {
                slots[g_idx] = LookupDepsSlot {
                    flags: SIFT_LDEP_SLOT_BYPASS,
                    ..LookupDepsSlot::default()
                };
                continue;
            }
            all_bypass = false;

            let mut fks = input.fks.clone();
            fks.sort_unstable();
            fks.dedup();
            let mut maps = input.map_hashes.clone();
            maps.sort_unstable();
            maps.dedup();

            let mut slot = LookupDepsSlot::default();
            if input.candidate_only {
                slot.flags |= SIFT_LDEP_SLOT_CANDIDATE_ONLY;
                if self.embed_rdep {
                    rdep.add_hash(SIFT_RDEP_DOMAIN_CANDIDATE_ONLY, self.spec, 0, g);
                }
            }

            if !fks.is_empty() {
                slot.fk_min = fks[0];
                slot.fk_max = fks[fks.len() - 1];
                slot.nfks = fks.len() as u32;
                let mut bloom = 0u64;
                for &fk in &fks {
                    bloom |= lookup_bloom_mask(fk as u64);
                    if self.embed_rdep {
                        rdep.add_i64(SIFT_RDEP_DOMAIN_LOOKUP_ENTITY, self.spec, fk, g);
                    }
                }
                slot.fk_bloom = bloom;
                slot.flags |= SIFT_LDEP_SLOT_FK_COMPLETE;

                let fixed_len = fks.len() * 8;
                let bw = ldep_fk_bit_width(slot.fk_min, slot.fk_max);
                let packed_len = ldep_packed_bytes(slot.nfks, bw);
                if self.version >= SIFT_LOOKUP_DEPS_VERSION_V2 && bw <= 63 && packed_len < fixed_len
                {
                    slot.fk_codec = SIFT_LDEP_CODEC_PACKED_OFF;
                    slot.fk_off = (dir_end + payload.len()) as u32;
                    payload.extend_from_slice(&encode_packed_fks(&fks));
                } else {
                    while (dir_end + payload.len()) & 7 != 0 {
                        payload.push(0);
                    }
                    slot.fk_codec = SIFT_LDEP_CODEC_FIXED64;
                    slot.fk_off = (dir_end + payload.len()) as u32;
                    for &fk in &fks {
                        payload.extend_from_slice(&fk.to_le_bytes());
                    }
                }
            }

            if !maps.is_empty() {
                slot.nmaps = maps.len() as u32;
                let mut bloom = 0u64;
                for &mh in &maps {
                    bloom |= lookup_bloom_mask(mh as u64);
                    if self.embed_rdep {
                        rdep.add_hash(SIFT_RDEP_DOMAIN_LOOKUP_MAP, self.spec, mh as u64, g);
                    }
                }
                slot.map_bloom = bloom;
                slot.flags |= SIFT_LDEP_SLOT_MAP_COMPLETE;
                while (dir_end + payload.len()) & 7 != 0 {
                    payload.push(0);
                }
                slot.map_codec = SIFT_LDEP_CODEC_FIXED64;
                slot.map_off = (dir_end + payload.len()) as u32;
                for &mh in &maps {
                    payload.extend_from_slice(&mh.to_le_bytes());
                }
            }

            if !input.refs.is_empty() {
                any_refs = true;
                slot.flags |= SIFT_LDEP_SLOT_HAS_REFS;
                slot.refs_off = (dir_end + payload.len()) as u32;
                let start = payload.len();
                if self.use_pool {
                    let mut prev_fk = 0i64;
                    for rec in &input.refs {
                        let delta = rec.fk.wrapping_sub(prev_fk);
                        prev_fk = rec.fk;
                        svarint_put(&mut payload, delta);
                        for field in [
                            rec.keys[0].as_ref(),
                            rec.keys[1].as_ref(),
                            rec.outs[0].as_ref(),
                            rec.outs[1].as_ref(),
                        ] {
                            let code = match field {
                                None => 0u64,
                                Some(bytes) => {
                                    let id = match pool_map.get(bytes) {
                                        Some(&id) => id,
                                        None => {
                                            let id = (pool_strings.len() + 1) as u32;
                                            pool_strings.push(bytes.clone());
                                            pool_map.insert(bytes.clone(), id);
                                            id
                                        }
                                    };
                                    u64::from(id)
                                }
                            };
                            varint_put(&mut payload, code);
                        }
                    }
                } else {
                    for rec in &input.refs {
                        payload.extend_from_slice(&rec.fk.to_le_bytes());
                        for k in &rec.keys {
                            let l = k.as_ref().map_or(u32::MAX, |v| v.len() as u32);
                            payload.extend_from_slice(&l.to_le_bytes());
                        }
                        for o in &rec.outs {
                            let l = o.as_ref().map_or(u32::MAX, |v| v.len() as u32);
                            payload.extend_from_slice(&l.to_le_bytes());
                        }
                        for k in rec.keys.iter().flatten() {
                            payload.extend_from_slice(k);
                        }
                        for o in rec.outs.iter().flatten() {
                            payload.extend_from_slice(o);
                        }
                    }
                }
                slot.refs_len = (payload.len() - start) as u32;
            }
            slots[g_idx] = slot;
        }

        let mut hdr_flags = 0u16;
        if all_bypass {
            hdr_flags |= SIFT_LDEP_HDR_BYPASS_ONLY;
        }
        if any_refs {
            hdr_flags |= SIFT_LDEP_HDR_HAS_REFS;
            if self.use_pool {
                hdr_flags |= SIFT_LDEP_HDR_REFS_POOLED;
                while (dir_end + payload.len()) & 3 != 0 {
                    payload.push(0);
                }
                let pool_off = (dir_end + payload.len()) as u64;
                let pool_start = payload.len();
                let nstrings = pool_strings.len() as u32;
                payload.extend_from_slice(&nstrings.to_le_bytes());
                let mut cur_off = 0u32;
                payload.extend_from_slice(&cur_off.to_le_bytes());
                for s in &pool_strings {
                    cur_off += s.len() as u32;
                    payload.extend_from_slice(&cur_off.to_le_bytes());
                }
                for s in &pool_strings {
                    payload.extend_from_slice(s);
                }
                let pool_len = (payload.len() - pool_start) as u64;
                payload.extend_from_slice(&pool_off.to_le_bytes());
                payload.extend_from_slice(&pool_len.to_le_bytes());
            }
        }

        let data_bytes = payload.len() as u64;
        let rdep_bytes = if self.embed_rdep {
            rdep.finish(self.ngranules)?
        } else {
            None
        };
        if rdep_bytes.is_some() {
            hdr_flags |= SIFT_LDEP_HDR_HAS_RDEP;
        }

        let rdep_pad = if rdep_bytes.is_some() {
            align8(dir_end + payload.len()) - (dir_end + payload.len())
        } else {
            0
        };
        let total_len =
            dir_end + payload.len() + rdep_pad + rdep_bytes.as_ref().map_or(0, Vec::len);
        let mut out = vec![0u8; total_len];
        let hdr = LookupDepsHdr {
            magic: SIFT_LOOKUP_DEPS_MAGIC,
            version: self.version,
            flags: hdr_flags,
            ngranules: self.ngranules,
            directory_off: LookupDepsHdr::WIRE_SIZE as u32,
            spec: self.spec,
            data_bytes,
        };
        hdr.encode(&mut out[..LookupDepsHdr::WIRE_SIZE])?;
        for (idx, s) in slots.iter().enumerate() {
            let off = LookupDepsHdr::WIRE_SIZE + idx * LookupDepsSlot::WIRE_SIZE;
            s.encode(&mut out[off..off + LookupDepsSlot::WIRE_SIZE])?;
        }
        out[dir_end..dir_end + payload.len()].copy_from_slice(&payload);
        if let Some(rb) = rdep_bytes {
            let roff = dir_end + payload.len() + rdep_pad;
            out[roff..roff + rb.len()].copy_from_slice(&rb);
        }
        Ok(out)
    }
}

/// Refresh-wide dirty key view (`SiftLookupDirtyView`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct LookupDirtyView {
    pub entity_stamp: SiftConnStamp,
    pub lookup_stamp: SiftConnStamp,
    pub entity_exact: bool,
    pub entity_unkeyed_add: bool,
    pub entity_unchanged: bool,
    pub lookup_exact: bool,
    pub lookup_unchanged: bool,
    pub entity_ids: Vec<i64>,
    pub map_hashes: Vec<i64>,
    pub entity_bloom_union: u64,
    pub map_bloom_union: u64,
}

impl LookupDirtyView {
    pub fn from_dirty_keys(
        entity_stamp: SiftConnStamp,
        lookup_stamp: SiftConnStamp,
        mut entity_ids: Vec<i64>,
        mut map_hashes: Vec<i64>,
    ) -> Self {
        entity_ids.sort_unstable();
        entity_ids.dedup();
        map_hashes.sort_unstable();
        map_hashes.dedup();
        let entity_bloom_union = entity_ids
            .iter()
            .fold(0u64, |acc, &k| acc | lookup_bloom_mask(k as u64));
        let map_bloom_union = map_hashes
            .iter()
            .fold(0u64, |acc, &k| acc | lookup_bloom_mask(k as u64));
        Self {
            entity_stamp,
            lookup_stamp,
            entity_exact: true,
            entity_unkeyed_add: false,
            entity_unchanged: entity_ids.is_empty(),
            lookup_exact: true,
            lookup_unchanged: map_hashes.is_empty(),
            entity_ids,
            map_hashes,
            entity_bloom_union,
            map_bloom_union,
        }
    }
}

/// Per-part lookup impact verdict (`SiftLookupPartImpact`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct LookupPartImpact {
    pub ngranules: u32,
    pub dirty_granules: Vec<u32>,
    pub kinds: u32,
    pub reusable: bool,
}

/// Evaluates per-granule lookup impact against an `LDEP` section.
pub fn plan_part_impact(
    deps: &LookupDepsReader<'_>,
    dirty: &LookupDirtyView,
) -> Result<LookupPartImpact, SiftError> {
    let ng = deps.header().ngranules;
    if dirty.entity_unchanged && dirty.lookup_unchanged {
        return Ok(LookupPartImpact {
            ngranules: ng,
            dirty_granules: Vec::new(),
            kinds: SIFT_LOOKUP_IMPACT_NONE,
            reusable: true,
        });
    }
    let dirty_granules = match deps.rdep_dirty_granules(dirty)? {
        Some(list) => list,
        None => {
            let mut list = Vec::new();
            for g in 0..ng {
                if !deps.is_granule_pruned(g, dirty)? {
                    list.push(g);
                }
            }
            list
        }
    };
    let mut kinds = SIFT_LOOKUP_IMPACT_NONE;
    if !dirty_granules.is_empty() {
        if !dirty.entity_unchanged {
            kinds |= SIFT_LOOKUP_IMPACT_ENTITY;
        }
        if !dirty.lookup_unchanged {
            kinds |= SIFT_LOOKUP_IMPACT_MAPPING;
        }
    }
    Ok(LookupPartImpact {
        ngranules: ng,
        reusable: dirty_granules.is_empty(),
        dirty_granules,
        kinds,
    })
}
