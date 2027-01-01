use std::collections::HashMap;

use sift_host::SiftError;

use super::super::{
    cursor::Opening,
    postings::TermInfo,
    search::{Filter, MAX_OPEN_TERMS},
};
use super::eval::build_eval_tree;
use super::plan::{LeafCollector, corpus_totals, field_params, leaf_ub_weight, open_optional_phrase, plan_units};
use super::{Cursor, LeafKind, LeafSpec, RankControl, RankOptions, RankSeg, ScoreTerm, SegLeaf, Segment, Work};
use crate::query::{Node, Query};
use crate::rank::{Bm25Params, bm25_idf, bm25_score, bm25_term_weight, leaf_blended_df};
use crate::segment::masks::{PageMasks, PageUnion};
use crate::{SIFT_SB_PAGES, SIFT_SB_SHIFT};

/// A matching pending document. Terms are (scoring leaf index, frequency) in query order.
#[derive(Debug)]
pub struct PendingHit<'a> {
    pub key: u64,
    pub length: u16,
    pub fields: &'a [u16],
    pub terms: &'a [(usize, u8)],
    pub needs_text: bool,
}

/// One snapshot of the live corpus, including the pending documents.
/// Frequencies contain one entry per encoded query term in dictionary order.
#[derive(Debug)]
pub struct RankBinding<'a> {
    pub documents: u64,
    pub sum_dl: u64,
    pub field_documents: u64,
    pub field_sums: &'a [u64],
    pub frequencies: &'a [(&'a [u8], u64)],
    /// Matching documents in ascending key order, after removing duplicates.
    pub pending: &'a [PendingHit<'a>],
}

impl RankBinding<'_> {
    fn frequency(&self, kind: &mut LeafKind, control: &impl RankControl) -> Result<f64, SiftError> {
        match kind {
            LeafKind::Word { encoded, .. } | LeafKind::ExactTerm { encoded, .. } => {
                let at = self.frequencies.binary_search_by_key(&encoded.as_slice(), |&(term, _)| term);
                Ok(at.map_or(0.0, |i| self.frequencies[i].1 as f64))
            }
            LeafKind::Words(words) => {
                let mut frequencies = Vec::new();
                for &(term, df) in self.frequencies {
                    control.check()?;
                    if df > 0 && words.matches_term(term)? {
                        frequencies.push(df as f64);
                    }
                }
                Ok(leaf_blended_df(self.documents as f64, &frequencies))
            }
        }
    }

    fn candidates(
        &self,
        leaves: &[LeafSpec],
        bm: Bm25Params,
        fields: &[Bm25Params],
        filter: Option<&dyn Filter>,
        control: &impl RankControl,
    ) -> Result<Vec<Candidate>, SiftError> {
        let mut hits = Vec::with_capacity(self.pending.len());
        let mut masks = PageMasks::new();
        for group in self.pending.chunk_by(|a, b| a.sb() == b.sb()) {
            control.check()?;
            if let Some(filter) = filter {
                let sb = group[0].sb();
                if filter.next(sb) != Some(sb) {
                    continue;
                }
                let mut rows = masks.start_build();
                for doc in group {
                    if !rows.add(doc.page(), doc.offset()) {
                        return Err(SiftError::invariant("invalid pending document key order or offset"));
                    }
                }
                drop(rows);
                masks.edit(|pages, rows| filter.retain(sb, pages, rows))?;
            }
            for doc in group {
                if filter.is_some()
                    && !masks.page(doc.page() as u8).is_some_and(|row| {
                        let bit = doc.offset() as usize;
                        row[bit / 64] & (1 << (bit % 64)) != 0
                    })
                {
                    continue;
                }
                let mut score = 0.0;
                for &(index, tf) in doc.terms {
                    let leaf = leaves.get(index).ok_or_else(|| SiftError::invariant("unknown pending scoring leaf"))?;
                    let knorm = match leaf.field.checked_sub(1).map(usize::from) {
                        Some(f) if f < doc.fields.len() && f < fields.len() => fields[f].knorm(doc.fields[f]),
                        _ => bm.knorm(doc.length),
                    };
                    score += bm25_score(leaf.weight, tf, knorm);
                }
                hits.push(Candidate { key: doc.key, score, needs_text: doc.needs_text });
            }
        }
        Ok(hits)
    }
}

impl PendingHit<'_> {
    fn sb(&self) -> u32 {
        (self.key >> (16 + SIFT_SB_SHIFT)) as u32
    }

    fn page(&self) -> u32 {
        (self.key >> 16) as u32 % SIFT_SB_PAGES as u32
    }

    fn offset(&self) -> u32 {
        u32::from(self.key as u16).wrapping_sub(1)
    }
}

#[derive(Clone, Copy)]
pub(super) struct Candidate {
    pub(super) key: u64,
    pub(super) score: f32,
    pub(super) needs_text: bool,
}

impl<'o, S, M, L, A> super::Ranked<'o, S, M, L, A>
where
    S: sift_page::PageSource + Clone,
    M: core::ops::Deref<Target = super::SegmentMeta>,
    L: super::Liveness,
    A: core::ops::Deref<Target = super::Analyzer>,
{
    pub fn new(
        segments: impl IntoIterator<Item = (Segment<S, M>, L)>,
        queries: &[Query],
        analyzer: A,
        options: &RankOptions<'o>,
    ) -> Result<Self, SiftError> {
        Self::bind(segments, queries, analyzer, options, None, ())
    }
}

impl<'o, S, M, L, A, C: RankControl> super::Ranked<'o, S, M, L, A, C>
where
    S: sift_page::PageSource + Clone,
    M: core::ops::Deref<Target = super::SegmentMeta>,
    L: super::Liveness,
    A: core::ops::Deref<Target = super::Analyzer>,
{
    pub fn bind(
        segments: impl IntoIterator<Item = (Segment<S, M>, L)>,
        queries: &[Query],
        analyzer: A,
        options: &RankOptions<'o>,
        binding: Option<&RankBinding<'_>>,
        control: C,
    ) -> Result<Self, SiftError> {
        if let Some(stats) = binding
            && (!stats.frequencies.is_sorted_by(|a, b| a.0 < b.0) || !stats.pending.is_sorted_by(|a, b| a.key < b.key))
        {
            return Err(SiftError::invariant("unordered ranking snapshot"));
        }
        let utf8 = analyzer.utf8();
        let mut nodes = queries.iter().map(|q| Node::of(&q.root, utf8)).collect::<Result<Vec<_>, _>>()?;
        let query = if nodes.len() == 1 { nodes.pop() } else { Some(Node::And(nodes)) }.unwrap_or(Node::All);

        let mut collector =
            LeafCollector { utf8, leaves: Vec::new(), phrases: Vec::new(), rescore: false, opt_count: 0 };
        for q in queries {
            collector.visit(&q.root, true, true)?;
        }
        let LeafCollector { mut leaves, phrases, rescore, opt_count, .. } = collector;
        let mut raw_segs: Vec<(Segment<S, M>, L)> = segments.into_iter().collect();

        let (total_ndocs, total_sum_dl, max_fields) = binding
            .map_or_else(|| corpus_totals(&raw_segs), |stats| (stats.documents, stats.sum_dl, stats.field_sums.len()));
        let avgdl = if total_ndocs > 0 { total_sum_dl as f64 / total_ndocs as f64 } else { 1.0 };
        let bm = Bm25Params::new(options.scoring.k1, options.scoring.b, if avgdl > 0.0 { avgdl as f32 } else { 1.0 });

        let mut used_fields: Vec<usize> =
            leaves.iter().filter_map(|l| (l.field != 0).then(|| usize::from(l.field - 1))).collect();
        used_fields.sort_unstable();
        used_fields.dedup();
        let (fscored, bmf) = field_params(&raw_segs, &used_fields, max_fields, options.scoring, binding);

        if fscored && used_fields.last().is_some_and(|&f| f >= max_fields) {
            return Err(SiftError::invariant("missing ranking field statistics"));
        }
        let nsegs = raw_segs.len();
        let nleaves = leaves.len();
        let mut per_seg_terms: Vec<Vec<Option<Vec<TermInfo>>>> = vec![vec![None; nleaves]; nsegs];
        let mut wide_max_bounds: Vec<Vec<u8>> = vec![vec![0; nleaves]; nsegs];
        let mut exp_remaining = MAX_OPEN_TERMS;

        for (li, leaf) in leaves.iter_mut().enumerate() {
            control.check()?;
            let live_df = binding.map(|stats| stats.frequency(&mut leaf.kind, &control)).transpose()?;
            match &leaf.kind {
                LeafKind::Word { encoded, .. } | LeafKind::ExactTerm { encoded, .. } => {
                    let mut total_df = 0_u64;
                    for (si, (seg, _)) in raw_segs.iter_mut().enumerate() {
                        if let Some(info) = seg.term(encoded)? {
                            total_df += u64::from(info.meta.df);
                            per_seg_terms[si][li] = Some(vec![info]);
                        } else {
                            per_seg_terms[si][li] = Some(Vec::new());
                        }
                    }
                    leaf.weight = bm25_term_weight(
                        leaf.boost,
                        bm25_idf(total_ndocs as f64, live_df.unwrap_or(total_df as f64)),
                        options.scoring.k1,
                    );
                }
                LeafKind::Words(words) => {
                    let most = exp_remaining.min(options.search.max_expansions);
                    let mut over = false;
                    let mut collected: Vec<Vec<TermInfo>> = Vec::with_capacity(nsegs);
                    let mut df_by_term: HashMap<Vec<u8>, u64> = HashMap::new();
                    for (si, (seg, _)) in raw_segs.iter_mut().enumerate() {
                        let mut matcher = words.clone();
                        let mut terms = seg.terms_from(words.range().0)?;
                        let mut found = Vec::new();
                        while let Some((bytes, info)) = terms.next_entry_of(&mut matcher)? {
                            control.check()?;
                            *df_by_term.entry(bytes).or_insert(0) += u64::from(info.meta.df);
                            wide_max_bounds[si][li] = wide_max_bounds[si][li].max(info.meta.max_bound);
                            if !over {
                                if found.len() >= most || df_by_term.len() > most {
                                    over = true;
                                    found.clear();
                                } else {
                                    found.push(info);
                                }
                            }
                        }
                        collected.push(found);
                    }
                    let df_blend = live_df.unwrap_or_else(|| {
                        let ldfs: Vec<f64> = df_by_term.values().filter_map(|&d| (d > 0).then_some(d as f64)).collect();
                        leaf_blended_df(total_ndocs as f64, &ldfs)
                    });
                    leaf.weight =
                        bm25_term_weight(leaf.boost, bm25_idf(total_ndocs as f64, df_blend), options.scoring.k1);
                    if over {
                        leaf.wide = true;
                    } else {
                        let added: usize = collected.iter().map(Vec::len).sum();
                        exp_remaining = exp_remaining.saturating_sub(added);
                        for (si, found) in collected.into_iter().enumerate() {
                            per_seg_terms[si][li] = Some(found);
                        }
                    }
                }
            }
        }

        let can_eval = !leaves.is_empty() && leaves.iter().all(|l| !l.wide);
        let has_phrase = query.has_phrase();
        let mut segs = Vec::with_capacity(nsegs);
        let mut cursor_exp = MAX_OPEN_TERMS;
        let mut postings = 0;
        for (si, (mut segment, live)) in raw_segs.into_iter().enumerate() {
            control.check()?;
            let mut seg_leaves = Vec::with_capacity(nleaves);
            for (li, leaf) in leaves.iter().enumerate() {
                let ubw = leaf_ub_weight(segment.meta(), leaf, avgdl, &bmf, fscored, nleaves);
                if let LeafKind::Words(words) = &leaf.kind
                    && leaf.wide
                {
                    seg_leaves.push(SegLeaf::Wide { words: words.clone(), ubw, max_bound: wide_max_bounds[si][li] });
                } else {
                    let infos = per_seg_terms[si][li].take().unwrap_or_default();
                    let mut score_terms = Vec::with_capacity(infos.len());
                    for info in infos {
                        score_terms.push(ScoreTerm::new(segment.postings(info)?, ubw));
                    }
                    seg_leaves.push(SegLeaf::Terms(score_terms));
                }
            }

            let seg_has_pos = seg_leaves.iter().all(|sl| match sl {
                SegLeaf::Terms(ts) => ts.iter().all(|t| t.postings.term().flags & crate::dict::SIFT_TERM_POS != 0),
                SegLeaf::Wide { .. } => false,
            });
            let use_eval = can_eval && (!has_phrase || !seg_has_pos);
            let mut opening = Opening {
                segment: &mut segment,
                utf8,
                expansions: cursor_exp,
                most_expansions: options.search.max_expansions,
                budget: options.search.budget,
                undecided: false,
                postings: 0,
            };
            let (found, eval, needs_text) = if use_eval {
                opening.postings = seg_leaves.iter().map(SegLeaf::postings).sum();
                let mut next_leaf = 0;
                let tree = build_eval_tree(&query, &mut opening, &seg_leaves, &mut next_leaf)?;
                (None, Some(tree), has_phrase)
            } else {
                let mut found = opening.open(&query, true)?;
                found.iter_mut().for_each(Cursor::defer_phrases);
                (found, None, opening.undecided)
            };

            cursor_exp = opening.expansions;
            postings += opening.postings;
            let mut opt_phrases = Vec::with_capacity(opt_count);
            for ps in phrases.iter().filter(|ps| !ps.required) {
                opt_phrases.push(open_optional_phrase(&mut segment, &ps.phrase, utf8)?);
            }

            let score_by_length = leaves.len() > 1
                && leaves.iter().zip(&seg_leaves).all(|(leaf, stored)| {
                    leaf.required
                        && leaf.field == 0
                        && matches!(stored, SegLeaf::Terms(terms)
                    if terms.len() == 1 && terms[0].postings.term().flags & crate::dict::SIFT_TERM_ALL_TF1 != 0)
                });
            segment.release();
            segs.push(RankSeg {
                score_by_length,
                segment,
                live,
                found,
                eval,
                needs_text,
                leaves: seg_leaves,
                opt_phrases,
                rows: PageMasks::new(),
                union: PageUnion::default(),
                cursor_sb: 0,
            });
        }

        let units = plan_units(&mut segs, &leaves, options.search.filter, &control)?;
        for seg in &mut segs {
            seg.rewind_all();
            seg.release();
        }

        let big_k = options.limit.and_then(|k| usize::try_from(k).ok()).unwrap_or(usize::MAX);
        let pending = match binding {
            Some(stats) => stats.candidates(&leaves, bm, &bmf, options.search.filter, &control)?,
            None => Vec::new(),
        };
        Ok(Self {
            spill: None,
            control,
            pending,
            segs,
            filter: options.search.filter,
            analyzer,
            query,
            leaves,
            phrases,
            rescore,
            bm,
            bmf,
            fscored,
            used_fields,
            units,
            postings,
            with_ties: options.with_ties,
            big_k,
            searched: false,
            complete: big_k == 0,
            hits: Vec::new(),
            pos: 0,
            last_emitted: None,
            max_seen: 0.0,
            work: Work::new(max_fields),
        })
    }
}
