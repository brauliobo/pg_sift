use core::fmt;
use core::ops::{Deref, Range};

use sift_host::SiftError;
use sift_page::PageSource;

use super::cursor::{Cursor, Opening};
use super::liveness::Liveness;
use super::meta::SegmentMeta;
use super::segment::Segment;
use crate::SIFT_SB_SHIFT;
use crate::analyze::Analyzer;
use crate::query::{Document, Node, Query};
use crate::segment::masks::{OffsetMask, PageMask, PageMasks, PageUnion, bits_of, pages_of};

/// Terms that all words of a query together may be expanded to and still be read side by side.
pub(super) const MAX_OPEN_TERMS: usize = 65_536;

/// The documents that a search may find, from outside the query.
pub trait Filter {
    /// The first superblock at or after `sb` with allowed documents. Asked before anything is read there.
    fn next(&self, sb: u32) -> Option<u32>;

    /// Clears the documents that are not allowed in `rows`, the masks of the pages set in `pages`, in page order.
    fn retain(&self, sb: u32, pages: &PageMask, rows: &mut [OffsetMask]) -> Result<(), SiftError>;
}

/// The host's word on a document that the index alone cannot decide.
pub trait Verify {
    /// Whether the document counts. The host shows its text to `matches`; a document that is gone does not count.
    fn row(&mut self, key: u64, matches: &mut dyn FnMut(&[u8]) -> Result<bool, SiftError>) -> Result<bool, SiftError>;
}

#[derive(Copy, Clone)]
pub struct SearchOptions<'o> {
    /// Terms that a prefix or a pattern may stand for and still be read side by side.
    pub max_expansions: usize,
    /// Bytes for the documents of one that stands for more.
    pub budget: usize,
    pub filter: Option<&'o dyn Filter>,
}

impl fmt::Debug for SearchOptions<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { max_expansions, budget, filter } = self;
        f.debug_struct("SearchOptions")
            .field("max_expansions", max_expansions)
            .field("budget", budget)
            .field("filtered", &filter.is_some())
            .finish()
    }
}

/// What a search looks for in one segment.
struct Part<S: PageSource, M, L> {
    segment: Segment<S, M>,
    live: L,
    /// The documents that match, or may match when `sure` is there.
    found: Option<Cursor<S>>,
    /// Those of them that match for sure. Only for a segment that cannot decide the query.
    sure: Option<Option<Cursor<S>>>,
    rows: PageMasks,
    /// Documents of the terms that are open, each counted for its term.
    postings: u64,
}

/// The documents of a superblock that match.
#[derive(Copy, Clone, Debug)]
pub struct Matches<'s> {
    pub sb: u32,
    pub rows: &'s PageMasks,
    /// Those of them that match only if their text does.
    pub open: &'s PageMasks,
}

/// Documents that match all of some queries, in the segments of an index.
pub struct Search<'o, S: PageSource, M, L, A> {
    parts: Vec<Part<S, M, L>>,
    filter: Option<&'o dyn Filter>,
    analyzer: A,
    query: Node,
    postings: u64,
    gathered: PageUnion,
    gathered_open: PageUnion,
    rows: PageMasks,
    open: PageMasks,
}

impl<S: PageSource, M, L, A> fmt::Debug for Search<'_, S, M, L, A> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Search")
            .field("segments", &self.parts.len())
            .field("query", &self.query)
            .finish_non_exhaustive()
    }
}

impl<S: PageSource + Clone, M: Deref<Target = SegmentMeta>, L: Liveness> Part<S, M, L> {
    fn open(
        mut segment: Segment<S, M>,
        live: L,
        query: &Node,
        utf8: bool,
        options: &SearchOptions<'_>,
        expansions: &mut usize,
    ) -> Result<Self, SiftError> {
        let mut opening = Opening {
            segment: &mut segment,
            utf8,
            expansions: *expansions,
            most_expansions: options.max_expansions,
            budget: options.budget,
            undecided: false,
            postings: 0,
        };
        let mut found = opening.open(query, true)?;
        let postings = opening.postings;
        let sure = if opening.undecided { Some(opening.open(query, false)?) } else { None };
        *expansions = opening.expansions;
        found.iter_mut().for_each(Cursor::defer_phrases);
        segment.release();
        Ok(Self { segment, live, found, sure, rows: PageMasks::new(), postings })
    }

    fn seek(&mut self, sb: u32) -> Result<Option<u32>, SiftError> {
        self.found.as_mut().map_or(Ok(None), |found| found.seek(&mut self.segment, sb))
    }

    fn candidate(&mut self, from: u32, counting: bool) -> Result<Option<(u32, Option<u32>)>, SiftError> {
        if counting
            && self.sure.is_none()
            && let Some(term) = self.found.as_mut().and_then(Cursor::single_term)
            && term.has_cheap_bounds()
        {
            return Ok(term.seek(from)?.map(|group| {
                let docs = group.documents();
                (docs.sb, Some(docs.count))
            }));
        }
        Ok(self.seek(from)?.map(|sb| (sb, None)))
    }

    fn count_groups(parts: &mut [Self], sb: u32, groups: &[(usize, u32)]) -> Result<Option<u64>, SiftError> {
        if let [(part, n)] = groups {
            return Ok(parts[*part].live.is_clean(sb)?.then_some(u64::from(*n)));
        }
        let mut words = [0; crate::SIFT_SB_PAGES];
        for &(index, _) in groups {
            let part = &mut parts[index];
            let Some(term) = part.found.as_mut().and_then(Cursor::single_term) else { return Ok(None) };
            let group = term.here();
            let docs = group.documents();
            if docs.width > 8 || !part.live.is_clean(sb)? {
                return Ok(None);
            }
            if docs.width == 4 {
                for (page, row) in pages_of(docs.pages).zip(docs.rows.as_chunks::<4>().0) {
                    words[page] |= u64::from(u32::from_le_bytes(*row));
                }
            } else {
                for (page, row) in docs.pages() {
                    words[page] |= crate::bitmap::ld_upto8(row);
                }
            }
        }
        Ok(Some(sift_simd::bits::bits_count(&words)))
    }

    /// Leaves in `rows` the documents of the superblock the part is at.
    fn collect(&mut self, sb: u32, filter: Option<&dyn Filter>) -> Result<(), SiftError> {
        let Self { live, found, rows, .. } = self;
        let Some(found) = found else {
            rows.clear();
            return Ok(());
        };
        rows.clone_from(found.rows());
        if let Some(filter) = filter {
            rows.edit(|pages, masks| filter.retain(sb, pages, masks))?;
        }
        if !rows.is_empty() && !live.is_clean(sb)? {
            rows.edit(|pages, masks| live.retain(sb, pages, masks))?;
        }
        found.check_phrases(rows)
    }

    /// Takes the documents that match for sure out of `rows`.
    fn leave_open(&mut self, sb: u32) -> Result<(), SiftError> {
        let Some(sure) = &mut self.sure else {
            self.rows.clear();
            return Ok(());
        };
        if let Some(sure) = sure
            && sure.seek(&mut self.segment, sb)? == Some(sb)
        {
            self.rows.subtract(sure.rows());
        }
        Ok(())
    }
}

impl<'o, S, M, L, A> Search<'o, S, M, L, A>
where
    S: PageSource + Clone,
    M: Deref<Target = SegmentMeta>,
    L: Liveness,
    A: Deref<Target = Analyzer>,
{
    /// The queries are analyzed with `analyzer`, which also reads the texts that must be looked at.
    pub fn new(
        segments: impl IntoIterator<Item = (Segment<S, M>, L)>,
        queries: &[Query],
        analyzer: A,
        options: &SearchOptions<'o>,
    ) -> Result<Self, SiftError> {
        let mut queries =
            queries.iter().map(|query| Node::of(&query.root, analyzer.utf8())).collect::<Result<Vec<_>, _>>()?;
        let query = if queries.len() == 1 { queries.pop() } else { Some(Node::And(queries)) }.unwrap_or(Node::All);
        let mut expansions = MAX_OPEN_TERMS;
        let open = |(segment, live)| Part::open(segment, live, &query, analyzer.utf8(), options, &mut expansions);
        let parts = segments.into_iter().map(open).collect::<Result<Vec<_>, _>>()?;
        Ok(Self {
            postings: parts.iter().map(|part| part.postings).sum(),
            parts,
            filter: options.filter,
            analyzer,
            query,
            gathered: PageUnion::default(),
            gathered_open: PageUnion::default(),
            rows: PageMasks::new(),
            open: PageMasks::new(),
        })
    }

    /// Whether no document needs its text.
    pub fn is_decided(&self) -> bool {
        self.parts.iter().all(|part| part.sure.is_none())
    }

    /// The documents of the terms that the search reads side by side, each counted for every term it has.
    pub const fn postings(&self) -> u64 {
        self.postings
    }

    /// Lets go of pinned pages, for a host that keeps none between two calls. The search stays where it is.
    pub fn release(&mut self) {
        for part in &mut self.parts {
            part.segment.release();
            part.live.release();
            part.found.iter_mut().chain(part.sure.iter_mut().flatten()).for_each(Cursor::release);
        }
    }

    /// Whether an open document matches, from its text.
    pub fn confirms(&mut self, text: &[u8]) -> Result<bool, SiftError> {
        Document::read(text, &self.analyzer)?.confirms(&mut self.query)
    }

    /// The first superblock at or after `from` with documents that match or may match.
    pub fn next(&mut self, from: u32) -> Result<Option<Matches<'_>>, SiftError> {
        let found = self.advance(from..u32::MAX, None)?;
        Ok(found.map(|sb| Matches { sb, rows: &self.rows, open: &self.open }))
    }

    /// `next` for the documents that match, after `verify` has decided those the index could not.
    pub fn next_verified(
        &mut self,
        mut from: u32,
        verify: &mut dyn Verify,
    ) -> Result<Option<(u32, &PageMasks)>, SiftError> {
        while let Some(sb) = self.advance(from..u32::MAX, None)? {
            self.verify(sb, verify)?;
            if !self.rows.is_empty() {
                return Ok(Some((sb, &self.rows)));
            }
            from = sb + 1;
        }
        Ok(None)
    }

    fn verify(&mut self, sb: u32, verify: &mut dyn Verify) -> Result<(), SiftError> {
        let Self { analyzer, query, rows, open, .. } = self;
        if !open.is_empty() {
            open.edit(|pages, masks| {
                refused(sb, pages, masks, &mut |key| {
                    verify.row(key, &mut |text| Document::read(text, analyzer)?.confirms(query))
                })
            })?;
            rows.subtract(open);
        }
        Ok(())
    }

    /// Counts the documents that match in these superblocks. A search counts ranges in ascending order.
    pub fn count(&mut self, mut superblocks: Range<u32>, verify: &mut dyn Verify) -> Result<u64, SiftError> {
        let mut count = 0;
        while let Some(sb) = self.advance(superblocks.clone(), Some(&mut count))? {
            self.verify(sb, verify)?;
            count += self.rows.count();
            superblocks.start = sb + 1;
        }
        Ok(count)
    }

    fn advance(&mut self, mut range: Range<u32>, mut count: Option<&mut u64>) -> Result<Option<u32>, SiftError> {
        let mut groups = Vec::new();
        while let Some(mut from) = range.next() {
            if let Some(filter) = self.filter {
                let Some(allowed) = filter.next(from) else { break };
                from = allowed;
            }
            let mut sb = range.end;
            let mut grouped = true;
            groups.clear();
            for (index, part) in self.parts.iter_mut().enumerate() {
                if part.segment.meta().header.sb_lo > sb || part.segment.meta().header.sb_hi < from {
                    continue;
                }
                if let Some((at, n)) = part.candidate(from, count.is_some() && self.filter.is_none())?
                    && at <= sb
                {
                    if at < sb {
                        groups.clear();
                        grouped = true;
                        sb = at;
                    }
                    if let Some(n) = n {
                        groups.push((index, n));
                    } else {
                        grouped = false;
                    }
                }
            }
            if sb >= range.end {
                break;
            }
            if let Some(total) = count.as_deref_mut()
                && grouped
                && let Some(n) = Part::count_groups(&mut self.parts, sb, &groups)?
            {
                *total += n;
            } else if self.filter.is_none_or(|filter| filter.next(sb) == Some(sb)) {
                self.gather(sb)?;
                if !self.rows.is_empty() {
                    return Ok(Some(sb));
                }
            }
            range.start = sb + 1;
        }
        Ok(None)
    }

    fn gather(&mut self, sb: u32) -> Result<(), SiftError> {
        self.gathered.clear();
        self.gathered_open.clear();
        for part in &mut self.parts {
            if (part.segment.meta().header.sb_lo..=part.segment.meta().header.sb_hi).contains(&sb)
                && part.seek(sb)? == Some(sb)
            {
                part.collect(sb, self.filter)?;
                self.gathered.add(&part.rows);
                part.leave_open(sb)?;
                self.gathered_open.add(&part.rows);
            }
        }
        self.gathered.copy_to(&mut self.rows);
        self.gathered_open.copy_to(&mut self.open);
        Ok(())
    }
}

/// Leaves in `masks` the documents that `counts` answers false for.
fn refused(
    sb: u32,
    pages: &PageMask,
    masks: &mut [OffsetMask],
    counts: &mut dyn FnMut(u64) -> Result<bool, SiftError>,
) -> Result<(), SiftError> {
    for (page, mask) in pages_of(*pages).zip(masks) {
        for (at, word) in mask.iter_mut().enumerate() {
            for bit in bits_of(*word) {
                let block = u64::from(sb) << SIFT_SB_SHIFT | page as u64;
                if counts(block << 16 | (at * 64 + bit + 1) as u64)? {
                    *word &= !(1 << bit);
                }
            }
        }
    }
    Ok(())
}
