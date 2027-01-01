//! Temporary: how the C half of the extension searches a table, over the pages of its cache. It goes when the cursors and the cache are Rust.

use core::cell::UnsafeCell;
use core::ffi::{c_char, c_int};
use core::ptr::{NonNull, null};
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::rc::Rc;
use std::sync::Mutex;

use sift_abi::engine::CSiftSegEntry;
use sift_bm25::read::{Hit, RankVerify, RankWork, Scoring, Verdict, Verify};
use sift_host::{BlockNo, SiftError};
use sift_page::{Fork, PageAt, PageBytes, PageId, PageSource, PinnedPage};

use super::{ChunkBlobs, Connection, Failure, Store, slice_at, text_at};
use crate::facets::Matches;
use crate::search::{Documents, MatchList, PARALLEL_POSTINGS, QueryCache, Ranking, TableQuery};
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

/// `SqInv` is a boxed TableState owned by the table.
#[repr(C)]
#[derive(Debug)]
struct Inv {
    _opaque: UnsafeCell<[u8; 0]>,
}

/// `SqQuery` of `sqlite/vtab.h`.
#[repr(C)]
#[derive(Debug)]
pub struct QueryText {
    pub(super) text: *const u8,
    pub(super) len: c_int,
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
    opts: Option<&'c super::Options>,
    pub(super) budget: usize,
    blocks: u32,
    parallel: c_int,
    limit: i64,
    state: Option<NonNull<Inv>>,
}

unsafe extern "C" {
    fn sq_parallel(call: &SearchCall<'_>, work: *const core::ffi::c_void, failure: &mut Failure) -> bool;
    // Every block number yields either an owned pin or a failure. Only unpinning requires its original store.
    safe fn sq_page_pin<'c>(store: &'c Store, block: u32, failure: &mut Failure) -> Option<Pin<'c>>;
    fn sq_page_unpin(store: &Store, page: &PageBytes);
    fn sq_row_text(table: &Table, key: u64, text: NonNull<u8>, room: usize, failure: &mut Failure) -> usize;
}

/// The pages of a table, through the cache of its store.
#[derive(Clone, Debug)]
pub(super) struct CachePages<'c> {
    pub(super) store: &'c Store,
    pub(super) name: Rc<str>,
    pub(super) blocks: u32,
}

#[repr(transparent)]
#[derive(Debug)]
struct Pin<'c>(&'c PageBytes);

/// A page of the cache, which stays in its place until this is dropped.
#[derive(Debug)]
pub(super) struct CachePage<'c> {
    store: &'c Store,
    page: Pin<'c>,
}

impl PinnedPage for CachePage<'_> {
    type Bytes<'p>
        = &'p PageBytes
    where
        Self: 'p;

    fn read(&self) -> Result<&PageBytes, SiftError> {
        Ok(self.page.0)
    }
}

impl Drop for CachePage<'_> {
    fn drop(&mut self) {
        // SAFETY: the pin belongs to this store and no reader can outlive the CachePage.
        unsafe { sq_page_unpin(self.store, self.page.0) };
    }
}

impl<'c> PageSource for CachePages<'c> {
    type Page = CachePage<'c>;

    fn blocks(&self, _: Fork) -> Result<u32, SiftError> {
        Ok(self.blocks)
    }

    fn pin(&self, at: PageAt) -> Result<CachePage<'c>, SiftError> {
        let mut failure = Failure::NONE;
        let page = sq_page_pin(self.store, at.block.as_u32(), &mut failure);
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

impl RankVerify for Texts<'_> {
    fn row(
        &mut self,
        key: u64,
        text: Option<&mut dyn FnMut(&[u8]) -> Result<bool, SiftError>>,
    ) -> Result<Verdict, SiftError> {
        if let Some(matches) = text
            && !Verify::row(self, key, matches)?
        {
            return Ok(Verdict::Reject);
        }
        Ok(Verdict::Keep(key))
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
        opts: None,
        budget: 0,
        blocks: 0,
        parallel: 0,
        limit: 0,
        state: None,
    };

    fn options(&self) -> Result<&super::Options, SiftError> {
        self.opts.ok_or_else(|| SiftError::invariant("missing table options"))
    }

    fn with_inputs<T>(
        &self,
        run: impl FnOnce(&[CSiftSegEntry], &[&[u8]], String, &QueryCache) -> Result<T, SiftError>,
    ) -> Result<T, SiftError> {
        let state = self.state.ok_or_else(|| SiftError::invariant("missing search state"))?;
        // SAFETY: sq_search_call borrows the TableState from sq_inv_op until all workers join. Names end with a zero.
        let (segments, queries, name, state) = unsafe {
            let state = state.cast::<super::write::TableState>().as_ref();
            let queries = slice_at(self.queries, self.query_count).iter();
            let queries = queries.map(|query| slice_at(query.text, usize::try_from(query.len).unwrap_or(0)));
            let segments = slice_at(self.segments, self.segment_count);
            (segments, queries.collect::<Vec<_>>(), text_at(self.name), state)
        };
        run(segments, &queries, name, &state.cache)
    }

    fn open(&self) -> Result<TableQuery<CachePages<'c>>, SiftError> {
        let store = self.store.ok_or_else(|| SiftError::invariant("missing store"))?;
        self.with_inputs(|segments, queries, name, cache| {
            let pages = CachePages { store, name: name.into(), blocks: self.blocks };
            TableQuery::new(&pages, segments, queries, cache, || self.options()?.analyzer(), self.budget)
        })
    }

    fn texts(&self) -> Result<Texts<'c>, SiftError> {
        let table = self.table.ok_or_else(|| SiftError::invariant("missing table"))?;
        Ok(Texts { table, text: Vec::new() })
    }

    fn parallel(&self, work: &Work<'_>) -> Result<bool, SiftError> {
        let mut failure = Failure::NONE;
        // SAFETY: C only passes the shared work back to sq_participate and joins all workers before returning.
        let fits = unsafe { sq_parallel(self, core::ptr::from_ref(work).cast(), &mut failure) };
        failure.check()?;
        Ok(fits)
    }

    fn rank(&self, query: TableQuery<CachePages<'c>>) -> Result<Ranking<CachePages<'c>>, SiftError> {
        let opts = self.options()?;
        query.rank(Scoring { k1: opts.k1 as f32, b: opts.b as f32 }, self.limit.try_into().ok())
    }

    fn count(&self) -> Result<u64, SiftError> {
        let mut search = self.open()?.search()?;
        if self.parallel >= 2 && search.counts_faster_in_parallel() {
            let total = AtomicU64::new(0);
            if self.parallel(&Work::Count { next: AtomicU32::new(0), total: &total })? {
                return Ok(total.into_inner());
            }
        }
        search.count(0..u32::MAX, &mut self.texts()?)
    }

    /// Counts superblocks that no other thread has taken from `next`, up to `end`.
    fn count_part(&self, next: &AtomicU32, end: u32) -> Result<u64, SiftError> {
        let (mut search, mut texts, mut count) = (self.open()?.search()?, self.texts()?, 0);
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
        self.with_inputs(|segments, queries, name, cache| {
            let store = PageStore::new(ChunkBlobs::new(connection, schema, &name)?, chunk_bytes, FACET_QUERY_CACHE);
            store.set_blocks(self.blocks);
            TableQuery::new(&&store, segments, queries, cache, || self.options()?.analyzer(), self.budget)?
                .search()?
                .matches(&mut self.texts()?, self.budget)
        })
    }
}

#[derive(Debug)]
enum Results {
    Documents(Documents<CachePages<'static>>),
    Keys(MatchList<CachePages<'static>>),
    Ranked(Box<Ranking<CachePages<'static>>>),
}

#[derive(Debug)]
pub struct OpenSearch {
    results: Results,
    texts: Texts<'static>,
}

impl OpenSearch {
    fn new(call: &SearchCall<'static>, ranked: bool) -> Result<Self, SiftError> {
        let query = call.open()?;
        let texts = call.texts()?;
        let results = if call.query_count == 0 {
            Results::Documents(query.documents())
        } else if ranked {
            let mut rank = call.rank(query)?;
            if call.parallel >= 2 && rank.can_share() && rank.postings() >= PARALLEL_POSTINGS {
                rank.release();
                let hits = Mutex::default();
                if call.parallel(&Work::Rank { share: RankWork::default(), hits: &hits })? {
                    let mut hits = hits.into_inner().map_err(|_| SiftError::invariant("rank worker failed"))?;
                    hits.sort_unstable_by(|a, b| b.score.total_cmp(&a.score).then(a.visible.cmp(&b.visible)));
                    hits.truncate(call.limit as usize);
                    rank.resume(hits)?;
                }
            }
            Results::Ranked(Box::new(rank))
        } else {
            Results::Keys(MatchList::new(query.search()?))
        };
        Ok(Self { results, texts })
    }

    fn next(&mut self, score: Option<&mut f64>) -> Result<Option<u64>, SiftError> {
        match &mut self.results {
            Results::Documents(docs) => docs.next_key(),
            Results::Keys(list) => list.next(&mut self.texts),
            Results::Ranked(rank) => {
                let score = score.ok_or_else(|| SiftError::invariant("missing rank column"))?;
                let hit = rank.next(&mut self.texts);
                rank.release();
                Ok(hit?.map(|hit| {
                    *score = f64::from(hit.score);
                    hit.key
                }))
            }
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn sq_search_cursor(
    slot: Option<&mut Option<Box<OpenSearch>>>,
    call: Option<&SearchCall<'static>>,
    score: Option<&mut f64>,
    failure: Option<&mut Failure>,
) -> u64 {
    let Some(slot) = slot else {
        return match (call, failure) {
            (Some(call), Some(failure)) => failure.of(call.count()).unwrap_or(0),
            _ => 0,
        };
    };
    let Some(failure) = failure else {
        *slot = None;
        return 0;
    };
    if let Some(call) = call {
        *slot = failure.of(OpenSearch::new(call, score.is_some())).map(Box::new);
    }
    let Some(search) = slot.as_deref_mut() else { return 0 };
    failure.of(search.next(score)).flatten().unwrap_or(0)
}

#[derive(Debug)]
pub enum Work<'a> {
    Count { next: AtomicU32, total: &'a AtomicU64 },
    Rank { share: RankWork, hits: &'a Mutex<Vec<Hit>> },
}

impl Work<'_> {
    fn run(&self, call: &SearchCall<'_>, end: u32) -> Result<(), SiftError> {
        match self {
            Self::Count { next, total } => {
                total.fetch_add(call.count_part(next, end)?, Ordering::Relaxed);
            }
            Self::Rank { share, hits } => {
                let part = call.rank(call.open()?)?.first_round(&mut call.texts()?, share)?;
                hits.lock().map_err(|_| SiftError::invariant("rank worker failed"))?.extend(part);
            }
        }
        Ok(())
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn sq_participate(call: &SearchCall<'_>, work: &Work<'_>, end: u32, failure: &mut Failure) {
    failure.of(work.run(call, end));
}
