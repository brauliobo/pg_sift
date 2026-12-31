//! Temporary: how the C half of the extension searches a table, over the pages of its cache. It goes when the cursors and the cache are Rust.

use core::cell::UnsafeCell;
use core::ffi::{c_char, c_int};
use core::ptr::{NonNull, null};
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::rc::Rc;

use sift_abi::engine::CSiftSegEntry;
use sift_bm25::analyze::{AnalyzerConfig, Stemmer};
use sift_bm25::read::Verify;
use sift_host::{BlockNo, SiftError};
use sift_page::{Fork, PageAt, PageBytes, PageId, PageSource, PinnedPage};

use super::{ChunkBlobs, Connection, Failure, Store, slice_at, text_at};
use crate::facets::Matches;
use crate::search::{MatchList, TableSearch};
use crate::store::{PageStore, damaged};

/// Superblocks that a thread counts before it asks for more.
const MORSEL: u32 = 4;
/// Pages kept in memory while `sift_facets` evaluates its query.
const FACET_QUERY_CACHE: usize = 8 << 20;

/// `SqVtab` of `sqlite/vtab.h`.
#[repr(C)]
#[derive(Debug)]
struct Table {
    _opaque: UnsafeCell<[u8; 0]>,
}

/// `SqQuery` of `sqlite/vtab.h`.
#[repr(C)]
#[derive(Debug)]
pub struct QueryText {
    text: *const u8,
    len: c_int,
}

impl QueryText {
    pub(super) const EMPTY: Self = Self { text: null(), len: 0 };
}

/// `SqSearchCall` of `sqlite/vtab.h`. Only C makes one: what it points to is there and does not change during the call.
#[repr(C)]
#[derive(Debug)]
pub struct SearchCall<'c> {
    table: Option<&'c Table>,
    store: Option<&'c Store>,
    segments: *const CSiftSegEntry,
    segment_count: usize,
    queries: *const QueryText,
    query_count: usize,
    name: *const c_char,
    stemmer: *const c_char,
    fields: *const c_char,
    pub(super) budget: usize,
    blocks: u32,
    parallel: c_int,
    prefix_len: c_int,
    case_fold: bool,
    accent_fold: bool,
    keyword: bool,
}

unsafe extern "C" {
    fn sq_page_pin(store: &Store, block: u32, failure: &mut Failure) -> Option<NonNull<PageBytes>>;
    fn sq_page_unpin(store: &Store, page: NonNull<PageBytes>);
    fn sq_row_text(table: &Table, key: u64, text: NonNull<u8>, room: usize, failure: &mut Failure) -> usize;
}

/// The pages of a table, through the cache of its store.
#[derive(Clone, Debug)]
struct CachePages<'c> {
    store: &'c Store,
    name: Rc<str>,
    blocks: u32,
}

/// A page of the cache, which stays in its place until this is dropped.
#[derive(Debug)]
struct CachePage<'c> {
    store: &'c Store,
    page: NonNull<PageBytes>,
}

impl PinnedPage for CachePage<'_> {
    type Bytes<'p>
        = &'p PageBytes
    where
        Self: 'p;

    fn read(&self) -> Result<&PageBytes, SiftError> {
        // SAFETY: the page is pinned, and nothing writes to it while a search runs.
        Ok(unsafe { self.page.as_ref() })
    }
}

impl Drop for CachePage<'_> {
    fn drop(&mut self) {
        // SAFETY: the page was pinned once by `pin`.
        unsafe { sq_page_unpin(self.store, self.page) };
    }
}

impl<'c> PageSource for CachePages<'c> {
    type Page = CachePage<'c>;

    fn blocks(&self, _: Fork) -> Result<u32, SiftError> {
        Ok(self.blocks)
    }

    fn pin(&self, at: PageAt) -> Result<CachePage<'c>, SiftError> {
        let mut failure = Failure::NONE;
        // SAFETY: `store` is valid for `'c`, and `sq_page_pin` returns a pinned page or sets `failure`.
        let page = unsafe { sq_page_pin(self.store, at.block.as_u32(), &mut failure) };
        page.map(|page| CachePage { store: self.store, page }).ok_or_else(|| failure.error())
    }

    fn prefetch(&self, _: Fork, _: &[BlockNo]) -> Result<(), SiftError> {
        Ok(())
    }

    fn misses(&self) -> u64 {
        0
    }

    fn refuse(&self, at: Option<PageAt>, expected: PageId, found: SiftError) -> SiftError {
        damaged(&self.name, at, expected, &found)
    }
}

/// The texts of the rows of a table.
#[derive(Debug)]
struct Texts<'c> {
    table: &'c Table,
    text: Vec<u8>,
}

impl Verify for Texts<'_> {
    fn row(&mut self, key: u64, matches: &mut dyn FnMut(&[u8]) -> Result<bool, SiftError>) -> Result<bool, SiftError> {
        loop {
            let (mut failure, room) = (Failure::NONE, self.text.len());
            let dst = NonNull::new(self.text.as_mut_ptr()).unwrap_or(NonNull::dangling());
            // SAFETY: the function writes at most `room` bytes.
            let len = unsafe { sq_row_text(self.table, key, dst, room, &mut failure) };
            failure.check()?;
            match self.text.get(..len) {
                Some(text) => return matches(text),
                None => self.text.resize(len, 0),
            }
        }
    }
}

impl<'c> SearchCall<'c> {
    pub(super) const EMPTY: Self = Self {
        table: None,
        store: None,
        segments: null(),
        segment_count: 0,
        queries: null(),
        query_count: 0,
        name: null(),
        stemmer: null(),
        fields: null(),
        budget: 0,
        blocks: 0,
        parallel: 0,
        prefix_len: 0,
        case_fold: false,
        accent_fold: false,
        keyword: false,
    };

    fn with_inputs<T>(
        &self,
        run: impl FnOnce(&[CSiftSegEntry], &[&[u8]], String, AnalyzerConfig) -> Result<T, SiftError>,
    ) -> Result<T, SiftError> {
        // SAFETY: the promise of `SearchCall`; the names end with a zero.
        let (segments, queries, name, stemmer, fields) = unsafe {
            let queries = slice_at(self.queries, self.query_count).iter();
            let queries = queries.map(|query| slice_at(query.text, usize::try_from(query.len).unwrap_or(0)));
            let segments = slice_at(self.segments, self.segment_count);
            (segments, queries.collect::<Vec<_>>(), text_at(self.name), text_at(self.stemmer), text_at(self.fields))
        };
        let stemmer = Stemmer::builtin(stemmer.as_bytes());
        let stemmer = stemmer.ok_or_else(|| SiftError::invariant("a stemmer that this build does not have"))?;
        let mut analyzer = AnalyzerConfig::new(self.case_fold, self.accent_fold, stemmer);
        analyzer.prefix_len = self.prefix_len as u8;
        analyzer.fields = fields.split(',').filter(|name| !name.is_empty()).map(str::to_owned).collect();
        analyzer.keyword = self.keyword;
        run(segments, &queries, name, analyzer)
    }

    fn open(&self) -> Result<TableSearch<CachePages<'c>>, SiftError> {
        let store = self.store.ok_or_else(|| SiftError::invariant("missing store"))?;
        self.with_inputs(|segments, queries, name, analyzer| {
            let pages = CachePages { store, name: name.into(), blocks: self.blocks };
            TableSearch::new(&pages, segments, queries, analyzer, self.budget)
        })
    }

    fn texts(&self) -> Result<Texts<'c>, SiftError> {
        let table = self.table.ok_or_else(|| SiftError::invariant("missing table"))?;
        Ok(Texts { table, text: Vec::new() })
    }

    fn count(&self) -> Result<u64, SiftError> {
        let mut search = self.open()?;
        if self.parallel >= 2 && search.counts_faster_in_parallel() {
            return Ok(u64::MAX);
        }
        search.count(0..u32::MAX, &mut self.texts()?)
    }

    /// Counts superblocks that no other thread has taken from `next`, up to `end`.
    fn count_part(&self, next: &AtomicU32, end: u32) -> Result<u64, SiftError> {
        let (mut search, mut texts, mut count) = (self.open()?, self.texts()?, 0);
        loop {
            let start = next.fetch_add(MORSEL, Ordering::Relaxed);
            if start >= end {
                return Ok(count);
            }
            count += search.count(start..start.saturating_add(MORSEL), &mut texts)?;
        }
    }

    /// The matches for a facet, within the budget of the call.
    pub(super) fn matches(
        &self,
        connection: Connection<'_>,
        schema: &str,
        chunk_bytes: usize,
    ) -> Result<Matches, SiftError> {
        self.with_inputs(|segments, queries, name, analyzer| {
            let store = PageStore::new(ChunkBlobs::new(connection, schema, &name)?, chunk_bytes, FACET_QUERY_CACHE);
            store.set_blocks(self.blocks);
            TableSearch::new(&&store, segments, queries, analyzer, self.budget)?
                .matches(&mut self.texts()?, self.budget)
        })
    }
}

/// `SqSearch` of `sqlite/vtab.h`: a match list that a cursor keeps between its calls.
#[derive(Debug)]
pub struct OpenSearch {
    matches: MatchList<CachePages<'static>>,
    texts: Texts<'static>,
}

/// Opens (`call` is `Some`), advances (`call` is `None`, `failure` is `Some`), or closes (`failure` is `None`) a cursor search.
/// Returns the next match key when advancing, or 0 at end / error / open / close.
#[unsafe(no_mangle)]
pub extern "C" fn sq_search_cursor(
    slot: &mut Option<Box<OpenSearch>>,
    call: Option<&SearchCall<'static>>,
    failure: Option<&mut Failure>,
) -> u64 {
    let Some(failure) = failure else {
        *slot = None;
        return 0;
    };
    if let Some(call) = call {
        *slot = failure
            .of(call.open().and_then(|s| Ok(OpenSearch { matches: MatchList::new(s), texts: call.texts()? })))
            .map(Box::new);
        return 0;
    }
    let Some(search) = slot.as_deref_mut() else { return 0 };
    failure.of(search.matches.next(&mut search.texts)).flatten().unwrap_or(0)
}

/// Counts matches in one thread (`next` is `None`, returning `u64::MAX` when C should run in parallel),
/// or as a parallel worker (`next` and `count` are `Some`).
#[unsafe(no_mangle)]
pub extern "C" fn sq_search_count(
    call: &SearchCall<'_>,
    next: Option<&AtomicU32>,
    end: u32,
    count: Option<&AtomicU64>,
    failure: &mut Failure,
) -> u64 {
    if let (Some(next), Some(count)) = (next, count) {
        count.fetch_add(failure.of(call.count_part(next, end)).unwrap_or(0), Ordering::Relaxed);
        0
    } else {
        failure.of(call.count()).unwrap_or(0)
    }
}
