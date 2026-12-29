//! Safe Rust multi-hop `ResolvedChainState` engine backing `src/col/f2/compact/transform_resolve.c`.

use std::collections::{HashMap, HashSet};

use sift_abi::hash::FxBuildHasher;
use sift_f2_wire::transform_log::{
    SIFT_TRANSFORM_VERSION_V2, SIFT_XFORM_DICT_IDENTITY, SIFT_XFORM_DICT_REMAPPED,
    SIFT_XFORM_DICT_UNAVAILABLE, SIFT_XFORM_F_ABORTED_REMOVED, SIFT_XFORM_F_COL_LINEAGE,
    SIFT_XFORM_F_DELTA_FOLDED, SIFT_XFORM_F_DV_EXCISED, SIFT_XFORM_F_EXACT_RUNS,
    SIFT_XFORM_F_PARTIAL_RUNS, SIFT_XFORM_F_WHOLE_UNION, SIFT_XFORM_RUN_COL_LINEAGE,
    SIFT_XFORM_RUN_DELTA_FOLDED, SIFT_XFORM_RUN_DV_EXCISED, SIFT_XFORM_RUN_EXACT,
    SIFT_XFORM_STATE_COL_LINEAGE, SIFT_XFORM_STATE_GRAN_FOLD, SIFT_XFORM_STATE_PART_FOLD,
    SiftTransformDict, SiftTransformPart, SiftTransformRun, SiftTransformState,
};

use crate::digest::{
    CompactLineageGran, CompactLineageHdr, CompactLineageSrc, SIFT_CLNG_DELTA_FOLDED,
    SIFT_CLNG_DICT_IDENTITY, SIFT_CLNG_DICT_REMAPPED, SIFT_CLNG_DV_EXCISED,
    SIFT_CLNG_GRAN_COL_LINEAGE, SIFT_CLNG_GRAN_DV_EXCISED, SIFT_CLNG_GRAN_EXACT,
    SIFT_CLNG_GRAN_FOLDED, SIFT_CLNG_GRANULE_MAP, SIFT_CLNG_SRC_DICT_IDENTITY,
    SIFT_CLNG_WHOLE_PARTS, SIFT_COMPACT_LINEAGE_DICT_CAP, SIFT_COMPACT_LINEAGE_MAGIC,
    SIFT_COMPACT_LINEAGE_VERSION,
};
use crate::lineage_codec::{CLNG_DICT_BYTES, CLNG_GRAN_BYTES, CLNG_HDR_BYTES, CLNG_SRC_BYTES};
use crate::transform_resolve::{lineage_src_from_xform, pack_lineage_dict_entry};

type FxMap<K, V> = HashMap<K, V, FxBuildHasher>;
type FxSet<K> = HashSet<K, FxBuildHasher>;

/// Extracts part-level folded column bloom and max delta cut from `SiftTransformState` records.
pub fn extract_event_fold_state(states: &[SiftTransformState]) -> (bool, u64, u64) {
    let mut found = false;
    let mut bloom = 0u64;
    let mut cut = 0u64;
    for st in states {
        if (st.flags & SIFT_XFORM_STATE_PART_FOLD) != 0 {
            found = true;
            bloom |= st.delta_hash_lo;
            if st.delta_cut > cut {
                cut = st.delta_cut;
            }
        }
    }
    (found, bloom, cut)
}

/// Returns whether a transform run maps granules 1:1 for scope lineage (`run_maps_granules`).
#[inline]
pub const fn run_maps_granules(ev_flags: u16, run_flags: u32) -> bool {
    let masked =
        run_flags & (SIFT_XFORM_RUN_EXACT | SIFT_XFORM_RUN_DV_EXCISED | SIFT_XFORM_RUN_COL_LINEAGE);
    masked == SIFT_XFORM_RUN_EXACT
        || (masked == (SIFT_XFORM_RUN_EXACT | SIFT_XFORM_RUN_DV_EXCISED)
            && (ev_flags & SIFT_XFORM_F_ABORTED_REMOVED) == 0)
        || (masked == (SIFT_XFORM_RUN_EXACT | SIFT_XFORM_RUN_COL_LINEAGE)
            && (run_flags & SIFT_XFORM_RUN_DELTA_FOLDED) != 0
            && (ev_flags & (SIFT_XFORM_F_DV_EXCISED | SIFT_XFORM_F_ABORTED_REMOVED)) == 0)
}

/// Borrowed slice view of a `SiftTransformEventView` passed into [`ResolvedChainState`].
#[derive(Copy, Clone, Debug)]
pub struct EventSlices<'a> {
    pub version: u16,
    pub flags: u16,
    pub seq: u64,
    pub srcs: &'a [SiftTransformPart],
    pub outs: &'a [SiftTransformPart],
    pub runs: &'a [SiftTransformRun],
    pub dicts: &'a [SiftTransformDict],
    pub codes: &'a [u32],
    pub states: &'a [SiftTransformState],
}

#[derive(Clone, Debug)]
struct DictEntryBuf {
    src_idx: u32,
    leaf: u16,
    flags: u16,
    codes: Vec<u32>,
}

/// Multi-hop compaction lineage resolution state (`ResolvedChain` in `transform_resolve.c`).
#[derive(Clone, Debug)]
pub struct ResolvedChainState {
    srcs: Vec<CompactLineageSrc>,
    src_seq: Vec<u64>,
    gmap: Option<Vec<CompactLineageGran>>,
    gran_att_bloom: Option<Vec<u64>>,
    ngranules: u32,
    dicts: Vec<DictEntryBuf>,
    flags: u32,
    folded_att_bloom: u64,
    folded_delta_gen: u64,
    out_nrows: u64,
}

fn resolve_event_gmap(
    ev: &EventSlices<'_>,
    dst_idx: u32,
    out_ngranules: u32,
) -> Result<Option<Vec<CompactLineageGran>>, ()> {
    if (ev.flags & (SIFT_XFORM_F_EXACT_RUNS | SIFT_XFORM_F_PARTIAL_RUNS)) == 0 || out_ngranules == 0
    {
        return Ok(None);
    }
    let nsrc = ev.srcs.len() as u32;
    let mut gmap = vec![CompactLineageGran::default(); out_ngranules as usize];
    let mut covered = 0u32;
    for run in ev.runs {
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
    let ok = if (ev.flags & SIFT_XFORM_F_EXACT_RUNS) != 0 {
        covered == out_ngranules
    } else {
        covered > 0
    };
    Ok(ok.then_some(gmap))
}

/// Looks up per-granule folded/col-lineage attribute bloom from `states`
/// (`sift_xform_event_gran_bloom` in `digest.c`). Returns `(bloom, found)`.
pub fn event_gran_bloom_lookup(
    version: u16,
    flags: u16,
    states: &[SiftTransformState],
    src_idx: u32,
    src_granule: u32,
) -> (u64, bool) {
    if version < SIFT_TRANSFORM_VERSION_V2 || (flags & SIFT_XFORM_F_COL_LINEAGE) == 0 {
        return (0, false);
    }
    let mut bloom = 0u64;
    let mut found = false;
    for st in states {
        if st.src_idx == src_idx
            && st.granule == src_granule
            && (st.flags & (SIFT_XFORM_STATE_GRAN_FOLD | SIFT_XFORM_STATE_COL_LINEAGE)) != 0
        {
            bloom |= st.delta_hash_lo;
            found = true;
        }
    }
    (bloom, found)
}

/// Builds per-output-granule attribute bloom array for a v2 `COL_LINEAGE` event,
/// clearing stale `SIFT_CLNG_GRAN_FOLDED` bits on unrecorded granules
/// (`sift_xform_init_gran_blooms` in `digest.c`).
pub fn init_gran_blooms_slice(
    version: u16,
    flags: u16,
    states: &[SiftTransformState],
    gmap: &mut [CompactLineageGran],
) -> Option<Vec<u64>> {
    if version < SIFT_TRANSFORM_VERSION_V2
        || (flags & SIFT_XFORM_F_COL_LINEAGE) == 0
        || gmap.is_empty()
    {
        return None;
    }
    let mut blooms = vec![0u64; gmap.len()];
    for (g, gm) in gmap.iter_mut().enumerate() {
        if (gm.flags & SIFT_CLNG_GRAN_EXACT) == 0 {
            continue;
        }
        let (bl, found) =
            event_gran_bloom_lookup(version, flags, states, gm.src_idx, gm.src_granule);
        blooms[g] = bl;
        if !found
            && (gm.flags & SIFT_CLNG_GRAN_FOLDED) != 0
            && (gm.flags & SIFT_CLNG_GRAN_COL_LINEAGE) == 0
        {
            gm.flags &= !SIFT_CLNG_GRAN_FOLDED;
        }
    }
    Some(blooms)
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
    let push_unavail = |v: &mut Vec<DictEntryBuf>| {
        v.push(DictEntryBuf {
            src_idx: new_src_idx,
            leaf,
            flags: SIFT_XFORM_DICT_UNAVAILABLE,
            codes: Vec::new(),
        });
    };
    if (in_f & SIFT_XFORM_DICT_UNAVAILABLE) != 0 || (out_f & SIFT_XFORM_DICT_UNAVAILABLE) != 0 {
        push_unavail(dst);
        return;
    }
    if (in_f & SIFT_XFORM_DICT_IDENTITY) != 0 {
        let (flags, codes) = outer.map_or((SIFT_XFORM_DICT_IDENTITY, Vec::new()), |o| {
            (o.flags, o.codes.clone())
        });
        dst.push(DictEntryBuf {
            src_idx: new_src_idx,
            leaf,
            flags,
            codes,
        });
        return;
    }
    let Some(inn) = inner else {
        return;
    };
    let s = inn.code_off as usize;
    let Some(ic) = inner_codes.get(s..s.saturating_add(inn.ncodes as usize)) else {
        push_unavail(dst);
        return;
    };
    if (out_f & SIFT_XFORM_DICT_IDENTITY) != 0 {
        dst.push(DictEntryBuf {
            src_idx: new_src_idx,
            leaf,
            flags: SIFT_XFORM_DICT_REMAPPED,
            codes: ic.to_vec(),
        });
        return;
    }
    let Some(o) = outer else {
        push_unavail(dst);
        return;
    };
    let mut comp = Vec::with_capacity(ic.len());
    for &c in ic {
        let Some(&mapped) = o.codes.get(c as usize) else {
            push_unavail(dst);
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

impl ResolvedChainState {
    /// Initializes a resolved chain from the most recent transform event.
    pub fn init_from_event(
        ev: &EventSlices<'_>,
        dst_idx: u32,
        out_ngranules: u32,
        out_nrows: u64,
    ) -> Option<Self> {
        if ev.srcs.is_empty() || (dst_idx as usize) >= ev.outs.len() {
            return None;
        }
        let srcs: Vec<CompactLineageSrc> = ev
            .srcs
            .iter()
            .map(|sp| lineage_src_from_xform(sp, SIFT_CLNG_SRC_DICT_IDENTITY))
            .collect();
        let src_seq = vec![ev.seq; srcs.len()];
        let mut flags = 0u32;
        let mut folded_att_bloom = 0u64;
        let mut folded_delta_gen = 0u64;
        if (ev.flags & SIFT_XFORM_F_WHOLE_UNION) != 0 {
            flags |= SIFT_CLNG_WHOLE_PARTS;
        }
        if (ev.flags & SIFT_XFORM_F_DV_EXCISED) != 0 {
            flags |= SIFT_CLNG_DV_EXCISED;
        }
        if (ev.flags & SIFT_XFORM_F_DELTA_FOLDED) != 0 {
            flags |= SIFT_CLNG_DELTA_FOLDED;
            let (_, b, c) = extract_event_fold_state(ev.states);
            folded_att_bloom |= b;
            folded_delta_gen = folded_delta_gen.max(c);
        }
        let mut dicts = Vec::new();
        for de in ev.dicts {
            if de.dst_idx != dst_idx {
                continue;
            }
            let codes = if (de.flags & SIFT_XFORM_DICT_REMAPPED) != 0 && de.ncodes > 0 {
                let s = de.code_off as usize;
                ev.codes
                    .get(s..s.saturating_add(de.ncodes as usize))
                    .map_or_else(Vec::new, |sl| sl.to_vec())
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
        let mut gmap = resolve_event_gmap(ev, dst_idx, out_ngranules).ok()?;
        let gran_att_bloom = gmap
            .as_deref_mut()
            .and_then(|gm| init_gran_blooms_slice(ev.version, ev.flags, ev.states, gm));
        Some(Self {
            srcs,
            src_seq,
            gmap,
            gran_att_bloom,
            ngranules: out_ngranules,
            dicts,
            flags,
            folded_att_bloom,
            folded_delta_gen,
            out_nrows,
        })
    }

    #[inline]
    pub fn sources(&self) -> &[CompactLineageSrc] {
        &self.srcs
    }

    #[inline]
    pub(crate) fn src_seq(&self) -> &[u64] {
        &self.src_seq
    }

    /// Expands source index `si` backward across one predecessor event `pev`.
    pub fn expand_one_hop(&mut self, si: usize, pev: &EventSlices<'_>, pdst_idx: u32) -> bool {
        self.expand_hop_batch(&[(si, *pev, pdst_idx)]) > 0
    }

    /// Expands a batch of `(si, pev, pdst_idx)` entries (in strictly ascending `si` order)
    /// backward across one hop in a single pass. Returns the number of sources expanded.
    pub fn expand_hop_batch(&mut self, batch: &[(usize, EventSlices<'_>, u32)]) -> usize {
        if batch.is_empty() {
            return 0;
        }
        let old_nsrcs = self.srcs.len();
        let mut accepted: Vec<(usize, EventSlices<'_>, u32)> = Vec::with_capacity(batch.len());
        let mut running_flags = self.flags;
        let mut folded_bloom = self.folded_att_bloom;
        let mut folded_gen = self.folded_delta_gen;
        let mut last_si: Option<usize> = None;

        for &(si, pev, pdst_idx) in batch {
            if last_si.is_some_and(|prev| si <= prev) {
                continue;
            }
            let pnsrc = pev.srcs.len();
            if pnsrc == 0
                || si >= old_nsrcs
                || (pdst_idx as usize) >= pev.outs.len()
                || self.srcs[si].ndead != 0
            {
                continue;
            }
            if (running_flags & SIFT_CLNG_DELTA_FOLDED) != 0 {
                let pev_ng: u32 = pev.srcs.iter().map(|s| s.ngranules).sum();
                if pev_ng != self.srcs[si].ngranules {
                    continue;
                }
            }
            if (pev.flags & SIFT_XFORM_F_WHOLE_UNION) == 0 {
                running_flags &= !SIFT_CLNG_WHOLE_PARTS;
            }
            if (pev.flags & SIFT_XFORM_F_DV_EXCISED) != 0 {
                running_flags |= SIFT_CLNG_DV_EXCISED;
            }
            if (pev.flags & SIFT_XFORM_F_DELTA_FOLDED) != 0 {
                running_flags |= SIFT_CLNG_DELTA_FOLDED;
                let (_, b, c) = extract_event_fold_state(pev.states);
                folded_bloom |= b;
                folded_gen = folded_gen.max(c);
            }
            last_si = Some(si);
            accepted.push((si, pev, pdst_idx));
        }
        if accepted.is_empty() {
            return 0;
        }
        self.flags = running_flags;
        self.folded_att_bloom = folded_bloom;
        self.folded_delta_gen = folded_gen;

        let extra: usize = accepted.iter().map(|(_, pev, _)| pev.srcs.len() - 1).sum();
        let new_len = old_nsrcs + extra;
        let mut new_srcs = Vec::with_capacity(new_len);
        let mut new_seq = Vec::with_capacity(new_len);
        let mut new_base = vec![0u32; old_nsrcs];
        let mut acc_for_src = vec![u32::MAX; old_nsrcs];
        for (ai, &(si, _, _)) in accepted.iter().enumerate() {
            acc_for_src[si] = ai as u32;
        }
        for si in 0..old_nsrcs {
            new_base[si] = new_srcs.len() as u32;
            let ai = acc_for_src[si];
            if ai != u32::MAX {
                let (_, pev, _) = accepted[ai as usize];
                let parent_flags = self.srcs[si].flags;
                for sp in pev.srcs {
                    new_srcs.push(lineage_src_from_xform(sp, parent_flags));
                    new_seq.push(pev.seq);
                }
            } else {
                new_srcs.push(self.srcs[si]);
                new_seq.push(self.src_seq[si]);
            }
        }

        if let Some(ref mut gmap) = self.gmap {
            let mut pmaps: Vec<(u32, Vec<CompactLineageGran>, u64)> =
                Vec::with_capacity(accepted.len());
            let mut keep_gmap = true;
            for &(_, pev, pdst_idx) in &accepted {
                let pout_ng = pev.outs[pdst_idx as usize].ngranules;
                match resolve_event_gmap(&pev, pdst_idx, pout_ng) {
                    Ok(Some(pmap)) => {
                        let fold_b = if (pev.flags & SIFT_XFORM_F_DELTA_FOLDED) != 0 {
                            extract_event_fold_state(pev.states).1
                        } else {
                            0
                        };
                        pmaps.push((pout_ng, pmap, fold_b));
                    }
                    _ => {
                        keep_gmap = false;
                        break;
                    }
                }
            }
            if keep_gmap {
                let mut remaining = 0u32;
                let mut ok = true;
                for (g, gm) in gmap.iter_mut().enumerate() {
                    if (gm.flags & SIFT_CLNG_GRAN_EXACT) == 0 {
                        continue;
                    }
                    let old_si = gm.src_idx as usize;
                    if old_si >= old_nsrcs {
                        ok = false;
                        break;
                    }
                    let ai = acc_for_src[old_si];
                    if ai != u32::MAX {
                        let (_, pev, _) = accepted[ai as usize];
                        let (pout_ng, ref pmap, fold_b) = pmaps[ai as usize];
                        let sg = gm.src_granule;
                        if sg >= pout_ng {
                            ok = false;
                            break;
                        }
                        let pm = pmap[sg as usize];
                        if (pm.flags & SIFT_CLNG_GRAN_EXACT) == 0 {
                            *gm = CompactLineageGran::default();
                            continue;
                        }
                        gm.src_idx = new_base[old_si] + pm.src_idx;
                        gm.src_granule = pm.src_granule;
                        gm.flags |= pm.flags;
                        if let Some(ref mut blooms) = self.gran_att_bloom {
                            if pev.version >= SIFT_TRANSFORM_VERSION_V2
                                && (pev.flags & SIFT_XFORM_F_COL_LINEAGE) != 0
                            {
                                blooms[g] |= event_gran_bloom_lookup(
                                    pev.version,
                                    pev.flags,
                                    pev.states,
                                    pm.src_idx,
                                    pm.src_granule,
                                )
                                .0;
                            } else if (pev.flags & SIFT_XFORM_F_DELTA_FOLDED) != 0 {
                                blooms[g] |= fold_b;
                            }
                        }
                    } else {
                        gm.src_idx = new_base[old_si];
                    }
                    remaining += 1;
                }
                keep_gmap = ok && remaining > 0;
            }
            if !keep_gmap {
                self.gmap = None;
            }
        }

        let old_dicts = core::mem::take(&mut self.dicts);
        let add_dicts: usize = accepted.iter().map(|(_, pev, _)| pev.dicts.len()).sum();
        let mut tmp_dicts = Vec::with_capacity(old_dicts.len() + add_dicts);
        let mut outer_buf: Vec<DictEntryBuf> = Vec::new();
        let mut outer_by_acc: Vec<Vec<usize>> = vec![Vec::new(); accepted.len()];
        let mut outer_lookup: FxMap<(u32, u16), usize> =
            FxMap::with_capacity_and_hasher(old_dicts.len(), FxBuildHasher::default());

        for mut d in old_dicts {
            let old_si = d.src_idx as usize;
            let ai = if old_si < old_nsrcs {
                acc_for_src[old_si]
            } else {
                u32::MAX
            };
            if ai == u32::MAX {
                if old_si < old_nsrcs {
                    d.src_idx = new_base[old_si];
                }
                tmp_dicts.push(d);
            } else {
                let idx = outer_buf.len();
                outer_lookup.entry((ai, d.leaf)).or_insert(idx);
                outer_by_acc[ai as usize].push(idx);
                outer_buf.push(d);
            }
        }

        let mut seen_leaves: FxSet<u16> = FxSet::with_hasher(FxBuildHasher::default());
        for (ai, &(si, pev, pdst_idx)) in accepted.iter().enumerate() {
            let pnsrc = pev.srcs.len();
            let mut by_k: Vec<Vec<&SiftTransformDict>> = vec![Vec::new(); pnsrc];
            for de in pev.dicts {
                if de.dst_idx == pdst_idx && (de.src_idx as usize) < pnsrc {
                    by_k[de.src_idx as usize].push(de);
                }
            }
            for (k, k_dicts) in by_k.iter().enumerate() {
                let new_si = new_base[si] + k as u32;
                seen_leaves.clear();
                for &de in k_dicts {
                    let outer = outer_lookup
                        .get(&(ai as u32, de.leaf))
                        .map(|&idx| &outer_buf[idx]);
                    compose_dict_entry(&mut tmp_dicts, new_si, de.leaf, Some(de), pev.codes, outer);
                    seen_leaves.insert(de.leaf);
                }
                for &oidx in &outer_by_acc[ai] {
                    let od = &outer_buf[oidx];
                    if !seen_leaves.insert(od.leaf) {
                        continue;
                    }
                    compose_dict_entry(&mut tmp_dicts, new_si, od.leaf, None, &[], Some(od));
                }
            }
        }

        self.srcs = new_srcs;
        self.src_seq = new_seq;
        self.dicts = tmp_dicts;
        accepted.len()
    }

    /// Packs the resolved lineage into wire bytes matching `pack_resolved_view`.
    /// Returns `(hdr, backing_bytes, bloom_byte_offset_or_0)`.
    pub fn pack_wire(&self) -> (CompactLineageHdr, Vec<u8>, usize) {
        let mut dict_recs = Vec::new();
        let mut codes_out: Vec<u32> = Vec::new();
        let mut all_dict_id = true;
        for de in &self.dicts {
            if (de.flags & SIFT_XFORM_DICT_IDENTITY) != 0 {
                continue;
            }
            all_dict_id = false;
            dict_recs.push(pack_lineage_dict_entry(
                de.src_idx,
                de.leaf,
                de.flags,
                &de.codes,
                &mut codes_out,
                SIFT_COMPACT_LINEAGE_DICT_CAP,
            ));
        }
        let have_gmap = self.gmap.is_some();
        let mut flags = self.flags;
        if have_gmap {
            flags |= SIFT_CLNG_GRANULE_MAP;
        }
        flags |= if all_dict_id {
            SIFT_CLNG_DICT_IDENTITY
        } else {
            SIFT_CLNG_DICT_REMAPPED
        };
        let hdr = CompactLineageHdr {
            magic: SIFT_COMPACT_LINEAGE_MAGIC,
            version: SIFT_COMPACT_LINEAGE_VERSION,
            reserved: 0,
            flags,
            nsources: self.srcs.len() as u32,
            ngranules: if have_gmap { self.ngranules } else { 0 },
            ndicts: dict_recs.len() as u32,
            ncodes: codes_out.len() as u32,
            pad: 0,
            folded_att_bloom: self.folded_att_bloom,
            folded_delta_gen: self.folded_delta_gen,
            out_nrows: self.out_nrows,
        };
        let mut buf = Vec::with_capacity(
            CLNG_HDR_BYTES
                + self.srcs.len() * CLNG_SRC_BYTES
                + (hdr.ngranules as usize) * CLNG_GRAN_BYTES
                + dict_recs.len() * CLNG_DICT_BYTES
                + codes_out.len() * 4
                + 8
                + (hdr.ngranules as usize) * 8,
        );
        buf.extend_from_slice(&hdr.magic.to_le_bytes());
        buf.extend_from_slice(&hdr.version.to_le_bytes());
        buf.extend_from_slice(&hdr.reserved.to_le_bytes());
        buf.extend_from_slice(&hdr.flags.to_le_bytes());
        buf.extend_from_slice(&hdr.nsources.to_le_bytes());
        buf.extend_from_slice(&hdr.ngranules.to_le_bytes());
        buf.extend_from_slice(&hdr.ndicts.to_le_bytes());
        buf.extend_from_slice(&hdr.ncodes.to_le_bytes());
        buf.extend_from_slice(&hdr.pad.to_le_bytes());
        buf.extend_from_slice(&hdr.folded_att_bloom.to_le_bytes());
        buf.extend_from_slice(&hdr.folded_delta_gen.to_le_bytes());
        buf.extend_from_slice(&hdr.out_nrows.to_le_bytes());
        for s in &self.srcs {
            buf.extend_from_slice(&s.src_gen.to_le_bytes());
            buf.extend_from_slice(&s.dv_gen.to_le_bytes());
            buf.extend_from_slice(&s.live_rows.to_le_bytes());
            buf.extend_from_slice(&s.ndead.to_le_bytes());
            buf.extend_from_slice(&s.ngranules.to_le_bytes());
            buf.extend_from_slice(&s.flags.to_le_bytes());
            buf.extend_from_slice(&s.reserved.to_le_bytes());
        }
        if let Some(ref gmap) = self.gmap {
            for g in gmap {
                buf.extend_from_slice(&g.src_idx.to_le_bytes());
                buf.extend_from_slice(&g.src_granule.to_le_bytes());
                buf.extend_from_slice(&g.flags.to_le_bytes());
                buf.extend_from_slice(&g.reserved.to_le_bytes());
            }
        }
        for d in &dict_recs {
            buf.extend_from_slice(&d.src_idx.to_le_bytes());
            buf.extend_from_slice(&d.leaf.to_le_bytes());
            buf.extend_from_slice(&d.ncodes.to_le_bytes());
            buf.extend_from_slice(&d.off.to_le_bytes());
            buf.extend_from_slice(&d.flags.to_le_bytes());
        }
        for &c in &codes_out {
            buf.extend_from_slice(&c.to_le_bytes());
        }
        let mut bloom_off = 0usize;
        if hdr.ngranules > 0
            && let Some(ref blooms) = self.gran_att_bloom
        {
            let pad = (8 - (buf.len() & 7)) & 7;
            buf.resize(buf.len() + pad, 0);
            bloom_off = buf.len();
            for &b in blooms.iter().take(hdr.ngranules as usize) {
                buf.extend_from_slice(&b.to_le_bytes());
            }
        }
        (hdr, buf, bloom_off)
    }
}
