//! `SEC_LOOKUP_ROUTE` (`0x0222`, `LKRT` v1), `SEC_LOOKUP_RAW_CUBE` (`0x021C`, `RAWC` v1),
//! sorted string dictionary codec, and `LookupProbeCache` zero-base-decode remap engine.

use std::collections::{BTreeMap, HashMap};

use sift_f2_wire::page::crc32c;
use sift_host::SiftError;

use crate::rdep::{
    RdepReader, SIFT_RDEP_DOMAIN_LOOKUP_ENTITY, SIFT_RDEP_DOMAIN_LOOKUP_MAP, align8,
    encode_composite,
};
use crate::record::{put_u64_at, u32_at, u64_at};

use super::LookupDirtyView;

pub const SIFT_LOOKUP_ROUTE_MAGIC: u32 = 0x5452_4B4C; // "LKRT"
pub const SIFT_LOOKUP_ROUTE_VERSION: u16 = 1;

pub const SIFT_LOOKUP_RAW_MAGIC: u32 = 0x4357_4152; // "RAWC"
pub const SIFT_LOOKUP_RAW_VERSION: u16 = 1;

/// 104-byte `SiftLookupRouteHdr` (`src/col/f2/lookup/route.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct LookupRouteHdr {
    pub magic: u32,
    pub version: u16,
    pub flags: u16,
    pub npayloads: u32,
    pub payloads_off: u32,
    pub rdep_off: u32,
    pub rdep_len: u32,
    pub spec64: u64,
    pub entity_relid: u32,
    pub entity_jrnl_oid: u32,
    pub lookup_relid: u32,
    pub lookup_jrnl_oid: u32,
    pub entity_rel_loc: [u32; 3],
    pub entity_jrnl_loc: [u32; 3],
    pub lookup_rel_loc: [u32; 3],
    pub lookup_jrnl_loc: [u32; 3],
    pub view_hash: u32,
    pub pad: u32,
}

const _: () = assert!(core::mem::size_of::<LookupRouteHdr>() == 104);

impl LookupRouteHdr {
    pub const WIRE_SIZE: usize = 104;
}

crate::wire_io::impl_le_codec!(LookupRouteHdr, LookupRouteHdr::WIRE_SIZE, {
    magic,
    version,
    flags,
    npayloads,
    payloads_off,
    rdep_off,
    rdep_len,
    spec64,
    entity_relid,
    entity_jrnl_oid,
    lookup_relid,
    lookup_jrnl_oid,
    entity_rel_loc,
    entity_jrnl_loc,
    lookup_rel_loc,
    lookup_jrnl_loc,
    view_hash,
    pad,
});

/// Encodes a `SEC_LOOKUP_ROUTE` (`LKRT`) leaf mapping entity/mapping keys to
/// sorted payload generation indices.
pub fn encode_lookup_route(
    mut hdr: LookupRouteHdr,
    payload_gens: &[u64],
    rdep_bytes: Option<&[u8]>,
) -> Result<Vec<u8>, SiftError> {
    for w in payload_gens.windows(2) {
        if w[0] >= w[1] {
            return Err(SiftError::InvalidParam {
                msg: "lookup route payload_gens must be strictly ascending".to_owned(),
            });
        }
    }
    let payloads_off = LookupRouteHdr::WIRE_SIZE;
    let gens_end = payloads_off + payload_gens.len() * 8;
    let (rdep_off, rdep_len, total) = match rdep_bytes {
        Some(rb) if !rb.is_empty() => {
            let off = align8(gens_end);
            (off, rb.len(), off + rb.len())
        }
        _ => (0, 0, gens_end),
    };
    hdr.magic = SIFT_LOOKUP_ROUTE_MAGIC;
    hdr.version = SIFT_LOOKUP_ROUTE_VERSION;
    hdr.flags = 0;
    hdr.npayloads = payload_gens.len() as u32;
    hdr.payloads_off = payloads_off as u32;
    hdr.rdep_off = rdep_off as u32;
    hdr.rdep_len = rdep_len as u32;

    let mut out = vec![0u8; total];
    hdr.encode(&mut out[..LookupRouteHdr::WIRE_SIZE])?;
    for (i, &g) in payload_gens.iter().enumerate() {
        put_u64_at(&mut out, payloads_off + i * 8, g);
    }
    if let Some(rb) = rdep_bytes
        && !rb.is_empty()
    {
        out[rdep_off..rdep_off + rb.len()].copy_from_slice(rb);
    }
    Ok(out)
}

/// Validated reader over a `SEC_LOOKUP_ROUTE` (`LKRT` v1) section.
#[derive(Copy, Clone, Debug)]
pub struct LookupRouteReader<'a> {
    data: &'a [u8],
    hdr: LookupRouteHdr,
}

impl<'a> LookupRouteReader<'a> {
    pub fn open(data: &'a [u8]) -> Result<Self, SiftError> {
        let hdr = LookupRouteHdr::decode(data)?;
        if hdr.magic != SIFT_LOOKUP_ROUTE_MAGIC
            || hdr.version != SIFT_LOOKUP_ROUTE_VERSION
            || hdr.flags != 0
            || hdr.payloads_off as usize != LookupRouteHdr::WIRE_SIZE
        {
            return Err(SiftError::CorruptIndex {
                msg: "invalid SEC_LOOKUP_ROUTE header".to_owned(),
                detail: String::new(),
            });
        }
        let gens_end = LookupRouteHdr::WIRE_SIZE + (hdr.npayloads as usize) * 8;
        if gens_end > data.len() {
            return Err(SiftError::CorruptIndex {
                msg: "SEC_LOOKUP_ROUTE payload table truncated".to_owned(),
                detail: String::new(),
            });
        }
        for i in 1..hdr.npayloads as usize {
            let prev = u64_at(data, LookupRouteHdr::WIRE_SIZE + (i - 1) * 8);
            let cur = u64_at(data, LookupRouteHdr::WIRE_SIZE + i * 8);
            if cur <= prev {
                return Err(SiftError::CorruptIndex {
                    msg: "SEC_LOOKUP_ROUTE payload table not strictly sorted".to_owned(),
                    detail: String::new(),
                });
            }
        }
        if hdr.rdep_len > 0 {
            let roff = hdr.rdep_off as usize;
            let rlen = hdr.rdep_len as usize;
            if roff < align8(gens_end) || roff + rlen > data.len() {
                return Err(SiftError::CorruptIndex {
                    msg: "SEC_LOOKUP_ROUTE RDEP bounds invalid".to_owned(),
                    detail: String::new(),
                });
            }
            let _ = RdepReader::open(&data[roff..roff + rlen], true)?;
        } else if hdr.rdep_off != 0 {
            return Err(SiftError::CorruptIndex {
                msg: "SEC_LOOKUP_ROUTE non-zero rdep_off with zero rdep_len".to_owned(),
                detail: String::new(),
            });
        }
        Ok(Self { data, hdr })
    }

    #[inline]
    pub const fn header(&self) -> LookupRouteHdr {
        self.hdr
    }

    pub fn payload_gen_at(&self, idx: usize) -> Option<u64> {
        if idx < self.hdr.npayloads as usize {
            Some(u64_at(self.data, LookupRouteHdr::WIRE_SIZE + idx * 8))
        } else {
            None
        }
    }

    /// Returns the sorted set of physical `payload_id`s affected by `dirty`.
    pub fn affected_payloads(&self, dirty: &LookupDirtyView) -> Result<Vec<u64>, SiftError> {
        if self.hdr.rdep_len == 0 || (dirty.entity_unchanged && dirty.lookup_unchanged) {
            return Ok(Vec::new());
        }
        let rdep = RdepReader::open(
            &self.data[self.hdr.rdep_off as usize
                ..self.hdr.rdep_off as usize + self.hdr.rdep_len as usize],
            false,
        )?;
        let mut hit = vec![false; self.hdr.npayloads as usize];
        if !dirty.entity_unchanged {
            for &fk in &dirty.entity_ids {
                let _ =
                    rdep.lookup_i64(SIFT_RDEP_DOMAIN_LOOKUP_ENTITY, self.hdr.spec64, fk, |p| {
                        if (p as usize) < hit.len() {
                            hit[p as usize] = true;
                        }
                    })?;
            }
        }
        if !dirty.lookup_unchanged {
            for &mh in &dirty.map_hashes {
                let _ = rdep.lookup_hash(
                    SIFT_RDEP_DOMAIN_LOOKUP_MAP,
                    self.hdr.spec64,
                    mh as u64,
                    None,
                    |p| {
                        if (p as usize) < hit.len() {
                            hit[p as usize] = true;
                        }
                    },
                )?;
            }
        }
        let mut out = Vec::new();
        for (i, is_hit) in hit.into_iter().enumerate() {
            if is_hit && let Some(pg) = self.payload_gen_at(i) {
                out.push(pg);
            }
        }
        Ok(out)
    }
}

/// 40-byte `SiftLookupRawHdr` (`src/col/f2/lookup/raw_cube.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct LookupRawHdr {
    pub magic: u32,
    pub version: u16,
    pub flags: u16,
    pub ngranules: u32,
    pub ncubes: u16,
    pub n_raw: u16,
    pub dict_off: [u32; 2],
    pub dict_len: [u32; 2],
    pub preagg_off: u32,
    pub preagg_len: u32,
}

const _: () = assert!(core::mem::size_of::<LookupRawHdr>() == 40);

impl LookupRawHdr {
    pub const WIRE_SIZE: usize = 40;
}

crate::wire_io::impl_le_codec!(LookupRawHdr, LookupRawHdr::WIRE_SIZE, {
    magic,
    version,
    flags,
    ngranules,
    ncubes,
    n_raw,
    dict_off,
    dict_len,
    preagg_off,
    preagg_len,
});

/// Encodes a sorted dictionary (`u32 count + (count+1) u32 offsets + bytes`).
pub fn encode_sorted_dict(strings: &[Vec<u8>]) -> Vec<u8> {
    let mut sorted = strings.to_vec();
    sorted.sort();
    sorted.dedup();
    let mut out = Vec::new();
    out.extend_from_slice(&(sorted.len() as u32).to_le_bytes());
    let mut off = 0u32;
    out.extend_from_slice(&off.to_le_bytes());
    for s in &sorted {
        off += s.len() as u32;
        out.extend_from_slice(&off.to_le_bytes());
    }
    for s in &sorted {
        out.extend_from_slice(s);
    }
    out
}

/// Decodes and validates a sorted dictionary from `data`.
pub fn decode_sorted_dict(data: &[u8]) -> Result<Vec<Vec<u8>>, SiftError> {
    if data.len() < 8 {
        return Err(SiftError::CorruptIndex {
            msg: "lookup dict truncated".to_owned(),
            detail: String::new(),
        });
    }
    let count = u32_at(data, 0) as usize;
    let hdr_bytes = 4 + (count + 1) * 4;
    if hdr_bytes > data.len() {
        return Err(SiftError::CorruptIndex {
            msg: "lookup dict offset table truncated".to_owned(),
            detail: String::new(),
        });
    }
    let str_bytes = data.len() - hdr_bytes;
    if u32_at(data, 4) != 0 || u32_at(data, 4 + count * 4) as usize != str_bytes {
        return Err(SiftError::CorruptIndex {
            msg: "lookup dict offsets inconsistent".to_owned(),
            detail: String::new(),
        });
    }
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let lo = u32_at(data, 4 + i * 4) as usize;
        let hi = u32_at(data, 4 + (i + 1) * 4) as usize;
        if hi < lo {
            return Err(SiftError::CorruptIndex {
                msg: "lookup dict offsets not monotonic".to_owned(),
                detail: String::new(),
            });
        }
        let s = data[hdr_bytes + lo..hdr_bytes + hi].to_vec();
        if let Some(prev) = out.last()
            && *prev >= s
        {
            return Err(SiftError::CorruptIndex {
                msg: "lookup dict strings not strictly sorted".to_owned(),
                detail: String::new(),
            });
        }
        out.push(s);
    }
    Ok(out)
}

/// Encodes a `SEC_LOOKUP_RAW_CUBE` (`RAWC` v1) section.
pub fn encode_lookup_raw_cube(
    ngranules: u32,
    ncubes: u16,
    dicts: [&[Vec<u8>]; 2],
    preagg_bytes: &[u8],
) -> Result<Vec<u8>, SiftError> {
    let d0 = if dicts[0].is_empty() {
        Vec::new()
    } else {
        encode_sorted_dict(dicts[0])
    };
    let d1 = if dicts[1].is_empty() {
        Vec::new()
    } else {
        encode_sorted_dict(dicts[1])
    };
    let n_raw = u16::from(!d0.is_empty()) + u16::from(!d1.is_empty());

    let mut cur = LookupRawHdr::WIRE_SIZE;
    let d0_off = if !d0.is_empty() {
        let o = cur;
        cur = align8(cur + d0.len());
        o
    } else {
        0
    };
    let d1_off = if !d1.is_empty() {
        let o = cur;
        cur = align8(cur + d1.len());
        o
    } else {
        0
    };
    let pa_off = cur;
    let total = pa_off + preagg_bytes.len();
    let hdr = LookupRawHdr {
        magic: SIFT_LOOKUP_RAW_MAGIC,
        version: SIFT_LOOKUP_RAW_VERSION,
        flags: 0,
        ngranules,
        ncubes,
        n_raw,
        dict_off: [d0_off as u32, d1_off as u32],
        dict_len: [d0.len() as u32, d1.len() as u32],
        preagg_off: pa_off as u32,
        preagg_len: preagg_bytes.len() as u32,
    };
    let mut out = vec![0u8; total];
    hdr.encode(&mut out[..LookupRawHdr::WIRE_SIZE])?;
    if !d0.is_empty() {
        out[d0_off..d0_off + d0.len()].copy_from_slice(&d0);
    }
    if !d1.is_empty() {
        out[d1_off..d1_off + d1.len()].copy_from_slice(&d1);
    }
    out[pa_off..pa_off + preagg_bytes.len()].copy_from_slice(preagg_bytes);
    Ok(out)
}

/// Decoded `SEC_LOOKUP_RAW_CUBE` (`RAWC` v1) section.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LookupRawCube<'a> {
    pub hdr: LookupRawHdr,
    pub dicts: [Vec<Vec<u8>>; 2],
    pub preagg_bytes: &'a [u8],
}

pub fn decode_lookup_raw_cube(data: &[u8]) -> Result<LookupRawCube<'_>, SiftError> {
    let hdr = LookupRawHdr::decode(data)?;
    if hdr.magic != SIFT_LOOKUP_RAW_MAGIC
        || hdr.version != SIFT_LOOKUP_RAW_VERSION
        || hdr.flags != 0
    {
        return Err(SiftError::CorruptIndex {
            msg: "invalid SEC_LOOKUP_RAW_CUBE header".to_owned(),
            detail: String::new(),
        });
    }
    let mut dicts: [Vec<Vec<u8>>; 2] = [Vec::new(), Vec::new()];
    for (i, slot) in dicts.iter_mut().enumerate() {
        let off = hdr.dict_off[i] as usize;
        let len = hdr.dict_len[i] as usize;
        if len > 0 {
            if off < LookupRawHdr::WIRE_SIZE || off + len > data.len() {
                return Err(SiftError::CorruptIndex {
                    msg: format!("SEC_LOOKUP_RAW_CUBE dict[{i}] out of bounds"),
                    detail: String::new(),
                });
            }
            *slot = decode_sorted_dict(&data[off..off + len])?;
        }
    }
    let pa_off = hdr.preagg_off as usize;
    let pa_len = hdr.preagg_len as usize;
    if pa_off < LookupRawHdr::WIRE_SIZE || pa_off + pa_len > data.len() {
        return Err(SiftError::CorruptIndex {
            msg: "SEC_LOOKUP_RAW_CUBE preagg payload out of bounds".to_owned(),
            detail: String::new(),
        });
    }
    Ok(LookupRawCube {
        hdr,
        dicts,
        preagg_bytes: &data[pa_off..pa_off + pa_len],
    })
}

/// Lookup probe cache (`cache.c` / `probe.c`) resolving `fk -> entity_attr` and
/// `(entity_attr, key0, key1) -> mapped output values` for zero-base-decode remap.
#[derive(Clone, Debug, Default)]
pub struct LookupProbeCache {
    entities: HashMap<i64, Vec<u8>>,
    mappings: HashMap<Vec<u8>, Vec<u8>>,
    pub hits: u64,
    pub misses: u64,
}

impl LookupProbeCache {
    pub fn insert_entity(&mut self, fk: i64, attr: Vec<u8>) {
        self.entities.insert(fk, attr);
    }

    pub fn insert_mapping(&mut self, parts: [Option<&[u8]>; 3], mapped_out: Vec<u8>) {
        if let Some(canon) = encode_composite(parts) {
            self.mappings.insert(canon, mapped_out);
        }
    }

    pub fn probe(&mut self, fk: i64, key0: Option<&[u8]>, key1: Option<&[u8]>) -> Option<&[u8]> {
        let Some(attr) = self.entities.get(&fk) else {
            self.misses += 1;
            return None;
        };
        let canon = encode_composite([Some(attr.as_slice()), key0, key1])?;
        match self.mappings.get(&canon) {
            Some(val) => {
                self.hits += 1;
                Some(val.as_slice())
            }
            None => {
                self.misses += 1;
                None
            }
        }
    }

    /// Remaps raw intermediate `(fk, raw_key) -> count` states into new output
    /// groups without decoding any base granules (`raw_cube_remap.c`).
    pub fn remap_raw_states(
        &mut self,
        raw_states: &[(i64, Vec<u8>, u64)],
    ) -> BTreeMap<Option<Vec<u8>>, u64> {
        let mut grouped: BTreeMap<Option<Vec<u8>>, u64> = BTreeMap::new();
        for (fk, raw_key, count) in raw_states {
            let mapped = self
                .probe(*fk, Some(raw_key.as_slice()), None)
                .map(<[u8]>::to_vec);
            *grouped.entry(mapped).or_insert(0) += *count;
        }
        grouped
    }
}

/// Computes the deterministic CRC32C view hash matching `compute_view_hash()` in `route.c`.
pub fn compute_route_view_hash(spec_bytes: &[u8], where_sql: Option<&str>) -> u32 {
    let mut buf = spec_bytes.to_vec();
    if let Some(w) = where_sql {
        buf.extend_from_slice(w.as_bytes());
    }
    crc32c(&buf)
}
