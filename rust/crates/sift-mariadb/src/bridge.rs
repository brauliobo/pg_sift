//! Temporary: the text engine of today behind safe types. It goes, with `mariadb/bridge.c`, when `sift-bm25` reads and writes segments.
//!
//! Each C function is one whole operation that catches the errors of the engine and returns; no Rust frame is skipped.
#![allow(unsafe_code)]

use core::ffi::{CStr, c_char, c_int};
use core::ptr::NonNull;
use std::ffi::CString;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;

pub use sift_abi::engine::CSiftSegEntry as SegmentEntry;
use sift_host::SiftError;

use crate::documents::DocId;

const ERROR_BYTES: usize = 1024;

#[repr(C)]
struct COptions {
    k1: f64,
    b: f64,
    stemmer: *const c_char,
    fields: *const c_char,
    prefix_index: c_int,
    case_folding: bool,
    accent_folding: bool,
    positions: bool,
    keyword: bool,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
struct CSegment {
    entry: SegmentEntry,
    slot: u32,
    blocks: u32,
    map: c_int,
}

/// What to merge, and where its results go: the segment, whose slot is given, and the dead documents the sources held.
#[repr(C)]
struct CMerge {
    sources: *const CSegment,
    source_count: usize,
    dead: *const i64,
    dead_count: usize,
    generation: u64,
    segment: CSegment,
    dropped: *mut i64,
    dropped_count: usize,
}

type Recheck = unsafe extern "C" fn(*mut CContext, i64, *mut *const c_char, *mut usize) -> c_int;

#[repr(C)]
struct CQuery {
    segments: *const CSegment,
    segment_count: usize,
    dead: [*const i64; 2],
    dead_count: [usize; 2],
    only: *const i64,
    only_count: usize,
    text: *const c_char,
    len: usize,
    context: *mut CContext,
    recheck: Recheck,
}

#[repr(C)]
struct CIndex(core::cell::UnsafeCell<[u8; 0]>);
#[repr(C)]
struct CBuild(core::cell::UnsafeCell<[u8; 0]>);
/// What a callback gets back: the `Context` of a search, or the words of a text.
#[repr(C)]
struct CContext(core::cell::UnsafeCell<[u8; 0]>);

unsafe extern "C" {
    fn br_temp_dir(dir: *const c_char);
    fn br_open(
        name: *const c_char,
        dir: *const c_char,
        docs_per_page: u32,
        options: *const COptions,
        check: bool,
        err: *mut c_char,
    ) -> *mut CIndex;
    fn br_close(index: *mut CIndex);
    fn br_map(path: *const c_char, segment: *mut CSegment, err: *mut c_char) -> c_int;
    fn br_unmap(segment: *const CSegment);
    fn br_build(index: *const CIndex, budget: usize, err: *mut c_char) -> *mut CBuild;
    fn br_build_add(build: *mut CBuild, doc: i64, text: *const c_char, len: usize, err: *mut c_char) -> c_int;
    fn br_build_end(
        build: *mut CBuild,
        generation: u64,
        memory: bool,
        segment: *mut CSegment,
        err: *mut c_char,
    ) -> c_int;
    fn br_build_free(build: *mut CBuild);
    fn br_merge(index: *const CIndex, merge: *mut CMerge, err: *mut c_char) -> c_int;
    fn br_holds(
        index: *const CIndex,
        segment: *const CSegment,
        docs: *const i64,
        count: usize,
        held: *mut usize,
        err: *mut c_char,
    ) -> c_int;
    fn br_count(index: *const CIndex, query: *const CQuery, count: *mut i64, err: *mut c_char) -> c_int;
    fn br_matches(
        index: *const CIndex,
        query: *const CQuery,
        take: unsafe extern "C" fn(*mut CContext, *const i64, usize) -> c_int,
        err: *mut c_char,
    ) -> c_int;
    fn br_rank(
        index: *const CIndex,
        query: *const CQuery,
        k: usize,
        take: unsafe extern "C" fn(*mut CContext, *const i64, *const f32, usize) -> i64,
        err: *mut c_char,
    ) -> c_int;
    fn br_tokens(
        index: *const CIndex,
        text: *const c_char,
        len: usize,
        context: *mut CContext,
        take: unsafe extern "C" fn(*mut CContext, *const c_char, usize) -> c_int,
        err: *mut c_char,
    ) -> c_int;
}

fn c_text(text: &str) -> Result<CString, SiftError> {
    CString::new(text).map_err(|_| SiftError::invalid("sift: a name or an option contains a zero byte"))
}

/// Runs one function of the bridge. Its error is the message it left.
fn run(call: impl FnOnce(*mut c_char) -> c_int) -> Result<(), SiftError> {
    let mut message = [0_u8; ERROR_BYTES];
    if call(message.as_mut_ptr().cast()) == 0 {
        return Ok(());
    }
    let text = CStr::from_bytes_until_nul(&message).unwrap_or_default().to_string_lossy();
    Err(SiftError::invalid(text))
}

/// `run` for a function that returns a new handle, or null.
fn make<T>(call: impl FnOnce(*mut c_char) -> *mut T) -> Result<NonNull<T>, SiftError> {
    let mut made = None;
    run(|err| {
        made = NonNull::new(call(err));
        c_int::from(made.is_none())
    })?;
    made.ok_or_else(|| SiftError::invariant("sift: the engine made nothing"))
}

/// The directory of temporary files. Called once, before anything else.
pub fn set_temp_dir(dir: &str) -> Result<(), SiftError> {
    let dir = c_text(dir)?;
    // SAFETY: the bridge copies the text.
    unsafe { br_temp_dir(dir.as_ptr()) };
    Ok(())
}

#[derive(Clone, Debug)]
pub struct Options {
    pub k1: f64,
    pub b: f64,
    pub stemmer: String,
    pub fields: String,
    pub prefix_index: i32,
    pub case_folding: bool,
    pub accent_folding: bool,
    pub positions: bool,
    pub keyword: bool,
}

/// An index as the engine knows it: its options and the name its caches use.
#[derive(Debug)]
pub struct Engine(NonNull<CIndex>);

// SAFETY: every function takes the handle as const and works on a copy of its own; the caches behind it have locks.
unsafe impl Send for Engine {}
// SAFETY: as above.
unsafe impl Sync for Engine {}

impl Engine {
    /// With `check` the engine also looks whether it can work with the options.
    pub fn open(name: &str, dir: &str, docs_per_page: u32, o: &Options, check: bool) -> Result<Self, SiftError> {
        let (name, dir) = (c_text(name)?, c_text(dir)?);
        let (stemmer, fields) = (c_text(&o.stemmer)?, c_text(&o.fields)?);
        let options = COptions {
            k1: o.k1,
            b: o.b,
            stemmer: stemmer.as_ptr(),
            fields: fields.as_ptr(),
            prefix_index: o.prefix_index,
            case_folding: o.case_folding,
            accent_folding: o.accent_folding,
            positions: o.positions,
            keyword: o.keyword,
        };
        // SAFETY: all texts end with a zero byte and live until the call returns; the bridge copies them.
        make(|err| unsafe { br_open(name.as_ptr(), dir.as_ptr(), docs_per_page, &raw const options, check, err) })
            .map(Self)
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        // SAFETY: the handle of `open`, closed once.
        unsafe { br_close(self.0.as_ptr()) };
    }
}

/// A segment in memory: a mapped file, or the live segment.
#[derive(Debug)]
pub struct Mapped(CSegment);

impl Mapped {
    pub fn open(path: &str, entry: SegmentEntry, slot: u32) -> Result<Self, SiftError> {
        let path = c_text(path)?;
        let mut segment = CSegment { entry, slot, ..CSegment::default() };
        // SAFETY: the path ends with a zero byte; the bridge fills `segment`.
        run(|err| unsafe { br_map(path.as_ptr(), &raw mut segment, err) })?;
        Ok(Self(segment))
    }

    pub const fn entry(&self) -> &SegmentEntry {
        &self.0.entry
    }

    pub const fn slot(&self) -> u32 {
        self.0.slot
    }

    pub const fn bytes(&self) -> i64 {
        self.0.blocks as i64 * 8192
    }
}

impl Drop for Mapped {
    fn drop(&mut self) {
        // SAFETY: mapped by the bridge, unmapped once. Whoever reads it holds a reference to this value.
        unsafe { br_unmap(&raw const self.0) };
    }
}

/// Documents on their way into a segment.
#[derive(Debug)]
pub struct Builder {
    build: NonNull<CBuild>,
    // the build points into it
    _engine: Arc<Engine>,
}

impl Builder {
    pub fn new(engine: &Arc<Engine>, budget: usize) -> Result<Self, SiftError> {
        // SAFETY: the handle is open, and `Self` keeps it open.
        let build = make(|err| unsafe { br_build(engine.0.as_ptr(), budget, err) })?;
        Ok(Self { build, _engine: Arc::clone(engine) })
    }

    pub fn add(&mut self, doc: DocId, text: &[u8]) -> Result<(), SiftError> {
        // SAFETY: the build is alive; the text is as long as it says and is read before the call returns.
        run(|err| unsafe { br_build_add(self.build.as_ptr(), doc, text.as_ptr().cast(), text.len(), err) })
    }

    /// Writes `new-<slot>.tmp` in the directory of the index, synced.
    pub fn write(self, generation: u64, slot: u32) -> Result<SegmentEntry, SiftError> {
        self.end(generation, slot, false).map(|segment| segment.entry)
    }

    pub fn into_memory(self, generation: u64, slot: u32) -> Result<Mapped, SiftError> {
        self.end(generation, slot, true).map(Mapped)
    }

    fn end(self, generation: u64, slot: u32, memory: bool) -> Result<CSegment, SiftError> {
        let mut segment = CSegment { slot, ..CSegment::default() };
        // SAFETY: the build is alive; the bridge fills `segment`.
        run(|err| unsafe { br_build_end(self.build.as_ptr(), generation, memory, &raw mut segment, err) })?;
        Ok(segment)
    }
}

impl Drop for Builder {
    fn drop(&mut self) {
        // SAFETY: the build of `new`, freed once.
        unsafe { br_build_free(self.build.as_ptr()) };
    }
}

#[derive(Debug)]
pub struct Merged {
    /// `None` when no document is left.
    pub entry: Option<SegmentEntry>,
    /// The dead documents the sources still held, ascending.
    pub dropped: Vec<DocId>,
}

impl Engine {
    /// The sources without the dead documents as `new-<slot>.tmp` in the directory of the index, synced.
    pub fn merge(
        &self,
        sources: &[Arc<Mapped>],
        dead: &[DocId],
        generation: u64,
        slot: u32,
    ) -> Result<Merged, SiftError> {
        let sources = raw(sources);
        let mut dropped: Vec<DocId> = vec![0; dead.len()];
        let mut merge = CMerge {
            sources: sources.as_ptr(),
            source_count: sources.len(),
            dead: dead.as_ptr(),
            dead_count: dead.len(),
            generation,
            segment: CSegment { slot, ..CSegment::default() },
            dropped: dropped.as_mut_ptr(),
            dropped_count: 0,
        };
        // SAFETY: every array is as long as it says, and `dropped` has room for all of `dead`: the bridge writes no more.
        run(|err| unsafe { br_merge(self.0.as_ptr(), &raw mut merge, err) })?;
        dropped.truncate(merge.dropped_count);
        dropped.sort_unstable();
        let entry = merge.segment.entry;
        Ok(Merged { entry: (entry.ndocs > 0).then_some(entry), dropped })
    }

    /// How many of the documents the segment holds.
    pub fn held(&self, segment: &Mapped, docs: &[DocId]) -> Result<usize, SiftError> {
        let mut held = 0;
        // SAFETY: the handle and the segment are open; the array is as long as it says.
        run(|err| unsafe {
            br_holds(self.0.as_ptr(), &raw const segment.0, docs.as_ptr(), docs.len(), &raw mut held, err)
        })?;
        Ok(held)
    }
}

fn raw(segments: &[Arc<Mapped>]) -> Vec<CSegment> {
    segments.iter().map(|segment| segment.0).collect()
}

/// What a search looks at. All lists ascend.
pub struct Search<'a> {
    pub segments: &'a [Arc<Mapped>],
    pub dead: [&'a [DocId]; 2],
    pub only: Option<&'a [DocId]>,
    pub query: &'a [u8],
    /// The text of a document, for a phrase the index cannot decide; `None` when it has none.
    pub text: &'a mut dyn FnMut(DocId) -> Result<Option<Vec<u8>>, SiftError>,
}

type Take<'a> = &'a mut dyn FnMut(&[DocId], &[f32]) -> Result<usize, SiftError>;

struct Context<'a> {
    text: &'a mut dyn FnMut(DocId) -> Result<Option<Vec<u8>>, SiftError>,
    shown: Vec<u8>,
    take: Take<'a>,
    failure: Option<SiftError>,
}

impl Context<'_> {
    /// A callback of the engine: an error or a panic is kept, and `None` stops the operation.
    fn callback<T>(&mut self, body: impl FnOnce(&mut Self) -> Result<T, SiftError>) -> Option<T> {
        let result = catch_unwind(AssertUnwindSafe(|| body(self)))
            .unwrap_or_else(|_| Err(SiftError::invariant("sift: internal error, the statement was stopped")));
        result.map_err(|failure| self.failure = Some(failure)).ok()
    }
}

unsafe extern "C" fn recheck(context: *mut CContext, doc: i64, text: *mut *const c_char, len: *mut usize) -> c_int {
    // SAFETY: `Engine::search` passes its context and nothing else uses it during the call.
    let context = unsafe { &mut *context.cast::<Context<'_>>() };
    let found = context.callback(|context| {
        let found = (context.text)(doc)?;
        let exists = found.is_some();
        context.shown = found.unwrap_or_default();
        Ok(exists)
    });
    // SAFETY: the bridge gives both places; the text lives in the context until the next callback.
    unsafe {
        *text = context.shown.as_ptr().cast();
        *len = context.shown.len();
    }
    found.map_or(-1, c_int::from)
}

unsafe extern "C" fn take_hits(context: *mut CContext, docs: *const i64, scores: *const f32, count: usize) -> i64 {
    // SAFETY: as in `recheck`; both arrays have `count` entries.
    let (context, docs, scores) = unsafe {
        let arrays = (core::slice::from_raw_parts(docs, count), core::slice::from_raw_parts(scores, count));
        (&mut *context.cast::<Context<'_>>(), arrays.0, arrays.1)
    };
    context.callback(|context| (context.take)(docs, scores)).map_or(-1, |kept| kept as i64)
}

unsafe extern "C" fn take_matches(context: *mut CContext, docs: *const i64, count: usize) -> c_int {
    // SAFETY: as in `recheck`; the array has `count` entries.
    let (context, docs) = unsafe { (&mut *context.cast::<Context<'_>>(), core::slice::from_raw_parts(docs, count)) };
    context.callback(|context| (context.take)(docs, &[])).map_or(-1, |_| 0)
}

impl Engine {
    fn search(
        &self,
        search: &mut Search<'_>,
        take: Take<'_>,
        call: impl FnOnce(*const CIndex, *const CQuery, *mut c_char) -> c_int,
    ) -> Result<(), SiftError> {
        let segments = raw(search.segments);
        let mut context = Context { text: &mut *search.text, shown: Vec::new(), take, failure: None };
        let query = CQuery {
            segments: segments.as_ptr(),
            segment_count: segments.len(),
            dead: search.dead.map(<[i64]>::as_ptr),
            dead_count: search.dead.map(<[i64]>::len),
            only: search.only.map_or(core::ptr::null(), <[i64]>::as_ptr),
            only_count: search.only.map_or(0, <[i64]>::len),
            text: search.query.as_ptr().cast(),
            len: search.query.len(),
            context: (&raw mut context).cast(),
            recheck,
        };
        let result = run(|err| call(self.0.as_ptr(), &raw const query, err));
        context.failure.take().map_or(result, Err)
    }

    pub fn count(&self, search: &mut Search<'_>) -> Result<i64, SiftError> {
        let mut count = 0;
        // SAFETY: `search` gives an open handle and a query whose arrays live until the call returns.
        self.search(search, &mut |_, _| Ok(0), |index, query, err| unsafe {
            br_count(index, query, &raw mut count, err)
        })?;
        Ok(count)
    }

    /// Shows every match, ascending, some at a time.
    pub fn matches(
        &self,
        search: &mut Search<'_>,
        each: &mut dyn FnMut(&[DocId]) -> Result<(), SiftError>,
    ) -> Result<(), SiftError> {
        // SAFETY: as in `count`.
        self.search(search, &mut |docs, _| each(docs).map(|()| 0), |index, query, err| unsafe {
            br_matches(index, query, take_matches, err)
        })
    }

    /// Shows the best `k` matches. `take` says how many of them count; as many as are missing are ranked next.
    pub fn best(&self, search: &mut Search<'_>, k: usize, take: Take<'_>) -> Result<(), SiftError> {
        // SAFETY: as in `count`.
        self.search(search, take, |index, query, err| unsafe { br_rank(index, query, k, take_hits, err) })
    }
}

unsafe extern "C" fn take_word(words: *mut CContext, word: *const c_char, len: usize) -> c_int {
    // SAFETY: `Engine::tokens` passes its vector and nothing else uses it during the call; the word has `len` bytes.
    unsafe {
        let words = &mut *words.cast::<Vec<Vec<u8>>>();
        words.push(core::slice::from_raw_parts(word.cast(), len).to_vec());
    }
    0
}

impl Engine {
    /// The words the index makes of a text, in order.
    pub fn tokens(&self, text: &[u8]) -> Result<Vec<Vec<u8>>, SiftError> {
        let mut words: Vec<Vec<u8>> = Vec::new();
        let context = (&raw mut words).cast();
        // SAFETY: the handle is open; the text is as long as it says; the callback gets the vector it expects.
        run(|err| unsafe { br_tokens(self.0.as_ptr(), text.as_ptr().cast(), text.len(), context, take_word, err) })?;
        Ok(words)
    }
}
