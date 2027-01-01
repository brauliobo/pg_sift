use core::cmp::Ordering;
use core::ops::Deref;
use std::collections::BTreeMap;

use sift_host::SiftError;
use sift_page::PageSource;

use super::super::cursor::{Term, lookup_phrase};
use super::super::liveness::Liveness;
use super::super::meta::SegmentMeta;
use super::super::phrase::PhraseCheck;
use super::super::search::Filter;
use super::super::segment::Segment;
use super::score::{OptionalPhrase, SegLeaf};
use super::{LeafKind, LeafSpec, PhraseSpec, RankSeg, Scoring, Unit};
use crate::SIFT_BLKS_PER_SB;
use crate::query::{Phrase, QKind, QNode, Words, prefix_term, term_of};
use crate::rank::{Bm25Params, ub_weight};
use crate::segment::masks::PageMasks;

pub(super) struct LeafCollector {
    pub(super) utf8: bool,
    pub(super) leaves: Vec<LeafSpec>,
    pub(super) phrases: Vec<PhraseSpec>,
    pub(super) rescore: bool,
    pub(super) opt_count: usize,
}

impl LeafCollector {
    pub(super) fn visit(&mut self, node: &QNode, positive: bool, required: bool) -> Result<(), SiftError> {
        match node.kind {
            QKind::All | QKind::Nothing => {}
            QKind::Not => {
                for child in &node.children {
                    self.visit(child, !positive, false)?;
                }
            }
            QKind::And => {
                for child in &node.children {
                    self.visit(child, positive, required)?;
                }
            }
            QKind::Or => {
                let child_req = required && node.children.len() == 1;
                for child in &node.children {
                    self.visit(child, positive, child_req)?;
                }
            }
            QKind::Term | QKind::Prefix | QKind::Wildcard | QKind::Regex | QKind::Fuzzy if positive => {
                let kind = if node.kind == QKind::Term {
                    let encoded = term_of(&node.text, node.field, self.utf8);
                    LeafKind::Word { word: node.text.clone(), encoded, field: node.field }
                } else if node.gram {
                    LeafKind::ExactTerm { encoded: prefix_term(node), field: node.field }
                } else {
                    LeafKind::Words(Words::of(node, self.utf8)?)
                };
                self.leaves.push(LeafSpec {
                    kind,
                    boost: node.boost,
                    field: node.field,
                    phrase: None,
                    optional_phrase: None,
                    required,
                    weight: 0.0,
                    wide: false,
                });
            }
            QKind::Phrase if positive => {
                let offsets = node.offs.clone().unwrap_or_else(|| (0..node.terms.len() as u32).collect());
                let phrase_idx = self.phrases.len();
                let opt_idx = if !required {
                    self.rescore = true;
                    let idx = self.opt_count;
                    self.opt_count += 1;
                    Some(idx)
                } else {
                    None
                };
                self.phrases.push(PhraseSpec {
                    phrase: Phrase { words: node.terms.clone(), offsets, field: node.field },
                    required,
                });
                let mut seen: Vec<&[u8]> = Vec::with_capacity(node.terms.len());
                for word in &node.terms {
                    if seen.iter().any(|&w| w == word.as_slice()) {
                        continue;
                    }
                    seen.push(word.as_slice());
                    let encoded = term_of(word, node.field, self.utf8);
                    self.leaves.push(LeafSpec {
                        kind: LeafKind::Word { word: word.clone(), encoded, field: node.field },
                        boost: node.boost,
                        field: node.field,
                        phrase: Some(phrase_idx),
                        optional_phrase: opt_idx,
                        required,
                        weight: 0.0,
                        wide: false,
                    });
                }
            }
            _ => {}
        }
        Ok(())
    }
}

pub(super) fn corpus_totals<S: PageSource + Clone, M: Deref<Target = SegmentMeta>, L>(
    segs: &[(Segment<S, M>, L)],
) -> (u64, u64, usize) {
    let (mut ndocs, mut sum_dl, mut max_fields) = (0_u64, 0_u64, 0_usize);
    for (seg, _) in segs {
        ndocs += seg.meta().header.ndocs;
        sum_dl += seg.meta().header.sum_dl;
        if let Some(ft) = &seg.meta().fields {
            max_fields = max_fields.max(ft.sum_dl.len());
        }
    }
    (ndocs, sum_dl, max_fields)
}

pub(super) fn field_params<S: PageSource + Clone, M: Deref<Target = SegmentMeta>, L>(
    segs: &[(Segment<S, M>, L)],
    used_fields: &[usize],
    max_fields: usize,
    scoring: Scoring,
    binding: Option<&super::RankBinding<'_>>,
) -> (bool, Vec<Bm25Params>) {
    let mut seg_fdocs = 0_u64;
    let mut seg_fsum = vec![0_u64; max_fields];
    if let Some(stats) = binding {
        seg_fdocs = stats.field_documents;
        seg_fsum.copy_from_slice(stats.field_sums);
    } else if !used_fields.is_empty() {
        for (seg, _) in segs {
            if let Some(ft) = &seg.meta().fields
                && !ft.sum_dl.is_empty()
            {
                seg_fdocs += seg.meta().header.ndocs;
                for (dst, &src) in seg_fsum.iter_mut().zip(&ft.sum_dl) {
                    *dst += src;
                }
            }
        }
    }
    let fscored = seg_fdocs > 0;
    let bmf = (0..max_fields)
        .map(|f| {
            let favg = if fscored { seg_fsum[f] as f64 / seg_fdocs as f64 } else { 0.0 };
            Bm25Params::new(scoring.k1, scoring.b, if favg > 0.0 { favg as f32 } else { 1.0 })
        })
        .collect();
    (fscored, bmf)
}

pub(super) fn leaf_ub_weight(
    meta: &SegmentMeta,
    leaf: &LeafSpec,
    avgdl: f64,
    bmf: &[Bm25Params],
    fscored: bool,
    nleaves: usize,
) -> f32 {
    let mut avg = avgdl;
    let mut ref_v = f64::from(meta.header.avgdl_ref);
    if leaf.field != 0
        && fscored
        && let Some(ft) = &meta.fields
        && usize::from(leaf.field) <= ft.sum_dl.len()
        && usize::from(leaf.field) <= bmf.len()
    {
        let fi = usize::from(leaf.field - 1);
        avg = f64::from(bmf[fi].avgdl);
        ref_v = f64::from((ft.sum_dl[fi] as f64 / meta.header.ndocs.max(1) as f64) as f32);
    }
    ub_weight(leaf.weight, avg, if ref_v > 0.0 { ref_v } else { 1.0 }, nleaves)
}

pub(super) fn open_optional_phrase<S: PageSource + Clone, M: Deref<Target = SegmentMeta>>(
    segment: &mut Segment<S, M>,
    phrase: &Phrase,
    utf8: bool,
) -> Result<Option<OptionalPhrase<S>>, SiftError> {
    let Some((infos, parts, decides)) = lookup_phrase(segment, phrase, utf8)? else {
        return Ok(Some(OptionalPhrase {
            terms: Vec::new(),
            check: PhraseCheck::new(Vec::new()),
            rows: PageMasks::new(),
            current_sb: None,
            sought_sb: 0,
        }));
    };
    if !decides {
        return Ok(None);
    }
    let terms = infos.into_iter().map(|info| segment.postings(info).map(Term::new)).collect::<Result<Vec<_>, _>>()?;
    Ok(Some(OptionalPhrase {
        terms,
        check: PhraseCheck::new(parts),
        rows: PageMasks::new(),
        current_sb: None,
        sought_sb: 0,
    }))
}

fn next_allowed(mut sb: u32, hi: u32, filter: Option<&dyn Filter>, req: Option<&[u32]>) -> Option<u32> {
    if let Some(filter) = filter {
        sb = filter.next(sb)?;
    }
    if let Some(req) = req {
        let idx = req.partition_point(|&r| r < sb);
        sb = *req.get(idx)?;
    }
    (sb <= hi).then_some(sb)
}

fn is_allowed(sb: u32, filter: Option<&dyn Filter>, req: Option<&[u32]>) -> bool {
    filter.is_none_or(|f| f.next(sb) == Some(sb)) && req.is_none_or(|r| r.binary_search(&sb).is_ok())
}

pub(super) fn plan_units<S: PageSource + Clone, M: Deref<Target = SegmentMeta>, L: Liveness>(
    segs: &mut [RankSeg<S, M, L>],
    leaves: &[LeafSpec],
    filter: Option<&dyn Filter>,
    control: &impl super::RankControl,
) -> Result<Vec<Unit>, SiftError> {
    if leaves.is_empty() {
        return Ok(Vec::new());
    }
    let mut units = Vec::new();
    for (si, seg) in segs.iter_mut().enumerate() {
        let mut by_sb: BTreeMap<u32, [f32; SIFT_BLKS_PER_SB]> = BTreeMap::new();
        let mut has_wide = false;
        let mut wide_ub = [0.0_f32; SIFT_BLKS_PER_SB];

        let mut order: Vec<usize> = (0..seg.leaves.len()).collect();
        order.sort_by_key(|&li| {
            let req_rank = u8::from(!leaves[li].required);
            (req_rank, seg.leaves[li].postings())
        });

        let mut required_present: Option<Vec<u32>> = None;

        for li in order {
            let leaf = &mut seg.leaves[li];
            let is_required = leaves[li].required;
            match leaf {
                SegLeaf::Wide { ubw, max_bound, .. } => {
                    has_wide = true;
                    let v = *ubw * f32::from(*max_bound);
                    wide_ub.iter_mut().for_each(|slot| *slot += v);
                }
                SegLeaf::Terms(terms) => {
                    if terms.is_empty() {
                        if is_required {
                            by_sb.clear();
                            has_wide = false;
                            required_present = Some(Vec::new());
                            break;
                        }
                        continue;
                    }
                    let mut leaf_sbs: BTreeMap<u32, [f32; SIFT_BLKS_PER_SB]> = BTreeMap::new();
                    let (seg_lo, seg_hi) = (seg.segment.meta().header.sb_lo, seg.segment.meta().header.sb_hi);
                    let small_span = seg_hi.saturating_sub(seg_lo) <= 8;
                    for term in terms.iter_mut() {
                        control.check()?;
                        let mut sb = seg_lo;
                        let req = required_present.as_deref();
                        if small_span && !term.postings.has_cheap_bounds() {
                            let ub = term.ubw * f32::from(term.postings.term().max_bound);
                            while let Some(at) = next_allowed(sb, seg_hi, filter, req) {
                                if is_allowed(at, filter, req) {
                                    let entry = leaf_sbs.entry(at).or_insert([0.0; SIFT_BLKS_PER_SB]);
                                    entry.iter_mut().for_each(|dst| *dst = dst.max(ub));
                                }
                                let Some(next) = at.checked_add(1) else { break };
                                sb = next;
                            }
                            continue;
                        }
                        while let Some(at) = next_allowed(sb, seg_hi, filter, req) {
                            let Some(gb) = term.postings.peek_bounds(at)? else { break };
                            control.check()?;
                            if gb.gid > seg_hi {
                                break;
                            }
                            if is_allowed(gb.gid, filter, req) {
                                let entry = leaf_sbs.entry(gb.gid).or_insert([0.0; SIFT_BLKS_PER_SB]);
                                for (dst, &bb) in entry.iter_mut().zip(&gb.blk_bound) {
                                    *dst = dst.max(term.ubw * f32::from(bb));
                                }
                            }
                            let Some(next) = gb.gid.checked_add(1) else { break };
                            sb = next;
                        }
                    }
                    if is_required {
                        let keys: Vec<u32> = leaf_sbs.keys().copied().collect();
                        if keys.is_empty() {
                            by_sb.clear();
                            has_wide = false;
                            required_present = Some(Vec::new());
                            break;
                        }
                        required_present = Some(keys);
                    }
                    for (sb, blk) in leaf_sbs {
                        let entry = by_sb.entry(sb).or_insert([0.0; SIFT_BLKS_PER_SB]);
                        entry.iter_mut().zip(blk).for_each(|(dst, src)| *dst += src);
                    }
                }
            }
        }

        if let Some(req) = &required_present {
            by_sb.retain(|sb, _| req.binary_search(sb).is_ok());
        }

        if has_wide {
            if let Some(req) = &required_present {
                for &sb in req {
                    let entry = by_sb.entry(sb).or_insert([0.0; SIFT_BLKS_PER_SB]);
                    entry.iter_mut().zip(wide_ub).for_each(|(dst, src)| *dst += src);
                }
            } else {
                let mut sb = seg.segment.meta().header.sb_lo;
                let sb_hi = seg.segment.meta().header.sb_hi;
                while sb <= sb_hi {
                    control.check()?;
                    if let Some(filter) = filter {
                        let Some(allowed) = filter.next(sb) else { break };
                        if allowed > sb_hi {
                            break;
                        }
                        sb = allowed;
                    }
                    let entry = by_sb.entry(sb).or_insert([0.0; SIFT_BLKS_PER_SB]);
                    entry.iter_mut().zip(wide_ub).for_each(|(dst, src)| *dst += src);
                    let Some(next) = sb.checked_add(1) else { break };
                    sb = next;
                }
            }
        }

        for (sb, blk_ub) in by_sb {
            let max_ub = blk_ub.iter().copied().fold(0.0_f32, f32::max);
            units.push(Unit { seg: si, sb, max_ub, blk_ub });
        }
    }

    units.sort_unstable_by(|a, b| {
        if a.max_ub != b.max_ub {
            if a.max_ub > b.max_ub { Ordering::Less } else { Ordering::Greater }
        } else {
            a.sb.cmp(&b.sb).then_with(|| a.seg.cmp(&b.seg))
        }
    });
    Ok(units)
}
