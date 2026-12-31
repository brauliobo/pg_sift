use core::fmt;
use core::ops::Range;
use std::rc::Rc;

use sift_abi::engine::CSiftSegEntry;
use sift_bm25::SIFT_SB_SHIFT;
use sift_bm25::analyze::{Analyzer, AnalyzerConfig};
use sift_bm25::query::{QKind, QNode, Query, QueryLimits, read_query};
use sift_bm25::read::{Search, SearchOptions, Segment, SegmentMeta, StoredLiveness, Verify};
use sift_bm25::segment::masks::rows_of;
use sift_host::SiftError;
use sift_page::PageSource;

use crate::facets::{Matches, check_budget};

/// A group in a group takes up to 6 KB of stack, and a thread of an application may have 256 KB.
const LIMITS: QueryLimits = QueryLimits { max_depth: 32, ..QueryLimits::DEFAULT };
/// Terms a prefix or a pattern may stand for and still be read side by side.
const MAX_EXPANSIONS: usize = 512;
/// Documents of the terms of a query from which threads save more time than they cost.
const PARALLEL_POSTINGS: u64 = 100_000;

type Meta = Rc<SegmentMeta>;

/// The documents of a table that match all of some queries.
pub struct TableSearch<S: PageSource> {
    search: Search<'static, S, Meta, StoredLiveness<S, Meta>, Rc<Analyzer>>,
    has_phrase: bool,
}

impl<S: PageSource> fmt::Debug for TableSearch<S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.search.fmt(f)
    }
}

fn has_phrase(node: &QNode) -> bool {
    node.kind == QKind::Phrase || node.children.iter().any(has_phrase)
}

impl<S: PageSource + Clone> TableSearch<S> {
    /// `budget` is the memory for the documents of a pattern with many terms.
    pub fn new(
        pages: &S,
        segments: &[CSiftSegEntry],
        queries: &[&[u8]],
        analyzer: AnalyzerConfig,
        budget: usize,
    ) -> Result<Self, SiftError> {
        let analyzer = Rc::new(Analyzer::new(analyzer));
        let queries = queries.iter().map(|text| read_query(text, &analyzer, &LIMITS)).collect::<Result<Vec<_>, _>>()?;
        let open = |entry| {
            let meta = Rc::new(SegmentMeta::open(pages.clone(), entry)?);
            let live = StoredLiveness::new(pages.clone(), Rc::clone(&meta), entry)?;
            Ok((Segment::new(pages.clone(), meta)?, live))
        };
        let segments = segments.iter().map(open).collect::<Result<Vec<_>, SiftError>>()?;
        let options = SearchOptions { max_expansions: MAX_EXPANSIONS, budget, filter: None };
        let has_phrase = queries.iter().any(|Query { root, .. }| has_phrase(root));
        Ok(Self { search: Search::new(segments, &queries, analyzer, &options)?, has_phrase })
    }

    /// Whether threads count faster. Without a phrase, whose positions are decoded, a count is quick. No thread but that of the
    /// connection can read a text.
    pub fn counts_faster_in_parallel(&self) -> bool {
        self.has_phrase && self.search.is_decided() && self.search.postings() >= PARALLEL_POSTINGS
    }

    pub fn count(&mut self, superblocks: Range<u32>, texts: &mut dyn Verify) -> Result<u64, SiftError> {
        self.search.count(superblocks, texts)
    }

    /// All matches, for facets, in at most `budget` bytes.
    pub fn matches(mut self, texts: &mut dyn Verify, budget: usize) -> Result<Matches, SiftError> {
        let (mut matches, mut from) = (Matches::default(), 0);
        while let Some((sb, rows)) = self.search.next_verified(from, texts)? {
            rows.iter().for_each(|(page, rows)| matches.add(sb << SIFT_SB_SHIFT | u32::from(page), rows[0] as u32));
            check_budget(matches.memory(), budget)?;
            from = sb + 1;
        }
        Ok(matches)
    }
}

/// The matches of a table one by one, by ascending key. No page stays pinned between two of them.
#[derive(Debug)]
pub struct MatchList<S: PageSource> {
    search: TableSearch<S>,
    /// The keys of a superblock, and whether a document matches only if its text does.
    found: Vec<(u64, bool)>,
    at: usize,
    next_superblock: Option<u32>,
}

impl<S: PageSource + Clone> MatchList<S> {
    pub const fn new(search: TableSearch<S>) -> Self {
        Self { search, found: Vec::new(), at: 0, next_superblock: Some(0) }
    }

    pub fn next(&mut self, texts: &mut dyn Verify) -> Result<Option<u64>, SiftError> {
        loop {
            while let Some(&(key, open)) = self.found.get(self.at) {
                self.at += 1;
                if !open || texts.row(key, &mut |text| self.search.search.confirms(text))? {
                    return Ok(Some(key));
                }
            }
            if !self.load()? {
                return Ok(None);
            }
        }
    }

    fn load(&mut self) -> Result<bool, SiftError> {
        self.found.clear();
        self.at = 0;
        let Some(from) = self.next_superblock else { return Ok(false) };
        let search = &mut self.search.search;
        let found = search.next(from)?;
        self.next_superblock = found.as_ref().and_then(|found| found.sb.checked_add(1));
        if let Some(found) = found {
            for (page, rows) in found.rows.iter() {
                let block = u64::from(found.sb) << SIFT_SB_SHIFT | u64::from(page);
                let open = found.open.page(page).copied().unwrap_or_default();
                let key = |row| (block << 16 | (row as u64 + 1), open[row / 64] >> (row % 64) & 1 != 0);
                self.found.extend(rows_of(rows).map(key));
            }
        }
        search.release();
        Ok(!self.found.is_empty())
    }
}
