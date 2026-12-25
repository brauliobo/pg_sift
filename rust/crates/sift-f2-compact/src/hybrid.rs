//! Granule-level hybrid zero-decode compaction (`hybrid.{h,c}`, `hybrid_class.c`,
//! `hybrid_dict.c`, `hybrid_splice.c`):
//! - O(G log G) granule classification closure (`hyb_class_close`) under overlap,
//!   cross-part mixing, unknown-epoch overlap, and small-granule neighbour fill
//! - Dominant-L2 dictionary inheritance + append-compatible code remapping
//! - Zero-decode verbatim pass-through of clean disjoint granules combined with
//!   `LoserTree` rewrite of dirty/overlapping granules, section splicing, and
//!   Format 2.5 bit-58 per-column content lineage digest capture.

use std::collections::{BTreeMap, HashMap};

use sift_f2_fsm::{BlockLifecycleHooks, FsmHorizons};
use sift_f2_l0::{FROZEN_XID, INVALID_XID, PartSpec, RowBuf, XidOracle, XidStatus};
use sift_f2_manifest::{
    BoundBytes, ManifestEngine, SIFT_PART_FLAG_ALL_VISIBLE, SIFT_PART_FLAG_HAS_TIME0,
    SIFT_PART_FLAG_HAS_TIME1, SiftPartDesc,
};
use sift_f2_part::{PartHost, SecInput, SiftZone, decode_zones, encode_zones, open_part};
use sift_f2_wire::key_marks::{KeyMarks, KeyMarksBuilder, SiftKeySpec};
use sift_f2_wire::tags::{SIFT_PART_FLAG_UNFROZEN, SiftSectionTag};
use sift_f2_wire::transform_log::SiftTransformColDigest;
use sift_granule::{
    DictKind, GDESC_ALL_FROZEN, GRANULE_DESC_SIZE, GRANULE_ROWS, GranuleDesc, GranuleView, PartDict,
};
use sift_host::{Host, SiftError};

use crate::alloc::{
    CompactPartMeta, commit_compaction_swap, effective_compress_tier, read_part_granules,
    resolve_partition_inputs, write_compacted_part,
};
use crate::dead::{CompactFailReason, CompactResult, load_compact_dead};
use crate::digest::{digest_rowbuf_cols, match_col_lineage};
use crate::epoch::{cut_splits, epoch_of_granule, epoch_of_row, part_flag};
use crate::merge::{CompactExecOpts, compute_granule_zones, kway_merge_rowbufs};
use crate::tiered::SIFT_MAX_PART_LEVEL;

pub const SIFT_KEY_BYTES_MAX: usize = 40;

/// One input granule classified for hybrid compaction (`SiftHybClassItem`).
#[derive(Clone, Debug)]
pub struct HybClassItem {
    pub part_idx: u16,
    pub granule: u32,
    pub rewrite: bool,
    pub epoch_ok: bool,
    pub small: bool,
    pub live_rows: u32,
    pub src_nrows: u32,
    pub rows_in_epoch: bool,
    pub epoch_id: i64,
    pub src_col_digests: Option<Vec<SiftTransformColDigest>>,
    pub lo: [u8; SIFT_KEY_BYTES_MAX],
    pub hi: [u8; SIFT_KEY_BYTES_MAX],
}

impl Default for HybClassItem {
    fn default() -> Self {
        Self {
            part_idx: 0,
            granule: 0,
            rewrite: false,
            epoch_ok: true,
            small: false,
            live_rows: 0,
            src_nrows: 0,
            rows_in_epoch: true,
            epoch_id: 0,
            src_col_digests: None,
            lo: [0u8; SIFT_KEY_BYTES_MAX],
            hi: [0u8; SIFT_KEY_BYTES_MAX],
        }
    }
}

/// Exact O(G log G) closure of the hybrid rewrite set (`sift_hyb_class_close`):
/// - Overlap: a rewritten granule rewrites every overlapping granule of its epoch.
/// - Unknown epoch: an unknown-epoch granule rewrites every overlapping granule.
/// - Cross-part mix: two overlapping granules from different parts in the same epoch both rewrite.
/// - Neighbour fill: a small granule adjacent in `(part, granule)` to a rewritten granule rewrites.
pub fn hyb_class_close(items: &mut [HybClassItem], kb: usize) {
    let n = items.len();
    if n == 0 {
        return;
    }
    let kb = kb.min(SIFT_KEY_BYTES_MAX);

    let mut comp = vec![usize::MAX; n];
    let mut order: Vec<usize> = (0..n).filter(|&i| items[i].epoch_ok).collect();
    order.sort_by(|&a, &b| {
        items[a]
            .epoch_id
            .cmp(&items[b].epoch_id)
            .then_with(|| items[a].lo[..kb].cmp(&items[b].lo[..kb]))
    });

    let mut start = Vec::new();
    let mut run_hi: Option<[u8; SIFT_KEY_BYTES_MAX]> = None;
    for (k, &idx) in order.iter().enumerate() {
        let new_comp = k == 0
            || items[idx].epoch_id != items[order[k - 1]].epoch_id
            || run_hi.is_some_and(|rh| items[idx].lo[..kb] > rh[..kb]);
        if new_comp {
            start.push(k);
            run_hi = Some(items[idx].hi);
        } else if let Some(ref mut rh) = run_hi
            && items[idx].hi[..kb] > rh[..kb]
        {
            *rh = items[idx].hi;
        }
        comp[idx] = start.len() - 1;
    }
    let ncomp = start.len();
    start.push(order.len());

    let mut by_gran: Vec<usize> = (0..n).collect();
    by_gran.sort_by(|&a, &b| {
        items[a]
            .part_idx
            .cmp(&items[b].part_idx)
            .then_with(|| items[a].granule.cmp(&items[b].granule))
    });
    let mut place = vec![0usize; n];
    for (k, &idx) in by_gran.iter().enumerate() {
        place[idx] = k;
    }

    let mut queued = vec![false; ncomp];
    let mut queue = Vec::new();
    let mark = |c: usize, queued: &mut [bool], queue: &mut Vec<usize>| {
        if c < queued.len() && !queued[c] {
            queued[c] = true;
            queue.push(c);
        }
    };

    // Seed components containing an already-rewritten granule or cross-part overlap.
    for c in 0..ncomp {
        let mut top: Option<&[u8]> = None;
        let mut second: Option<&[u8]> = None;
        let mut top_part = 0u16;
        let mut seeded = false;
        for &idx in &order[start[c]..start[c + 1]] {
            let it = &items[idx];
            let other = if it.part_idx != top_part { top } else { second };
            if it.rewrite || other.is_some_and(|o| o >= &it.lo[..kb]) {
                seeded = true;
                break;
            }
            if let Some(t) = top {
                if it.part_idx == top_part {
                    if &it.hi[..kb] > t {
                        top = Some(&it.hi[..kb]);
                    }
                } else if &it.hi[..kb] > t {
                    second = top;
                    top = Some(&it.hi[..kb]);
                    top_part = it.part_idx;
                } else if second.is_none_or(|s| &it.hi[..kb] > s) {
                    second = Some(&it.hi[..kb]);
                }
            } else {
                top = Some(&it.hi[..kb]);
                top_part = it.part_idx;
            }
        }
        if seeded {
            mark(c, &mut queued, &mut queue);
        }
    }

    // Mark known-epoch components overlapping any unknown-epoch granule.
    let mut unk: Vec<usize> = (0..n).filter(|&i| !items[i].epoch_ok).collect();
    unk.sort_by(|&a, &b| items[a].lo[..kb].cmp(&items[b].lo[..kb]));
    let mut segs: Vec<(&[u8], &[u8])> = Vec::new();
    for &idx in &unk {
        let lo = &items[idx].lo[..kb];
        let hi = &items[idx].hi[..kb];
        if let Some(last) = segs.last_mut()
            && lo <= last.1
        {
            if hi > last.1 {
                last.1 = hi;
            }
        } else {
            segs.push((lo, hi));
        }
    }
    if !segs.is_empty() {
        for (i, it) in items.iter().enumerate() {
            if !it.epoch_ok {
                continue;
            }
            let pos = segs.partition_point(|&(slo, _)| slo <= &it.hi[..kb]);
            if pos > 0 && segs[pos - 1].1 >= &it.lo[..kb] {
                mark(comp[i], &mut queued, &mut queue);
            }
        }
    }

    let fill_nb = |from_idx: usize,
                   delta: isize,
                   items: &[HybClassItem],
                   by_gran: &[usize],
                   place: &[usize],
                   comp: &[usize],
                   queued: &mut [bool],
                   queue: &mut Vec<usize>| {
        let k = place[from_idx] as isize + delta;
        if k < 0 || (k as usize) >= items.len() {
            return;
        }
        let nb_idx = by_gran[k as usize];
        let from = &items[from_idx];
        let nb = &items[nb_idx];
        if nb.part_idx == from.part_idx
            && nb.small
            && nb.epoch_ok
            && (!from.epoch_ok || nb.epoch_id == from.epoch_id)
            && comp[nb_idx] < queued.len()
            && !queued[comp[nb_idx]]
        {
            queued[comp[nb_idx]] = true;
            queue.push(comp[nb_idx]);
        }
    };

    for i in 0..n {
        if !items[i].epoch_ok {
            fill_nb(
                i,
                -1,
                items,
                &by_gran,
                &place,
                &comp,
                &mut queued,
                &mut queue,
            );
            fill_nb(
                i,
                1,
                items,
                &by_gran,
                &place,
                &comp,
                &mut queued,
                &mut queue,
            );
        }
    }

    let mut q = 0usize;
    while q < queue.len() {
        let c = queue[q];
        q += 1;
        for &idx in &order[start[c]..start[c + 1]] {
            items[idx].rewrite = true;
            fill_nb(
                idx,
                -1,
                items,
                &by_gran,
                &place,
                &comp,
                &mut queued,
                &mut queue,
            );
            fill_nb(
                idx,
                1,
                items,
                &by_gran,
                &place,
                &comp,
                &mut queued,
                &mut queue,
            );
        }
    }
}

/// Dominant-L2 dictionary inheritance + append-compatible union code plan (`SiftHybridDictPlan`).
#[derive(Clone, Debug, Default)]
pub struct HybridDictPlan {
    pub dominant: usize,
    pub nparts: usize,
    pub ncols: usize,
    pub dicts: Vec<Option<PartDict>>,
    /// Indexed as `part * ncols + col`.
    pub code_maps: Vec<Vec<u32>>,
    pub map_identity: Vec<bool>,
}

impl HybridDictPlan {
    /// Builds an append-compatible union dictionary starting from the dominant part `dominant`.
    /// Dominant part codes are guaranteed identity (`map_identity[dominant * ncols + c] == true`),
    /// while secondary parts get dense remapped codes.
    pub fn build(dominant: usize, part_dicts: &[Vec<Option<PartDict>>], ncols: usize) -> Self {
        let nparts = part_dicts.len();
        let mut dicts = vec![None; ncols];
        let mut code_maps = vec![Vec::new(); nparts * ncols];
        let mut map_identity = vec![true; nparts * ncols];

        for c in 0..ncols {
            let Some(dom_dict) = part_dicts
                .get(dominant)
                .and_then(|v| v.get(c))
                .and_then(Option::as_ref)
            else {
                continue;
            };
            let mut union_off = dom_dict.off.clone();
            let mut union_bytes = dom_dict.bytes.clone();
            let mut lookup: HashMap<Vec<u8>, u32> = HashMap::with_capacity(dom_dict.len() as usize);
            for i in 0..dom_dict.len() {
                if let Some(b) = dom_dict.get_str(i) {
                    lookup.insert(b.to_vec(), i);
                }
            }
            code_maps[dominant * ncols + c] = (0..dom_dict.len()).collect();
            map_identity[dominant * ncols + c] = true;

            for (p, pd) in part_dicts.iter().enumerate() {
                if p == dominant {
                    continue;
                }
                let Some(d) = pd.get(c).and_then(Option::as_ref) else {
                    map_identity[p * ncols + c] = false;
                    continue;
                };
                let mut cmap = Vec::with_capacity(d.len() as usize);
                let mut id = true;
                for i in 0..d.len() {
                    let s = d.get_str(i).unwrap_or(&[]);
                    let code = if let Some(&existing) = lookup.get(s) {
                        existing
                    } else {
                        let nc = (union_off.len() - 1) as u32;
                        union_bytes.extend_from_slice(s);
                        union_off.push(union_bytes.len() as u32);
                        lookup.insert(s.to_vec(), nc);
                        nc
                    };
                    if code != i {
                        id = false;
                    }
                    cmap.push(code);
                }
                map_identity[p * ncols + c] = id;
                code_maps[p * ncols + c] = cmap;
            }
            dicts[c] = Some(PartDict {
                col: c as u16,
                kind: DictKind::Str,
                off: union_off,
                bytes: union_bytes,
                fsst: None,
            });
        }

        Self {
            dominant,
            nparts,
            ncols,
            dicts,
            code_maps,
            map_identity,
        }
    }
}

/// Output granule descriptor produced by hybrid splice (`SiftHybridOutGran`).
#[derive(Clone, Debug)]
pub struct HybridOutGran {
    pub is_pass: bool,
    pub has_lineage_src: bool,
    pub has_col_lineage: bool,
    pub src_part: u16,
    pub src_g: u32,
    pub col_diff_bloom: u64,
    pub out_col_digests: Option<Vec<SiftTransformColDigest>>,
    pub epoch_id: i64,
    pub gd: GranuleDesc,
    pub key_lo: [u8; SIFT_KEY_BYTES_MAX],
    pub key_hi: [u8; SIFT_KEY_BYTES_MAX],
    pub raw_rec: Vec<u8>,
    pub zones: Vec<SiftZone>,
}

/// Result of [`execute_hybrid_compaction`], carrying per-output granule lineage records
/// ready to feed `TransformDraft::capture_hybrid`.
#[derive(Clone, Debug)]
pub struct HybridExecOutput {
    pub outputs: Vec<SiftPartDesc>,
    pub out_grans: Vec<Vec<HybridOutGran>>,
    pub result: CompactResult,
}

/// Executes hybrid zero-decode granule-splice compaction on `gens` in `(part_id, key_lo)`:
/// clean disjoint granules are copied byte-for-byte without decoding; dirty/overlapping
/// granules are decoded, filtered, sorted via `LoserTree`, re-encoded, matched for bit-58
/// per-column content digests, spliced into key order, and committed atomically via
/// [`ManifestEngine`].
#[allow(clippy::too_many_arguments)]
pub fn execute_hybrid_compaction<
    H: Host + PartHost,
    L: BlockLifecycleHooks + Copy,
    O: XidOracle + ?Sized,
>(
    engine: &ManifestEngine<'_, H, L>,
    part_id: u64,
    key_lo: BoundBytes,
    gens: &[u64],
    spec: &PartSpec,
    opts: &CompactExecOpts,
    horizons: &FsmHorizons,
    oracle: &O,
) -> Result<HybridExecOutput, SiftError> {
    let host = engine.host();
    let rel = engine.rel();
    let inputs = resolve_partition_inputs(engine, part_id, key_lo, gens)?;

    let split = cut_splits(&opts.cut, spec);
    let kb = opts.key_spec.map_or(SIFT_KEY_BYTES_MAX, |ks| {
        (ks.key_bytes as usize).min(SIFT_KEY_BYTES_MAX)
    });
    let mut res = CompactResult {
        nparts_in: inputs.len(),
        ..CompactResult::default()
    };

    struct LoadedIn {
        desc: SiftPartDesc,
        gdescs: Vec<GranuleDesc>,
        data: Vec<u8>,
        zones: Vec<SiftZone>,
        dead: crate::dead::CompactDead,
    }
    let mut loaded = Vec::with_capacity(inputs.len());
    let mut items = Vec::new();
    let mut max_level = 0u8;

    for (pidx, d) in inputs.iter().enumerate() {
        max_level = max_level.max(d.level);
        let part = open_part(host, rel, d.header_blk, d.part_gen, part_id as u32)?;
        let pg = read_part_granules(host, rel, &part, "hybrid input")?;
        let (gdescs, grows, data) = (pg.gdescs, pg.grows, pg.data);
        let ng = gdescs.len();
        let zones = match part.read_section(host, rel, SiftSectionTag::SecZones as u16)? {
            Some(zb) => decode_zones(&zb, (spec.ncols() * ng) as u32)?,
            None => Vec::new(),
        };
        let km_blob = part.read_section(host, rel, SiftSectionTag::SecKeyMarks as u16)?;
        let km_open = match (&km_blob, opts.key_spec) {
            (Some(b), Some(ks)) => KeyMarks::open(b, &ks, part.hdr.ngranules).ok(),
            _ => None,
        };
        let dead = load_compact_dead(host, rel, d, ng, &grows, opts.horizon, oracle)?;
        if dead.unsettled && !opts.keep_dead {
            res.fail_reason = CompactFailReason::UnsettledDv;
            return Ok(HybridExecOutput {
                outputs: Vec::new(),
                out_grans: Vec::new(),
                result: res,
            });
        }
        res.stripped_xid = res.stripped_xid.max(dead.stripped_xid);

        for (g, gd) in gdescs.iter().enumerate() {
            let mut it = HybClassItem {
                part_idx: pidx as u16,
                granule: g as u32,
                src_nrows: u32::from(gd.nrows),
                small: usize::from(gd.nrows) < opts.granule_rows / 4,
                ..HybClassItem::default()
            };
            // Granule key bounds from SEC_KEY_MARKS when present, else part bounds.
            if let Some(ref km) = km_open
                && let Some(hi) = km.hi(g as u32)
            {
                let lo = km.lo(g as u32);
                it.lo[..lo.len().min(SIFT_KEY_BYTES_MAX)]
                    .copy_from_slice(&lo[..lo.len().min(SIFT_KEY_BYTES_MAX)]);
                it.hi[..hi.len().min(SIFT_KEY_BYTES_MAX)]
                    .copy_from_slice(&hi[..hi.len().min(SIFT_KEY_BYTES_MAX)]);
            } else {
                it.lo = d.key_lo;
                it.hi = d.key_hi;
            }
            if split
                && let Some(tc) = spec.time_cols.get(opts.cut.slot).copied().flatten()
                && zones.len() == spec.ncols() * ng
            {
                match epoch_of_granule(&opts.cut, &zones[tc * ng + g], gd.nrows) {
                    Some(ep) => {
                        it.epoch_ok = true;
                        it.epoch_id = ep;
                    }
                    None => {
                        it.epoch_ok = false;
                        it.rewrite = true;
                    }
                }
            }
            let has_dead = dead
                .all
                .granules
                .get(g)
                .and_then(Option::as_ref)
                .is_some_and(|w| w.iter().any(|&word| word != 0));
            let unfrozen = (gd.flags & GDESC_ALL_FROZEN) == 0;
            if has_dead || unfrozen {
                it.rewrite = true;
            }
            items.push(it);
        }
        loaded.push(LoadedIn {
            desc: *d,
            gdescs,
            data,
            zones,
            dead,
        });
    }

    // Run exact O(G log G) closure.
    hyb_class_close(&mut items, kb);

    // Collect pass-through granules verbatim and decode/filter rewritten granules per epoch.
    let mut pass_by_epoch: BTreeMap<i64, Vec<HybridOutGran>> = BTreeMap::new();
    let mut rew_rbs_by_epoch: BTreeMap<i64, Vec<RowBuf>> = BTreeMap::new();

    for it in &mut items {
        let lin = &loaded[usize::from(it.part_idx)];
        let g = it.granule as usize;
        let gd = lin.gdescs[g];
        let start = gd.data_off as usize;
        let end = start + gd.data_len as usize;
        let ng = lin.gdescs.len();

        if !it.rewrite {
            res.rows_in += u64::from(gd.nrows);
            res.rows_out += u64::from(gd.nrows);
            res.granules_copied += 1;
            let mut gzones = Vec::with_capacity(spec.ncols());
            if lin.zones.len() == spec.ncols() * ng {
                for c in 0..spec.ncols() {
                    gzones.push(lin.zones[c * ng + g]);
                }
            }
            pass_by_epoch
                .entry(it.epoch_id)
                .or_default()
                .push(HybridOutGran {
                    is_pass: true,
                    has_lineage_src: true,
                    has_col_lineage: false,
                    src_part: it.part_idx,
                    src_g: it.granule,
                    col_diff_bloom: 0,
                    out_col_digests: None,
                    epoch_id: it.epoch_id,
                    gd,
                    key_lo: it.lo,
                    key_hi: it.hi,
                    raw_rec: lin.data[start..end].to_vec(),
                    zones: gzones,
                });
            continue;
        }

        // Decode rewritten granule, compute pre-DV column digests for bit-58 matching, and filter.
        let gv = GranuleView::open(&lin.data[start..end], Some(&gd), None)?;
        let xmin = if (gd.flags & GDESC_ALL_FROZEN) != 0 {
            FROZEN_XID
        } else {
            gd.min_xid as u32
        };
        let mut raw_rb = RowBuf::new(spec);
        raw_rb.append_from_granule(&gv, spec, xmin, gd.single_cmin, 0, gv.nrows(), None, host)?;
        if lin.desc.level > 0 {
            it.src_col_digests = digest_rowbuf_cols(host, &raw_rb, spec);
        }

        let mut kept_by_ep: BTreeMap<i64, RowBuf> = BTreeMap::new();
        for r in 0..raw_rb.len() {
            res.rows_in += 1;
            if !opts.keep_dead && lin.dead.settled.is_dead(g, r as u16) {
                res.dead_dropped += 1;
                continue;
            }
            let rx = raw_rb.xmin[r];
            let final_xmin = if rx == FROZEN_XID || rx == INVALID_XID {
                FROZEN_XID
            } else {
                match oracle.status(rx) {
                    XidStatus::Aborted if !opts.keep_dead => {
                        res.aborted_dropped += 1;
                        continue;
                    }
                    XidStatus::Committed if u64::from(rx) < opts.horizon => {
                        res.frozen += 1;
                        res.stripped_xid = res.stripped_xid.max(u64::from(rx));
                        FROZEN_XID
                    }
                    _ => rx,
                }
            };
            let ep = if split {
                epoch_of_row(&opts.cut, spec, &raw_rb, r)
            } else {
                0
            };
            let dst = kept_by_ep.entry(ep).or_insert_with(|| RowBuf::new(spec));
            dst.copy_row_from(&raw_rb, r, final_xmin, raw_rb.cmin[r], 0)?;
            it.live_rows += 1;
        }
        for (ep, mut rb) in kept_by_ep {
            rb.sort(spec);
            rew_rbs_by_epoch.entry(ep).or_default().push(rb);
        }
    }

    // Collect all active epochs.
    let mut all_epochs: Vec<i64> = pass_by_epoch
        .keys()
        .chain(rew_rbs_by_epoch.keys())
        .copied()
        .collect();
    all_epochs.sort_unstable();
    all_epochs.dedup();

    let out_level = if opts.keep_level {
        max_level
    } else {
        (max_level + 1).min(SIFT_MAX_PART_LEVEL)
    };
    res.promoted = out_level > max_level;
    let tier = effective_compress_tier(host, out_level);

    let mut outputs = Vec::new();
    let mut all_out_grans = Vec::new();

    for ep in all_epochs {
        let mut grans = pass_by_epoch.remove(&ep).unwrap_or_default();
        if let Some(rbs) = rew_rbs_by_epoch.remove(&ep) {
            let merged = kway_merge_rowbufs(&rbs, spec)?;
            let step = opts.granule_rows.clamp(1, GRANULE_ROWS);
            let mut r0 = 0usize;
            while r0 < merged.len() {
                let r1 = (r0 + step).min(merged.len());
                let (raw_rec, mut gd) = merged.encode_granule_slice(spec, r0, r1, tier, host)?;
                let mut g_frozen = true;
                let mut g_min = u64::MAX;
                let mut g_max = 0u64;
                for r in r0..r1 {
                    let x = merged.xmin[r];
                    if x != FROZEN_XID && x != INVALID_XID {
                        g_frozen = false;
                        g_min = g_min.min(u64::from(x));
                        g_max = g_max.max(u64::from(x));
                    }
                }
                if g_frozen {
                    gd.flags |= GDESC_ALL_FROZEN;
                    gd.min_xid = u64::from(FROZEN_XID);
                    gd.max_xid = u64::from(FROZEN_XID);
                } else {
                    gd.flags &= !GDESC_ALL_FROZEN;
                    gd.min_xid = g_min;
                    gd.max_xid = g_max;
                }
                let mut slice_rb = RowBuf::new(spec);
                for r in r0..r1 {
                    slice_rb.copy_row_from(&merged, r, merged.xmin[r], merged.cmin[r], 0)?;
                }
                let out_digests = digest_rowbuf_cols(host, &slice_rb, spec);
                res.rows_out += (r1 - r0) as u64;
                grans.push(HybridOutGran {
                    is_pass: false,
                    has_lineage_src: false,
                    has_col_lineage: false,
                    src_part: 0,
                    src_g: 0,
                    col_diff_bloom: 0,
                    out_col_digests: out_digests,
                    epoch_id: ep,
                    gd,
                    key_lo: merged.keys[r0].bytes,
                    key_hi: merged.keys[r1 - 1].bytes,
                    raw_rec,
                    zones: compute_granule_zones(&merged, r0, r1),
                });
                r0 = r1;
            }
        }
        if grans.is_empty() {
            continue;
        }
        // Splice pass-through and rewritten granules into ascending key order.
        grans.sort_by(|a, b| a.key_lo[..kb].cmp(&b.key_lo[..kb]));
        // Format 2.5 bit-58 per-column content lineage matching on rewritten granules.
        match_col_lineage(&items, ep, kb, spec.ncols(), &mut grans);

        // Assemble spliced part container.
        let part_gen = engine.new_gen(1)?;
        let mut data_buf = Vec::new();
        let mut gdir_bytes = Vec::with_capacity(grans.len() * GRANULE_DESC_SIZE);
        let mut zones_col_major = Vec::with_capacity(spec.ncols() * grans.len());
        let mut km_builder = opts
            .key_spec
            .filter(SiftKeySpec::is_valid)
            .and_then(|ks| KeyMarksBuilder::new(ks, true).ok());

        let mut row_base = 0u64;
        let mut all_frozen = true;
        let mut min_xid = u64::MAX;
        let mut max_xid = 0u64;
        let mut tid_min = u64::MAX;
        let mut tid_max = 0u64;

        for og in &mut grans {
            og.gd.data_off = data_buf.len() as u64;
            og.gd.data_len = og.raw_rec.len() as u32;
            og.gd.row_base = row_base;
            row_base += u64::from(og.gd.nrows);
            data_buf.extend_from_slice(&og.raw_rec);
            while (data_buf.len() & 7) != 0 {
                data_buf.push(0);
            }
            if (og.gd.flags & GDESC_ALL_FROZEN) == 0 {
                all_frozen = false;
                min_xid = min_xid.min(og.gd.min_xid);
                max_xid = max_xid.max(og.gd.max_xid);
            }
            if og.gd.tid_min != 0 {
                tid_min = tid_min.min(og.gd.tid_min);
            }
            tid_max = tid_max.max(og.gd.tid_max);
            gdir_bytes.extend_from_slice(&og.gd.to_bytes());
            if let (Some(km), Some(ks)) = (km_builder.as_mut(), opts.key_spec) {
                let km_b = ks.key_bytes as usize;
                km.add_raw(&og.key_lo[..km_b], Some(&og.key_hi[..km_b]), false)?;
            }
        }
        let have_zones = grans.iter().all(|g| g.zones.len() == spec.ncols());
        if have_zones {
            for c in 0..spec.ncols() {
                for g in &grans {
                    zones_col_major.push(g.zones[c]);
                }
            }
        }

        let mut secs = vec![
            SecInput::new(SiftSectionTag::SecGranules, data_buf),
            SecInput::new(SiftSectionTag::SecGranuleDir, gdir_bytes),
        ];
        if have_zones {
            let zone_slices: Vec<&[SiftZone]> = zones_col_major.chunks(grans.len()).collect();
            secs.push(SecInput::new(
                SiftSectionTag::SecZones,
                encode_zones(&zone_slices),
            ));
        }
        let mut ext_flags = 0u8;
        if let Some(km) = km_builder {
            secs.push(SecInput::new(SiftSectionTag::SecKeyMarks, km.finish()?));
            ext_flags |= sift_f2_manifest::wire::SIFT_PART_EXT_KEY_MARKS;
        }

        let mut flags = if split { part_flag(&opts.cut, ep) } else { 0 };
        if all_frozen {
            flags |= SIFT_PART_FLAG_ALL_VISIBLE as u16;
        } else {
            flags |= SIFT_PART_FLAG_UNFROZEN as u16;
        }
        let mut time_min = [0i64; 2];
        let mut time_max = [0i64; 2];
        if have_zones {
            for (slot, &tc_opt) in spec.time_cols.iter().enumerate() {
                if let Some(tc) = tc_opt {
                    let mut tlo = i64::MAX;
                    let mut thi = i64::MIN;
                    for g in &grans {
                        let z = &g.zones[tc];
                        if (z.flags & sift_f2_part::SIFT_ZONE_NONE) == 0 {
                            tlo = tlo.min(z.min_raw);
                            thi = thi.max(z.max_raw);
                        }
                    }
                    if tlo <= thi {
                        time_min[slot] = tlo;
                        time_max[slot] = thi;
                    } else {
                        time_min[slot] = 1;
                        time_max[slot] = 0;
                    }
                    flags |= if slot == 0 {
                        SIFT_PART_FLAG_HAS_TIME0 as u16
                    } else {
                        SIFT_PART_FLAG_HAS_TIME1 as u16
                    };
                }
            }
        }

        let pm = CompactPartMeta {
            part_id: part_id as u32,
            part_gen,
            level: out_level,
            ncols: spec.ncols() as u16,
            flags,
            ext_flags,
            nrows: row_base,
            ngranules: grans.len() as u32,
            granule_rows: opts.granule_rows as u32,
            all_frozen,
            min_xid,
            max_xid,
            key_lo: grans[0].key_lo,
            key_hi: grans[grans.len() - 1].key_hi,
            tid_min,
            tid_max,
            time_min,
            time_max,
        };
        let (desc, _) = write_compacted_part(engine, &pm, secs, horizons)?;
        if res.new_gen == 0 {
            res.new_gen = part_gen;
        }
        res.granules_written += grans.len() as u64;
        res.bytes_out += desc.nbytes;
        outputs.push(desc);
        all_out_grans.push(grans);
    }

    res.nparts_out = outputs.len();
    commit_compaction_swap(
        engine,
        part_id,
        key_lo,
        gens,
        &inputs,
        outputs.clone(),
        res.stripped_xid,
        horizons,
    )?;

    Ok(HybridExecOutput {
        outputs,
        out_grans: all_out_grans,
        result: res,
    })
}
