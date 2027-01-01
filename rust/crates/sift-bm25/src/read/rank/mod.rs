mod bind;
mod eval;
mod parallel;
mod plan;
mod score;
mod topk;

use core::fmt;
use core::ops::Deref;

use sift_host::SiftError;
use sift_page::PageSource;

use super::cursor::Cursor;
use super::docs::CachedSb;
use super::liveness::Liveness;
use super::meta::SegmentMeta;
use super::postings::Postings;
use super::search::{Filter, SearchOptions};
use super::segment::Segment;
use crate::analyze::Analyzer;
use crate::dict::SIFT_TERM_BMW128;
use crate::query::{Document, Node, Phrase, Words};
use crate::rank::{Bm25Params, bm25_score};
use crate::segment::masks::{PageMasks, PageUnion, bits_of};
use crate::{SIFT_BLK_PAGES, SIFT_BLKS_PER_SB, SIFT_OFFMASK_WORDS, SIFT_SB_SHIFT};

pub use bind::{PendingHit, RankBinding};
use eval::EvalTree;
pub use parallel::{RankShare, RankWork};
use score::{
    BlockLeaf, OptionalPhrase, ScoreTerm, SegLeaf, Work, block_page_mask, block_rank_range, for_knorm, hit_better,
    init_scores, score_document,
};
pub use topk::RankSpill;
use topk::TopK;

/// BM25 scoring parameters.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct Scoring {
    pub k1: f32,
    pub b: f32,
}

impl Default for Scoring {
    fn default() -> Self {
        Self { k1: 1.2, b: 0.75 }
    }
}

/// Options for a ranked search.
#[derive(Copy, Clone, Debug)]
pub struct RankOptions<'o> {
    pub search: SearchOptions<'o>,
    pub scoring: Scoring,
    /// Initial number of top hits to collect; `None` returns all matching hits best-first.
    pub limit: Option<u64>,
    /// Whether to include hits tied with the `limit`-th hit.
    pub with_ties: bool,
}

/// One ranked match. Ordered by `score` descending, then `visible` ascending.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct Hit {
    pub key: u64,
    pub visible: u64,
    pub score: f32,
}

/// The host's verdict on a candidate document.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Verdict {
    /// Document is visible and matches; carries the visible key used for tie-breaking.
    Keep(u64),
    /// Document is not visible or failed the text check.
    Reject,
    /// Document is dead for all snapshots.
    Dead,
}

/// The host's word on a ranked candidate: visibility, and text when positions do not decide.
pub trait RankVerify {
    fn row(
        &mut self,
        key: u64,
        text: Option<&mut dyn FnMut(&[u8]) -> Result<bool, SiftError>>,
    ) -> Result<Verdict, SiftError>;
}

#[derive(Clone)]
enum LeafKind {
    Word { word: Vec<u8>, encoded: Vec<u8>, field: u8 },
    ExactTerm { encoded: Vec<u8>, field: u8 },
    Words(Words),
}

#[derive(Clone)]
struct LeafSpec {
    kind: LeafKind,
    boost: f32,
    field: u8,
    phrase: Option<usize>,
    optional_phrase: Option<usize>,
    required: bool,
    weight: f32,
    wide: bool,
}

#[derive(Clone)]
struct PhraseSpec {
    phrase: Phrase,
    required: bool,
}

struct RankSeg<S: PageSource, M, L> {
    segment: Segment<S, M>,
    live: L,
    found: Option<Cursor<S>>,
    eval: Option<EvalTree<S>>,
    needs_text: bool,
    score_by_length: bool,
    leaves: Vec<SegLeaf<S>>,
    opt_phrases: Vec<Option<OptionalPhrase<S>>>,
    rows: PageMasks,
    union: PageUnion,
    cursor_sb: u32,
}

impl<S: PageSource + Clone, M: Deref<Target = SegmentMeta>, L: Liveness> RankSeg<S, M, L> {
    fn seek_matching(&mut self, sb: u32, filter: Option<&dyn Filter>) -> Result<bool, SiftError> {
        if let Some(eval) = &mut self.eval {
            if !eval.eval(sb, &mut self.segment, &mut self.leaves, &mut self.rows, &mut self.union)? {
                return Ok(false);
            }
        } else {
            let Some(found) = &mut self.found else {
                self.rows.clear();
                return Ok(false);
            };
            if self.cursor_sb > sb {
                found.rewind();
            }
            let at = found.seek(&mut self.segment, sb)?;
            self.cursor_sb = at.unwrap_or(u32::MAX);
            if at != Some(sb) {
                self.rows.clear();
                return Ok(false);
            }
            self.rows.clone_from(found.rows());
        }
        if let Some(filter) = filter {
            self.rows.edit(|pages, masks| filter.retain(sb, pages, masks))?;
        }
        if !self.rows.is_empty() && !self.live.is_clean(sb)? {
            self.rows.edit(|pages, masks| self.live.retain(sb, pages, masks))?;
        }
        Ok(!self.rows.is_empty())
    }

    fn rewind_all(&mut self) {
        if let Some(found) = &mut self.found {
            found.rewind();
        }
        if let Some(eval) = &mut self.eval {
            eval.rewind();
        }
        self.cursor_sb = 0;
        for leaf in &mut self.leaves {
            if let SegLeaf::Terms(terms) = leaf {
                terms.iter_mut().for_each(ScoreTerm::rewind);
            }
        }
        self.opt_phrases.iter_mut().flatten().for_each(OptionalPhrase::rewind);
    }

    fn release(&mut self) {
        self.segment.release();
        self.live.release();
        if let Some(found) = &mut self.found {
            found.release();
        }
        if let Some(eval) = &mut self.eval {
            eval.release();
        }
        for leaf in &mut self.leaves {
            if let SegLeaf::Terms(terms) = leaf {
                terms.iter_mut().for_each(ScoreTerm::release);
            }
        }
        self.opt_phrases.iter_mut().flatten().for_each(OptionalPhrase::release);
    }
}

#[derive(Copy, Clone, Debug)]
struct Unit {
    seg: usize,
    sb: u32,
    max_ub: f32,
    blk_ub: [f32; SIFT_BLKS_PER_SB],
}

struct FusedBlock<'a> {
    unit: &'a Unit,
    b: usize,
    live_pages: u16,
    rows: &'a PageMasks,
    cached: &'a CachedSb,
    has_fields: bool,
}

/// Host cancellation at list and block boundaries.
pub trait RankControl {
    type Spill: RankSpill;
    fn spill(&self) -> Option<Self::Spill>;
    fn check(&self) -> Result<(), SiftError>;
}

impl RankControl for () {
    type Spill = core::convert::Infallible;
    fn spill(&self) -> Option<Self::Spill> {
        None
    }
    fn check(&self) -> Result<(), SiftError> {
        Ok(())
    }
}

/// Top-K ranked search over the segments of an index.
pub struct Ranked<'o, S: PageSource, M, L, A, C: RankControl = ()> {
    spill: Option<C::Spill>,
    control: C,
    segs: Vec<RankSeg<S, M, L>>,
    filter: Option<&'o dyn Filter>,
    analyzer: A,
    query: Node,
    leaves: Vec<LeafSpec>,
    phrases: Vec<PhraseSpec>,
    rescore: bool,
    bm: Bm25Params,
    bmf: Vec<Bm25Params>,
    fscored: bool,
    used_fields: Vec<usize>,
    units: Vec<Unit>,
    postings: u64,
    with_ties: bool,
    big_k: usize,
    searched: bool,
    complete: bool,
    pending: Vec<bind::Candidate>,
    hits: Vec<Hit>,
    pos: usize,
    last_emitted: Option<Hit>,
    max_seen: f32,
    work: Work,
}

impl<S: PageSource, M, L, A, C: RankControl> fmt::Debug for Ranked<'_, S, M, L, A, C> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Ranked")
            .field("segments", &self.segs.len())
            .field("leaves", &self.leaves.len())
            .field("units", &self.units.len())
            .finish_non_exhaustive()
    }
}

#[inline]
fn sum_ub_slack(nleaves: usize) -> f64 {
    1.0 + (nleaves as f64) * 1e-6
}

impl<'o, S, M, L, A, C: RankControl> Ranked<'o, S, M, L, A, C>
where
    S: PageSource + Clone,
    M: Deref<Target = SegmentMeta>,
    L: Liveness,
    A: Deref<Target = Analyzer>,
{
    /// Returns the next best hit accepted by `verify`, or `None` when none remain.
    pub fn next(&mut self, verify: &mut dyn RankVerify) -> Result<Option<Hit>, SiftError> {
        if self.big_k == 0 {
            return Ok(None);
        }
        loop {
            let hit = if let Some(&hit) = self.hits.get(self.pos) {
                Some(hit)
            } else if let Some(spill) = &mut self.spill {
                let hit = spill.next()?;
                if self.with_ties
                    && self.pos >= self.big_k
                    && hit.map(|h| h.score) != self.last_emitted.map(|h| h.score)
                {
                    self.spill = None;
                    return Ok(None);
                }
                hit
            } else {
                None
            };
            if let Some(hit) = hit {
                self.pos += 1;
                if hit.score > self.max_seen {
                    self.max_seen = hit.score;
                }
                self.last_emitted = Some(hit);
                return Ok(Some(hit));
            }
            if self.complete {
                return Ok(None);
            }
            if self.searched {
                self.big_k = self.big_k.saturating_mul(2).max(self.big_k.saturating_add(64));
                self.segs.iter_mut().for_each(RankSeg::rewind_all);
            }
            self.search_once(verify)?;
            self.pos =
                self.last_emitted.map_or(0, |last| self.hits.partition_point(|h| hit_better(h, &last) || *h == last));
        }
    }

    /// The best score accepted by `verify`, or `0.0` if no hit matches.
    pub fn max_score(&mut self, verify: &mut dyn RankVerify) -> Result<f32, SiftError> {
        if !self.searched && self.big_k > 0 {
            self.search_once(verify)?;
        }
        Ok(self.hits.first().map_or(self.max_seen, |h| h.score.max(self.max_seen)))
    }

    /// Sum of document frequencies of the posting lists opened for matching.
    pub const fn postings(&self) -> u64 {
        self.postings
    }

    /// Whether no segment needs document texts to decide or score the query.
    pub fn is_decided(&self) -> bool {
        self.pending.iter().all(|doc| !doc.needs_text) && self.segs.iter().all(|seg| !seg.needs_text)
    }

    /// Releases any pinned pages held by segments and postings.
    pub fn release(&mut self) {
        self.segs.iter_mut().for_each(RankSeg::release);
    }

    fn search_once(&mut self, verify: &mut dyn RankVerify) -> Result<(), SiftError> {
        self.hits.clear();
        self.pos = 0;
        let mut topk = TopK::new(self.big_k, self.with_ties, self.control.spill())?;
        let slack = sum_ub_slack(self.leaves.len());
        for i in 0..self.pending.len() {
            if i % 256 == 0 {
                self.control.check()?;
            }
            let bind::Candidate { key, mut score, needs_text } = self.pending[i];
            if let Verdict::Keep(visible) = self.verify_candidate(key, needs_text, &mut score, verify)? {
                topk.push(Hit { key, visible, score })?;
            }
        }

        if self.leaves.is_empty() {
            for seg_idx in 0..self.segs.len() {
                let mut sb = self.segs[seg_idx].segment.meta().header.sb_lo;
                let sb_hi = self.segs[seg_idx].segment.meta().header.sb_hi;
                while sb <= sb_hi {
                    self.control.check()?;
                    if let Some(filter) = self.filter {
                        let Some(allowed) = filter.next(sb) else { break };
                        if allowed > sb_hi {
                            break;
                        }
                        sb = allowed;
                    }
                    let next_sb = {
                        let seg = &mut self.segs[seg_idx];
                        let Some(found) = &mut seg.found else { break };
                        let at = found.seek(&mut seg.segment, sb)?;
                        seg.cursor_sb = at.unwrap_or(u32::MAX);
                        at
                    };
                    let Some(found_sb) = next_sb else { break };
                    if found_sb > sb_hi {
                        break;
                    }
                    if self.filter.is_none_or(|f| f.next(found_sb) == Some(found_sb))
                        && self.segs[seg_idx].seek_matching(found_sb, self.filter)?
                    {
                        self.emit_zero_score_sb(seg_idx, found_sb, verify, &mut topk)?;
                    }
                    let Some(next) = found_sb.checked_add(1) else { break };
                    sb = next;
                }
            }
        } else {
            self.collect_units(verify, &mut topk, slack, None::<&RankWork>)?;
        }

        (self.hits, self.complete, self.spill) = topk.finish()?;
        if let Some(spill) = &mut self.spill {
            while let Some(hit) = spill.next()? {
                if self.last_emitted.is_none_or(|last| hit_better(&last, &hit)) {
                    self.hits.push(hit);
                    break;
                }
            }
        }
        self.searched = true;
        Ok(())
    }

    fn emit_zero_score_sb(
        &mut self,
        seg_idx: usize,
        sb: u32,
        verify: &mut dyn RankVerify,
        topk: &mut TopK<C::Spill>,
    ) -> Result<(), SiftError> {
        let needs_text = self.segs[seg_idx].needs_text;
        let mut rows = self.segs[seg_idx].rows.clone();
        if let Some(found) = &mut self.segs[seg_idx].found {
            found.check_phrases(&mut rows)?;
        }
        for (page, mask) in rows.iter() {
            let block = u64::from(sb) << SIFT_SB_SHIFT | u64::from(page);
            for (w, &word) in mask.iter().enumerate() {
                for bit in bits_of(word) {
                    let key = block << 16 | (w * 64 + bit + 1) as u64;
                    let cand = Hit { key, visible: (key & !0xFFFF_u64) | 1, score: 0.0 };
                    if !topk.admits_or_tie(&cand) {
                        continue;
                    }
                    let mut score = 0.0_f32;
                    if let Verdict::Keep(visible) = self.verify_candidate(key, needs_text, &mut score, verify)? {
                        topk.push(Hit { key, visible, score })?;
                    }
                }
            }
        }
        Ok(())
    }

    fn has_fields(&self, seg: usize) -> bool {
        self.fscored && self.segs[seg].segment.meta().fields.is_some()
    }

    fn score_unit(
        &mut self,
        unit: &Unit,
        slack: f64,
        verify: &mut dyn RankVerify,
        topk: &mut TopK<C::Spill>,
    ) -> Result<(), SiftError> {
        let (seg_idx, sb) = (unit.seg, unit.sb);
        let rows = core::mem::take(&mut self.segs[seg_idx].rows);
        let has_fields = self.has_fields(seg_idx);
        let cached = self.segs[seg_idx].segment.cached_sb(sb)?;

        let mut opt_masks: Vec<Option<PageMasks>> = Vec::with_capacity(self.segs[seg_idx].opt_phrases.len());
        for opt in &mut self.segs[seg_idx].opt_phrases {
            opt_masks.push(match opt {
                Some(opt) => Some(opt.mask_for(sb, &rows)?.clone()),
                None => None,
            });
        }

        let single_term = !self.segs[seg_idx].needs_text
            && self.leaves.len() == 1
            && self.leaves[0].phrase.is_none()
            && matches!(&self.segs[seg_idx].leaves[0], SegLeaf::Terms(ts) if ts.len() == 1);

        let score_leaves = if self.segs[seg_idx].score_by_length { 0 } else { self.leaves.len() };
        let mut leaf_ubs = vec![0.0_f32; self.leaves.len()];
        let result = (|| -> Result<(), SiftError> {
            for b in 0..SIFT_BLKS_PER_SB {
                let block_pages = block_page_mask(rows.pages(), b);
                if block_pages == 0 {
                    continue;
                }
                self.control.check()?;
                let theta = topk.theta_bound();
                if f64::from(unit.blk_ub[b]) * slack <= f64::from(theta) {
                    continue;
                }
                let live_pages = if score_leaves != 0 && theta > f32::NEG_INFINITY {
                    self.prune_block_pages(unit, b, block_pages, theta, slack, &mut leaf_ubs)?
                } else {
                    block_pages
                };
                if live_pages == 0 {
                    continue;
                }
                if single_term && let Some(cached_ref) = cached.as_deref() {
                    let ctx = FusedBlock { unit, b, live_pages, rows: &rows, cached: cached_ref, has_fields };
                    self.score_single_fused(&ctx, verify, topk)?;
                    continue;
                }
                if !self.load_block_knorm(unit, b, live_pages, &rows, has_fields, cached.as_deref())? {
                    continue;
                }

                for li in 0..score_leaves {
                    if theta > f32::NEG_INFINITY && leaf_ubs[li] <= 0.0 {
                        continue;
                    }
                    let cand = self.leaves[li]
                        .optional_phrase
                        .and_then(|idx| opt_masks.get(idx).and_then(Option::as_ref))
                        .unwrap_or(&rows);
                    if (block_page_mask(cand.pages(), b) & live_pages) == 0 {
                        continue;
                    }
                    self.score_leaf_in_block(unit, b, live_pages, li, cand, has_fields)?;
                }
                self.collect_block_candidates(unit, b, live_pages, &rows, verify, topk)?;
            }
            Ok(())
        })();
        self.segs[seg_idx].rows = rows;
        result
    }

    /// Fused register-only path for a single-leaf, single-term query with cached document lengths.
    fn score_single_fused(
        &mut self,
        ctx: &FusedBlock<'_>,
        verify: &mut dyn RankVerify,
        topk: &mut TopK<C::Spill>,
    ) -> Result<(), SiftError> {
        let &FusedBlock { unit, b, live_pages, rows, cached, has_fields } = ctx;
        let (seg_idx, sb) = (unit.seg, unit.sb);
        let leaf_w = self.leaves[0].weight;
        let leaf_field = self.leaves[0].field;
        let (bm, dls) = if leaf_field != 0 && has_fields {
            let f = usize::from(leaf_field - 1);
            (self.bmf[f], self.segs[seg_idx].segment.cached_field(cached, sb, f, b, live_pages)?)
        } else {
            (self.bm, cached.block_lengths(b, live_pages))
        };
        let SegLeaf::Terms(terms) = &mut self.segs[seg_idx].leaves[0] else {
            return Ok(());
        };
        let term = &mut terms[0];
        if !term.seek_sb(sb)? {
            return Ok(());
        }
        let term_pages = block_page_mask(term.rows.pages(), b);
        let common_pages = term_pages & live_pages;
        if common_pages == 0 {
            return Ok(());
        }
        let (term_rows, tfs) = term.block_rows_and_tfs(sb, b)?;
        let first_pg = b * SIFT_BLK_PAGES;
        let mut consider = |key: u64, score| -> Result<(), SiftError> {
            let probe = Hit { key, visible: (key & !0xFFFF_u64) | 1, score };
            if topk.admits_or_tie(&probe)
                && let Verdict::Keep(visible) = verify.row(key, None)?
            {
                topk.push(Hit { key, visible, score })?;
            }
            Ok(())
        };
        if let Some(tfs) = tfs {
            let mut tf_idx = 0_usize;
            for pg in bits_of(u64::from(term_pages)) {
                let page = (first_pg + pg) as u8;
                let Some(tm) = term_rows.page(page) else { continue };
                let active = (common_pages >> pg) & 1 != 0;
                let cm = active.then(|| rows.page(page)).flatten();
                let row_dl = if cm.is_some() { dls.row(pg).unwrap_or(&[]) } else { &[] };
                let block = u64::from(sb) << SIFT_SB_SHIFT | u64::from(page);
                for (w, &tw) in tm.iter().enumerate() {
                    let cw = cm.map_or(0, |m| m[w]);
                    if cw == 0 {
                        tf_idx += tw.count_ones() as usize;
                        continue;
                    }
                    for bit in bits_of(tw) {
                        let tf = tfs[tf_idx];
                        tf_idx += 1;
                        if (cw >> bit) & 1 != 0 {
                            let off = w * 64 + bit;
                            let dl = row_dl.get(off).copied().unwrap_or(0);
                            let score = bm25_score(leaf_w, tf, bm.knorm(dl));
                            let key = block << 16 | (off + 1) as u64;
                            consider(key, score)?;
                        }
                    }
                }
            }
        } else {
            for pg in bits_of(u64::from(common_pages)) {
                let page = (first_pg + pg) as u8;
                let (Some(tm), Some(cm)) = (term_rows.page(page), rows.page(page)) else { continue };
                let row_dl = dls.row(pg).unwrap_or(&[]);
                let block = u64::from(sb) << SIFT_SB_SHIFT | u64::from(page);
                for (w, (&tw, &cw)) in tm.iter().zip(cm).enumerate() {
                    for bit in bits_of(tw & cw) {
                        let off = w * 64 + bit;
                        let dl = row_dl.get(off).copied().unwrap_or(0);
                        let score = bm25_score(leaf_w, 1, bm.knorm(dl));
                        let key = block << 16 | (off + 1) as u64;
                        consider(key, score)?;
                    }
                }
            }
        }
        Ok(())
    }

    fn load_block_knorm(
        &mut self,
        unit: &Unit,
        b: usize,
        block_pages: u16,
        rows: &PageMasks,
        has_fields: bool,
        cached: Option<&CachedSb>,
    ) -> Result<bool, SiftError> {
        let (seg_idx, sb) = (unit.seg, unit.sb);
        self.work.ensure_base();
        let by_length = self.segs[seg_idx].score_by_length.then_some(self.leaves.as_slice());
        if let Some(cached) = cached {
            let dls = cached.block_lengths(b, block_pages);
            init_scores(b, block_pages, rows, &dls, self.bm, &mut self.work, by_length);
            if has_fields {
                for &f in &self.used_fields {
                    self.work.ensure_field(f);
                    let fdls = self.segs[seg_idx].segment.cached_field(cached, sb, f, b, block_pages)?;
                    let dst = &mut self.work.field_knorm[f];
                    for_knorm(b, block_pages, rows, &fdls, self.bmf[f], |slot, value| dst[slot] = value);
                }
            }
            return Ok(true);
        }
        let Some(mut docs) = self.segs[seg_idx].segment.docs_from(sb)?.filter(|d| d.sb == sb) else {
            return Ok(false);
        };
        let dls = docs.lengths(b, block_pages)?;
        init_scores(b, block_pages, rows, &dls, self.bm, &mut self.work, by_length);
        if has_fields {
            for &f in &self.used_fields {
                self.work.ensure_field(f);
                let fdls = docs.field_lengths(f, b, block_pages)?;
                let dst = &mut self.work.field_knorm[f];
                for_knorm(b, block_pages, rows, &fdls, self.bmf[f], |slot, value| dst[slot] = value);
            }
        }
        Ok(true)
    }

    /// Computes per-page upper bounds in block `b` (including BMW128 tightening) and returns the surviving page mask.
    fn prune_block_pages(
        &mut self,
        unit: &Unit,
        b: usize,
        block_pages: u16,
        theta: f32,
        slack: f64,
        leaf_ubs: &mut [f32],
    ) -> Result<u16, SiftError> {
        let (seg_idx, sb) = (unit.seg, unit.sb);
        let has_fields = self.has_fields(seg_idx);
        let mut page_ub = [0.0_f32; SIFT_BLK_PAGES];
        for (li, leaf_spec) in self.leaves.iter().enumerate() {
            let bm =
                if leaf_spec.field != 0 && has_fields { &self.bmf[usize::from(leaf_spec.field - 1)] } else { &self.bm };
            match &mut self.segs[seg_idx].leaves[li] {
                SegLeaf::Wide { ubw, max_bound, .. } => {
                    let v = *ubw * f32::from(*max_bound);
                    leaf_ubs[li] = v;
                    for pg in bits_of(u64::from(block_pages)) {
                        page_ub[pg] += v;
                    }
                }
                SegLeaf::Terms(terms) => {
                    let single = theta >= 0.0 && self.leaves.len() == 1 && terms.len() == 1;
                    let mut leaf_pg = [0.0_f32; SIFT_BLK_PAGES];
                    let mut leaf_max = 0.0_f32;
                    for term in terms.iter_mut() {
                        if !term.seek_sb(sb)? {
                            continue;
                        }
                        let tp = block_page_mask(term.rows.pages(), b) & block_pages;
                        if tp == 0 {
                            continue;
                        }
                        let mut v = term.ubw * f32::from(term.cur_blk_bound[b]);
                        if term.postings.term().flags & SIFT_TERM_BMW128 != 0 {
                            term.ensure_block_bases(sb);
                            let from = term.group_rank + term.block_base[b];
                            let to = term.group_rank + term.block_base[b + 1];
                            if let Some(bmw) =
                                term.postings.bmw128_ub(from, to, bm.k1, bm.b, bm.avgdl, leaf_spec.weight)?
                                && bmw < v
                            {
                                v = bmw;
                            }
                        }
                        if single {
                            leaf_ubs[li] = v;
                            return Ok(if f64::from(v) * slack > f64::from(theta) { tp } else { 0 });
                        }
                        leaf_max = leaf_max.max(v);
                        for pg in bits_of(u64::from(tp)) {
                            leaf_pg[pg] = leaf_pg[pg].max(v);
                        }
                    }
                    leaf_ubs[li] = leaf_max;
                    for pg in bits_of(u64::from(block_pages)) {
                        page_ub[pg] += leaf_pg[pg];
                    }
                }
            }
        }
        let mut live = 0_u16;
        for pg in bits_of(u64::from(block_pages)) {
            if f64::from(page_ub[pg]) * slack > f64::from(theta) {
                live |= 1_u16 << pg;
            }
        }
        Ok(live)
    }

    fn score_leaf_in_block(
        &mut self,
        unit: &Unit,
        b: usize,
        live_pages: u16,
        li: usize,
        cand: &PageMasks,
        has_fields: bool,
    ) -> Result<(), SiftError> {
        let (seg_idx, sb) = (unit.seg, unit.sb);
        let leaf_w = self.leaves[li].weight;
        let leaf_field = self.leaves[li].field;
        let seg = &mut self.segs[seg_idx];
        let Work { knorm, field_knorm, scratch } = &mut self.work;
        let kn: &[f32] = if leaf_field != 0 && has_fields { &field_knorm[usize::from(leaf_field - 1)] } else { knorm };
        let bl = BlockLeaf { sb, b, live_pages, cand, weight: leaf_w, knorm: kn };
        match &mut seg.leaves[li] {
            SegLeaf::Terms(terms) => {
                if terms.len() == 1 {
                    bl.score_single(&mut terms[0], &mut scratch.scores)?;
                } else if !terms.is_empty() {
                    bl.score_multi(terms, scratch)?;
                }
            }
            SegLeaf::Wide { words, .. } => {
                let mut matcher = words.clone();
                let mut bytes = seg.segment.bytes()?;
                let mut dict_terms = seg.segment.terms_from(words.range().0)?;
                scratch.ensure_multi();

                while let Some(info) = dict_terms.next_of(&mut matcher)? {
                    self.control.check()?;
                    let mut postings = Postings::new(&mut bytes, info)?;
                    if let Some(group) = postings.seek(sb)?
                        && group.documents().sb == sb
                    {
                        let mut term_rows = PageMasks::new();
                        group.documents().copy_to(&mut term_rows);
                        if block_page_mask(term_rows.pages(), b) != 0 {
                            bl.for_postings(
                                &mut postings,
                                &term_rows,
                                || block_rank_range(&term_rows, b),
                                |slot, tf| {
                                    let sc = bm25_score(leaf_w, tf, kn[slot]);
                                    scratch.record(slot, sc);
                                },
                            )?;
                        }
                    }
                }
                scratch.finish_leaf();
            }
        }
        Ok(())
    }

    fn collect_block_candidates(
        &mut self,
        unit: &Unit,
        b: usize,
        live_pages: u16,
        rows: &PageMasks,
        verify: &mut dyn RankVerify,
        topk: &mut TopK<C::Spill>,
    ) -> Result<(), SiftError> {
        let sb = unit.sb;
        let needs_text = self.segs[unit.seg].needs_text;
        let (row_bm, row_slice) = rows.block_slice(b);
        let first_pg = b * SIFT_BLK_PAGES;
        for (pg, mask) in bits_of(u64::from(row_bm)).zip(row_slice) {
            if (live_pages >> pg) & 1 == 0 {
                continue;
            }
            let page = (first_pg + pg) as u8;
            let block = u64::from(sb) << SIFT_SB_SHIFT | u64::from(page);
            let base = pg * SIFT_OFFMASK_WORDS * 64;
            for (w, &word) in mask.iter().enumerate() {
                for bit in bits_of(word) {
                    let off = w * 64 + bit;
                    let mut score = self.work.scratch.scores[base + off];
                    let key = block << 16 | (off + 1) as u64;
                    let probe = Hit { key, visible: (key & !0xFFFF_u64) | 1, score };
                    if !topk.admits_or_tie(&probe) {
                        continue;
                    }
                    if let Some(found) = &mut self.segs[unit.seg].found
                        && !found.matches_phrases(usize::from(page), off)?
                    {
                        continue;
                    }
                    if let Verdict::Keep(visible) = self.verify_candidate(key, needs_text, &mut score, verify)? {
                        topk.push(Hit { key, visible, score })?;
                    }
                }
            }
        }
        Ok(())
    }

    fn verify_candidate(
        &mut self,
        key: u64,
        needs_text: bool,
        score: &mut f32,
        verify: &mut dyn RankVerify,
    ) -> Result<Verdict, SiftError> {
        if !needs_text {
            return verify.row(key, None);
        }
        let Self { analyzer, query, leaves, phrases, rescore, bm, bmf, fscored, .. } = self;
        let (rescore, bm, fscored) = (*rescore, *bm, *fscored);
        let mut check = |text: &[u8]| -> Result<bool, SiftError> {
            let doc = Document::read(text, analyzer)?;
            if !doc.confirms(query)? {
                return Ok(false);
            }
            if rescore {
                *score = score_document(&doc, leaves, phrases, bm, bmf, fscored)?;
            }
            Ok(true)
        };
        verify.row(key, Some(&mut check))
    }
}
