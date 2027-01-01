use core::cmp::Reverse;
use core::fmt;
use core::ops::Range;
use std::collections::BinaryHeap;
use std::sync::{Arc, OnceLock};

use sift_abi::engine::CSiftSegEntry;
use sift_bm25::SIFT_SB_SHIFT;
use sift_bm25::analyze::{Analyzer, AnalyzerConfig};
use sift_bm25::query::{QKind, QNode, Query, QueryLimits, read_query};
use sift_bm25::read::{
    Liveness, RankOptions, Ranked, Scoring, Search, SearchOptions, Segment, SegmentMeta, StoredLiveness, Verify,
};
use sift_bm25::segment::masks::{pages_of, rows_of};
use sift_host::SiftError;
use sift_page::PageSource;

use crate::facets::{Matches, check_budget};

/// A group in a group takes up to 6 KB of stack, and a thread of an application may have 256 KB.
const LIMITS: QueryLimits = QueryLimits { max_depth: 32, ..QueryLimits::DEFAULT };
/// Terms a prefix or a pattern may stand for and still be read side by side.
const MAX_EXPANSIONS: usize = 512;
/// Documents of the terms of a query from which threads save more time than they cost.
pub(crate) const PARALLEL_POSTINGS: u64 = 100_000;

type Meta = Arc<SegmentMeta>;

#[derive(Debug, Default)]
pub struct QueryCache {
    content: [u64; 2],
    bytes: usize,
    analyzer: OnceLock<Arc<Analyzer>>,
    directory: OnceLock<Vec<Meta>>,
}

impl QueryCache {
    pub fn prepare(&mut self, content: [u64; 2], bytes: usize) {
        if self.content != content || self.bytes != bytes {
            self.directory.take();
            self.content = content;
            self.bytes = bytes;
        }
    }
}

/// The documents of a table that match all of some queries.
pub struct TableSearch<S: PageSource> {
    search: Search<'static, S, Meta, StoredLiveness<S, Meta>, Arc<Analyzer>>,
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

pub type Ranking<S> = Ranked<'static, S, Meta, StoredLiveness<S, Meta>, Arc<Analyzer>>;

#[derive(Debug)]
pub struct TableQuery<S: PageSource> {
    segments: Vec<Part<S>>,
    queries: Vec<Query>,
    analyzer: Arc<Analyzer>,
    options: SearchOptions<'static>,
}

impl<S: PageSource + Clone> TableQuery<S> {
    /// `budget` is the memory for the documents of a pattern with many terms.
    pub fn new(
        pages: &S,
        segments: &[CSiftSegEntry],
        queries: &[&[u8]],
        cache: &QueryCache,
        config: impl FnOnce() -> Result<AnalyzerConfig, SiftError>,
        budget: usize,
    ) -> Result<Self, SiftError> {
        let analyzer = match cache.analyzer.get() {
            Some(value) => Arc::clone(value),
            None => {
                let config = config()?;
                Arc::clone(cache.analyzer.get_or_init(|| Arc::new(Analyzer::new(config))))
            }
        };
        let queries = queries.iter().map(|text| read_query(text, &analyzer, &LIMITS)).collect::<Result<Vec<_>, _>>()?;
        let directory = cache.directory.get();
        let mut opened = Vec::new();
        let open = |(i, entry): (usize, &CSiftSegEntry)| {
            let meta = match directory {
                Some(entries) => Arc::clone(&entries[i]),
                None => {
                    let meta = Arc::new(SegmentMeta::open(pages.clone(), entry)?);
                    opened.push(Arc::clone(&meta));
                    meta
                }
            };
            let live = StoredLiveness::new(pages.clone(), Arc::clone(&meta), entry)?;
            Ok((Segment::new(pages.clone(), meta)?, live))
        };
        let segments = segments.iter().enumerate().map(open).collect::<Result<Vec<_>, SiftError>>()?;
        if directory.is_none() && opened.iter().map(|m| m.memory()).sum::<usize>() <= cache.bytes {
            cache.directory.get_or_init(|| opened);
        }
        let options = SearchOptions { max_expansions: MAX_EXPANSIONS, budget, filter: None };
        Ok(Self { segments, queries, analyzer, options })
    }

    pub fn rank(self, scoring: Scoring, limit: Option<u64>) -> Result<Ranking<S>, SiftError> {
        let options = RankOptions { search: self.options, scoring, limit, with_ties: false };
        Ranked::new(self.segments, &self.queries, self.analyzer, &options)
    }

    pub fn documents(self) -> Documents<S> {
        let heads = self.segments.iter().enumerate().map(|(i, (seg, _))| Reverse((seg.meta().header.sb_lo, i)));
        Documents { heads: heads.collect(), segments: self.segments, keys: Vec::new() }
    }

    pub fn search(self) -> Result<TableSearch<S>, SiftError> {
        let has_phrase = self.queries.iter().any(|query| has_phrase(&query.root));
        let search = Search::new(self.segments, &self.queries, self.analyzer, &self.options)?;
        Ok(TableSearch { search, has_phrase })
    }
}

impl<S: PageSource + Clone> TableSearch<S> {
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

type Part<S> = (Segment<S, Meta>, StoredLiveness<S, Meta>);

/// A deep integrity check must see duplicate keys in different segments.
#[derive(Debug)]
pub struct Documents<S: PageSource> {
    segments: Vec<Part<S>>,
    heads: BinaryHeap<Reverse<(u32, usize)>>,
    keys: Vec<u64>,
}

impl<S: PageSource + Clone> Documents<S> {
    pub fn next_key(&mut self) -> Result<Option<u64>, SiftError> {
        while self.keys.is_empty() {
            let Some(&Reverse((sb, _))) = self.heads.peek() else { return Ok(None) };
            while self.heads.peek().is_some_and(|Reverse((next, _))| *next == sb) {
                let Some(Reverse((_, i))) = self.heads.pop() else { break };
                let (segment, live) = &mut self.segments[i];
                let Some(docs) = segment.docs_from(sb)? else {
                    segment.release();
                    continue;
                };
                if docs.sb != sb {
                    self.heads.push(Reverse((docs.sb, i)));
                } else {
                    let mut rows = docs.rows().to_vec();
                    if !live.is_clean(sb)? {
                        live.retain(sb, docs.pages(), &mut rows)?;
                    }
                    for (page, mask) in pages_of(*docs.pages()).zip(&rows) {
                        let block = u64::from(sb) << SIFT_SB_SHIFT | page as u64;
                        self.keys.extend(rows_of(mask).map(|row| block << 16 | (row as u64 + 1)));
                    }
                    if sb < segment.meta().header.sb_hi {
                        self.heads.push(Reverse((sb + 1, i)));
                    }
                }
                segment.release();
                live.release();
            }
            self.keys.sort_unstable_by(|a, b| b.cmp(a));
        }
        Ok(self.keys.pop())
    }
}
