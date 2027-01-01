//! The state that the participants of a parallel build or merge of an index share.
use super::host::build::{Bm25aRangesInfo, Bm25aSharedInfo};
use super::safe_requests::{Field, fields, safe_request};
use crate::SiftSegEntry;
use crate::consts::{MAX_MERGE_FANIN, MAX_RANGES};
use crate::runs::CSiftSpoolRef;
use crate::runs::{CSiftTermCut, RunFiles};
use crate::seg_abi::CSiftScoreRef;
use core::cell::UnsafeCell;
use core::ffi::{c_int, c_void};
use core::marker::PhantomData;
use core::ptr::NonNull;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

/// A `SiftBuildShared` in the shared memory of a live build. C reads and writes its fields.
#[repr(C)]
pub(crate) struct BuildShare {
    state: UnsafeCell<[u8; 0]>,
    process: PhantomData<*mut c_void>,
}

/// Where a build keeps the parts of its state that the code of runs and segments reads by address.
#[repr(C)]
#[derive(Debug)]
pub(crate) struct BuildStorage {
    pub fs: *mut sift_pg_base::sys::pg::FileSet,
    pub arena: *mut c_void,
    pub ref_p: *mut CSiftScoreRef,
    pub cut_ptr: *mut CSiftTermCut,
    pub seg_ptr: *mut SiftSegEntry,
    pub budget: usize,
    pub npart: c_int,
    pub f21: bool,
}

/// What a participant can wait for.
#[derive(Copy, Clone, Debug)]
pub(crate) enum Wait {
    /// A group of ranges after this one, or the end of the build.
    NextGroup(c_int),
    UniqueKeysWritten,
    UniqueKeysChecked,
    Range(c_int),
    Dictionary,
    Streams(c_int),
}

/// The files of a range of terms, and their contents.
#[derive(Copy, Clone, Debug, Default)]
pub(crate) struct RangeFiles {
    pub postings: CSiftSpoolRef,
    pub entries: CSiftSpoolRef,
    pub terms: u64,
    pub worker_postings: u64,
}

/// The file of a run, which `worker` named by `id`.
#[derive(Copy, Clone, Debug, Default)]
pub(crate) struct RunFile {
    pub worker: c_int,
    pub id: c_int,
    pub storage: CSiftSpoolRef,
}

fields!(f64, &BuildShare, &mut Bm25aSharedInfo, &mut Bm25aRangesInfo);
fields!(Option<&mut CSiftSpoolRef>, Option<&CSiftScoreRef>);

safe_request!(SharedInfo<'a>, bm25_pg_shared_info, shared: &'a BuildShare, info: &'a mut Bm25aSharedInfo);
safe_request!(AddCounts<'a>, bm25_pg_add_counts, tuples: f64, indexed: f64, shared: &'a BuildShare,
    count_worker: bool);
safe_request!(RangesInfo<'a>, bm25_pg_ranges_info, shared: &'a BuildShare, info: &'a mut Bm25aRangesInfo);
safe_request!(WaitRanges<'a>, bm25_pg_wait_ranges, kind: i64, argument: i64, shared: &'a BuildShare);
safe_request!(RangeLock<'a>, bm25_pg_range_lock, action: i64, argument: i64, result: i64, shared: &'a BuildShare);
safe_request!(PublishRange<'a>, bm25_pg_publish_range, ready: bool, start: i64, end: i64, shared: &'a BuildShare);
safe_request!(RangeField<'a>, bm25_pg_range_field, flag: bool, action: i64, index: i64, field: i64, number: i64,
    shared: &'a BuildShare, data: Option<&'a mut CSiftSpoolRef>, output: Option<&'a mut CSiftSpoolRef>,
    score: Option<&'a CSiftScoreRef>, value: u64, size: u64);

unsafe extern "C" {
    fn bm25a_build_storage(shared: &BuildShare) -> BuildStorage;
}

const TAKE_RANGE: i64 = 0;
const CLAIM_DICTIONARY: i64 = 1;
const TAKE_UNIQUE_PART: i64 = 2;
const COUNT_UNIQUE_PART: i64 = 3;
const CLOSE: i64 = 4;
const RANGE_IS_WRITTEN: i64 = 5;
const RANGE_IS_TAKEN: i64 = 6;
const SET_UNIQUE_SOURCES: i64 = 7;

const RUN_STARTS: i64 = 1;
const DICTIONARY: i64 = 2;
const RANGE_STEP: i64 = 3;
const RUN: i64 = 4;
const PLAN: i64 = 5;
const UNIQUE_KEYS: i64 = 6;
const READ_ENTRIES: i64 = 7;
const FINISH: i64 = 8;
const TEST: i64 = 9;

/// A step of a build that tests count or hold.
#[derive(Copy, Clone, Debug)]
pub(crate) enum TestStep {
    Postings(u64),
    StartBytes { range: c_int, bytes: u64 },
    MergeSpill,
    DictionaryProgress,
    MemoryPeak,
}

impl BuildShare {
    /// # Safety
    /// `state` must be null or the shared state of a build that PostgreSQL has set up and keeps mapped during `'a`.
    pub(crate) unsafe fn from_raw<'a>(state: *mut c_void) -> Option<&'a Self> {
        // SAFETY: the caller's.
        unsafe { state.cast::<Self>().as_ref() }
    }

    /// The state of a build that this process takes part in.
    ///
    /// # Safety
    /// As `from_raw`.
    pub(crate) unsafe fn joined<'a>(state: *mut c_void) -> Result<&'a Self, SiftError> {
        // SAFETY: the caller's.
        unsafe { Self::from_raw(state) }.ok_or_else(|| SiftError::invariant("a parallel build has no shared state"))
    }

    pub(crate) fn as_ptr(&self) -> *mut c_void {
        self.state.get().cast()
    }

    pub(crate) fn info(&self) -> Result<Bm25aSharedInfo, SiftError> {
        let mut info = Bm25aSharedInfo::default();
        SharedInfo { shared: self, info: &mut info }.run()?;
        Ok(info)
    }

    pub(crate) fn ranges(&self) -> Result<Bm25aRangesInfo, SiftError> {
        let mut info = Bm25aRangesInfo::default();
        RangesInfo { shared: self, info: &mut info }.run()?;
        Ok(info)
    }

    pub(crate) fn storage(&self) -> BuildStorage {
        // SAFETY: the state is live, and C computes the addresses of its parts.
        unsafe { bm25a_build_storage(self) }
    }

    /// The arena and the file set that the spools of the build live in.
    pub(crate) fn files(&self) -> RunFiles {
        let BuildStorage { fs, arena, .. } = self.storage();
        RunFiles { fileset: NonNull::new(fs), arena: NonNull::new(arena.cast()) }
    }

    pub(crate) fn add_counts(&self, tuples: f64, indexed: f64) -> Result<(), SiftError> {
        AddCounts { tuples, indexed, shared: self, count_worker: false }.run().map(drop)
    }

    /// Tells the leader that this worker has scanned its part of the table.
    pub(crate) fn finish_scan(&self) -> Result<(), SiftError> {
        AddCounts { tuples: 0.0, indexed: 0.0, shared: self, count_worker: true }.run().map(drop)
    }

    pub(crate) fn wait(&self, event: Wait) -> Result<(), SiftError> {
        let (kind, argument) = match event {
            Wait::NextGroup(group) => (0, group.into()),
            Wait::UniqueKeysWritten => (1, 0),
            Wait::UniqueKeysChecked => (2, 0),
            Wait::Range(range) => (3, range_index(range)?),
            Wait::Dictionary => (4, 0),
            Wait::Streams(count) => (5, count.into()),
        };
        WaitRanges { kind, argument, shared: self }.run().map(drop)
    }

    fn locked(&self, action: i64, argument: i64) -> Result<c_int, SiftError> {
        RangeLock { action, argument, result: 0, shared: self }.run().map(|request| request.result as c_int)
    }

    /// The next range of `group` that no participant has taken.
    pub(crate) fn take_range(&self, group: c_int) -> Result<Option<c_int>, SiftError> {
        self.locked(TAKE_RANGE, group.into()).map(|range| (range >= 0).then_some(range))
    }

    pub(crate) fn claim_dictionary(&self, group: c_int) -> Result<bool, SiftError> {
        self.locked(CLAIM_DICTIONARY, group.into()).map(|claimed| claimed != 0)
    }

    pub(crate) fn take_unique_part(&self) -> Result<c_int, SiftError> {
        self.locked(TAKE_UNIQUE_PART, 0)
    }

    pub(crate) fn finish_unique_part(&self) -> Result<(), SiftError> {
        self.locked(COUNT_UNIQUE_PART, 0).map(drop)
    }

    pub(crate) fn set_unique_sources(&self, count: c_int) -> Result<(), SiftError> {
        self.locked(SET_UNIQUE_SOURCES, count.into()).map(drop)
    }

    /// Lets the workers end: no more groups of ranges come.
    pub(crate) fn close(&self) -> Result<(), SiftError> {
        self.locked(CLOSE, 0).map(drop)
    }

    pub(crate) fn range_is_written(&self, range: c_int) -> Result<bool, SiftError> {
        self.locked(RANGE_IS_WRITTEN, range_index(range)?).map(|written| written != 0)
    }

    pub(crate) fn range_is_taken(&self, range: c_int) -> Result<bool, SiftError> {
        self.locked(RANGE_IS_TAKEN, range.into()).map(|taken| taken != 0)
    }

    /// Starts the next group, whose ranges `cuts` part. With `stream`, the writers send them instead of storing them.
    pub(crate) fn publish_ranges(&self, cuts: c_int, writers: c_int, stream: bool) -> Result<(), SiftError> {
        range_index(cuts)?;
        PublishRange { ready: stream, start: cuts.into(), end: writers.into(), shared: self }.run().map(drop)
    }

    fn field(&self, action: i64, index: i64) -> RangeField<'_> {
        RangeField {
            flag: false,
            action,
            index,
            field: 0,
            number: 0,
            shared: self,
            data: None,
            output: None,
            score: None,
            value: 0,
            size: 0,
        }
    }

    /// Says what the ranges of the next group come from.
    pub(crate) fn plan(
        &self,
        runs: usize,
        segments: usize,
        writer_memory: usize,
        score: &CSiftScoreRef,
    ) -> Result<(), SiftError> {
        let most = MAX_MERGE_FANIN + 1;
        let (runs, segments) = (index_below(runs as i64, most)?, index_below(segments as i64, most)?);
        let plan =
            RangeField { field: segments, value: writer_memory as u64, score: Some(score), ..self.field(PLAN, runs) };
        plan.run().map(drop)
    }

    pub(crate) fn run_starts(&self) -> Result<CSiftSpoolRef, SiftError> {
        let mut starts = CSiftSpoolRef::default();
        RangeField { data: Some(&mut starts), ..self.field(RUN_STARTS, 0) }.run()?;
        Ok(starts)
    }

    pub(crate) fn set_run_starts(&self, mut starts: CSiftSpoolRef) -> Result<(), SiftError> {
        RangeField { flag: true, data: Some(&mut starts), ..self.field(RUN_STARTS, 0) }.run().map(drop)
    }

    pub(crate) fn run(&self, index: usize) -> Result<RunFile, SiftError> {
        let mut storage = CSiftSpoolRef::default();
        let run = RangeField { data: Some(&mut storage), ..self.field(RUN, source_index(index)?) }.run()?;
        let (worker, id) = (run.field as c_int, run.number as c_int);
        Ok(RunFile { worker, id, storage })
    }

    pub(crate) fn set_run(&self, index: usize, mut run: RunFile) -> Result<(), SiftError> {
        let request = RangeField {
            flag: true,
            field: run.worker.into(),
            number: run.id.into(),
            data: Some(&mut run.storage),
            ..self.field(RUN, source_index(index)?)
        };
        request.run().map(drop)
    }

    /// The file of the dictionary, and the memory that it needs.
    pub(crate) fn dictionary(&self) -> Result<(CSiftSpoolRef, u64), SiftError> {
        let mut file = CSiftSpoolRef::default();
        let memory = RangeField { data: Some(&mut file), ..self.field(DICTIONARY, 0) }.run()?.value;
        Ok((file, memory))
    }

    pub(crate) fn set_dictionary(&self, mut file: CSiftSpoolRef, memory: u64) -> Result<(), SiftError> {
        let request = RangeField { flag: true, data: Some(&mut file), value: memory, ..self.field(DICTIONARY, 0) };
        request.run().map(drop)
    }

    pub(crate) fn range(&self, range: c_int) -> Result<RangeFiles, SiftError> {
        let mut files = RangeFiles::default();
        let request = RangeField {
            data: Some(&mut files.postings),
            output: Some(&mut files.entries),
            ..self.field(RANGE_STEP, range_index(range)?)
        };
        (files.terms, files.worker_postings) = request.run().map(|request| (request.value, request.size))?;
        Ok(files)
    }

    pub(crate) fn finish_range(&self, range: c_int, mut files: RangeFiles) -> Result<(), SiftError> {
        let request = RangeField {
            flag: true,
            data: Some(&mut files.postings),
            output: Some(&mut files.entries),
            value: files.terms,
            size: files.worker_postings,
            ..self.field(RANGE_STEP, range_index(range)?)
        };
        request.run().map(drop)
    }

    /// Tells if this is the last reader of the entries of a range.
    pub(crate) fn finish_entries(&self, range: c_int) -> Result<bool, SiftError> {
        self.field(READ_ENTRIES, range_index(range)?).run().map(|request| request.flag)
    }

    pub(crate) fn finish_dictionary(&self) -> Result<(), SiftError> {
        self.field(FINISH, 0).run().map(drop)
    }

    pub(crate) fn finish_stream(&self) -> Result<(), SiftError> {
        self.field(FINISH, 1).run().map(drop)
    }

    pub(crate) fn unique_keys(&self, source: c_int, part: c_int) -> Result<CSiftSpoolRef, SiftError> {
        let mut keys = CSiftSpoolRef::default();
        let request =
            RangeField { field: part.into(), data: Some(&mut keys), ..self.field(UNIQUE_KEYS, source.into()) };
        request.run()?;
        Ok(keys)
    }

    pub(crate) fn set_unique_keys(&self, source: c_int, part: c_int, mut keys: CSiftSpoolRef) -> Result<(), SiftError> {
        let request = RangeField {
            flag: true,
            field: part.into(),
            data: Some(&mut keys),
            ..self.field(UNIQUE_KEYS, source.into())
        };
        request.run().map(drop)
    }

    pub(crate) fn test_step(&self, step: TestStep) -> Result<(), SiftError> {
        if cfg!(not(feature = "testing")) {
            return Ok(());
        }
        let (index, field, value) = match step {
            TestStep::Postings(count) => (0, 0, count),
            TestStep::StartBytes { range, bytes } => (1, range_index(range)?, bytes),
            TestStep::MergeSpill => (2, 0, 0),
            TestStep::DictionaryProgress => (3, 0, 0),
            TestStep::MemoryPeak => (4, 0, 0),
        };
        RangeField { field, value, ..self.field(TEST, index) }.run().map(drop)
    }

    /// The bytes that the starts of the runs of a range take in its file, and those of all cuts in memory.
    #[cfg(feature = "testing")]
    pub(crate) fn start_bytes(&self, range: c_int) -> Result<(u64, u64), SiftError> {
        let request = RangeField { flag: true, field: range_index(range)?, ..self.field(TEST, 1) };
        request.run().map(|request| (request.value, request.size))
    }
}

fn range_index(range: c_int) -> Result<i64, SiftError> {
    index_below(range.into(), MAX_RANGES)
}
fn source_index(index: usize) -> Result<i64, SiftError> {
    index_below(index as i64, MAX_MERGE_FANIN)
}
fn index_below(index: i64, count: usize) -> Result<i64, SiftError> {
    if (0..count as i64).contains(&index) {
        return Ok(index);
    }
    Err(SiftError::invariant(format!("part {index} of a parallel build, which has at most {count}")))
}
