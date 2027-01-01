use sift_host::SiftError;
use sift_page::{ByteSource, PageSource, StreamReader};

use super::super::cursor::Term;
use super::super::docs::BlockRows;
use super::super::phrase::PhraseCheck;
use super::super::postings::Postings;
use super::{Hit, LeafKind, LeafSpec, PhraseSpec};
use crate::query::{Document, Words};
use crate::rank::{Bm25Params, bm25_score};
use crate::segment::masks::{PageMask, PageMasks, bits_of};
use crate::{SIFT_BLK_PAGES, SIFT_BLKS_PER_SB, SIFT_OFFMASK_WORDS};

pub(super) const BLOCK_SLOTS: usize = SIFT_BLK_PAGES * SIFT_OFFMASK_WORDS * 64;

pub(super) type Bytes<S> = StreamReader<S>;

#[inline]
pub(super) fn hit_better(a: &Hit, b: &Hit) -> bool {
    a.score > b.score || (a.score == b.score && a.visible < b.visible)
}

#[inline]
pub(super) fn block_page_mask(pages: &PageMask, b: usize) -> u16 {
    ((pages[b / 4] >> ((b % 4) * SIFT_BLK_PAGES)) & 0xFFFF) as u16
}

pub(super) struct ScoreTerm<S: PageSource> {
    pub(super) postings: Postings<Bytes<S>>,
    pub(super) ubw: f32,
    pub(super) rows: PageMasks,
    pub(super) cur_blk_bound: [u8; SIFT_BLKS_PER_SB],
    current_sb: Option<u32>,
    sought_sb: u32,
    pub(super) block_base: [u32; SIFT_BLKS_PER_SB + 1],
    pub(super) group_rank: u32,
    based_sb: Option<u32>,
    tf_cache: Vec<u8>,
    tf_whole: bool,
    nblk_tf: u8,
}

impl<S: PageSource + Clone> ScoreTerm<S> {
    pub(super) fn new(postings: Postings<Bytes<S>>, ubw: f32) -> Self {
        let max_b = postings.term().max_bound;
        Self {
            postings,
            ubw,
            rows: PageMasks::new(),
            cur_blk_bound: [max_b; SIFT_BLKS_PER_SB],
            current_sb: None,
            sought_sb: 0,
            block_base: [0; SIFT_BLKS_PER_SB + 1],
            group_rank: 0,
            based_sb: None,
            tf_cache: Vec::new(),
            tf_whole: false,
            nblk_tf: 0,
        }
    }

    pub(super) fn rewind(&mut self) {
        self.postings.rewind();
        self.rows.clear();
        self.current_sb = None;
        self.sought_sb = 0;
        self.based_sb = None;
        self.tf_whole = false;
        self.nblk_tf = 0;
    }

    pub(super) fn release(&mut self) {
        self.postings.release();
    }

    pub(super) fn seek_sb(&mut self, sb: u32) -> Result<bool, SiftError> {
        if self.current_sb == Some(sb) {
            return Ok(true);
        }
        if self.sought_sb > sb {
            self.rewind();
        }
        let Some((found_sb, rank, bounds)) = self.postings.seek_masks(sb, &mut self.rows)? else {
            self.rows.clear();
            self.current_sb = None;
            self.sought_sb = u32::MAX;
            self.based_sb = None;
            self.tf_whole = false;
            self.nblk_tf = 0;
            return Ok(false);
        };
        self.sought_sb = found_sb;
        self.group_rank = rank;
        self.cur_blk_bound = bounds;
        self.current_sb = Some(found_sb);
        self.based_sb = None;
        self.tf_whole = false;
        self.nblk_tf = 0;
        Ok(found_sb == sb)
    }

    /// Returns `(&self.rows, Option<&[u8]>)` for block `b` of `sb`, caching whole-group TF when small or reused.
    pub(super) fn block_rows_and_tfs(&mut self, sb: u32, b: usize) -> Result<(&PageMasks, Option<&[u8]>), SiftError> {
        if self.postings.here().all_tf1()? {
            return Ok((&self.rows, None));
        }
        self.ensure_block_bases(sb);
        let rank = self.block_base[b];
        let count = self.block_base[b + 1] - rank;
        let total = self.block_base[SIFT_BLKS_PER_SB];
        if !self.tf_whole && (total <= 1024 || self.nblk_tf >= 1 || count.saturating_mul(3) >= total) {
            let mut group = self.postings.here();
            let all = group.frequencies(0, total)?;
            self.tf_cache.clear();
            self.tf_cache.extend_from_slice(all);
            self.tf_whole = true;
        }
        if self.tf_whole {
            return Ok((&self.rows, Some(&self.tf_cache[rank as usize..(rank + count) as usize])));
        }
        self.nblk_tf = self.nblk_tf.saturating_add(1);
        let mut group = self.postings.here();
        let part = group.frequencies(rank, count)?;
        self.tf_cache.clear();
        self.tf_cache.extend_from_slice(part);
        Ok((&self.rows, Some(&self.tf_cache[..count as usize])))
    }

    pub(super) fn ensure_block_bases(&mut self, sb: u32) {
        if self.based_sb == Some(sb) {
            return;
        }
        let mut n = 0_u32;
        for b in 0..SIFT_BLKS_PER_SB {
            self.block_base[b] = n;
            n += block_doc_count(&self.rows, b);
        }
        self.block_base[SIFT_BLKS_PER_SB] = n;
        self.based_sb = Some(sb);
    }
}

pub(super) enum SegLeaf<S: PageSource> {
    Terms(Vec<ScoreTerm<S>>),
    Wide { words: Words, ubw: f32, max_bound: u8 },
}

impl<S: PageSource + Clone> SegLeaf<S> {
    pub(super) fn postings(&self) -> u64 {
        match self {
            Self::Terms(terms) => terms.iter().map(|t| u64::from(t.postings.term().df)).sum(),
            Self::Wide { .. } => u64::MAX,
        }
    }
}

/// Optional phrase position checker for one segment when the segment has positions for it.
pub(super) struct OptionalPhrase<S: PageSource> {
    pub(super) terms: Vec<Term<Bytes<S>>>,
    pub(super) check: PhraseCheck,
    pub(super) rows: PageMasks,
    pub(super) current_sb: Option<u32>,
    pub(super) sought_sb: u32,
}

impl<S: PageSource + Clone> OptionalPhrase<S> {
    pub(super) fn rewind(&mut self) {
        for term in &mut self.terms {
            term.postings.rewind();
            term.rows.clear();
        }
        self.rows.clear();
        self.current_sb = None;
        self.sought_sb = 0;
    }

    pub(super) fn release(&mut self) {
        self.terms.iter_mut().for_each(|t| t.postings.release());
    }

    pub(super) fn mask_for(&mut self, sb: u32, cand: &PageMasks) -> Result<&PageMasks, SiftError> {
        if self.terms.is_empty() {
            self.rows.clear();
            return Ok(&self.rows);
        }
        if self.current_sb == Some(sb) {
            return Ok(&self.rows);
        }
        if self.sought_sb > sb {
            self.rewind();
        }
        self.rows.clone_from(cand);
        for term in &mut self.terms {
            let Some(group) = term.postings.seek(sb)? else {
                self.rows.clear();
                self.current_sb = Some(sb);
                self.sought_sb = u32::MAX;
                return Ok(&self.rows);
            };
            let docs = group.documents();
            if docs.sb != sb {
                self.rows.clear();
                self.current_sb = Some(sb);
                self.sought_sb = docs.sb;
                return Ok(&self.rows);
            }
            docs.copy_to(&mut term.rows);
            self.rows.intersect(&term.rows);
            if self.rows.is_empty() {
                self.current_sb = Some(sb);
                self.sought_sb = sb;
                return Ok(&self.rows);
            }
        }
        self.check.filter(&mut self.terms, &mut self.rows)?;
        self.current_sb = Some(sb);
        self.sought_sb = sb;
        Ok(&self.rows)
    }
}

/// Scratch buffers for scoring one block, allocated lazily when first needed.
pub(super) struct ScoreScratch {
    pub(super) scores: Vec<f32>,
    leaf_scores: Vec<Option<f32>>,
    touched: Vec<usize>,
}

impl ScoreScratch {
    pub(super) fn ensure_multi(&mut self) {
        if self.leaf_scores.is_empty() {
            self.leaf_scores.resize(BLOCK_SLOTS, None);
        }
    }

    #[inline]
    pub(super) fn record(&mut self, slot: usize, score: f32) {
        match &mut self.leaf_scores[slot] {
            Some(best) => *best = best.max(score),
            entry => {
                self.touched.push(slot);
                *entry = Some(score);
            }
        }
    }

    pub(super) fn finish_leaf(&mut self) {
        for slot in self.touched.drain(..) {
            if let Some(score) = self.leaf_scores[slot].take() {
                self.scores[slot] += score;
            }
        }
    }
}

/// Scratch buffers reused across blocks; allocated lazily so empty/fast queries allocate nothing.
pub(super) struct Work {
    pub(super) knorm: Vec<f32>,
    pub(super) field_knorm: Vec<Vec<f32>>,
    pub(super) scratch: ScoreScratch,
}

impl Work {
    pub(super) fn new(nfields: usize) -> Self {
        Self {
            knorm: Vec::new(),
            field_knorm: (0..nfields).map(|_| Vec::new()).collect(),
            scratch: ScoreScratch { scores: Vec::new(), leaf_scores: Vec::new(), touched: Vec::new() },
        }
    }

    pub(super) fn ensure_base(&mut self) {
        if self.knorm.is_empty() {
            self.knorm.resize(BLOCK_SLOTS, 0.0);
            self.scratch.scores.resize(BLOCK_SLOTS, 0.0);
        }
    }

    pub(super) fn ensure_field(&mut self, f: usize) {
        if self.field_knorm[f].is_empty() {
            self.field_knorm[f].resize(BLOCK_SLOTS, 0.0);
        }
    }
}

/// Parameters for scoring one leaf inside one 16-page block.
pub(super) struct BlockLeaf<'a> {
    pub(super) sb: u32,
    pub(super) b: usize,
    pub(super) live_pages: u16,
    pub(super) cand: &'a PageMasks,
    pub(super) weight: f32,
    pub(super) knorm: &'a [f32],
}

impl BlockLeaf<'_> {
    fn for_tfs(&self, term_rows: &PageMasks, tfs: Option<&[u8]>, mut on_hit: impl FnMut(usize, u8)) {
        let (term_pages, term_slice) = term_rows.block_slice(self.b);
        let (cand_pages, cand_slice) = self.cand.block_slice(self.b);
        let common_pages = term_pages & cand_pages & self.live_pages;
        if common_pages == 0 {
            return;
        }
        let Some(tfs) = tfs else {
            let (mut ti, mut ci) = (0_usize, 0_usize);
            for pg in bits_of(u64::from(term_pages | cand_pages)) {
                let in_t = (term_pages >> pg) & 1 != 0;
                let in_c = (cand_pages >> pg) & 1 != 0;
                if in_t && in_c && (self.live_pages >> pg) & 1 != 0 {
                    let (tm, cm) = (&term_slice[ti], &cand_slice[ci]);
                    let base = pg * SIFT_OFFMASK_WORDS * 64;
                    for (w, (&tw, &cw)) in tm.iter().zip(cm).enumerate() {
                        for bit in bits_of(tw & cw) {
                            on_hit(base + w * 64 + bit, 1);
                        }
                    }
                }
                ti += usize::from(in_t);
                ci += usize::from(in_c);
            }
            return;
        };
        let mut tf_idx = 0_usize;
        for (pg, tm) in bits_of(u64::from(term_pages)).zip(term_slice) {
            let cm = if (common_pages >> pg) & 1 != 0 {
                let mask_before = (1_u16 << pg) - 1;
                Some(&cand_slice[(cand_pages & mask_before).count_ones() as usize])
            } else {
                None
            };
            let base = pg * SIFT_OFFMASK_WORDS * 64;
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
                        on_hit(base + w * 64 + bit, tf);
                    }
                }
            }
        }
    }

    pub(super) fn for_postings<B: ByteSource>(
        &self,
        postings: &mut Postings<B>,
        term_rows: &PageMasks,
        range: impl FnOnce() -> (u32, u32),
        on_hit: impl FnMut(usize, u8),
    ) -> Result<(), SiftError> {
        let common =
            block_page_mask(term_rows.pages(), self.b) & block_page_mask(self.cand.pages(), self.b) & self.live_pages;
        if common == 0 {
            return Ok(());
        }
        if postings.here().all_tf1()? {
            self.for_tfs(term_rows, None, on_hit);
            return Ok(());
        }
        let (rank, count) = range();
        if count == 0 {
            return Ok(());
        }
        let mut group = postings.here();
        let tfs = group.frequencies(rank, count)?;
        self.for_tfs(term_rows, Some(tfs), on_hit);
        Ok(())
    }

    pub(super) fn score_single<S: PageSource + Clone>(
        &self,
        term: &mut ScoreTerm<S>,
        dst: &mut [f32],
    ) -> Result<(), SiftError> {
        if !term.seek_sb(self.sb)? || (block_page_mask(term.rows.pages(), self.b) & self.live_pages) == 0 {
            return Ok(());
        }
        let (rows, tfs) = term.block_rows_and_tfs(self.sb, self.b)?;
        self.for_tfs(rows, tfs, |slot, tf| {
            dst[slot] += bm25_score(self.weight, tf, self.knorm[slot]);
        });
        Ok(())
    }

    pub(super) fn score_multi<S: PageSource + Clone>(
        &self,
        terms: &mut [ScoreTerm<S>],
        scratch: &mut ScoreScratch,
    ) -> Result<(), SiftError> {
        scratch.ensure_multi();

        let (sb, b) = (self.sb, self.b);
        for term in terms.iter_mut() {
            if !term.seek_sb(sb)? || (block_page_mask(term.rows.pages(), b) & self.live_pages) == 0 {
                continue;
            }
            let (rows, tfs) = term.block_rows_and_tfs(sb, b)?;
            self.for_tfs(rows, tfs, |slot, tf| {
                let sc = bm25_score(self.weight, tf, self.knorm[slot]);
                scratch.record(slot, sc);
            });
        }
        scratch.finish_leaf();
        Ok(())
    }
}

fn block_doc_count(rows: &PageMasks, b: usize) -> u32 {
    let (_, slice) = rows.block_slice(b);
    sift_simd::bits::bits_count(slice.as_flattened()) as u32
}

pub(super) fn block_rank_range(rows: &PageMasks, b: usize) -> (u32, u32) {
    let before: u32 = (0..b).map(|prev_b| block_doc_count(rows, prev_b)).sum();
    (before, block_doc_count(rows, b))
}

pub(super) fn init_scores(
    b: usize,
    block_pages: u16,
    rows: &PageMasks,
    dls: &BlockRows<'_>,
    bm: Bm25Params,
    work: &mut Work,
    by_length: Option<&[LeafSpec]>,
) {
    if let Some(leaves) = by_length {
        // Each required term occurs once. Preserve query order when summing its contributions.
        let mut last = f32::NAN;
        let mut score = 0.0;
        for_knorm(b, block_pages, rows, dls, bm, |slot, value| {
            if value != last {
                score = leaves.iter().fold(0.0, |sum, leaf| sum + bm25_score(leaf.weight, 1, value));
                last = value;
            }
            work.scratch.scores[slot] = score;
        });
    } else {
        for_knorm(b, block_pages, rows, dls, bm, |slot, value| {
            work.knorm[slot] = value;
            work.scratch.scores[slot] = 0.0;
        });
    }
}

pub(super) fn for_knorm(
    b: usize,
    block_pages: u16,
    rows: &PageMasks,
    dls: &BlockRows<'_>,
    bm: Bm25Params,
    mut apply: impl FnMut(usize, f32),
) {
    let (row_bm, row_slice) = rows.block_slice(b);
    for (pg, mask) in bits_of(u64::from(row_bm)).zip(row_slice) {
        if (block_pages >> pg) & 1 == 0 {
            continue;
        }
        let row_dl = dls.row(pg).unwrap_or(&[]);
        let base = pg * SIFT_OFFMASK_WORDS * 64;
        for (w, &word) in mask.iter().enumerate() {
            for bit in bits_of(word) {
                let off = w * 64 + bit;
                let dl = row_dl.get(off).copied().unwrap_or(0);
                apply(base + off, bm.knorm(dl));
            }
        }
    }
}

pub(super) fn score_document(
    doc: &Document,
    leaves: &mut [LeafSpec],
    phrases: &[PhraseSpec],
    bm: Bm25Params,
    bmf: &[Bm25Params],
    fscored: bool,
) -> Result<f32, SiftError> {
    let kn = bm.knorm(doc.len());
    let mut score = 0.0_f32;
    for leaf in leaves.iter_mut() {
        if let Some(pi) = leaf.phrase
            && !doc.has(&phrases[pi].phrase)
        {
            continue;
        }
        let lkn = if leaf.field != 0 && fscored && usize::from(leaf.field) <= bmf.len() {
            bmf[usize::from(leaf.field - 1)].knorm(doc.field_len(leaf.field))
        } else {
            kn
        };
        let tf = match &mut leaf.kind {
            LeafKind::Word { word, field, .. } => doc.tf(word, *field),
            LeafKind::ExactTerm { encoded, field } => {
                let prefix = if *field != 0 { &encoded[2..] } else { &encoded[1..] };
                let mut w = Words::prefix(prefix, *field)?;
                doc.words_max_tf(&mut w)?
            }
            LeafKind::Words(words) => doc.words_max_tf(words)?,
        };
        if tf > 0 {
            score += bm25_score(leaf.weight, tf, lkn);
        }
    }
    Ok(score)
}
