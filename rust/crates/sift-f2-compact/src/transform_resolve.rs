//! Multi-hop compaction lineage replay (`transform_resolve.c`) feeding
//! `sift-f2-derived` and `sift-f2-scope-store` zero-decode handoffs, plus a
//! bounded LRU `TransformRootCache` (`transform_root_cache.c`).

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use sift_f2_derived::DerivedLedger;
use sift_f2_manifest::SiftManifestScopeRef;
use sift_f2_part::{GranuleStateSec, PartHost};
use sift_f2_scope_store::{
    LineageEvent, LineageLog, LineageLogHdr, SIFT_LINEAGE_MAGIC, SIFT_LINEAGE_VERSION,
};
use sift_f2_wire::transform_log::{
    SIFT_TRANSFORM_DICT_CAP, SIFT_TRANSFORM_VERSION_V2, SIFT_XFORM_DICT_IDENTITY,
    SIFT_XFORM_DICT_REMAPPED, SIFT_XFORM_DICT_UNAVAILABLE, SIFT_XFORM_F_COL_LINEAGE,
    SIFT_XFORM_F_DELTA_FOLDED, SIFT_XFORM_F_DV_EXCISED, SIFT_XFORM_F_EXACT_RUNS,
    SIFT_XFORM_F_PARTIAL_RUNS, SIFT_XFORM_F_WHOLE_UNION, SIFT_XFORM_PART_DICT_IDENTITY,
    SIFT_XFORM_PART_FOLDED, SIFT_XFORM_RUN_COL_LINEAGE, SIFT_XFORM_RUN_DELTA_FOLDED,
    SIFT_XFORM_RUN_DV_EXCISED, SIFT_XFORM_RUN_EXACT, SIFT_XFORM_STATE_PART_FOLD, SiftTransformDict,
    SiftTransformPart, TransformEventWire,
};
use sift_host::{BlockNo, RelHandle, SiftError};

use crate::digest::{
    CompactLineageDict, CompactLineageGran, CompactLineageHdr, CompactLineageSrc,
    CompactLineageView, SIFT_CLNG_DELTA_FOLDED, SIFT_CLNG_DICT_IDENTITY, SIFT_CLNG_DICT_REMAPPED,
    SIFT_CLNG_DICT_UNMAPPED, SIFT_CLNG_DV_EXCISED, SIFT_CLNG_GRAN_COL_LINEAGE,
    SIFT_CLNG_GRAN_DV_EXCISED, SIFT_CLNG_GRAN_EXACT, SIFT_CLNG_GRAN_FOLDED,
    SIFT_CLNG_GRANULE_CONCAT, SIFT_CLNG_GRANULE_MAP, SIFT_CLNG_SRC_DICT_IDENTITY,
    SIFT_CLNG_SRC_FOLDED, SIFT_CLNG_WHOLE_PARTS, SIFT_COMPACT_LINEAGE_MAGIC,
    SIFT_COMPACT_LINEAGE_VERSION, build_folded_granule_state, event_gran_bloom, init_gran_blooms,
};
use crate::transform_log::{TransformRootData, read_transform_event};

const MAX_RESOLVE_HOPS: usize = 64;

// ---------------------------------------------------------------------------
// Bounded Per-Relation `TransformRootCache` (`transform_root_cache.c`)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
struct CachedRootEntry {
    scope_dir_gen: u64,
    scope_dir_blk: u32,
    scope_ref: SiftManifestScopeRef,
    data: Arc<TransformRootData>,
    bytes: usize,
    tick: u64,
}

/// Statistics tracked by [`TransformRootCache`].
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct TransformRootCacheStats {
    pub hits: u64,
    pub misses: u64,
    pub evictions: u64,
    pub entries: usize,
    pub bytes: usize,
}

/// Bounded per-relation LRU cache of decoded [`TransformRootData`] views (`transform_root_cache.c`).
#[derive(Debug)]
pub struct TransformRootCache {
    limit_bytes: usize,
    total_bytes: usize,
    tick: u64,
    hits: u64,
    misses: u64,
    evictions: u64,
    entries: HashMap<u64, CachedRootEntry>,
}

impl TransformRootCache {
    pub fn new(limit_bytes: usize) -> Self {
        Self {
            limit_bytes: limit_bytes.max(1024),
            total_bytes: 0,
            tick: 0,
            hits: 0,
            misses: 0,
            evictions: 0,
            entries: HashMap::new(),
        }
    }

    #[inline]
    fn estimate_bytes(rd: &TransformRootData) -> usize {
        64 + rd.dir.len() * 32 + rd.out_idx.len() * 16
    }

    /// Looks up a cached root by `(rel_key, scope_dir_gen, scope_dir_blk)`.
    pub fn lookup_dir(
        &mut self,
        rel_key: u64,
        scope_dir_gen: u64,
        scope_dir_blk: u32,
    ) -> Option<(SiftManifestScopeRef, Arc<TransformRootData>)> {
        if let Some(e) = self.entries.get_mut(&rel_key)
            && e.scope_dir_gen != 0
            && e.scope_dir_gen == scope_dir_gen
            && e.scope_dir_blk == scope_dir_blk
        {
            self.tick += 1;
            e.tick = self.tick;
            self.hits += 1;
            return Some((e.scope_ref, Arc::clone(&e.data)));
        }
        self.misses += 1;
        None
    }

    /// Looks up a cached root directly by `(rel_key, header_blk, meta_gen)`.
    pub fn lookup_part(
        &mut self,
        rel_key: u64,
        header_blk: u32,
        meta_gen: u64,
    ) -> Option<Arc<TransformRootData>> {
        if let Some(e) = self.entries.get_mut(&rel_key)
            && e.scope_ref.header_blk == header_blk
            && e.scope_ref.meta_gen == meta_gen
        {
            self.tick += 1;
            e.tick = self.tick;
            self.hits += 1;
            return Some(Arc::clone(&e.data));
        }
        self.misses += 1;
        None
    }

    /// Installs or replaces the cached root for `rel_key`, evicting LRU entries if needed.
    pub fn install(
        &mut self,
        rel_key: u64,
        scope_dir_gen: u64,
        scope_dir_blk: u32,
        scope_ref: SiftManifestScopeRef,
        data: Arc<TransformRootData>,
    ) {
        self.invalidate(rel_key);
        let bytes = Self::estimate_bytes(&data);
        if bytes > self.limit_bytes {
            return;
        }
        while self.total_bytes + bytes > self.limit_bytes && !self.entries.is_empty() {
            let victim = self
                .entries
                .iter()
                .min_by_key(|(_, e)| e.tick)
                .map(|(&k, _)| k);
            let Some(vk) = victim else { break };
            if let Some(removed) = self.entries.remove(&vk) {
                self.total_bytes = self.total_bytes.saturating_sub(removed.bytes);
                self.evictions += 1;
            }
        }
        self.tick += 1;
        self.total_bytes += bytes;
        self.entries.insert(
            rel_key,
            CachedRootEntry {
                scope_dir_gen,
                scope_dir_blk,
                scope_ref,
                data,
                bytes,
                tick: self.tick,
            },
        );
    }

    /// Repoints a cached entry after tail relocation without dropping the decoded `Arc`.
    pub fn repoint(
        &mut self,
        rel_key: u64,
        old_ref: &SiftManifestScopeRef,
        new_ref: &SiftManifestScopeRef,
    ) {
        let matches = self.entries.get(&rel_key).is_some_and(|e| {
            e.scope_ref.header_blk == old_ref.header_blk && e.scope_ref.meta_gen == old_ref.meta_gen
        });
        if matches {
            if let Some(e) = self.entries.get_mut(&rel_key) {
                e.scope_ref = *new_ref;
                e.scope_dir_gen = 0;
                e.scope_dir_blk = BlockNo::INVALID.as_u32();
            }
        } else {
            self.invalidate(rel_key);
        }
    }

    /// Invalidates the cached entry for `rel_key`.
    pub fn invalidate(&mut self, rel_key: u64) {
        if let Some(removed) = self.entries.remove(&rel_key) {
            self.total_bytes = self.total_bytes.saturating_sub(removed.bytes);
        }
    }

    pub fn stats(&self) -> TransformRootCacheStats {
        TransformRootCacheStats {
            hits: self.hits,
            misses: self.misses,
            evictions: self.evictions,
            entries: self.entries.len(),
            bytes: self.total_bytes,
        }
    }
}

// ---------------------------------------------------------------------------
// Multi-Hop Compaction Replay (`transform_resolve.c`)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
struct DictEntryBuf {
    src_idx: u32,
    leaf: u16,
    flags: u16,
    codes: Vec<u32>,
}

struct ResolvedChain {
    srcs: Vec<CompactLineageSrc>,
    src_seq: Vec<u64>,
    gmap: Option<Vec<CompactLineageGran>>,
    gran_att_bloom: Option<Vec<u64>>,
    event_folded_gs: Option<GranuleStateSec>,
    dicts: Vec<DictEntryBuf>,
    flags: u32,
    folded_att_bloom: u64,
    folded_delta_gen: u64,
    out_nrows: u64,
}

fn ledger_has_src_gen(prev: Option<&DerivedLedger>, src_gen: u64) -> bool {
    let Some(l) = prev else {
        return true;
    };
    l.records.iter().any(|r| r.link.src_gen == src_gen)
}

fn extract_event_fold_state(ev: &TransformEventWire, bloom: &mut u64, cut: Option<&mut u64>) {
    let mut best_cut = cut.as_deref().copied().unwrap_or(0);
    for st in &ev.states {
        if (st.flags & SIFT_XFORM_STATE_PART_FOLD) != 0 {
            *bloom |= st.delta_hash_lo;
            if st.delta_cut > best_cut {
                best_cut = st.delta_cut;
            }
        }
    }
    if let Some(c) = cut {
        *c = best_cut;
    }
}

pub(crate) fn lineage_src_from_xform(
    sp: &SiftTransformPart,
    parent_flags: u32,
) -> CompactLineageSrc {
    let dict_id = (sp.flags & SIFT_XFORM_PART_DICT_IDENTITY) != 0
        && (parent_flags & SIFT_CLNG_SRC_DICT_IDENTITY) != 0;
    let folded =
        (sp.flags & SIFT_XFORM_PART_FOLDED) != 0 || (parent_flags & SIFT_CLNG_SRC_FOLDED) != 0;
    CompactLineageSrc {
        src_gen: sp.generation,
        dv_gen: sp.dv_gen,
        live_rows: sp.rows.saturating_sub(sp.ndead.min(sp.rows)),
        ndead: sp.ndead.min(u64::from(u32::MAX)) as u32,
        ngranules: sp.ngranules,
        flags: (if folded { SIFT_CLNG_SRC_FOLDED } else { 0 })
            | (if dict_id {
                SIFT_CLNG_SRC_DICT_IDENTITY
            } else {
                0
            }),
        reserved: 0,
    }
}

pub(crate) fn pack_lineage_dict_entry(
    src_idx: u32,
    leaf: u16,
    dict_flags: u16,
    codes: &[u32],
    packed_codes: &mut Vec<u32>,
    cap_bytes: u64,
) -> CompactLineageDict {
    let mut entry = CompactLineageDict {
        src_idx: src_idx as u16,
        leaf,
        ncodes: 0,
        off: 0,
        flags: 0,
    };
    if (dict_flags & SIFT_XFORM_DICT_REMAPPED) != 0
        && !codes.is_empty()
        && ((packed_codes.len() + codes.len()) as u64) * 4 <= cap_bytes
    {
        entry.ncodes = codes.len() as u32;
        entry.off = packed_codes.len() as u32;
        packed_codes.extend_from_slice(codes);
    } else {
        entry.flags |= SIFT_CLNG_DICT_UNMAPPED;
    }
    entry
}

fn resolve_event_gmap(
    ev: &TransformEventWire,
    dst_idx: u32,
    nsrc: u32,
    out_ngranules: u32,
) -> Result<Option<Vec<CompactLineageGran>>, ()> {
    if (ev.hdr.flags & (SIFT_XFORM_F_EXACT_RUNS | SIFT_XFORM_F_PARTIAL_RUNS)) == 0
        || out_ngranules == 0
    {
        return Ok(None);
    }
    let mut gmap = vec![CompactLineageGran::default(); out_ngranules as usize];
    let mut covered = 0u32;
    for run in &ev.runs {
        if run.dst_idx != dst_idx || (run.flags & SIFT_XFORM_RUN_EXACT) == 0 {
            continue;
        }
        if run.src_idx >= nsrc
            || u64::from(run.dst_first) + u64::from(run.count) > u64::from(out_ngranules)
        {
            return Err(());
        }
        let gf = SIFT_CLNG_GRAN_EXACT
            | if (run.flags & SIFT_XFORM_RUN_DV_EXCISED) != 0 {
                SIFT_CLNG_GRAN_DV_EXCISED
            } else {
                0
            }
            | if (run.flags & SIFT_XFORM_RUN_DELTA_FOLDED) != 0 {
                SIFT_CLNG_GRAN_FOLDED
            } else {
                0
            }
            | if (run.flags & SIFT_XFORM_RUN_COL_LINEAGE) != 0 {
                SIFT_CLNG_GRAN_COL_LINEAGE
            } else {
                0
            };
        for k in 0..run.count {
            gmap[(run.dst_first + k) as usize] = CompactLineageGran {
                src_idx: run.src_idx,
                src_granule: run.src_first + k,
                flags: gf,
                reserved: 0,
            };
            covered += 1;
        }
    }
    let want_all = (ev.hdr.flags & SIFT_XFORM_F_EXACT_RUNS) != 0;
    if (want_all && covered != out_ngranules) || (!want_all && covered == 0) {
        return Ok(None);
    }
    Ok(Some(gmap))
}

fn compose_dict_entry(
    dst: &mut Vec<DictEntryBuf>,
    new_src_idx: u32,
    leaf: u16,
    inner: Option<&SiftTransformDict>,
    inner_codes: &[u32],
    outer: Option<&DictEntryBuf>,
) {
    let in_f = inner.map_or(SIFT_XFORM_DICT_IDENTITY, |d| d.flags);
    let out_f = outer.map_or(SIFT_XFORM_DICT_IDENTITY, |d| d.flags);
    if (in_f & SIFT_XFORM_DICT_UNAVAILABLE) != 0 || (out_f & SIFT_XFORM_DICT_UNAVAILABLE) != 0 {
        dst.push(DictEntryBuf {
            src_idx: new_src_idx,
            leaf,
            flags: SIFT_XFORM_DICT_UNAVAILABLE,
            codes: Vec::new(),
        });
        return;
    }
    if (in_f & SIFT_XFORM_DICT_IDENTITY) != 0 {
        if let Some(o) = outer {
            dst.push(DictEntryBuf {
                src_idx: new_src_idx,
                leaf,
                flags: o.flags,
                codes: o.codes.clone(),
            });
        } else {
            dst.push(DictEntryBuf {
                src_idx: new_src_idx,
                leaf,
                flags: SIFT_XFORM_DICT_IDENTITY,
                codes: Vec::new(),
            });
        }
        return;
    }
    let Some(inner_d) = inner else {
        return;
    };
    let ic = &inner_codes[inner_d.code_off as usize..(inner_d.code_off + inner_d.ncodes) as usize];
    if (out_f & SIFT_XFORM_DICT_IDENTITY) != 0 {
        dst.push(DictEntryBuf {
            src_idx: new_src_idx,
            leaf,
            flags: SIFT_XFORM_DICT_REMAPPED,
            codes: ic.to_vec(),
        });
        return;
    }
    let Some(outer_d) = outer else {
        return;
    };
    let mut comp = Vec::with_capacity(ic.len());
    for &c in ic {
        let Some(&mapped) = outer_d.codes.get(c as usize) else {
            dst.push(DictEntryBuf {
                src_idx: new_src_idx,
                leaf,
                flags: SIFT_XFORM_DICT_UNAVAILABLE,
                codes: Vec::new(),
            });
            return;
        };
        comp.push(mapped);
    }
    dst.push(DictEntryBuf {
        src_idx: new_src_idx,
        leaf,
        flags: SIFT_XFORM_DICT_REMAPPED,
        codes: comp,
    });
}

fn apply_event_flags(rc: &mut ResolvedChain, ev: &TransformEventWire, initial: bool) {
    if initial {
        if (ev.hdr.flags & SIFT_XFORM_F_WHOLE_UNION) != 0 {
            rc.flags |= SIFT_CLNG_WHOLE_PARTS;
        }
    } else if (ev.hdr.flags & SIFT_XFORM_F_WHOLE_UNION) == 0 {
        rc.flags &= !SIFT_CLNG_WHOLE_PARTS;
    }
    if (ev.hdr.flags & SIFT_XFORM_F_DV_EXCISED) != 0 {
        rc.flags |= SIFT_CLNG_DV_EXCISED;
    }
    if (ev.hdr.flags & SIFT_XFORM_F_DELTA_FOLDED) != 0 {
        rc.flags |= SIFT_CLNG_DELTA_FOLDED;
        extract_event_fold_state(ev, &mut rc.folded_att_bloom, Some(&mut rc.folded_delta_gen));
    }
}

fn expand_one_hop(
    rc: &mut ResolvedChain,
    si: usize,
    pev: &TransformEventWire,
    pdst_idx: u32,
) -> bool {
    let pnsrc = pev.srcs.len();
    if pnsrc == 0 || (pdst_idx as usize) >= pev.outs.len() || rc.srcs[si].ndead != 0 {
        return false;
    }
    if (rc.flags & SIFT_CLNG_DELTA_FOLDED) != 0 {
        let pev_ng: u32 = pev.srcs.iter().map(|s| s.ngranules).sum();
        if pev_ng != rc.srcs[si].ngranules {
            return false;
        }
    }
    apply_event_flags(rc, pev, false);

    let parent_flags = rc.srcs[si].flags;
    let mut new_srcs = Vec::with_capacity(rc.srcs.len() - 1 + pnsrc);
    let mut new_seq = Vec::with_capacity(rc.srcs.len() - 1 + pnsrc);
    new_srcs.extend_from_slice(&rc.srcs[..si]);
    new_seq.extend_from_slice(&rc.src_seq[..si]);
    for sp in &pev.srcs {
        new_srcs.push(lineage_src_from_xform(sp, parent_flags));
        new_seq.push(pev.hdr.seq);
    }
    new_srcs.extend_from_slice(&rc.srcs[si + 1..]);
    new_seq.extend_from_slice(&rc.src_seq[si + 1..]);

    // Remap exact granule map across this hop.
    if let Some(ref mut gmap) = rc.gmap {
        let pout_ng = pev.outs[pdst_idx as usize].ngranules;
        match resolve_event_gmap(pev, pdst_idx, pnsrc as u32, pout_ng) {
            Ok(Some(pmap)) => {
                let mut remaining = 0usize;
                let mut valid = true;
                for (g, gm) in gmap.iter_mut().enumerate() {
                    if (gm.flags & SIFT_CLNG_GRAN_EXACT) == 0 {
                        continue;
                    }
                    if gm.src_idx == si as u32 {
                        let sg = gm.src_granule as usize;
                        if sg >= pmap.len() {
                            valid = false;
                            break;
                        }
                        if (pmap[sg].flags & SIFT_CLNG_GRAN_EXACT) == 0 {
                            *gm = CompactLineageGran::default();
                            continue;
                        }
                        gm.src_idx = (si as u32) + pmap[sg].src_idx;
                        gm.src_granule = pmap[sg].src_granule;
                        gm.flags |= pmap[sg].flags;
                        if let Some(ref mut blooms) = rc.gran_att_bloom {
                            if pev.hdr.version >= SIFT_TRANSFORM_VERSION_V2
                                && (pev.hdr.flags & SIFT_XFORM_F_COL_LINEAGE) != 0
                            {
                                let (b, _) =
                                    event_gran_bloom(pev, pmap[sg].src_idx, pmap[sg].src_granule);
                                blooms[g] |= b;
                            } else if (pev.hdr.flags & SIFT_XFORM_F_DELTA_FOLDED) != 0 {
                                extract_event_fold_state(pev, &mut blooms[g], None);
                            }
                        }
                    } else if gm.src_idx > si as u32 {
                        gm.src_idx += (pnsrc - 1) as u32;
                    }
                    remaining += 1;
                }
                if !valid || remaining == 0 {
                    rc.gmap = None;
                }
            }
            _ => rc.gmap = None,
        }
    }

    // Compose dictionary remaps across hop.
    let mut next_dicts = Vec::new();
    for d in &rc.dicts {
        if (d.src_idx as usize) < si {
            next_dicts.push(d.clone());
        } else if (d.src_idx as usize) > si {
            let mut shifted = d.clone();
            shifted.src_idx += (pnsrc - 1) as u32;
            next_dicts.push(shifted);
        }
    }
    let find_outer = |leaf: u16| {
        rc.dicts
            .iter()
            .find(|d| d.src_idx == si as u32 && d.leaf == leaf)
    };
    for k in 0..pnsrc {
        for de in &pev.dicts {
            if de.dst_idx != pdst_idx || de.src_idx != k as u32 {
                continue;
            }
            compose_dict_entry(
                &mut next_dicts,
                (si + k) as u32,
                de.leaf,
                Some(de),
                &pev.codes,
                find_outer(de.leaf),
            );
        }
        for od in &rc.dicts {
            if od.src_idx != si as u32 {
                continue;
            }
            if next_dicts
                .iter()
                .any(|d| d.src_idx == (si + k) as u32 && d.leaf == od.leaf)
            {
                continue;
            }
            compose_dict_entry(
                &mut next_dicts,
                (si + k) as u32,
                od.leaf,
                None,
                &[],
                Some(od),
            );
        }
    }

    rc.srcs = new_srcs;
    rc.src_seq = new_seq;
    rc.dicts = next_dicts;
    true
}

/// Resolves multi-hop compaction lineage for output part `out_gen` against `root` and an optional
/// `previous` [`DerivedLedger`] snapshot (`sift_transform_resolve_preagg`).
pub fn resolve_preagg_lineage<H: PartHost>(
    host: &H,
    rel: RelHandle,
    root: &TransformRootData,
    out_gen: u64,
    out_ngranules: u32,
    out_nrows: u64,
    previous: Option<&DerivedLedger>,
) -> Result<Option<CompactLineageView>, SiftError> {
    let Some((dir_idx, dst_idx)) = root.find_output(out_gen) else {
        return Ok(None);
    };
    let ev = read_transform_event(host, rel, &root.dir[dir_idx], false)?.event;
    if ev.srcs.is_empty() || (dst_idx as usize) >= ev.outs.len() {
        return Ok(None);
    }

    let Ok(mut gmap) = resolve_event_gmap(&ev, dst_idx, ev.srcs.len() as u32, out_ngranules) else {
        return Ok(None);
    };
    let gran_att_bloom = gmap.as_mut().and_then(|gm| init_gran_blooms(&ev, gm));
    let srcs: Vec<CompactLineageSrc> = ev
        .srcs
        .iter()
        .map(|sp| lineage_src_from_xform(sp, SIFT_CLNG_SRC_DICT_IDENTITY))
        .collect();
    let event_folded_gs = build_folded_granule_state(&ev, &srcs);

    let mut dicts = Vec::new();
    for de in &ev.dicts {
        if de.dst_idx == dst_idx {
            let codes = if (de.flags & SIFT_XFORM_DICT_REMAPPED) != 0 {
                ev.codes[de.code_off as usize..(de.code_off + de.ncodes) as usize].to_vec()
            } else {
                Vec::new()
            };
            dicts.push(DictEntryBuf {
                src_idx: de.src_idx,
                leaf: de.leaf,
                flags: de.flags,
                codes,
            });
        }
    }

    let mut rc = ResolvedChain {
        src_seq: vec![ev.hdr.seq; srcs.len()],
        srcs,
        gmap,
        gran_att_bloom,
        event_folded_gs,
        dicts,
        flags: 0,
        folded_att_bloom: 0,
        folded_delta_gen: 0,
        out_nrows,
    };
    apply_event_flags(&mut rc, &ev, true);

    // Multi-hop backward expansion until every source exists in `previous` (or no further hop).
    if previous.is_some() {
        let mut hops = 0usize;
        let mut visited: HashSet<u64> = HashSet::new();
        visited.insert(out_gen);
        while hops < MAX_RESOLVE_HOPS {
            let mut expanded = false;
            for si in 0..rc.srcs.len() {
                let sgen = rc.srcs[si].src_gen;
                if ledger_has_src_gen(previous, sgen) {
                    continue;
                }
                if visited.contains(&sgen) {
                    continue;
                }
                let Some((pdir, pdst)) = root.find_output(sgen) else {
                    continue;
                };
                if root.dir[pdir].seq >= rc.src_seq[si] {
                    continue;
                }
                let pev = read_transform_event(host, rel, &root.dir[pdir], false)?.event;
                if !expand_one_hop(&mut rc, si, &pev, pdst) {
                    return Ok(None);
                }
                visited.insert(sgen);
                expanded = true;
                hops += 1;
                break;
            }
            if !expanded {
                break;
            }
        }
    }

    // Pack into CompactLineageView.
    let mut packed_dicts = Vec::new();
    let mut packed_codes = Vec::new();
    let mut all_dict_id = true;
    for d in &rc.dicts {
        if (d.flags & SIFT_XFORM_DICT_IDENTITY) != 0 {
            continue;
        }
        all_dict_id = false;
        packed_dicts.push(pack_lineage_dict_entry(
            d.src_idx,
            d.leaf,
            d.flags,
            &d.codes,
            &mut packed_codes,
            SIFT_TRANSFORM_DICT_CAP,
        ));
    }

    let mut flags = rc.flags;
    if rc.gmap.is_some() {
        flags |= SIFT_CLNG_GRANULE_MAP;
    }
    flags |= if all_dict_id {
        SIFT_CLNG_DICT_IDENTITY
    } else {
        SIFT_CLNG_DICT_REMAPPED
    };

    let grans = rc.gmap.unwrap_or_default();
    let mut view = CompactLineageView {
        hdr: CompactLineageHdr {
            magic: SIFT_COMPACT_LINEAGE_MAGIC,
            version: SIFT_COMPACT_LINEAGE_VERSION,
            reserved: 0,
            flags,
            nsources: rc.srcs.len() as u32,
            ngranules: grans.len() as u32,
            ndicts: packed_dicts.len() as u32,
            ncodes: packed_codes.len() as u32,
            pad: 0,
            folded_att_bloom: rc.folded_att_bloom,
            folded_delta_gen: rc.folded_delta_gen,
            out_nrows: rc.out_nrows,
        },
        sources: rc.srcs,
        grans,
        dicts: packed_dicts,
        codes: packed_codes,
        gran_att_bloom: rc.gran_att_bloom,
        event_folded_gs: rc.event_folded_gs,
        legacy_join: false,
    };
    if view.gmap_is_concat() {
        view.hdr.flags |= SIFT_CLNG_GRANULE_CONCAT;
    }
    Ok(Some(view))
}

/// Converts the durable `TransformLog` into a [`sift_f2_scope_store::LineageLog`] (`SLNG` v1)
/// for zero-decode scope handoffs (`sift_transform_to_scope_log`).
pub fn to_scope_lineage_log<H: PartHost>(
    host: &H,
    rel: RelHandle,
    root: &TransformRootData,
) -> Result<LineageLog, SiftError> {
    let mut events = Vec::with_capacity(root.dir.len());
    for de in &root.dir {
        let ev = read_transform_event(host, rel, de, false)?.event;
        events.push(LineageEvent::from_transform_event(&ev)?);
    }
    Ok(LineageLog {
        hdr: LineageLogHdr {
            magic: SIFT_LINEAGE_MAGIC,
            version: SIFT_LINEAGE_VERSION,
            nevents: events.len() as u16,
            next_seq: root.root.next_seq,
        },
        events,
    })
}
