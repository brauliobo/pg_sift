//! Safe Rust orchestration for Format 2.3 transformation log resolution,
//! scope-log translation, preagg corrections, and pruning (`transform_resolve.c`,
//! `transform_log_gc.c`).

use std::collections::{HashMap, HashSet, VecDeque};

use sift_abi::hash::FxBuildHasher;
use sift_f2_wire::transform_log::{
    SIFT_XFORM_CORR_PREAGG_ADD, SIFT_XFORM_CORR_PREAGG_SUB, SIFT_XFORM_F_ABORTED_REMOVED,
    SIFT_XFORM_F_COMPLETE_CORR, SIFT_XFORM_F_DELTA_FOLDED, SIFT_XFORM_F_DV_EXCISED,
    SIFT_XFORM_F_EXACT_RUNS, SIFT_XFORM_PART_FOLDED, SIFT_XFORM_RUN_DV_EXCISED,
    SiftTransformColDigest, SiftTransformCorrection, SiftTransformDict, SiftTransformDirEntry,
    SiftTransformPart, SiftTransformRun, SiftTransformState, transform_corr_payload_stride,
};
use sift_host::SiftError;

use crate::digest::{CompactLineageHdr, CompactLineageSrc};
use crate::hybrid_codecs::prune_compact_out_idx;
use crate::resolved_chain::{
    EventSlices, ResolvedChainState, extract_event_fold_state, run_maps_granules,
};
use crate::visit::CompactVisit;
use crate::xform_wire::{OutIdxEntry, find_output_entry};

fn find_output<H: ResolveHost>(
    host: &mut H,
    out_idx: &[OutIdxEntry],
    generation: u64,
) -> Option<(u32, u32)> {
    host.visit(CompactVisit::FindOutput);
    find_output_entry(out_idx, generation)
}

/// Legacy SLNG constants matching `src/col/skip/skip.h`.
pub const SIFT_LINEAGE_MAGIC: u32 = 0x534C_4E47;
pub const SIFT_LINEAGE_VERSION: u16 = 1;
pub(crate) const SIFT_LINEAGE_F_PURE: u32 = 1 << 0;
pub(crate) const SIFT_LINEAGE_F_GRANULE_MAP: u32 = 1 << 1;
pub(crate) const SIFT_LINEAGE_F_FOLDED_DEL: u32 = 1 << 2;
pub(crate) const SIFT_LINEAGE_F_FOLDED_DELTA: u32 = 1 << 3;
pub(crate) const SIFT_LINEAGE_F_PARTIAL_MAP: u32 = 1 << 5;
pub(crate) const SIFT_LINEAGE_GMAP_EXCISED: u32 = 1 << 0;
pub(crate) const SIFT_LINEAGE_ROW_DELTA: u16 = 1 << 1;

const INVALID_BLK: u32 = u32::MAX;
const MAX_ALLOC_BYTES: usize = 0x3FFF_FFFF;

/// Owned view of a decoded `TransformRoot` directory.
#[derive(Clone, Debug, Default)]
pub struct RootDirData {
    pub next_seq: u64,
    pub retired_seq: u64,
    pub dir: Vec<SiftTransformDirEntry>,
    pub out_idx: Vec<OutIdxEntry>,
}

/// Borrowed slice view of a `TransformRoot` directory.
#[derive(Copy, Clone, Debug, Default)]
pub struct RootDirSlices<'a> {
    pub next_seq: u64,
    pub retired_seq: u64,
    pub dir: &'a [SiftTransformDirEntry],
    pub out_idx: &'a [OutIdxEntry],
}

/// Owned view of a decoded `TransformEvent` + optional corrections.
#[derive(Clone, Debug, Default)]
pub struct XformEventData {
    pub version: u16,
    pub flags: u16,
    pub seq: u64,
    pub manifest_before: u64,
    pub manifest_after: u64,
    pub part_id: u64,
    pub ncorrections: u32,
    pub srcs: Vec<SiftTransformPart>,
    pub outs: Vec<SiftTransformPart>,
    pub runs: Vec<SiftTransformRun>,
    pub states: Vec<SiftTransformState>,
    pub dicts: Vec<SiftTransformDict>,
    pub codes: Vec<u32>,
    pub col_digests: Vec<SiftTransformColDigest>,
    pub corrs: Vec<SiftTransformCorrection>,
    pub corr_payload: Vec<u8>,
}

impl XformEventData {
    pub(crate) fn as_slices(&self) -> EventSlices<'_> {
        let Self {
            version,
            flags,
            seq,
            srcs,
            outs,
            runs,
            states,
            dicts,
            codes,
            ..
        } = self;
        EventSlices {
            version: *version,
            flags: *flags,
            seq: *seq,
            srcs,
            outs,
            runs,
            dicts,
            codes,
            states,
        }
    }
}

/// Host abstraction for `transform_resolve.c` operations.
pub trait ResolveHost {
    fn visit(&mut self, _visit: CompactVisit) {}
    fn read_cached_part_event(
        &mut self,
        part_gen: u64,
        header_blk: u32,
    ) -> Result<Option<XformEventData>, SiftError>;
    fn read_root(&mut self) -> Result<Option<RootDirData>, SiftError>;
    /// Borrows the transform root directory slices without forcing `Vec` copies.
    fn with_root<R, F>(&mut self, f: F) -> Result<R, SiftError>
    where
        F: FnOnce(&mut Self, Option<RootDirSlices<'_>>) -> Result<R, SiftError>,
    {
        let root = self.read_root()?;
        let slices = root.as_ref().map(|r| RootDirSlices {
            next_seq: r.next_seq,
            retired_seq: r.retired_seq,
            dir: &r.dir,
            out_idx: &r.out_idx,
        });
        f(self, slices)
    }
    fn read_event(
        &mut self,
        entry: &SiftTransformDirEntry,
        load_corrs: bool,
    ) -> Result<Option<XformEventData>, SiftError>;
    fn read_part_event(&mut self) -> Result<Option<XformEventData>, SiftError>;
    fn ledger_has_src(&mut self, src_gen: u64) -> Result<bool, SiftError>;
}

/// Output of multi-hop preagg lineage resolution.
#[derive(Clone, Debug)]
pub struct ResolvedPreaggOut {
    pub initial_event: XformEventData,
    pub initial_srcs: Vec<CompactLineageSrc>,
    pub hdr: CompactLineageHdr,
    pub backing: Vec<u8>,
    pub bloom_off: usize,
}

const RESOLVED_CACHE_MAX_ENTRIES: usize = 256;
const RESOLVED_CACHE_MAX_BYTES: usize = 4 * 1024 * 1024;

/// Cache key for a resolved preagg compaction lineage view.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub struct ResolvedLineageKey {
    pub locator: [u32; 3],
    pub part_gen: u64,
    pub header_blk: u32,
    pub ngranules: u32,
    pub nrows: u64,
    pub prev_ptr: usize,
    pub prev_root_blk: u32,
    pub prev_n: i32,
    pub prev_gens: i32,
    pub prev_spec_hash: u32,
    pub prev_manifest_ver: u64,
    pub prev_linked_rows: u64,
    pub prev_epoch_digest: u64,
}

/// Inputs retained to rebuild `event_folded_gs` in the caller's memory context on cache hit.
#[derive(Clone, Debug)]
pub struct CachedFoldedGs {
    pub version: u16,
    pub flags: u16,
    pub nsrc: u32,
    pub states: Vec<SiftTransformState>,
    pub col_digests: Vec<SiftTransformColDigest>,
    pub initial_srcs: Vec<CompactLineageSrc>,
}

/// Cached resolved preagg lineage wire payload.
#[derive(Clone, Debug)]
pub struct CachedResolvedLineage {
    pub hdr: CompactLineageHdr,
    pub backing: Vec<u8>,
    pub bloom_off: usize,
    pub folded_gs: Option<CachedFoldedGs>,
}

impl CachedResolvedLineage {
    fn est_bytes(&self) -> usize {
        let fg = self.folded_gs.as_ref().map_or(0, |f| {
            f.states.len() * core::mem::size_of::<SiftTransformState>()
                + f.col_digests.len() * core::mem::size_of::<SiftTransformColDigest>()
                + f.initial_srcs.len() * core::mem::size_of::<CompactLineageSrc>()
        });
        self.backing.len() + fg + 64
    }
}

/// Bounded backend-local cache of resolved preagg compaction lineage views.
#[derive(Debug, Default)]
pub struct ResolvedLineageCache {
    entries: HashMap<ResolvedLineageKey, CachedResolvedLineage, FxBuildHasher>,
    order: VecDeque<ResolvedLineageKey>,
    total_bytes: usize,
}

impl ResolvedLineageCache {
    pub fn new() -> Self {
        Self {
            entries: HashMap::with_hasher(FxBuildHasher::default()),
            order: VecDeque::new(),
            total_bytes: 0,
        }
    }

    pub fn get(&self, key: &ResolvedLineageKey) -> Option<&CachedResolvedLineage> {
        self.entries.get(key)
    }

    pub fn put(&mut self, key: ResolvedLineageKey, val: CachedResolvedLineage) {
        let sz = val.est_bytes();
        if sz > RESOLVED_CACHE_MAX_BYTES / 2 || self.entries.contains_key(&key) {
            return;
        }
        while self.entries.len() >= RESOLVED_CACHE_MAX_ENTRIES
            || self.total_bytes.saturating_add(sz) > RESOLVED_CACHE_MAX_BYTES
        {
            let Some(old_k) = self.order.pop_front() else {
                break;
            };
            if let Some(old_v) = self.entries.remove(&old_k) {
                self.total_bytes = self.total_bytes.saturating_sub(old_v.est_bytes());
            }
        }
        self.total_bytes = self.total_bytes.saturating_add(sz);
        self.entries.insert(key, val);
        self.order.push_back(key);
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

fn finish_resolved_chain<H: ResolveHost>(
    host: &mut H,
    ev: XformEventData,
    dst_idx: u32,
    ngranules: u32,
    nrows: u64,
    rv_opt: Option<RootDirSlices<'_>>,
    has_previous: bool,
) -> Result<Option<ResolvedPreaggOut>, SiftError> {
    host.visit(CompactVisit::InitResolvedFromEvent);
    let Some(mut chain) =
        ResolvedChainState::init_from_event(&ev.as_slices(), dst_idx, ngranules, nrows)
    else {
        return Ok(None);
    };
    let initial_srcs = chain.sources().to_vec();

    if has_previous && let Some(rv) = rv_opt {
        for _ in 0..rv.dir.len() {
            let nsrcs = chain.sources().len();
            let mut pending: Vec<(usize, XformEventData, u32)> = Vec::new();
            for si in 0..nsrcs {
                let sgen = chain.sources()[si].src_gen;
                let sseq = chain.src_seq()[si];
                if host.ledger_has_src(sgen)? {
                    continue;
                }
                let Some((pdir_u, pdst)) = find_output(host, rv.out_idx, sgen) else {
                    continue;
                };
                let pdir = pdir_u as usize;
                if pdir >= rv.dir.len() || rv.dir[pdir].seq >= sseq {
                    continue;
                }
                let Some(pev) = host.read_event(&rv.dir[pdir], false)? else {
                    continue;
                };
                host.visit(CompactVisit::ExpandOneHop);
                pending.push((si, pev, pdst));
            }
            if pending.is_empty() {
                break;
            }
            let batch: Vec<(usize, EventSlices<'_>, u32)> = pending
                .iter()
                .map(|(si, pev, pdst)| (*si, pev.as_slices(), *pdst))
                .collect();
            if chain.expand_hop_batch(&batch) == 0 {
                break;
            }
        }
    }

    host.visit(CompactVisit::PackResolvedView);
    let (hdr, backing, bloom_off) = chain.pack_wire();
    host.visit(CompactVisit::FreeResolvedChain);
    Ok(Some(ResolvedPreaggOut {
        initial_event: ev,
        initial_srcs,
        hdr,
        backing,
        bloom_off,
    }))
}

/// Resolves a preagg compaction lineage view across unbounded multi-hop events.
pub fn resolve_preagg_chain<H: ResolveHost>(
    host: &mut H,
    part_gen: u64,
    header_blk: u32,
    ngranules: u32,
    nrows: u64,
    has_part: bool,
    has_previous: bool,
) -> Result<Option<ResolvedPreaggOut>, SiftError> {
    if !has_part && header_blk != INVALID_BLK {
        let Some(ev) = host.read_cached_part_event(part_gen, header_blk)? else {
            return Ok(None);
        };
        return finish_resolved_chain(host, ev, 0, ngranules, nrows, None, has_previous);
    }
    host.with_root(|host, rv_opt| {
        let mut dst_idx = 0u32;
        let mut found = None;
        if let Some(rv) = rv_opt
            && let Some((dir_idx_u, di)) = find_output(host, rv.out_idx, part_gen)
            && (dir_idx_u as usize) < rv.dir.len()
        {
            dst_idx = di;
            found = host.read_event(&rv.dir[dir_idx_u as usize], false)?;
        }
        if found.is_none() && has_part {
            dst_idx = 0;
            found = host.read_part_event()?;
        }
        let Some(ev) = found else {
            return Ok(None);
        };
        finish_resolved_chain(host, ev, dst_idx, ngranules, nrows, rv_opt, has_previous)
    })
}

/// Collects all transitive ancestor source generations of `part_gen` via BFS.
pub fn collect_source_gens_bfs<H: ResolveHost>(
    host: &mut H,
    part_gen: u64,
) -> Result<Option<Vec<u64>>, SiftError> {
    let fallback = |h: &mut H| -> Result<Option<Vec<u64>>, SiftError> {
        let Some(ev) = h.read_part_event()? else {
            return Ok(None);
        };
        Ok(Some(ev.srcs.iter().map(|s| s.generation).collect()))
    };
    host.with_root(|host, rv_opt| {
        let Some(rv) = rv_opt else {
            return fallback(host);
        };
        if find_output(host, rv.out_idx, part_gen).is_none() {
            return fallback(host);
        }

        let mut out = Vec::new();
        let mut visited = HashSet::new();
        let mut queue = VecDeque::new();
        visited.insert(part_gen);
        queue.push_back(part_gen);

        while let Some(cur) = queue.pop_front() {
            let Some((cdir_u, _)) = find_output(host, rv.out_idx, cur) else {
                continue;
            };
            let cdir = cdir_u as usize;
            if cdir >= rv.dir.len() {
                continue;
            }
            let Some(ev) = host.read_event(&rv.dir[cdir], false)? else {
                continue;
            };
            for src in &ev.srcs {
                out.push(src.generation);
                if visited.insert(src.generation) {
                    queue.push_back(src.generation);
                }
            }
        }
        Ok(Some(out))
    })
}

/// One converted scope-log event header + byte offsets inside the packed `raw` buffer.
#[derive(Copy, Clone, Debug, Default)]
pub struct ScopeEventMeta {
    pub seq: u64,
    pub base_manifest_version: u64,
    pub part_id: u64,
    pub flags: u32,
    pub nold: u16,
    pub nnew: u16,
    pub nmap: u16,
    pub folded_att_bloom: u64,
    pub has_folded_bloom: bool,
    pub old_off: usize,
    pub fold_off: usize,
    pub new_off: usize,
    pub map_off: usize,
}

/// Complete packed scope lineage log built from the Format 2.3 transform log.
#[derive(Clone, Debug, Default)]
pub struct ScopeLogBuildOut {
    pub next_seq: u64,
    pub events: Vec<ScopeEventMeta>,
    pub raw: Vec<u8>,
}

fn append_scope_part_refs(
    raw: &mut Vec<u8>,
    parts: &[SiftTransformPart],
    n: usize,
    write_fold: bool,
) -> (usize, usize) {
    let off = raw.len();
    for p in parts.iter().take(n) {
        raw.extend_from_slice(&p.generation.to_le_bytes());
        raw.extend_from_slice(&p.ngranules.to_le_bytes());
        raw.extend_from_slice(&0u32.to_le_bytes());
        raw.extend_from_slice(&p.rows.to_le_bytes());
        raw.extend_from_slice(&p.ndead.to_le_bytes());
    }
    let fold_off = raw.len();
    if write_fold {
        for p in parts.iter().take(n) {
            let d = if (p.flags & SIFT_XFORM_PART_FOLDED) != 0 {
                p.delta_digest
            } else {
                0
            };
            raw.extend_from_slice(&d.to_le_bytes());
        }
    }
    (off, fold_off)
}

/// Translates the transform log root and its events into a `SiftLineageLog` layout.
pub fn build_scope_log_wire<H: ResolveHost>(
    host: &mut H,
) -> Result<Option<ScopeLogBuildOut>, SiftError> {
    host.with_root(|host, rv_opt| {
        let Some(rv) = rv_opt else {
            return Ok(None);
        };
        let mut events = Vec::with_capacity(rv.dir.len());
        let mut raw = Vec::new();
        for entry in rv.dir {
            let Some(ev) = host.read_event(entry, false)? else {
                events.push(ScopeEventMeta::default());
                continue;
            };
            let nold = ev.srcs.len().min(u16::MAX as usize) as u16;
            let nnew = ev.outs.len().min(u16::MAX as usize) as u16;
            let mut flags = 0u32;
            if (ev.flags & SIFT_XFORM_F_EXACT_RUNS) != 0 {
                flags |= SIFT_LINEAGE_F_GRANULE_MAP;
            }
            if (ev.flags & (SIFT_XFORM_F_DV_EXCISED | SIFT_XFORM_F_ABORTED_REMOVED)) != 0 {
                flags |= SIFT_LINEAGE_F_FOLDED_DEL;
            }
            let mut has_folded_bloom = false;
            let mut folded_att_bloom = 0u64;
            if (ev.flags & SIFT_XFORM_F_DELTA_FOLDED) != 0 {
                flags |= SIFT_LINEAGE_F_FOLDED_DELTA;
                host.visit(CompactVisit::ExtractEventFoldState);
                let (found, bloom, _) = extract_event_fold_state(&ev.states);
                has_folded_bloom = found;
                folded_att_bloom = bloom;
            }
            if (ev.flags & SIFT_XFORM_F_EXACT_RUNS) != 0
                && (flags & (SIFT_LINEAGE_F_FOLDED_DEL | SIFT_LINEAGE_F_FOLDED_DELTA)) == 0
            {
                flags |= SIFT_LINEAGE_F_PURE;
            }
            host.visit(CompactVisit::AppendScopePartRefs);
            let (old_off, fold_off) =
                append_scope_part_refs(&mut raw, &ev.srcs, nold as usize, true);
            host.visit(CompactVisit::AppendScopePartRefs);
            let (new_off, _) = append_scope_part_refs(&mut raw, &ev.outs, nnew as usize, false);
            let map_off = raw.len();
            let full_pure = (flags & (SIFT_LINEAGE_F_PURE | SIFT_LINEAGE_F_GRANULE_MAP))
                == (SIFT_LINEAGE_F_PURE | SIFT_LINEAGE_F_GRANULE_MAP);
            let mut ncopied = 0u16;
            for r in ev.runs.iter().take(u16::MAX as usize) {
                if (!full_pure && !run_maps_granules(ev.flags, r.flags))
                    || r.count == 0
                    || (r.src_idx as usize) >= ev.srcs.len()
                    || (r.dst_idx as usize) >= ev.outs.len()
                {
                    continue;
                }
                let gm_flags = if (r.flags & SIFT_XFORM_RUN_DV_EXCISED) != 0 {
                    SIFT_LINEAGE_GMAP_EXCISED
                } else {
                    0
                };
                raw.extend_from_slice(&ev.srcs[r.src_idx as usize].generation.to_le_bytes());
                raw.extend_from_slice(&r.src_first.to_le_bytes());
                raw.extend_from_slice(&r.count.to_le_bytes());
                raw.extend_from_slice(&ev.outs[r.dst_idx as usize].generation.to_le_bytes());
                raw.extend_from_slice(&r.dst_first.to_le_bytes());
                raw.extend_from_slice(&gm_flags.to_le_bytes());
                ncopied += 1;
            }
            if !full_pure {
                flags &= !SIFT_LINEAGE_F_GRANULE_MAP;
                if ncopied > 0 {
                    flags |= SIFT_LINEAGE_F_PARTIAL_MAP;
                }
            }
            events.push(ScopeEventMeta {
                seq: ev.seq,
                base_manifest_version: ev.manifest_before,
                part_id: ev.part_id,
                flags,
                nold,
                nnew,
                nmap: ncopied,
                folded_att_bloom,
                has_folded_bloom,
                old_off,
                fold_off,
                new_off,
                map_off,
            });
        }
        Ok(Some(ScopeLogBuildOut {
            next_seq: rv.next_seq,
            events,
            raw,
        }))
    })
}

/// Scans the transform log forward from `retired` generations checking for folded deletes/deltas.
pub fn check_has_folded_events<H: ResolveHost>(
    host: &mut H,
    retired: &[u64],
    deltas_only: bool,
    want_rows: bool,
) -> Result<(bool, u64), SiftError> {
    if retired.is_empty() {
        return Ok((false, 0));
    }
    host.with_root(|host, rv_opt| {
        let Some(rv) = rv_opt else {
            return Ok((false, 0));
        };
        let flag_mask = if deltas_only {
            SIFT_XFORM_F_DELTA_FOLDED
        } else {
            SIFT_XFORM_F_DV_EXCISED | SIFT_XFORM_F_DELTA_FOLDED | SIFT_XFORM_F_ABORTED_REMOVED
        };
        let mut tracked: HashSet<u64> = retired.iter().copied().collect();
        let mut folded = false;
        let mut rows = 0u64;
        for entry in rv.dir {
            if !want_rows && folded {
                break;
            }
            let Some(ev) = host.read_event(entry, false)? else {
                continue;
            };
            if ev.srcs.iter().any(|s| tracked.contains(&s.generation)) {
                for o in &ev.outs {
                    tracked.insert(o.generation);
                }
                if (ev.flags & flag_mask) != 0 {
                    folded = true;
                    if want_rows {
                        rows = rows.saturating_add(u64::from(ev.ncorrections));
                    }
                }
            }
        }
        Ok((folded, rows))
    })
}

/// Collected preagg signed corrections across ancestor events.
#[derive(Clone, Debug, Default)]
pub struct PreaggCorrsOut {
    pub complete: bool,
    pub max_seq: u64,
    pub corrs: Vec<SiftTransformCorrection>,
    pub payload: Vec<u8>,
}

/// BFS over transform events collecting `PREAGG_SUB`/`PREAGG_ADD` corrections back to `previous`.
pub fn collect_preagg_corrs_bfs<H: ResolveHost>(
    host: &mut H,
    part_gen: u64,
    has_previous: bool,
) -> Result<Option<PreaggCorrsOut>, SiftError> {
    host.with_root(|host, rv_opt| {
        let Some(rv) = rv_opt else {
            return Ok(None);
        };
        if find_output(host, rv.out_idx, part_gen).is_none() {
            return Ok(None);
        }
        let mut out = PreaggCorrsOut {
            complete: true,
            ..Default::default()
        };
        let mut visited = HashSet::new();
        let mut queue = VecDeque::new();
        visited.insert(part_gen);
        queue.push_back(part_gen);
        let fold_mask =
            SIFT_XFORM_F_DV_EXCISED | SIFT_XFORM_F_DELTA_FOLDED | SIFT_XFORM_F_ABORTED_REMOVED;

        while let Some(cur) = queue.pop_front() {
            let Some((cdir_u, _)) = find_output(host, rv.out_idx, cur) else {
                continue;
            };
            let cdir = cdir_u as usize;
            if cdir >= rv.dir.len() {
                continue;
            }
            let Some(ev) = host.read_event(&rv.dir[cdir], true)? else {
                continue;
            };
            if ev.seq > out.max_seq {
                out.max_seq = ev.seq;
            }
            let has_fold = (ev.flags & fold_mask) != 0;
            if has_fold && (ev.flags & SIFT_XFORM_F_COMPLETE_CORR) == 0 {
                out.complete = false;
            }
            for c in &ev.corrs {
                if c.kind != SIFT_XFORM_CORR_PREAGG_SUB && c.kind != SIFT_XFORM_CORR_PREAGG_ADD {
                    continue;
                }
                let off = c.payload_off as usize;
                let len = c.payload_len as usize;
                if len == 0
                    || off
                        .checked_add(len)
                        .is_none_or(|e| e > ev.corr_payload.len())
                {
                    out.complete = false;
                    continue;
                }
                let stride = transform_corr_payload_stride(c.payload_len) as usize;
                if out.payload.len().saturating_add(stride) > MAX_ALLOC_BYTES {
                    out.complete = false;
                    continue;
                }
                let mut nc = *c;
                nc.payload_off = out.payload.len() as u32;
                out.payload
                    .extend_from_slice(&ev.corr_payload[off..off + len]);
                out.payload.resize(out.payload.len() + (stride - len), 0);
                out.corrs.push(nc);
            }
            for src in &ev.srcs {
                if has_previous && host.ledger_has_src(src.generation)? {
                    continue;
                }
                if visited.insert(src.generation) {
                    queue.push_back(src.generation);
                }
            }
        }
        Ok(Some(out))
    })
}

/// Returns the max `seq` in `dir` whose `manifest_after <= max_manifest_version`.
pub fn max_seq_at_manifest_version(
    dir: &[SiftTransformDirEntry],
    max_manifest_version: u64,
) -> u64 {
    if max_manifest_version == 0 {
        return 0;
    }
    for e in dir.iter().rev() {
        if e.manifest_after <= max_manifest_version {
            return e.seq;
        }
    }
    0
}

/// Result of computing which transform log directory entries survive pruning.
#[derive(Clone, Debug, Default)]
pub struct PrunePlanOut {
    pub changed: bool,
    pub retired_seq: u64,
    pub kept_dir: Vec<SiftTransformDirEntry>,
    pub kept_out_idx: Vec<OutIdxEntry>,
    pub newly_named: Vec<u64>,
}

/// Computes the pruned directory and output index for `sift_transform_prune`.
pub fn compute_prune_plan<F>(
    rv: &RootDirData,
    initial_named: &[u64],
    min_preagg_version: u64,
    min_corr_ack_seq: u64,
    mut read_event: F,
) -> Result<PrunePlanOut, SiftError>
where
    F: FnMut(&SiftTransformDirEntry) -> Result<Option<XformEventData>, SiftError>,
{
    let ndir = rv.dir.len();
    let mut keep = vec![false; ndir];
    let mut nkeep = 0usize;
    let mut retired_seq = rv.retired_seq;
    let mut named: HashSet<u64> = initial_named.iter().copied().collect();
    let mut newly_named = Vec::new();

    for (i, entry) in rv.dir.iter().enumerate() {
        if (min_preagg_version != u64::MAX && entry.manifest_after > min_preagg_version)
            || (min_corr_ack_seq != u64::MAX && entry.seq > min_corr_ack_seq)
        {
            keep[i] = true;
            nkeep += 1;
            continue;
        }
        if named.is_empty() {
            if entry.header_blk != INVALID_BLK && entry.seq > retired_seq {
                retired_seq = entry.seq;
            }
            continue;
        }
        let Some(ev) = read_event(entry)? else {
            continue;
        };
        if ev.srcs.iter().any(|s| named.contains(&s.generation)) {
            keep[i] = true;
            nkeep += 1;
            for o in &ev.outs {
                if named.insert(o.generation) {
                    newly_named.push(o.generation);
                }
            }
        } else if entry.seq > retired_seq {
            retired_seq = entry.seq;
        }
    }

    if nkeep >= ndir {
        return Ok(PrunePlanOut {
            changed: false,
            retired_seq,
            kept_dir: Vec::new(),
            kept_out_idx: Vec::new(),
            newly_named,
        });
    }
    let mut kept_dir = Vec::with_capacity(nkeep);
    for (i, &k) in keep.iter().enumerate() {
        if k {
            kept_dir.push(rv.dir[i]);
        }
    }
    let (_, kept_out_idx) = prune_compact_out_idx(&keep, &rv.out_idx);
    Ok(PrunePlanOut {
        changed: true,
        retired_seq,
        kept_dir,
        kept_out_idx,
        newly_named,
    })
}
