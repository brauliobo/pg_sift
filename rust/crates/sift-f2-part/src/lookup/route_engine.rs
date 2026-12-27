//! Safe Rust engine for `SEC_LOOKUP_ROUTE` (`src/col/f2/lookup/route.c`).
//!
//! Owns the route-view leaf table, bounded dirty-view bitmap cache, RDEP
//! lookups, live-payload dedup/ownership matching, fold planning, RDEP leaf
//! building, and `SEC_LOOKUP_ROUTE` section serialization.

use std::collections::HashMap;

use crate::le;
use crate::lookup::{route_find_payload, route_plan_folds};
use crate::rdep::{
    RdepBuilder, RdepDir, SIFT_RDEP_DOMAIN_CANDIDATE_ONLY, SIFT_RDEP_DOMAIN_LOOKUP_ENTITY,
    SIFT_RDEP_DOMAIN_LOOKUP_MAP,
};
use crate::rup8_u64;

pub(crate) const SIFT_LOOKUP_ROUTE_MAGIC: u32 = 0x5452_4B4C;
pub(crate) const SIFT_LOOKUP_ROUTE_VERSION: u16 = 1;
pub(crate) const SIFT_LOOKUP_ROUTE_HDR_BYTES: usize = 104;
pub(crate) const SIFT_LOOKUP_ROUTE_CACHE_MAX: usize = 16;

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

/// Decoded header of one `SEC_LOOKUP_ROUTE` leaf.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct RouteLeafHdr {
    pub npayloads: u32,
    pub payloads_off: u32,
    pub rdep_off: u32,
    pub rdep_len: u32,
    pub id: RouteHdrIdentity,
}

impl RouteLeafHdr {
    pub fn decode(data: &[u8]) -> Option<Self> {
        if data.len() < SIFT_LOOKUP_ROUTE_HDR_BYTES {
            return None;
        }
        let read_loc = |o: usize| {
            [
                le::u32_at(data, o),
                le::u32_at(data, o + 4),
                le::u32_at(data, o + 8),
            ]
        };
        Some(Self {
            npayloads: le::u32_at(data, 8),
            payloads_off: le::u32_at(data, 12),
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
        le::put_u32_at(dst, 0, SIFT_LOOKUP_ROUTE_MAGIC);
        le::put_u16_at(dst, 4, SIFT_LOOKUP_ROUTE_VERSION);
        le::put_u16_at(dst, 6, 0);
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

/// One validated route leaf loaded into memory.
#[derive(Clone, Debug)]
pub struct RouteLeafData {
    pub hdr: RouteLeafHdr,
    pub payload_gens: Vec<u64>,
    pub rdep_data: Vec<u8>,
    pub bm_base: u32,
}

impl RouteLeafData {
    pub fn from_section(sec: &[u8], expected: &RouteHdrIdentity) -> Option<Self> {
        let hdr = RouteLeafHdr::decode(sec)?;
        if hdr.id != *expected {
            return None;
        }
        let poff = hdr.payloads_off as usize;
        let plen = (hdr.npayloads as usize).checked_mul(8)?;
        if poff.checked_add(plen)? > sec.len() {
            return None;
        }
        let mut payload_gens = Vec::with_capacity(hdr.npayloads as usize);
        for i in 0..(hdr.npayloads as usize) {
            payload_gens.push(le::u64_at(sec, poff + i * 8));
        }
        let rdep_data = if hdr.rdep_len > 0 {
            let roff = hdr.rdep_off as usize;
            let rlen = hdr.rdep_len as usize;
            if roff.checked_add(rlen)? > sec.len() {
                return None;
            }
            sec[roff..roff + rlen].to_vec()
        } else {
            Vec::new()
        };
        Some(Self {
            hdr,
            payload_gens,
            rdep_data,
            bm_base: 0,
        })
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

    #[allow(clippy::too_many_arguments)]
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
                let Ok(dir) = RdepDir::open(&leaf.rdep_data) else {
                    continue;
                };
                let byte_base = (leaf.bm_base / 8) as usize;
                let sub = &mut bm[byte_base..];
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
    sorted.sort_by_key(|&(g, _)| g);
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

/// Builds the serialized `SEC_LOOKUP_ROUTE` section bytes for a newly folded/fresh leaf.
///
/// `fresh_rdeps[k]` holds `(ordinal, Option<rdep_slice_bytes>)` for each unowned live payload:
/// - `Some(Some(bytes))`: copy every distinct `(domain, binding_id, key_hash)` key from `bytes`
/// - `Some(None)`: bypass-only payload (adds nothing)
/// - `None`: fallback candidate-only (`CANDIDATE_ONLY` domain)
pub fn build_route_leaf_section(
    id: RouteHdrIdentity,
    plan: &RouteFinishPlan,
    prior_leaves: &[RouteLeafData],
    fresh_rdeps: &[(u32, Option<Option<&[u8]>>)],
    rdep_budget: u64,
) -> Option<Vec<u8>> {
    let mut rb = RdepBuilder::new(rdep_budget);
    for (pi, leaf) in prior_leaves.iter().enumerate() {
        if rb.overflowed() {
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
        if !leaf.rdep_data.is_empty()
            && let Ok(dir) = RdepDir::open(&leaf.rdep_data)
        {
            let _ = dir.for_each(|dom, bid, kh, old_pidx| {
                if let Some(&mapped) = old_to_new.get(old_pidx as usize)
                    && mapped >= 0
                {
                    rb.add_hash(dom, bid, kh, mapped as u32);
                }
            });
        }
    }
    for &(pidx, state) in fresh_rdeps {
        if rb.overflowed() {
            break;
        }
        match state {
            None => rb.add_i64(SIFT_RDEP_DOMAIN_CANDIDATE_ONLY, 0, 0, pidx),
            Some(None) => {}
            Some(Some(bytes)) => {
                if let Ok(dir) = RdepDir::open(bytes) {
                    dir.for_each_key(|dom, bid, kh| {
                        rb.add_hash(dom, bid, kh, pidx);
                    });
                }
            }
        }
    }
    if rb.overflowed() {
        return None;
    }
    let n = plan.new_leaf_gens.len() as u32;
    let rdep_buf = rb.finish(n).ok().flatten();
    let rdep_len = rdep_buf.as_ref().map_or(0u64, |b| b.len() as u64);
    let gens_end = (SIFT_LOOKUP_ROUTE_HDR_BYTES as u64) + u64::from(n) * 8;
    let rdep_off = if rdep_len > 0 { rup8_u64(gens_end) } else { 0 };
    let total_len = if rdep_len > 0 {
        rdep_off + rdep_len
    } else {
        gens_end
    };
    let mut out = vec![0u8; total_len as usize];
    let hdr = RouteLeafHdr {
        npayloads: n,
        payloads_off: SIFT_LOOKUP_ROUTE_HDR_BYTES as u32,
        rdep_off: rdep_off as u32,
        rdep_len: rdep_len as u32,
        id,
    };
    hdr.encode(&mut out[..SIFT_LOOKUP_ROUTE_HDR_BYTES]);
    for (i, &g) in plan.new_leaf_gens.iter().enumerate() {
        le::put_u64_at(&mut out, SIFT_LOOKUP_ROUTE_HDR_BYTES + i * 8, g);
    }
    if let Some(rb_bytes) = rdep_buf {
        let ro = rdep_off as usize;
        out[ro..ro + rb_bytes.len()].copy_from_slice(&rb_bytes);
    }
    Some(out)
}
