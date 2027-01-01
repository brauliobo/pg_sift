//! Queries over the segments of an index and its live segment.
//!
//! A query holds the index shared from its first look to its last read. One that finds that a drain has published the rows it
//! read from the queue starts again. A top-k asks the table which of its keys still exist and ranks further for those that do not:
//! rows removed without a trigger (TRUNCATE, a cascade) do not shorten a LIMIT.
use std::cell::RefCell;
use std::sync::Arc;

use sift_bm25::analyze::Analyzer;
use sift_bm25::query::{QueryLimits, read_query};
use sift_bm25::read::{
    Filter, RankOptions, RankVerify, Ranked, Scoring, Search, SearchOptions, Segment, SegmentMeta, Verdict, Verify,
};
use sift_host::{SiftError, SiftErrorKind};

use crate::documents::{DocId, Key, contains};
use crate::index::{Index, State};
use crate::live::{self, Live};
use crate::places::{Dead, Places, document, documents};
use crate::store::{Mapped, Pages};
use crate::table::Table;

const TRIES: usize = 8;
/// Terms a prefix or a pattern may stand for and still be read side by side, and the bytes for the documents of one with more.
const MAX_EXPANSIONS: usize = 512;
const WIDE_BUDGET: usize = 4 << 20;
/// A level of nesting takes up to 6 KB of the 292 KB that MariaDB gives a connection for its stack.
const LIMITS: QueryLimits = QueryLimits { max_depth: 32, ..QueryLimits::DEFAULT };

#[derive(Copy, Clone, Debug, PartialEq)]
pub struct Hit {
    pub key: Key,
    pub score: f32,
}

/// A query. `table` is `None` for an index that is fed by hand.
pub struct Query<'a> {
    pub index: &'a Index,
    pub text: &'a [u8],
    /// The keys that may be returned, ascending.
    pub filter: Option<&'a [Key]>,
    pub table: Option<&'a mut dyn Table>,
}

/// What a query looks at.
struct View<'a> {
    state: &'a State,
    live: Option<&'a Live>,
    /// Documents above this one are in the live segment.
    last_drained: DocId,
}

impl View<'_> {
    fn key(&self, doc: DocId) -> Result<Key, SiftError> {
        match self.live {
            Some(live) if doc > self.last_drained => live.key(doc),
            _ => self.state.documents.key(doc),
        }
    }

    fn segments(&self) -> Vec<Arc<Mapped>> {
        let live = self.live.into_iter().flat_map(Live::segments);
        self.state.segments.iter().chain(live).cloned().collect()
    }

    fn places<'d>(&self, docs: &'d [DocId]) -> Places<'d> {
        Places { docs, docs_per_page: self.state.manifest.docs_per_page }
    }

    /// The documents of the keys of a filter, ascending.
    fn documents_of(&self, keys: &[Key]) -> Vec<DocId> {
        let mut docs: Vec<_> = keys.iter().filter_map(|&key| self.state.documents.live_document(key)).collect();
        if let Some(live) = self.live {
            if keys.len() * 8 < live.len() {
                docs.extend(keys.iter().filter_map(|&key| live.live_document(key)));
            } else {
                let allowed =
                    live.documents().filter(|(key, doc)| contains(keys, *key) && !contains(live.dead(), *doc));
                docs.extend(allowed.map(|(_, doc)| doc));
            }
        }
        docs.sort_unstable();
        docs
    }
}

type Rows<'t> = Option<&'t mut dyn Table>;
type Found<'a> = Search<'a, Pages<'a>, &'a SegmentMeta, Dead<'a, 2>, &'a Analyzer>;

/// Shows the texts of the documents that the index cannot decide.
struct Texts<'a, 't> {
    view: &'a View<'a>,
    table: &'a RefCell<Rows<'t>>,
}

impl Texts<'_, '_> {
    fn check(
        &mut self,
        key: u64,
        matches: &mut dyn FnMut(&[u8]) -> Result<bool, SiftError>,
    ) -> Result<bool, SiftError> {
        let doc = document(key, self.view.state.manifest.docs_per_page);
        text_of(self.view, &mut self.table.borrow_mut(), doc)?.map_or(Ok(false), |text| matches(&text))
    }
}

impl Verify for Texts<'_, '_> {
    fn row(&mut self, key: u64, matches: &mut dyn FnMut(&[u8]) -> Result<bool, SiftError>) -> Result<bool, SiftError> {
        self.check(key, matches)
    }
}

impl RankVerify for Texts<'_, '_> {
    fn row(
        &mut self,
        key: u64,
        text: Option<&mut dyn FnMut(&[u8]) -> Result<bool, SiftError>>,
    ) -> Result<Verdict, SiftError> {
        let kept = match text {
            Some(matches) => self.check(key, matches)?,
            None => true,
        };
        Ok(if kept { Verdict::Keep(key) } else { Verdict::Reject })
    }
}

/// Damage in a segment, with the name of its index.
fn named(index: &Index, why: SiftError) -> SiftError {
    match why.kind() {
        SiftErrorKind::CorruptIndex { msg } | SiftErrorKind::CorruptData { msg } => {
            SiftError::corrupt_index(format!("sift index \"{}\" is corrupted: {msg}", index.name))
        }
        _ => why,
    }
}

/// The text of a document, for a phrase the index cannot decide.
fn text_of(view: &View<'_>, table: &mut Rows<'_>, doc: DocId) -> Result<Option<Vec<u8>>, SiftError> {
    if let Some(live) = view.live.filter(|_| doc > view.last_drained) {
        return live.text(doc).map(|text| Some(text.to_vec()));
    }
    let Some(table) = table else {
        return Err(SiftError::invalid(
            "sift: this phrase needs the text of the row, which a call without the table cannot read",
        ));
    };
    Ok(table.texts(&[view.state.documents.key(doc)?])?.pop().flatten())
}

/// A segment to search, and the documents in it that do not count.
fn part<'a>(
    view: &View<'a>,
    segment: &'a Mapped,
) -> Result<(Segment<Pages<'a>, &'a SegmentMeta>, Dead<'a, 2>), SiftError> {
    let entry = segment.entry();
    let lists = [view.state.documents.dead(), view.live.map_or(&[][..], Live::dead)];
    let lists = lists.map(|docs| view.places(view.places(docs).within(entry.sb_lo, entry.sb_hi)));
    Ok((Segment::new(segment.pages(), segment.meta()?)?.with_doc_cache(segment.doc_cache()), Dead { lists }))
}

impl Query<'_> {
    /// Runs `body` over a view that agrees with the queue, and the documents of the filter. The search and the check of its hits
    /// use the table, one after the other.
    fn run<T>(
        self,
        body: impl Fn(&View<'_>, Option<&[DocId]>, &RefCell<Rows<'_>>) -> Result<T, SiftError>,
    ) -> Result<T, SiftError> {
        let Self { index, filter, table, .. } = self;
        let table = RefCell::new(table);
        for _ in 0..TRIES {
            let live = match &mut *table.borrow_mut() {
                Some(table) if index.fresh => live::current(index, &mut **table)?,
                _ => None,
            };
            let state = index.read()?;
            let (drained, epoch) = (state.manifest.drained, state.epoch);
            if live.as_ref().is_some_and(|live| !live.is_over(drained, epoch)) {
                continue;
            }
            let view = View { state: &state, live: live.as_deref(), last_drained: drained + state.manifest.doc_base };
            let only = filter.map(|keys| view.documents_of(keys));
            return body(&view, only.as_deref(), &table);
        }
        Err(SiftError::invalid(format!("sift: index \"{}\" kept changing while the query ran", index.name)))
    }

    fn with_parts<T>(
        self,
        body: impl for<'a> Fn(
            &'a View<'a>,
            &[sift_bm25::query::Query],
            &'a Analyzer,
            &SearchOptions<'a>,
            Vec<(Segment<Pages<'a>, &'a SegmentMeta>, Dead<'a, 2>)>,
            &'a RefCell<Rows<'_>>,
        ) -> Result<T, SiftError>,
    ) -> Result<T, SiftError> {
        let (index, analyzer) = (self.index, self.index.recipe.analyzer());
        let query = [read_query(self.text, &analyzer, &LIMITS)?];
        self.run(|view, only, table| {
            let only = only.map(|docs| view.places(docs));
            let filter = only.as_ref().map(|only| only as &dyn Filter);
            let options = SearchOptions { max_expansions: MAX_EXPANSIONS, budget: WIDE_BUDGET, filter };
            let segments = view.segments();
            let parts = segments.iter().map(|segment| part(view, segment)).collect::<Result<Vec<_>, _>>();
            parts.and_then(|parts| body(view, &query, &analyzer, &options, parts, table)).map_err(|e| named(index, e))
        })
    }

    /// `run` for all matches.
    fn search<T>(
        self,
        body: impl Fn(&View<'_>, &mut Found<'_>, &mut Texts<'_, '_>) -> Result<T, SiftError>,
    ) -> Result<T, SiftError> {
        self.with_parts(|view, query, analyzer, options, parts, table| {
            let mut search = Search::new(parts, query, analyzer, options)?;
            body(view, &mut search, &mut Texts { view, table })
        })
    }

    pub fn count(self) -> Result<i64, SiftError> {
        self.search(|_, search, texts| search.count(0..u32::MAX, texts).map(u64::cast_signed))
    }

    /// The keys of all matches, in the order of their documents.
    pub fn keys(self) -> Result<Vec<Key>, SiftError> {
        self.search(|view, search, texts| {
            let (mut keys, mut at, mut from) = (Vec::new(), 0, 0);
            while let Some((sb, rows)) = search.next_verified(from, texts)? {
                for doc in documents(sb, rows, view.state.manifest.docs_per_page) {
                    keys.push(match view.live {
                        Some(live) if doc > view.last_drained => live.key(doc)?,
                        _ => view.state.documents.key_from(&mut at, doc)?,
                    });
                }
                from = sb + 1;
            }
            Ok(keys)
        })
    }

    /// The best `k` matches whose rows exist, best first.
    pub fn best(self, k: usize) -> Result<Vec<Hit>, SiftError> {
        let (recheck, scoring) = (self.index.recheck, Scoring { k1: self.index.recipe.k1, b: self.index.recipe.b });
        if k == 0 {
            read_query(self.text, &self.index.recipe.analyzer(), &LIMITS)?;
            return Ok(Vec::new());
        }
        self.with_parts(|view, query, analyzer, search, parts, table| {
            let options = RankOptions { search: *search, scoring, limit: Some(k as u64), with_ties: false };
            let mut ranked = Ranked::new(parts, query, analyzer, &options)?;
            let mut texts = Texts { view, table };
            let dpp = view.state.manifest.docs_per_page;
            let mut hits = Vec::with_capacity(k);
            let mut batch_keys = Vec::with_capacity(k);
            let mut batch_scores = Vec::with_capacity(k);
            while hits.len() < k {
                let need = k - hits.len();
                batch_keys.clear();
                batch_scores.clear();
                for _ in 0..need {
                    let Some(hit) = ranked.next(&mut texts)? else { break };
                    let doc = document(hit.key, dpp);
                    batch_keys.push(view.key(doc)?);
                    batch_scores.push(hit.score);
                }
                if batch_keys.is_empty() {
                    break;
                }
                let exist = match &mut *table.borrow_mut() {
                    Some(table) if recheck => table.exist(&batch_keys)?,
                    _ => vec![true; batch_keys.len()],
                };
                let found = batch_keys.iter().zip(&batch_scores).zip(exist).filter(|(_, exists)| *exists);
                hits.extend(found.map(|((&key, &score), _)| Hit { key, score }));
                if batch_keys.len() < need {
                    break;
                }
            }
            Ok(hits)
        })
    }
}
