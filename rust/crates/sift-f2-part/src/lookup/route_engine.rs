//! Safe Rust engine for `SEC_LOOKUP_ROUTE` (`src/col/f2/lookup/route.c`).
//!
//! Owns the route-view leaf table, bounded dirty-view bitmap cache, RDEP
//! lookups (`LKRT` v1 monolithic and `LKRT` v2 hash-sharded), live-payload
//! dedup/ownership matching, fold planning, RDEP leaf building, and
//! `SEC_LOOKUP_ROUTE` section serialization.

use std::collections::HashMap;

use crate::le;
use crate::lookup::{route_find_payload, route_plan_folds};
use crate::rdep::{
    RdepBuilder, RdepDir, RdepDirHdr, RdepEntry, SIFT_RDEP_DOMAIN_CANDIDATE_ONLY,
    SIFT_RDEP_DOMAIN_LOOKUP_ENTITY, SIFT_RDEP_DOMAIN_LOOKUP_MAP, SIFT_RDEP_MAGIC,
    SIFT_RDEP_VERSION, rdep_i64_key,
};
use crate::rup8_u64;

pub const SIFT_LOOKUP_ROUTE_MAGIC: u32 = 0x5452_4B4C;
pub const SIFT_LOOKUP_ROUTE_VERSION: u16 = 1;
pub const SIFT_LOOKUP_ROUTE_VERSION_V2: u16 = 2;
pub const SIFT_LOOKUP_ROUTE_V2_MIN_SHARDS: u16 = 16;
pub const SIFT_LOOKUP_ROUTE_V2_MAX_SHARDS: u16 = 64;
pub const SIFT_LOOKUP_ROUTE_V2_DEFAULT_SHARDS: u16 = 16;
pub const SIFT_LOOKUP_ROUTE_V2_AUTO_THRESHOLD: usize = 4096;
pub(crate) const SIFT_LOOKUP_ROUTE_V2_SHARD_MASK: u16 = 0x00FF;
pub(crate) const SIFT_LOOKUP_ROUTE_V2_F_HAS_CAND_ONLY: u16 = 0x8000;
pub(crate) const SIFT_LOOKUP_ROUTE_HDR_BYTES: usize = 104;
pub(crate) const SIFT_LOOKUP_ROUTE_CACHE_MAX: usize = 16;

/// Returns true iff `nshards` is a valid `LKRT` v2 shard count (power of 2 in `16..=64`).
#[inline]
pub const fn route_v2_valid_nshards(nshards: u16) -> bool {
    nshards >= SIFT_LOOKUP_ROUTE_V2_MIN_SHARDS
        && nshards <= SIFT_LOOKUP_ROUTE_V2_MAX_SHARDS
        && nshards.is_power_of_two()
}

/// Deterministic shard assignment for an `LKRT` v2 RDEP key `(domain, binding_id, key_hash)`.
#[inline]
pub const fn route_v2_shard_for_key(
    domain: u8,
    binding_id: u64,
    key_hash: u64,
    nshards: u16,
) -> usize {
    let mut h = key_hash
        ^ binding_id.rotate_left(17)
        ^ (domain as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    h ^= h >> 30;
    h = h.wrapping_mul(0xBF58_476D_1CE4_E5B9);
    h ^= h >> 27;
    h = h.wrapping_mul(0x94D0_49BB_1331_11EB);
    h ^= h >> 31;
    (h as usize) & ((nshards as usize) - 1)
}

/// O(1) header-only validation of an embedded `RDEP` v1 blob (avoids decoding all entries).
fn validate_rdep_hdr_fast(data: &[u8]) -> bool {
    let Ok(hdr) = RdepDirHdr::decode(data) else {
        return false;
    };
    if hdr.magic != SIFT_RDEP_MAGIC
        || hdr.version != SIFT_RDEP_VERSION
        || hdr.flags != 0
        || hdr.entries_off as usize != RdepDirHdr::WIRE_SIZE
        || (hdr.total_bytes as usize) > data.len()
        || (hdr.total_bytes as usize) < RdepDirHdr::WIRE_SIZE
    {
        return false;
    }
    let entries_end =
        u64::from(hdr.entries_off) + u64::from(hdr.nentries) * (RdepEntry::WIRE_SIZE as u64);
    entries_end <= u64::from(hdr.total_bytes)
        && u64::from(hdr.key_data_off) == entries_end
        && hdr.post_data_off >= hdr.key_data_off
        && hdr.post_data_off <= hdr.total_bytes
}

/// Identity fields checked against `SiftDerivedListBuildView` (`route_hdr_matches_view`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct RouteHdrIdentity {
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
}

/// Decoded header of one `SEC_LOOKUP_ROUTE` leaf (`LKRT` v1 or v2).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct RouteLeafHdr {
    pub version: u16,
    pub flags: u16,
    pub npayloads: u32,
    pub payloads_off: u32,
    pub rdep_off: u32,
    pub rdep_len: u32,
    pub id: RouteHdrIdentity,
}

impl RouteLeafHdr {
    /// Returns the number of RDEP shards (`1` for v1, `16..=64` for v2).
    #[inline]
    pub const fn nshards(&self) -> u16 {
        if self.version == SIFT_LOOKUP_ROUTE_VERSION_V2 {
            self.flags & SIFT_LOOKUP_ROUTE_V2_SHARD_MASK
        } else {
            1
        }
    }

    /// Returns true if this leaf may contain `CANDIDATE_ONLY` fallback entries.
    #[inline]
    pub const fn has_candidate_only(&self) -> bool {
        if self.version == SIFT_LOOKUP_ROUTE_VERSION_V2 {
            (self.flags & SIFT_LOOKUP_ROUTE_V2_F_HAS_CAND_ONLY) != 0
        } else {
            true
        }
    }

    pub fn decode(data: &[u8]) -> Option<Self> {
        if data.len() < SIFT_LOOKUP_ROUTE_HDR_BYTES {
            return None;
        }
        let magic = le::u32_at(data, 0);
        let version = le::u16_at(data, 4);
        let flags = le::u16_at(data, 6);
        let payloads_off = le::u32_at(data, 12);
        if magic != SIFT_LOOKUP_ROUTE_MAGIC
            || payloads_off != SIFT_LOOKUP_ROUTE_HDR_BYTES as u32
        {
            return None;
        }
        match version {
            SIFT_LOOKUP_ROUTE_VERSION => {
                if flags != 0 {
                    return None;
                }
            }
            SIFT_LOOKUP_ROUTE_VERSION_V2 => {
                let allowed =
                    SIFT_LOOKUP_ROUTE_V2_SHARD_MASK | SIFT_LOOKUP_ROUTE_V2_F_HAS_CAND_ONLY;
                if (flags & !allowed) != 0
                    || !route_v2_valid_nshards(flags & SIFT_LOOKUP_ROUTE_V2_SHARD_MASK)
                {
                    return None;
                }
            }
            _ => return None,
        }
        let read_loc = |o: usize| {
            [
                le::u32_at(data, o),
                le::u32_at(data, o + 4),
                le::u32_at(data, o + 8),
            ]
        };
        Some(Self {
            version,
            flags,
            npayloads: le::u32_at(data, 8),
            payloads_off,
            rdep_off: le::u32_at(data, 16),
            rdep_len: le::u32_at(data, 20),
            id: RouteHdrIdentity {
                spec64: le::u64_at(data, 24),
                entity_relid: le::u32_at(data, 32),
                entity_jrnl_oid: le::u32_at(data, 36),
                lookup_relid: le::u32_at(data, 40),
                lookup_jrnl_oid: le::u32_at(data, 44),
                entity_rel_loc: read_loc(48),
                entity_jrnl_loc: read_loc(60),
                lookup_rel_loc: read_loc(72),
                lookup_jrnl_loc: read_loc(84),
                view_hash: le::u32_at(data, 96),
            },
        })
    }

    pub fn encode(&self, dst: &mut [u8]) {
        let put_loc = |buf: &mut [u8], o: usize, loc: [u32; 3]| {
            le::put_u32_at(buf, o, loc[0]);
            le::put_u32_at(buf, o + 4, loc[1]);
            le::put_u32_at(buf, o + 8, loc[2]);
        };
        let ver = if self.version == 0 {
            SIFT_LOOKUP_ROUTE_VERSION
        } else {
            self.version
        };
        le::put_u32_at(dst, 0, SIFT_LOOKUP_ROUTE_MAGIC);
        le::put_u16_at(dst, 4, ver);
        le::put_u16_at(dst, 6, self.flags);
        le::put_u32_at(dst, 8, self.npayloads);
        le::put_u32_at(dst, 12, self.payloads_off);
        le::put_u32_at(dst, 16, self.rdep_off);
        le::put_u32_at(dst, 20, self.rdep_len);
        le::put_u64_at(dst, 24, self.id.spec64);
        le::put_u32_at(dst, 32, self.id.entity_relid);
        le::put_u32_at(dst, 36, self.id.entity_jrnl_oid);
        le::put_u32_at(dst, 40, self.id.lookup_relid);
        le::put_u32_at(dst, 44, self.id.lookup_jrnl_oid);
        put_loc(dst, 48, self.id.entity_rel_loc);
        put_loc(dst, 60, self.id.entity_jrnl_loc);
        put_loc(dst, 72, self.id.lookup_rel_loc);
        put_loc(dst, 84, self.id.lookup_jrnl_loc);
        le::put_u32_at(dst, 96, self.id.view_hash);
        le::put_u32_at(dst, 100, 0);
    }
}

/// Validates a `SEC_LOOKUP_ROUTE` (`LKRT` v1 or v2) section header and structural offsets.
pub fn validate_route_leaf_header(sec: &[u8]) -> Result<RouteLeafHdr, &'static str> {
    let hdr = RouteLeafHdr::decode(sec).ok_or("lookup route header is truncated or invalid")?;
    let poff = hdr.payloads_off as usize;
    let plen = (hdr.npayloads as usize)
        .checked_mul(8)
        .ok_or("lookup route payload table overflows")?;
    let gens_end = poff
        .checked_add(plen)
        .ok_or("lookup route payload table overflows")?;
    if gens_end > sec.len() {
        return Err("lookup route payload table exceeds section");
    }
    if hdr.rdep_len == 0 {
        if hdr.rdep_off != 0 {
            return Err("lookup route empty rdep has non-zero offset");
        }
        return Ok(hdr);
    }
    let roff = hdr.rdep_off as usize;
    let rlen = hdr.rdep_len as usize;
    let min_roff = rup8_u64(gens_end as u64) as usize;
    if roff < min_roff
        || roff.checked_add(rlen).is_none_or(|end| end > sec.len())
    {
        return Err("lookup route rdep region lies outside section");
    }
    let rdep = &sec[roff..roff + rlen];
    if hdr.version == SIFT_LOOKUP_ROUTE_VERSION {
        if !validate_rdep_hdr_fast(rdep) {
            return Err("lookup route v1 rdep header is invalid");
        }
    } else {
        let nshards = hdr.nshards() as usize;
        let dir_bytes = nshards * 8;
        if rdep.len() < dir_bytes {
            return Err("lookup route v2 shard directory is truncated");
        }
        for s in 0..nshards {
            let soff = le::u32_at(rdep, s * 8) as usize;
            let slen = le::u32_at(rdep, s * 8 + 4) as usize;
            if slen == 0 {
                if soff != 0 {
                    return Err("lookup route v2 empty shard has non-zero offset");
                }
                continue;
            }
            if soff < dir_bytes
                || soff.checked_add(slen).is_none_or(|end| end > rdep.len())
                || !validate_rdep_hdr_fast(&rdep[soff..soff + slen])
            {
                return Err("lookup route v2 shard slice is invalid");
            }
        }
    }
    Ok(hdr)
}

/// Statistics returned by a selective `LKRT` v2 probe.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct RouteProbeStats {
    pub shards_total: u16,
    pub shards_decoded: u16,
}

/// One validated route leaf loaded into memory (`LKRT` v1 or v2).
#[derive(Clone, Debug)]
pub struct RouteLeafData {
    pub hdr: RouteLeafHdr,
    pub payload_gens: Vec<u64>,
    pub rdep_data: Vec<u8>,
    /// Parsed `(off, len)` shard directory for `LKRT` v2 leaves (empty for v1).
    pub shard_dir: Vec<(u32, u32)>,
    pub bm_base: u32,
}

impl RouteLeafData {
    pub fn from_section(sec: &[u8], expected: &RouteHdrIdentity) -> Option<Self> {
        let hdr = validate_route_leaf_header(sec).ok()?;
        if hdr.id != *expected {
            return None;
        }
        let poff = hdr.payloads_off as usize;
        let mut payload_gens = Vec::with_capacity(hdr.npayloads as usize);
        for i in 0..(hdr.npayloads as usize) {
            payload_gens.push(le::u64_at(sec, poff + i * 8));
        }
        let rdep_data = if hdr.rdep_len > 0 {
            let roff = hdr.rdep_off as usize;
            let rlen = hdr.rdep_len as usize;
            sec[roff..roff + rlen].to_vec()
        } else {
            Vec::new()
        };
        let shard_dir = if hdr.version == SIFT_LOOKUP_ROUTE_VERSION_V2 && !rdep_data.is_empty() {
            let nshards = hdr.nshards() as usize;
            let mut dir = Vec::with_capacity(nshards);
            for s in 0..nshards {
                dir.push((
                    le::u32_at(&rdep_data, s * 8),
                    le::u32_at(&rdep_data, s * 8 + 4),
                ));
            }
            dir
        } else {
            Vec::new()
        };
        Some(Self {
            hdr,
            payload_gens,
            rdep_data,
            shard_dir,
            bm_base: 0,
        })
    }

    /// Iterates every `(domain, binding_id, key_hash, payload_ordinal)` entry in v1 or v2 leaves.
    pub fn for_each_rdep(&self, mut cb: impl FnMut(u8, u64, u64, u32)) {
        if self.rdep_data.is_empty() {
            return;
        }
        if self.hdr.version == SIFT_LOOKUP_ROUTE_VERSION_V2 {
            for &(soff, slen) in &self.shard_dir {
                if slen == 0 {
                    continue;
                }
                let start = soff as usize;
                let end = start + (slen as usize);
                if let Ok(dir) = RdepDir::open(&self.rdep_data[start..end]) {
                    let _ = dir.for_each(&mut cb);
                }
            }
        } else if let Ok(dir) = RdepDir::open(&self.rdep_data) {
            let _ = dir.for_each(cb);
        }
    }

    /// Probes an `LKRT` v2 leaf by deserializing ONLY the shards touched by `entity_ids`,
    /// `map_hashes`, and (when present) `CANDIDATE_ONLY`.
    pub fn affected_payloads_v2_selective(
        &self,
        bm_sub: &mut [u8],
        entity_unchanged: bool,
        lookup_unchanged: bool,
        entity_ids: &[i64],
        map_hashes: &[i64],
    ) -> RouteProbeStats {
        let nshards = self.hdr.nshards();
        if self.rdep_data.is_empty() || self.shard_dir.is_empty() {
            return RouteProbeStats {
                shards_total: nshards,
                shards_decoded: 0,
            };
        }
        let spec64 = self.hdr.id.spec64;
        let has_cand = self.hdr.has_candidate_only();
        let cand_shard =
            route_v2_shard_for_key(SIFT_RDEP_DOMAIN_CANDIDATE_ONLY, 0, rdep_i64_key(0), nshards);

        let mut shard_mask: u64 = 0;
        if has_cand {
            shard_mask |= 1u64 << cand_shard;
        }
        if !entity_unchanged {
            for &eid in entity_ids {
                let s = route_v2_shard_for_key(
                    SIFT_RDEP_DOMAIN_LOOKUP_ENTITY,
                    spec64,
                    rdep_i64_key(eid),
                    nshards,
                );
                shard_mask |= 1u64 << s;
            }
        }
        if !lookup_unchanged {
            for &mh in map_hashes {
                let s = route_v2_shard_for_key(
                    SIFT_RDEP_DOMAIN_LOOKUP_MAP,
                    spec64,
                    mh as u64,
                    nshards,
                );
                shard_mask |= 1u64 << s;
            }
        }

        let lim = self.hdr.npayloads;
        let mut decoded = 0u16;
        let mut rem = shard_mask;
        while rem != 0 {
            let s = rem.trailing_zeros() as usize;
            rem &= rem - 1;
            let Some(&(soff, slen)) = self.shard_dir.get(s) else {
                continue;
            };
            if slen == 0 {
                continue;
            }
            let start = soff as usize;
            let end = start + (slen as usize);
            let Ok(dir) = RdepDir::open(&self.rdep_data[start..end]) else {
                continue;
            };
            decoded += 1;
            if has_cand && s == cand_shard
                && let Ok(cands) = dir.lookup_i64(SIFT_RDEP_DOMAIN_CANDIDATE_ONLY, 0, 0)
            {
                mark_slices(bm_sub, lim, &cands);
            }
            if !entity_unchanged {
                for &eid in entity_ids {
                    if route_v2_shard_for_key(
                        SIFT_RDEP_DOMAIN_LOOKUP_ENTITY,
                        spec64,
                        rdep_i64_key(eid),
                        nshards,
                    ) == s
                        && let Ok(hits) =
                            dir.lookup_i64(SIFT_RDEP_DOMAIN_LOOKUP_ENTITY, spec64, eid)
                    {
                        mark_slices(bm_sub, lim, &hits);
                    }
                }
            }
            if !lookup_unchanged {
                for &mh in map_hashes {
                    if route_v2_shard_for_key(
                        SIFT_RDEP_DOMAIN_LOOKUP_MAP,
                        spec64,
                        mh as u64,
                        nshards,
                    ) == s
                        && let Ok(hits) =
                            dir.lookup_hash_any_key(SIFT_RDEP_DOMAIN_LOOKUP_MAP, spec64, mh as u64)
                    {
                        mark_slices(bm_sub, lim, &hits);
                    }
                }
            }
        }
        RouteProbeStats {
            shards_total: nshards,
            shards_decoded: decoded,
        }
    }
}

/// Pure-Rust `SiftLookupRouteView` holding open leaves and bounded dirty-bitmap cache.
#[derive(Clone, Debug, Default)]
pub struct RouteViewEngine {
    pub leaves: Vec<RouteLeafData>,
    pub bm_bits: u32,
    cache: HashMap<Vec<u8>, (bool, Vec<u8>)>,
}

fn mark_slices(bm: &mut [u8], limit: u32, slices: &[u32]) {
    for &s in slices {
        if s < limit {
            let idx = (s >> 3) as usize;
            if idx < bm.len() {
                bm[idx] |= 1u8 << (s & 7);
            }
        }
    }
}

impl RouteViewEngine {
    pub fn push_leaf(&mut self, mut leaf: RouteLeafData) {
        leaf.bm_base = self.bm_bits;
        let aligned = (leaf.hdr.npayloads.saturating_add(7)) & !7;
        self.bm_bits = self.bm_bits.saturating_add(aligned);
        self.leaves.push(leaf);
    }

    pub fn affected_bitmap(
        &mut self,
        dirty_key: &[u8],
        entity_unchanged: bool,
        entity_exact: bool,
        entity_unkeyed_add: bool,
        lookup_unchanged: bool,
        lookup_exact: bool,
        entity_ids: &[i64],
        map_hashes: &[i64],
    ) -> (bool, Option<&[u8]>) {
        if self.cache.contains_key(dirty_key) {
            let (exact, bm) = &self.cache[dirty_key];
            return (*exact, (*exact).then_some(bm.as_slice()));
        }
        if self.cache.len() >= SIFT_LOOKUP_ROUTE_CACHE_MAX {
            self.cache.clear();
        }
        let exact = (entity_unchanged || (entity_exact && !entity_unkeyed_add))
            && (lookup_unchanged || lookup_exact);
        let mut bm = if exact {
            vec![0u8; (self.bm_bits as usize) / 8 + 1]
        } else {
            Vec::new()
        };
        if exact {
            for leaf in &self.leaves {
                if leaf.rdep_data.is_empty() {
                    continue;
                }
                let byte_base = (leaf.bm_base / 8) as usize;
                let sub = &mut bm[byte_base..];
                if leaf.hdr.version == SIFT_LOOKUP_ROUTE_VERSION_V2 {
                    let _ = leaf.affected_payloads_v2_selective(
                        sub,
                        entity_unchanged,
                        lookup_unchanged,
                        entity_ids,
                        map_hashes,
                    );
                    continue;
                }
                let Ok(dir) = RdepDir::open(&leaf.rdep_data) else {
                    continue;
                };
                let lim = leaf.hdr.npayloads;
                if let Ok(cands) = dir.lookup_i64(SIFT_RDEP_DOMAIN_CANDIDATE_ONLY, 0, 0) {
                    mark_slices(sub, lim, &cands);
                }
                if !entity_unchanged {
                    for &eid in entity_ids {
                        if let Ok(hits) =
                            dir.lookup_i64(SIFT_RDEP_DOMAIN_LOOKUP_ENTITY, leaf.hdr.id.spec64, eid)
                        {
                            mark_slices(sub, lim, &hits);
                        }
                    }
                }
                if !lookup_unchanged {
                    for &mh in map_hashes {
                        if let Ok(hits) = dir.lookup_hash_any_key(
                            SIFT_RDEP_DOMAIN_LOOKUP_MAP,
                            leaf.hdr.id.spec64,
                            mh as u64,
                        ) {
                            mark_slices(sub, lim, &hits);
                        }
                    }
                }
            }
        }
        self.cache.insert(dirty_key.to_vec(), (exact, bm));
        let (ex, ref bytes) = self.cache[dirty_key];
        (ex, ex.then_some(bytes.as_slice()))
    }

    pub fn payload_clean(&self, affected_bm: &[u8], payload_id: u64) -> bool {
        if payload_id == 0 {
            return false;
        }
        for leaf in &self.leaves {
            if let Some(idx) = route_find_payload(&leaf.payload_gens, payload_id) {
                let bit = leaf.bm_base + (idx as u32);
                let byte_i = (bit >> 3) as usize;
                return byte_i < affected_bm.len()
                    && (affected_bm[byte_i] & (1u8 << (bit & 7))) == 0;
            }
        }
        false
    }
}

/// Deduplicates and sorts `(derived_gen, record_index)` pairs (`collect_live` in `route.c`).
pub fn collect_unique_live_payloads(pairs: &[(u64, u32)]) -> Vec<(u64, u32)> {
    let mut sorted = pairs.to_vec();
    sift_host::sort::sort_by_key(&mut sorted[..], |&(g, _)| g);
    let mut out: Vec<(u64, u32)> = Vec::with_capacity(sorted.len());
    for (g, rec_i) in sorted {
        if out.last().is_none_or(|&(prev, _)| prev != g) {
            out.push((g, rec_i));
        }
    }
    out
}

/// Plans ownership, fold flags, fresh payload ordinals, and gens for `sift_lookup_route_finish`.
#[derive(Clone, Debug)]
pub struct RouteFinishPlan {
    pub live_gens: Vec<u64>,
    pub live_rec_idx: Vec<u32>,
    pub owner: Vec<i32>,
    pub ordinal: Vec<i32>,
    pub prior_fold: Vec<bool>,
    pub prior_live: Vec<u32>,
    pub new_leaf_gens: Vec<u64>,
}

pub fn plan_route_finish(
    live_pairs: &[(u64, u32)],
    prior_leaves: &[RouteLeafData],
    max_leaves: usize,
) -> RouteFinishPlan {
    let n = live_pairs.len();
    let live_gens: Vec<u64> = live_pairs.iter().map(|&(g, _)| g).collect();
    let live_rec_idx: Vec<u32> = live_pairs.iter().map(|&(_, i)| i).collect();
    let mut owner = vec![-1i32; n];
    let mut prior_live = vec![0u32; prior_leaves.len()];
    let mut prior_npay = Vec::with_capacity(prior_leaves.len());

    for (pi, leaf) in prior_leaves.iter().enumerate() {
        prior_npay.push(leaf.hdr.npayloads);
        for &pg in &leaf.payload_gens {
            if let Some(ni) = route_find_payload(&live_gens, pg)
                && owner[ni] < 0
            {
                owner[ni] = pi as i32;
                prior_live[pi] += 1;
            }
        }
    }
    let unowned = owner.iter().filter(|&&o| o < 0).count() as u32;
    let (prior_fold, size) = route_plan_folds(&prior_live, &prior_npay, unowned, max_leaves);
    let mut ordinal = vec![-1i32; n];
    let mut new_leaf_gens = Vec::with_capacity(size as usize);
    for i in 0..n {
        if owner[i] < 0 || prior_fold[owner[i] as usize] {
            ordinal[i] = new_leaf_gens.len() as i32;
            new_leaf_gens.push(live_gens[i]);
        }
    }
    RouteFinishPlan {
        live_gens,
        live_rec_idx,
        owner,
        ordinal,
        prior_fold,
        prior_live,
        new_leaf_gens,
    }
}

/// Serializes an `LKRT` v1 leaf section from `payload_gens` and an optional monolithic `RDEP` blob.
pub fn encode_flat_leaf(
    id: RouteHdrIdentity,
    payload_gens: &[u64],
    rdep_buf: Option<&[u8]>,
) -> Vec<u8> {
    let n = payload_gens.len() as u32;
    let rdep_len = rdep_buf.map_or(0u64, |b| b.len() as u64);
    let gens_end = (SIFT_LOOKUP_ROUTE_HDR_BYTES as u64) + u64::from(n) * 8;
    let rdep_off = if rdep_len > 0 { rup8_u64(gens_end) } else { 0 };
    let total_len = if rdep_len > 0 {
        rdep_off + rdep_len
    } else {
        gens_end
    };
    let mut out = vec![0u8; total_len as usize];
    let hdr = RouteLeafHdr {
        version: SIFT_LOOKUP_ROUTE_VERSION,
        flags: 0,
        npayloads: n,
        payloads_off: SIFT_LOOKUP_ROUTE_HDR_BYTES as u32,
        rdep_off: rdep_off as u32,
        rdep_len: rdep_len as u32,
        id,
    };
    hdr.encode(&mut out[..SIFT_LOOKUP_ROUTE_HDR_BYTES]);
    for (i, &g) in payload_gens.iter().enumerate() {
        le::put_u64_at(&mut out, SIFT_LOOKUP_ROUTE_HDR_BYTES + i * 8, g);
    }
    if let Some(rb_bytes) = rdep_buf {
        let ro = rdep_off as usize;
        out[ro..ro + rb_bytes.len()].copy_from_slice(rb_bytes);
    }
    out
}

/// Serializes an `LKRT` v2 hash-sharded leaf section from `payload_gens` and `nshards` RDEP sub-blobs.
pub fn encode_v2_leaf(
    id: RouteHdrIdentity,
    payload_gens: &[u64],
    shard_bufs: &[Option<Vec<u8>>],
    has_candidate_only: bool,
) -> Option<Vec<u8>> {
    let nshards = u16::try_from(shard_bufs.len()).ok()?;
    if !route_v2_valid_nshards(nshards) {
        return None;
    }
    let n = u32::try_from(payload_gens.len()).ok()?;
    let has_any = shard_bufs
        .iter()
        .any(|b| b.as_ref().is_some_and(|v| !v.is_empty()));
    let gens_end = (SIFT_LOOKUP_ROUTE_HDR_BYTES as u64) + u64::from(n) * 8;
    let flags = nshards
        | if has_candidate_only {
            SIFT_LOOKUP_ROUTE_V2_F_HAS_CAND_ONLY
        } else {
            0
        };
    if !has_any {
        let mut out = vec![0u8; gens_end as usize];
        let hdr = RouteLeafHdr {
            version: SIFT_LOOKUP_ROUTE_VERSION_V2,
            flags,
            npayloads: n,
            payloads_off: SIFT_LOOKUP_ROUTE_HDR_BYTES as u32,
            rdep_off: 0,
            rdep_len: 0,
            id,
        };
        hdr.encode(&mut out[..SIFT_LOOKUP_ROUTE_HDR_BYTES]);
        for (i, &g) in payload_gens.iter().enumerate() {
            le::put_u64_at(&mut out, SIFT_LOOKUP_ROUTE_HDR_BYTES + i * 8, g);
        }
        return Some(out);
    }

    let dir_bytes = (nshards as u64) * 8;
    let mut cursor = dir_bytes;
    let mut dir_entries = Vec::with_capacity(nshards as usize);
    for slot in shard_bufs {
        match slot.as_deref() {
            Some(b) if !b.is_empty() => {
                let off = rup8_u64(cursor);
                let len = u32::try_from(b.len()).ok()?;
                let off_u32 = u32::try_from(off).ok()?;
                dir_entries.push((off_u32, len));
                cursor = off + u64::from(len);
            }
            _ => dir_entries.push((0, 0)),
        }
    }
    let rdep_off = rup8_u64(gens_end);
    let rdep_len = u32::try_from(cursor).ok()?;
    let total_len = usize::try_from(rdep_off + u64::from(rdep_len)).ok()?;
    let mut out = vec![0u8; total_len];
    let hdr = RouteLeafHdr {
        version: SIFT_LOOKUP_ROUTE_VERSION_V2,
        flags,
        npayloads: n,
        payloads_off: SIFT_LOOKUP_ROUTE_HDR_BYTES as u32,
        rdep_off: u32::try_from(rdep_off).ok()?,
        rdep_len,
        id,
    };
    hdr.encode(&mut out[..SIFT_LOOKUP_ROUTE_HDR_BYTES]);
    for (i, &g) in payload_gens.iter().enumerate() {
        le::put_u64_at(&mut out, SIFT_LOOKUP_ROUTE_HDR_BYTES + i * 8, g);
    }
    let ro = rdep_off as usize;
    for (s, &(off, len)) in dir_entries.iter().enumerate() {
        le::put_u32_at(&mut out, ro + s * 8, off);
        le::put_u32_at(&mut out, ro + s * 8 + 4, len);
        if len > 0
            && let Some(b) = shard_bufs[s].as_deref()
        {
            let dst_start = ro + (off as usize);
            out[dst_start..dst_start + b.len()].copy_from_slice(b);
        }
    }
    Some(out)
}

/// Feeds folded prior leaves and fresh payload RDEP entries into `add(dom, bid, kh, pidx)`.
fn feed_route_rdep_entries(
    plan: &RouteFinishPlan,
    prior_leaves: &[RouteLeafData],
    fresh_rdeps: &[(u32, Option<Option<&[u8]>>)],
    mut overflowed: impl FnMut() -> bool,
    mut add: impl FnMut(u8, u64, u64, u32),
) {
    for (pi, leaf) in prior_leaves.iter().enumerate() {
        if overflowed() {
            break;
        }
        if !plan.prior_fold[pi] || plan.prior_live[pi] == 0 {
            continue;
        }
        let mut old_to_new = vec![-1i32; leaf.payload_gens.len()];
        for (j, &pg) in leaf.payload_gens.iter().enumerate() {
            if let Some(ni) = route_find_payload(&plan.live_gens, pg)
                && plan.owner[ni] == pi as i32
            {
                old_to_new[j] = plan.ordinal[ni];
            }
        }
        leaf.for_each_rdep(|dom, bid, kh, old_pidx| {
            if let Some(&mapped) = old_to_new.get(old_pidx as usize)
                && mapped >= 0
            {
                add(dom, bid, kh, mapped as u32);
            }
        });
    }
    for &(pidx, state) in fresh_rdeps {
        if overflowed() {
            break;
        }
        match state {
            None => add(
                SIFT_RDEP_DOMAIN_CANDIDATE_ONLY,
                0,
                rdep_i64_key(0),
                pidx,
            ),
            Some(None) => {}
            Some(Some(bytes)) => {
                if let Ok(dir) = RdepDir::open(bytes) {
                    dir.for_each_key(|dom, bid, kh| {
                        add(dom, bid, kh, pidx);
                    });
                }
            }
        }
    }
}

/// Builds a `SEC_LOOKUP_ROUTE` section using an explicit format `version` (`1` or `2`) and `nshards`.
pub fn build_route_leaf_section_with_version(
    id: RouteHdrIdentity,
    plan: &RouteFinishPlan,
    prior_leaves: &[RouteLeafData],
    fresh_rdeps: &[(u32, Option<Option<&[u8]>>)],
    rdep_budget: u64,
    version: u16,
    nshards: u16,
) -> Option<Vec<u8>> {
    let n = plan.new_leaf_gens.len() as u32;
    if version == SIFT_LOOKUP_ROUTE_VERSION {
        let mut rb = RdepBuilder::new(rdep_budget);
        feed_route_rdep_entries(
            plan,
            prior_leaves,
            fresh_rdeps,
            || false,
            |dom, bid, kh, pidx| {
                if !rb.overflowed() {
                    rb.add_hash(dom, bid, kh, pidx);
                }
            },
        );
        if rb.overflowed() {
            return None;
        }
        let rdep_buf = rb.finish(n).ok().flatten();
        return Some(encode_flat_leaf(id, &plan.new_leaf_gens, rdep_buf.as_deref()));
    }
    if version != SIFT_LOOKUP_ROUTE_VERSION_V2 || !route_v2_valid_nshards(nshards) {
        return None;
    }
    let mut shards: Vec<RdepBuilder> = (0..nshards)
        .map(|_| RdepBuilder::new(rdep_budget))
        .collect();
    let mut any_overflow = false;
    let mut has_cand_only = false;
    feed_route_rdep_entries(
        plan,
        prior_leaves,
        fresh_rdeps,
        || false,
        |dom, bid, kh, pidx| {
            if any_overflow {
                return;
            }
            if dom == SIFT_RDEP_DOMAIN_CANDIDATE_ONLY {
                has_cand_only = true;
            }
            let s = route_v2_shard_for_key(dom, bid, kh, nshards);
            shards[s].add_hash(dom, bid, kh, pidx);
            if shards[s].overflowed() {
                any_overflow = true;
            }
        },
    );
    if any_overflow {
        return None;
    }
    let mut shard_bufs = Vec::with_capacity(nshards as usize);
    let mut total_rdep_bytes = (nshards as u64) * 8;
    for rb in shards {
        let buf = rb.finish(n).ok().flatten();
        if let Some(ref b) = buf {
            total_rdep_bytes = rup8_u64(total_rdep_bytes) + (b.len() as u64);
        }
        shard_bufs.push(buf);
    }
    if rdep_budget > 0 && total_rdep_bytes > rdep_budget {
        return None;
    }
    encode_v2_leaf(id, &plan.new_leaf_gens, &shard_bufs, has_cand_only)
}

/// Builds the serialized `SEC_LOOKUP_ROUTE` section bytes for a newly folded/fresh leaf.
///
/// Auto-upgrades to `LKRT` v2 (`16` shards) when `plan.new_leaf_gens.len() > 4096`,
/// keeping `LKRT` v1 for smaller leaves.
pub fn build_route_leaf_section(
    id: RouteHdrIdentity,
    plan: &RouteFinishPlan,
    prior_leaves: &[RouteLeafData],
    fresh_rdeps: &[(u32, Option<Option<&[u8]>>)],
    rdep_budget: u64,
) -> Option<Vec<u8>> {
    if plan.new_leaf_gens.len() > SIFT_LOOKUP_ROUTE_V2_AUTO_THRESHOLD {
        build_route_leaf_section_with_version(
            id,
            plan,
            prior_leaves,
            fresh_rdeps,
            rdep_budget,
            SIFT_LOOKUP_ROUTE_VERSION_V2,
            SIFT_LOOKUP_ROUTE_V2_DEFAULT_SHARDS,
        )
    } else {
        build_route_leaf_section_with_version(
            id,
            plan,
            prior_leaves,
            fresh_rdeps,
            rdep_budget,
            SIFT_LOOKUP_ROUTE_VERSION,
            1,
        )
    }
}
