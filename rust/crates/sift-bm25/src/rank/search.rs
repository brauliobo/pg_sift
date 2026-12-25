//! Block-Max WAND best-first top-k search and count evaluator across segments.

use std::cmp::Ordering;
use std::collections::{BinaryHeap, HashMap};

use sift_host::{Host, SiftError, check_interrupts};

use crate::analyze::{field_byte, is_synthetic_term, term_encode_field};
use crate::bitmap::{SiftTid, grp_tids, tid_blk, tid_off};
use crate::dict::{SIFT_TERM_INLINE, TermInfo, prefix_successor};
use crate::posting::{GroupBounds, PostingCursor};
use crate::query::{QKind, QNode, Query, leaf_match};
use crate::rank::{
    Bm25Params, SearchHit, TopK, bm25_idf, bm25_score, bm25_term_weight, phrase_match_positions,
    ub_weight,
};
use crate::segment::SegmentReader;
use crate::{SIFT_BLK_PAGES, SIFT_BLKS_PER_SB, SIFT_MAX_LEAVES, SIFT_PREFIX_SEP, SIFT_SB_PAGES};

/// Statistics gathered during a ranked search (`SiftPlanStats` / `SiftRankStats`).
#[derive(Copy, Clone, Debug, Default, PartialEq)]
pub struct SearchStats {
    pub ndocs: f64,
    pub avgdl: f64,
    pub sb_scanned: u64,
    pub blocks_scored: u64,
    pub blocks_skipped: u64,
    pub bmw_unit_skips: u64,
    pub candidates: u64,
    pub theta: f32,
}

type LeafScoreMap = HashMap<SiftTid, f32>;

/// Resolved term within one segment for a bound query leaf.
#[derive(Clone, Debug)]
struct BoundSegTerm {
    weight: f32,
    cursor: PostingCursor,
    bounds: Vec<GroupBounds>,
}

/// Resolved phrase terms within one segment.
#[derive(Clone, Debug)]
struct BoundPhraseTerm {
    weight: f32,
    cursor: PostingCursor,
    bounds: Vec<GroupBounds>,
}

#[derive(Clone, Debug)]
enum BoundLeafKind {
    Terms(Vec<BoundSegTerm>),
    Phrase {
        terms: Vec<BoundPhraseTerm>,
        offs: Vec<u32>,
    },
}

#[derive(Clone, Debug)]
struct BoundLeaf {
    field: u8,
    scoring: bool,
    kind: BoundLeafKind,
}

#[derive(Clone, Debug)]
struct Unit {
    seg_idx: usize,
    gid: u32,
    ub: [f32; SIFT_BLKS_PER_SB],
    max_ub: f32,
    nblk: u32,
}

impl PartialEq for Unit {
    fn eq(&self, other: &Self) -> bool {
        self.seg_idx == other.seg_idx
            && self.gid == other.gid
            && self.max_ub.to_bits() == other.max_ub.to_bits()
    }
}
impl Eq for Unit {}

impl PartialOrd for Unit {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Unit {
    fn cmp(&self, other: &Self) -> Ordering {
        self.max_ub
            .total_cmp(&other.max_ub)
            .then_with(|| other.gid.cmp(&self.gid))
            .then_with(|| other.seg_idx.cmp(&self.seg_idx))
    }
}

/// Expands a query leaf (`Term`, `Prefix`, `Wildcard`, `Fuzzy`, `Regex`) against a segment's
/// dictionary (using `FST1` automaton intersection when present!).
fn expand_leaf_in_segment<H: Host>(
    seg: &mut SegmentReader<'_, H>,
    leaf: &QNode,
) -> Result<Vec<(Vec<u8>, TermInfo)>, SiftError> {
    let fbyte = (leaf.field > 0).then(|| field_byte(leaf.field));
    if leaf.kind == QKind::Term {
        let key = if leaf.field > 0 {
            term_encode_field(leaf.field, &leaf.text, true)
        } else {
            leaf.text.clone()
        };
        return match seg.lookup(&key)? {
            Some(info) => Ok(vec![(key, info)]),
            None => Ok(Vec::new()),
        };
    }
    if leaf.kind == QKind::Prefix && leaf.gram {
        let mut key = Vec::with_capacity(2 + leaf.text.len());
        if let Some(fb) = fbyte {
            key.push(fb);
        }
        key.push(SIFT_PREFIX_SEP);
        key.extend_from_slice(&leaf.text);
        return match seg.lookup(&key)? {
            Some(info) => Ok(vec![(key, info)]),
            None => Ok(Vec::new()),
        };
    }

    // Fast path: Format 2.1 FST1 automaton intersection
    if let Some(fst) = seg.dict.fst.clone() {
        let mut blocks = Vec::new();
        let handled = match leaf.kind {
            QKind::Prefix => {
                fst.scan_prefix(&leaf.text, fbyte, &mut |b| {
                    blocks.push(b);
                    true
                });
                true
            }
            QKind::Fuzzy => fst.scan_fuzzy(
                &leaf.text[..leaf.headlen],
                &leaf.tail,
                leaf.fuzzy,
                fbyte,
                &mut |b| {
                    blocks.push(b);
                    true
                },
            ),
            QKind::Wildcard => fst.scan_wildcard(&leaf.text, fbyte, &mut |b| {
                blocks.push(b);
                true
            }),
            QKind::Regex => fst.scan_regex(&leaf.text, fbyte, &mut |b| {
                blocks.push(b);
                true
            }),
            _ => false,
        };
        if handled {
            let mut out = Vec::new();
            seg.dict.scan_blocks(&mut seg.sr, &blocks, |term, info| {
                push_matching_term(term, info, fbyte, leaf, &mut out);
                Ok(true)
            })?;
            return Ok(out);
        }
    }

    // Fallback: dictionary range scan
    let (lo, hi) = match fbyte {
        Some(fb) => {
            let mut lo_v = vec![fb];
            if leaf.kind == QKind::Prefix && !leaf.text.is_empty() {
                lo_v.extend_from_slice(&leaf.text);
                let hi_v = prefix_successor(&lo_v);
                (Some(lo_v), hi_v)
            } else {
                let hi_v = prefix_successor(&lo_v);
                lo_v.push(b' ');
                (Some(lo_v), hi_v)
            }
        }
        None => {
            if leaf.kind == QKind::Prefix && !leaf.text.is_empty() {
                let hi_v = prefix_successor(&leaf.text);
                (Some(leaf.text.clone()), hi_v)
            } else {
                (Some(vec![b' ']), None)
            }
        }
    };
    let mut out = Vec::new();
    seg.dict
        .scan(&mut seg.sr, lo.as_deref(), hi.as_deref(), |term, info| {
            push_matching_term(term, info, fbyte, leaf, &mut out);
            Ok(true)
        })?;
    Ok(out)
}

fn push_matching_term(
    term: &[u8],
    info: &TermInfo,
    fbyte: Option<u8>,
    leaf: &QNode,
    out: &mut Vec<(Vec<u8>, TermInfo)>,
) {
    let word = match fbyte {
        Some(fb) => {
            if term.len() < 2 || term[0] != fb {
                return;
            }
            &term[1..]
        }
        None => term,
    };
    if !is_synthetic_term(word) && leaf_match(leaf, word) {
        out.push((term.to_vec(), info.clone()));
    }
}

#[allow(clippy::too_many_arguments)]
fn prepare_bound_term<H: Host>(
    seg: &mut SegmentReader<'_, H>,
    term: &[u8],
    info: &TermInfo,
    global_df: &HashMap<Vec<u8>, u64>,
    total_ndocs: u64,
    boost: f32,
    k1: f32,
    avg_now: f64,
    avg_ref: f64,
    nleaves: usize,
    li: usize,
    scoring: bool,
    sum_ub: bool,
    gid_leaf_ubs: &mut HashMap<u32, Vec<Option<[f32; SIFT_BLKS_PER_SB]>>>,
) -> Result<(f32, PostingCursor, Vec<GroupBounds>), SiftError> {
    let df = *global_df.get(term).unwrap_or(&u64::from(info.ldf)) as f64;
    let idf = bm25_idf(total_ndocs as f64, df.min(total_ndocs as f64));
    let w = bm25_term_weight(boost, idf, k1);
    let ub_w = ub_weight(w, avg_now, avg_ref, nleaves);
    let pc = seg.open_postings(info, false)?;
    let mut bounds = pc.bounds();
    if (info.flags & SIFT_TERM_INLINE) == 0 {
        for gb in &mut bounds {
            if let Some(tight) = seg.apply_live_bounds(info.post_off, gb.gid, &gb.blk_bound)? {
                gb.blk_bound = tight;
                gb.bound = tight.iter().copied().max().unwrap_or(0);
            }
        }
    }
    if scoring {
        for gb in &bounds {
            let slot = gid_leaf_ubs
                .entry(gb.gid)
                .or_insert_with(|| vec![None; nleaves]);
            let arr = slot[li].get_or_insert([0.0f32; SIFT_BLKS_PER_SB]);
            for (blk_i, slot_ub) in arr.iter_mut().enumerate().take(SIFT_BLKS_PER_SB) {
                let v = ub_w * f32::from(gb.blk_bound[blk_i]);
                if sum_ub {
                    *slot_ub += v;
                } else if v > *slot_ub {
                    *slot_ub = v;
                }
            }
        }
    }
    Ok((w, pc, bounds))
}

type SbPostings = (u32, Vec<SiftTid>, Vec<u8>);

fn seek_sb_postings(
    cursor: &mut PostingCursor,
    bounds: &[GroupBounds],
    gid: u32,
) -> Result<Option<SbPostings>, SiftError> {
    cursor.rewind();
    let Some(grp) = cursor.seek(gid)?.cloned() else {
        return Ok(None);
    };
    if grp.gid != gid {
        return Ok(None);
    }
    let mut tids = Vec::new();
    grp_tids(&grp, None, &mut tids);
    let gb_i = bounds.binary_search_by_key(&gid, |gb| gb.gid).unwrap_or(0);
    let tfs = cursor.decode_group_tfs(gb_i, grp.base as usize, tids.len())?;
    Ok(Some((grp.base, tids, tfs)))
}

#[inline]
fn live_sb_slot(
    dc: &crate::segment::DocChunk,
    live_om: &[[u64; 8]],
    t: SiftTid,
) -> Option<(usize, usize)> {
    let pg = (tid_blk(t) as usize) & (SIFT_SB_PAGES - 1);
    let pi = dc.page_map[pg]?;
    let off0 = (tid_off(t) as usize) - 1;
    (((live_om[pi][off0 / 64] >> (off0 % 64)) & 1) != 0).then_some((pi, off0))
}

fn collect_leaves<'a>(n: &'a QNode, under_not: bool, out: &mut Vec<(&'a QNode, bool)>) {
    match n.kind {
        QKind::Term
        | QKind::Prefix
        | QKind::Wildcard
        | QKind::Regex
        | QKind::Fuzzy
        | QKind::Phrase => {
            out.push((n, !under_not));
        }
        QKind::Not => {
            for c in &n.children {
                collect_leaves(c, true, out);
            }
        }
        QKind::And | QKind::Or => {
            for c in &n.children {
                collect_leaves(c, under_not, out);
            }
        }
        QKind::All | QKind::Nothing => {}
    }
}

/// Evaluates top-k BM25 search with Block-Max WAND best-first unit & block skipping across
/// one or more [`SegmentReader`]s.
///
/// Honors `live2` `BND2` dirty-block bound overrides, `SiftBmw128` bounds, multi-field
/// BM25 scoring, and exact stored-position phrase verification.
pub fn search_topk<H: Host>(
    segments: &mut [SegmentReader<'_, H>],
    query: &Query,
    k1: f32,
    b: f32,
    k: usize,
) -> Result<(Vec<SearchHit>, SearchStats), SiftError> {
    if !query.analyzed {
        return Err(SiftError::InvalidParam {
            msg: "search_topk requires an analyzed query".to_owned(),
        });
    }
    let mut stats = SearchStats::default();
    if query.root.kind == QKind::Nothing || k == 0 || segments.is_empty() {
        return Ok((Vec::new(), stats));
    }

    // 1. Aggregate live corpus statistics (N, avgdl, field avgdls)
    let mut total_ndocs = 0u64;
    let mut total_dl = 0u64;
    for seg in segments.iter() {
        let (nd, sdl) = seg.live_totals()?;
        total_ndocs += nd;
        total_dl += sdl;
    }
    if total_ndocs == 0 {
        return Ok((Vec::new(), stats));
    }
    let avgdl = (total_dl as f64) / (total_ndocs as f64);
    let avgdl_f32 = if avgdl > 0.0 { avgdl as f32 } else { 1.0 };
    stats.ndocs = total_ndocs as f64;
    stats.avgdl = avgdl;
    let bm_global = Bm25Params::new(k1, b, avgdl_f32);

    let max_fields = segments
        .iter()
        .map(SegmentReader::nfields)
        .max()
        .unwrap_or(0);
    let mut bm_fields = vec![bm_global; max_fields];
    for (f, bmf) in bm_fields.iter_mut().enumerate() {
        let mut fsum = 0.0f64;
        let mut fcnt = 0.0f64;
        for seg in segments.iter() {
            let a = seg.field_avgdl_ref(f);
            if a > 0.0 {
                fsum += f64::from(a) * (seg.hdr.ndocs as f64);
                fcnt += seg.hdr.ndocs as f64;
            }
        }
        if fcnt > 0.0 && fsum > 0.0 {
            *bmf = Bm25Params::new(k1, b, (fsum / fcnt) as f32);
        }
    }

    // 2. Collect query leaves and expand across segments to compute global df per term
    let mut q_leaves = Vec::new();
    collect_leaves(&query.root, false, &mut q_leaves);
    if q_leaves.len() > SIFT_MAX_LEAVES {
        return Err(SiftError::limit(
            format!("query has more than {SIFT_MAX_LEAVES} leaves"),
            "Simplify the query.",
        ));
    }

    // Per-segment raw expansion
    type ExpandedLeaf = Vec<(Vec<u8>, TermInfo)>;
    let mut seg_expanded: Vec<Vec<ExpandedLeaf>> = Vec::with_capacity(segments.len());
    let mut global_df: HashMap<Vec<u8>, u64> = HashMap::new();

    for seg in segments.iter_mut() {
        let mut per_leaf = Vec::with_capacity(q_leaves.len());
        for &(qnode, _) in &q_leaves {
            if qnode.kind == QKind::Phrase {
                let mut pterms = Vec::with_capacity(qnode.terms.len());
                for t in &qnode.terms {
                    let key = if qnode.field > 0 {
                        term_encode_field(qnode.field, t, true)
                    } else {
                        t.clone()
                    };
                    if let Some(info) = seg.lookup(&key)? {
                        *global_df.entry(key.clone()).or_insert(0) += u64::from(info.ldf);
                        pterms.push((key, info));
                    } else {
                        pterms.clear();
                        break;
                    }
                }
                per_leaf.push(pterms);
            } else {
                let matches = expand_leaf_in_segment(seg, qnode)?;
                for (t, info) in &matches {
                    *global_df.entry(t.clone()).or_insert(0) += u64::from(info.ldf);
                }
                per_leaf.push(matches);
            }
        }
        seg_expanded.push(per_leaf);
    }

    // 3. Build bound cursors & per-superblock upper-bound units (applying BND2 overrides!)
    let mut bound_segs: Vec<Vec<BoundLeaf>> = Vec::with_capacity(segments.len());
    let mut units_heap: BinaryHeap<Unit> = BinaryHeap::new();
    let nleaves = q_leaves.len();

    for (seg_idx, seg) in segments.iter_mut().enumerate() {
        let mut leaves_for_seg = Vec::with_capacity(nleaves);
        let seg_avgdl_ref = f64::from(if seg.hdr.avgdl_ref > 0.0 {
            seg.hdr.avgdl_ref
        } else {
            1.0
        });
        // Track per-gid leaf block UBs: gid -> leaf_idx -> [f32; 16]
        let mut gid_leaf_ubs: HashMap<u32, Vec<Option<[f32; SIFT_BLKS_PER_SB]>>> = HashMap::new();

        for (li, &(qnode, scoring)) in q_leaves.iter().enumerate() {
            let avg_now = if qnode.field > 0 {
                f64::from(bm_fields[usize::from(qnode.field - 1)].avgdl)
            } else {
                avgdl
            };
            let avg_ref = if qnode.field > 0 {
                let fa = f64::from(seg.field_avgdl_ref(usize::from(qnode.field - 1)));
                if fa > 0.0 { fa } else { seg_avgdl_ref }
            } else {
                seg_avgdl_ref
            };
            if qnode.kind == QKind::Phrase {
                let raw_terms = &seg_expanded[seg_idx][li];
                let mut pterms = Vec::new();
                let mut p_offs = Vec::new();
                if raw_terms.len() == qnode.terms.len() && !raw_terms.is_empty() {
                    for (pi, (term, info)) in raw_terms.iter().enumerate() {
                        let (weight, cursor, bounds) = prepare_bound_term(
                            seg,
                            term,
                            info,
                            &global_df,
                            total_ndocs,
                            qnode.boost,
                            k1,
                            avg_now,
                            avg_ref,
                            nleaves,
                            li,
                            scoring,
                            true,
                            &mut gid_leaf_ubs,
                        )?;
                        pterms.push(BoundPhraseTerm {
                            weight,
                            cursor,
                            bounds,
                        });
                        p_offs.push(qnode.offs.as_ref().map_or(pi as u32, |o| o[pi]));
                    }
                }
                leaves_for_seg.push(BoundLeaf {
                    field: qnode.field,
                    scoring,
                    kind: BoundLeafKind::Phrase {
                        terms: pterms,
                        offs: p_offs,
                    },
                });
            } else {
                let raw_terms = &seg_expanded[seg_idx][li];
                let mut bterms = Vec::with_capacity(raw_terms.len());
                for (term, info) in raw_terms {
                    let (weight, cursor, bounds) = prepare_bound_term(
                        seg,
                        term,
                        info,
                        &global_df,
                        total_ndocs,
                        qnode.boost,
                        k1,
                        avg_now,
                        avg_ref,
                        nleaves,
                        li,
                        scoring,
                        false,
                        &mut gid_leaf_ubs,
                    )?;
                    bterms.push(BoundSegTerm {
                        weight,
                        cursor,
                        bounds,
                    });
                }
                leaves_for_seg.push(BoundLeaf {
                    field: qnode.field,
                    scoring,
                    kind: BoundLeafKind::Terms(bterms),
                });
            }
        }

        // If query root is NOT or ALL (no positive scoring terms), include all SBs with ub = 0
        if gid_leaf_ubs.is_empty() && can_match_empty(&query.root) {
            for sbi in 0..seg.nsb() {
                let dc = seg.load_sb_index(sbi)?;
                units_heap.push(Unit {
                    seg_idx,
                    gid: dc.sb,
                    ub: [0.0f32; SIFT_BLKS_PER_SB],
                    max_ub: 0.0,
                    nblk: SIFT_BLKS_PER_SB as u32,
                });
            }
        } else {
            for (gid, leaf_ubs) in gid_leaf_ubs {
                if !tree_can_match_sb(&query.root, &leaf_ubs) {
                    continue;
                }
                let mut ub = [0.0f32; SIFT_BLKS_PER_SB];
                for arr in leaf_ubs.iter().flatten() {
                    for blk_i in 0..SIFT_BLKS_PER_SB {
                        ub[blk_i] += arr[blk_i];
                    }
                }
                let mut max_ub = 0.0f32;
                let mut nblk = 0u32;
                for &v in &ub {
                    if v > max_ub {
                        max_ub = v;
                    }
                    if v > 0.0 {
                        nblk += 1;
                    }
                }
                units_heap.push(Unit {
                    seg_idx,
                    gid,
                    ub,
                    max_ub,
                    nblk,
                });
            }
        }
        bound_segs.push(leaves_for_seg);
    }

    // 4. Best-first Block-Max WAND over superblocks and 16-page scoring blocks
    let mut topk = TopK::new(k);

    while let Some(u) = units_heap.pop() {
        check_interrupts(segments[u.seg_idx].sr.host())?;
        let theta = topk.theta();
        if topk.len() == k && u.max_ub <= theta {
            stats.bmw_unit_skips += 1;
            stats.blocks_skipped += u64::from(u.nblk);
            // Because units_heap is a max-heap by `max_ub`, all remaining units are <= theta!
            while let Some(rem) = units_heap.pop() {
                stats.bmw_unit_skips += 1;
                stats.blocks_skipped += u64::from(rem.nblk);
            }
            break;
        }

        let seg = &mut segments[u.seg_idx];
        let Some(dc) = seg.load_sb(u.gid)? else {
            continue;
        };
        let live_om = seg.sb_live_offsets(&dc)?;
        stats.sb_scanned += 1;

        // Order blocks descending by block UB for fastest theta convergence
        let mut blk_order: Vec<usize> = (0..SIFT_BLKS_PER_SB).collect();
        blk_order.sort_by(|&a, &b| u.ub[b].total_cmp(&u.ub[a]));

        // Decode per-leaf postings & TFs for this SB lazily (only if >= 1 block survives)
        let mut sb_decoded = false;
        let mut leaf_doc_data: Vec<LeafScoreMap> = Vec::new();
        let mut phrase_doc_matches: Vec<LeafScoreMap> = Vec::new();
        let mut field_dls_cache: Vec<Option<Vec<Vec<u16>>>> = vec![None; max_fields];

        for blk_i in blk_order {
            let cur_theta = topk.theta();
            if topk.len() == k && u.ub[blk_i] <= cur_theta {
                if u.ub[blk_i] > 0.0 {
                    stats.blocks_skipped += 1;
                }
                continue;
            }
            // Check whether this 16-page block has any present pages in dc
            let pg_lo = blk_i * SIFT_BLK_PAGES;
            let pg_hi = pg_lo + SIFT_BLK_PAGES;
            let has_pages = (pg_lo..pg_hi).any(|p| dc.page_map[p].is_some());
            if !has_pages {
                continue;
            }

            if !sb_decoded {
                sb_decoded = true;
                let leaves = &mut bound_segs[u.seg_idx];
                leaf_doc_data = vec![HashMap::new(); leaves.len()];
                phrase_doc_matches = vec![HashMap::new(); leaves.len()];

                for (li, bl) in leaves.iter_mut().enumerate() {
                    if bl.field > 0 && field_dls_cache[usize::from(bl.field - 1)].is_none() {
                        field_dls_cache[usize::from(bl.field - 1)] =
                            Some(seg.load_sb_field_dls(&dc, usize::from(bl.field - 1))?);
                    }
                    let bm_p = if bl.field > 0 {
                        bm_fields[usize::from(bl.field - 1)]
                    } else {
                        bm_global
                    };
                    let fdl_ref = (bl.field > 0)
                        .then(|| field_dls_cache[usize::from(bl.field - 1)].as_ref())
                        .flatten();

                    match &mut bl.kind {
                        BoundLeafKind::Terms(bterms) => {
                            for bt in bterms.iter_mut() {
                                let Some((_base, tids, tfs)) =
                                    seek_sb_postings(&mut bt.cursor, &bt.bounds, u.gid)?
                                else {
                                    continue;
                                };
                                for (idx, &t) in tids.iter().enumerate() {
                                    let Some((pi, off0)) = live_sb_slot(&dc, &live_om, t) else {
                                        continue;
                                    };
                                    let dl = match fdl_ref {
                                        Some(fd) => fd[pi].get(off0).copied().unwrap_or(0),
                                        None => dc.page_dls[pi].get(off0).copied().unwrap_or(0),
                                    };
                                    let s = if bl.scoring {
                                        bm25_score(bt.weight, tfs[idx], bm_p.knorm(dl))
                                    } else {
                                        0.0
                                    };
                                    leaf_doc_data[li]
                                        .entry(t)
                                        .and_modify(|e| {
                                            if s > *e {
                                                *e = s;
                                            }
                                        })
                                        .or_insert(s);
                                }
                            }
                        }
                        BoundLeafKind::Phrase { terms, offs } => {
                            if terms.is_empty() {
                                continue;
                            }
                            // Intersect all phrase terms in this SB, then verify positions!
                            let mut per_term_maps: Vec<HashMap<SiftTid, (u32, u8, f32)>> =
                                Vec::with_capacity(terms.len());
                            let mut all_present = true;
                            for pt in terms.iter_mut() {
                                let Some((base, tids, tfs)) =
                                    seek_sb_postings(&mut pt.cursor, &pt.bounds, u.gid)?
                                else {
                                    all_present = false;
                                    break;
                                };
                                let mut map = HashMap::with_capacity(tids.len());
                                for (idx, &t) in tids.iter().enumerate() {
                                    if live_sb_slot(&dc, &live_om, t).is_none() {
                                        continue;
                                    }
                                    map.insert(t, (base + idx as u32, tfs[idx], pt.weight));
                                }
                                per_term_maps.push(map);
                            }
                            if !all_present {
                                continue;
                            }
                            let first_map = &per_term_maps[0];
                            for (&t, &(rank0, tf0, w0)) in first_map {
                                if !per_term_maps[1..].iter().all(|m| m.contains_key(&t)) {
                                    continue;
                                }
                                // Verify stored positions when available
                                let pos_ok = if terms.iter().all(|pt| pt.cursor.has_positions()) {
                                    let mut pos_vecs = Vec::with_capacity(terms.len());
                                    for (pi, pt) in terms.iter().enumerate() {
                                        let r = per_term_maps[pi][&t].0;
                                        pos_vecs.push(pt.cursor.positions(r)?);
                                    }
                                    let slices: Vec<&[u32]> =
                                        pos_vecs.iter().map(Vec::as_slice).collect();
                                    phrase_match_positions(&slices, offs)
                                } else {
                                    true
                                };
                                if !pos_ok {
                                    continue;
                                }
                                let pg = (tid_blk(t) as usize) & (SIFT_SB_PAGES - 1);
                                let Some(pi) = dc.page_map[pg] else { continue };
                                let off0 = (tid_off(t) as usize) - 1;
                                let dl = match fdl_ref {
                                    Some(fd) => fd[pi].get(off0).copied().unwrap_or(0),
                                    None => dc.page_dls[pi].get(off0).copied().unwrap_or(0),
                                };
                                let kn = bm_p.knorm(dl);
                                let mut score = if bl.scoring {
                                    bm25_score(w0, tf0, kn)
                                } else {
                                    0.0
                                };
                                let _ = rank0;
                                if bl.scoring {
                                    for m in &per_term_maps[1..] {
                                        let &(_, tf_i, w_i) = &m[&t];
                                        score += bm25_score(w_i, tf_i, kn);
                                    }
                                }
                                phrase_doc_matches[li].insert(t, score);
                            }
                        }
                    }
                }
            }

            stats.blocks_scored += 1;
            // Score all live docs in pages [pg_lo, pg_hi)
            for pg in pg_lo..pg_hi {
                let Some(pi) = dc.page_map[pg] else { continue };
                let blk_num = (u.gid << crate::SIFT_SB_SHIFT) | (pg as u32);
                for (wi, &word) in live_om[pi].iter().enumerate() {
                    let mut m = word;
                    while m != 0 {
                        let off0 = wi * 64 + m.trailing_zeros() as usize;
                        let key = crate::bitmap::sift_tid(blk_num, (off0 + 1) as u16);
                        if eval_doc_in_sb(&query.root, key, &leaf_doc_data, &phrase_doc_matches) {
                            let score = score_doc_in_sb(
                                &query.root,
                                key,
                                &leaf_doc_data,
                                &phrase_doc_matches,
                            );
                            stats.candidates += 1;
                            topk.push(score, key);
                        }
                        m &= m - 1;
                    }
                }
            }
        }
    }

    stats.theta = topk.theta();
    Ok((topk.into_sorted(), stats))
}

fn can_match_empty(n: &QNode) -> bool {
    match n.kind {
        QKind::All | QKind::Not => true,
        QKind::And => n.children.iter().all(can_match_empty),
        QKind::Or => n.children.iter().any(can_match_empty),
        _ => false,
    }
}

fn tree_can_match_sb(n: &QNode, leaf_ubs: &[Option<[f32; SIFT_BLKS_PER_SB]>]) -> bool {
    match n.kind {
        QKind::Term
        | QKind::Prefix
        | QKind::Wildcard
        | QKind::Regex
        | QKind::Fuzzy
        | QKind::Phrase => {
            let idx = n.leafno as usize;
            leaf_ubs.get(idx).is_some_and(Option::is_some)
        }
        QKind::And => n
            .children
            .iter()
            .all(|c| c.kind == QKind::Not || tree_can_match_sb(c, leaf_ubs)),
        QKind::Or => n.children.iter().any(|c| tree_can_match_sb(c, leaf_ubs)),
        QKind::Not | QKind::All => true,
        QKind::Nothing => false,
    }
}

fn eval_doc_in_sb(
    n: &QNode,
    key: SiftTid,
    leaf_data: &[LeafScoreMap],
    phrase_data: &[LeafScoreMap],
) -> bool {
    match n.kind {
        QKind::Term | QKind::Prefix | QKind::Wildcard | QKind::Regex | QKind::Fuzzy => {
            leaf_data[n.leafno as usize].contains_key(&key)
        }
        QKind::Phrase => phrase_data[n.leafno as usize].contains_key(&key),
        QKind::And => n
            .children
            .iter()
            .all(|c| eval_doc_in_sb(c, key, leaf_data, phrase_data)),
        QKind::Or => n
            .children
            .iter()
            .any(|c| eval_doc_in_sb(c, key, leaf_data, phrase_data)),
        QKind::Not => n
            .children
            .first()
            .is_none_or(|c| !eval_doc_in_sb(c, key, leaf_data, phrase_data)),
        QKind::All => true,
        QKind::Nothing => false,
    }
}

fn score_doc_in_sb(
    n: &QNode,
    key: SiftTid,
    leaf_data: &[LeafScoreMap],
    phrase_data: &[LeafScoreMap],
) -> f32 {
    match n.kind {
        QKind::Term | QKind::Prefix | QKind::Wildcard | QKind::Regex | QKind::Fuzzy => leaf_data
            [n.leafno as usize]
            .get(&key)
            .copied()
            .unwrap_or(0.0),
        QKind::Phrase => phrase_data[n.leafno as usize]
            .get(&key)
            .copied()
            .unwrap_or(0.0),
        QKind::And | QKind::Or => n
            .children
            .iter()
            .map(|c| score_doc_in_sb(c, key, leaf_data, phrase_data))
            .sum(),
        QKind::Not | QKind::All | QKind::Nothing => 0.0,
    }
}

/// Counts total live documents matching `query` across `segments` (`sift_eval_count`).
pub fn count_matches<H: Host>(
    segments: &mut [SegmentReader<'_, H>],
    query: &Query,
) -> Result<u64, SiftError> {
    let total_docs: usize = segments.iter().map(|s| s.hdr.ndocs as usize).sum();
    let (hits, _) = search_topk(segments, query, 1.2, 0.75, total_docs.max(1))?;
    Ok(hits.len() as u64)
}
