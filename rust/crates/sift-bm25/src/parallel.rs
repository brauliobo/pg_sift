//! What the participants of one parallel search share. Every field is an atomic, so nobody needs a lock.

use crate::SIFT_OFFMASK_WORDS;
use crate::rank_records::{CSiftFilterSB, CSiftParHit, CUnit};
use core::fmt;
use core::marker::PhantomData;
use core::ops::Range;
use core::sync::atomic::Ordering::{AcqRel, Relaxed, SeqCst};
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64};

const MORSEL_MAX: u64 = 16;
const MORSELS_PER_PARTICIPANT: u64 = 4;

const UNMADE: u32 = 0;
const MAKING: u32 = 1;
const MADE: u32 = 2;

const FINISHED: u64 = 1 << 32;
const EMITTER: u64 = 1 << 63;

/// Where a run of values lies in shared memory.
pub struct Stored<T> {
    pub at: u64,
    pub len: usize,
    kind: PhantomData<fn() -> T>,
}

impl<T> Stored<T> {
    pub const fn new(at: u64, len: usize) -> Self {
        Self { at, len, kind: PhantomData }
    }
}

impl<T> Clone for Stored<T> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<T> Copy for Stored<T> {}

impl<T> Default for Stored<T> {
    fn default() -> Self {
        Self::new(0, 0)
    }
}

impl<T> fmt::Debug for Stored<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} values at {:#x}", self.len, self.at)
    }
}

/// Values that one participant makes for all.
#[repr(C)]
#[derive(Debug)]
pub struct Published<T> {
    at: AtomicU64,
    len: AtomicU64,
    state: AtomicU32,
    kind: PhantomData<fn() -> T>,
}

impl<T> Default for Published<T> {
    fn default() -> Self {
        Self { at: AtomicU64::new(0), len: AtomicU64::new(0), state: AtomicU32::new(UNMADE), kind: PhantomData }
    }
}

impl<T> Published<T> {
    /// True for the one participant that has to make the values.
    pub fn claim(&self) -> bool {
        self.state.compare_exchange(UNMADE, MAKING, AcqRel, Relaxed).is_ok()
    }

    pub fn publish(&self, values: Stored<T>) {
        self.at.store(values.at, Relaxed);
        self.len.store(values.len as u64, Relaxed);
        self.state.store(MADE, SeqCst);
    }

    pub fn get(&self) -> Option<Stored<T>> {
        (self.state.load(SeqCst) == MADE).then(|| Stored::new(self.at.load(Relaxed), self.len.load(Relaxed) as usize))
    }
}

/// A word that many participants write, alone on its cache line.
#[repr(C)]
#[derive(Debug)]
struct Busy {
    word: AtomicU64,
    line: [u64; 15],
}

impl Busy {
    fn new(value: u64) -> Self {
        Self { word: AtomicU64::new(value), line: [0; 15] }
    }
}

/// The order of `f32` as the order of integers.
fn bound_key(value: f32) -> u64 {
    let bits = value.to_bits();
    u64::from(if bits >> 31 == 1 { !bits } else { bits | 1 << 31 })
}

fn bound_value(key: u64) -> f32 {
    let key = key as u32;
    f32::from_bits(if key >> 31 == 1 { key & !(1 << 31) } else { !key })
}

fn morsel(work: u64, participants: u32) -> u64 {
    (work / (MORSELS_PER_PARTICIPANT * u64::from(participants.max(1)))).clamp(1, MORSEL_MAX)
}

fn attached(attendance: u64) -> usize {
    attendance as u32 as usize
}

/// The part of the shared state that exists once.
#[repr(C)]
#[derive(Debug)]
pub struct Board {
    planned: u32,
    superblocks: u32,
    plan_line: [u64; 15],
    next: Busy,
    theta: Busy,
    /// Participants that attached, participants that finished, and whether the emitter is known.
    attendance: AtomicU64,
    buffer_taken: AtomicBool,
    drained: AtomicBool,
    pub bind: Published<u8>,
    /// The filter: its superblocks, made last, their rows, and what EXPLAIN tells about it.
    pub filter: Published<CSiftFilterSB>,
    pub filter_rows: Published<[u64; SIFT_OFFMASK_WORDS]>,
    filter_counts: [AtomicU64; 3],
    pub units: Published<CUnit>,
}

impl Board {
    pub fn new(planned: u32, superblocks: u32) -> Self {
        Self {
            planned,
            superblocks,
            plan_line: [0; 15],
            next: Busy::new(0),
            theta: Busy::new(bound_key(f32::NEG_INFINITY)),
            attendance: AtomicU64::new(0),
            buffer_taken: AtomicBool::new(false),
            drained: AtomicBool::new(false),
            bind: Published::default(),
            filter: Published::default(),
            filter_rows: Published::default(),
            filter_counts: Default::default(),
            units: Published::default(),
        }
    }

    /// The participants the plan counts on, the leader among them.
    pub fn planned(&self) -> u32 {
        self.planned
    }

    /// The slot of a new participant, none once the emitter took the result.
    pub fn attach(&self) -> Option<usize> {
        let join = |now: u64| (now & EMITTER == 0).then_some(now + 1);
        self.attendance.try_update(AcqRel, SeqCst, join).ok().map(attached)
    }

    pub fn attached(&self) -> usize {
        attached(self.attendance.load(SeqCst))
    }

    /// Counts a participant as finished. True for the last one, which emits the result.
    pub fn finish(&self) -> bool {
        let leave = |now: u64| {
            let after = now + FINISHED;
            let last = (after & !EMITTER) >> 32 == attached(after) as u64;
            after | if last { EMITTER } else { 0 }
        };
        let before = self.attendance.update(AcqRel, SeqCst, leave);
        leave(before) & !before & EMITTER != 0
    }

    /// True for the one participant that searches the write buffer.
    pub fn take_buffer(&self) -> bool {
        !self.buffer_taken.swap(true, AcqRel)
    }

    fn claim(&self, work: u64, size: u64) -> Option<Range<u64>> {
        let from = self.next.word.fetch_add(1, AcqRel).saturating_mul(size);
        (from < work).then(|| from..(from + size).min(work))
    }

    /// Superblocks that nobody else scans.
    pub fn next_range(&self) -> Option<Range<u32>> {
        let work = u64::from(self.superblocks);
        self.claim(work, morsel(work, self.planned)).map(|range| range.start as u32..range.end as u32)
    }

    /// Units that nobody else scores.
    pub fn next_units(&self, units: usize) -> Option<Range<usize>> {
        let work = units as u64;
        self.claim(work, morsel(work, self.planned)).map(|range| range.start as usize..range.end as usize)
    }

    /// The units somebody took so far.
    pub fn units_claimed(&self, units: usize) -> usize {
        let size = morsel(units as u64, self.planned);
        self.next.word.load(Relaxed).saturating_mul(size).min(units as u64) as usize
    }

    pub fn next_task(&self, tasks: u64) -> Option<u64> {
        self.claim(tasks, 1).map(|range| range.start)
    }

    pub fn set_filter_counts(&self, counts: [i64; 3]) {
        self.filter_counts.iter().zip(counts).for_each(|(to, count)| to.store(count as u64, Relaxed));
    }

    pub fn filter_counts(&self) -> [i64; 3] {
        self.filter_counts.each_ref().map(|count| count.load(Relaxed) as i64)
    }

    /// The score a hit has to pass to be in the result.
    pub fn theta(&self) -> f32 {
        bound_value(self.theta.word.load(Relaxed))
    }

    pub fn raise_theta(&self, theta: f32) {
        if theta > self.theta() {
            self.theta.word.fetch_max(bound_key(theta), Relaxed);
        }
    }

    /// Tells the participants that stream their hits that nobody reads them any more.
    pub fn drain(&self) {
        self.drained.store(true, SeqCst);
    }

    pub fn drained(&self) -> bool {
        self.drained.load(SeqCst)
    }
}

const FILLING: u32 = 0;
const FILLED: u32 = 1;
const ENDED: u32 = 2;

/// The hits of one participant: all of them, or one chunk after the other.
#[repr(C)]
#[derive(Debug, Default)]
pub struct Slot {
    at: AtomicU64,
    len: AtomicU64,
    chunk: AtomicU32,
    streams: AtomicBool,
}

impl Slot {
    pub fn put(&self, hits: Stored<CSiftParHit>) {
        self.at.store(hits.at, Relaxed);
        self.len.store(hits.len as u64, SeqCst);
    }

    pub fn hits(&self) -> Stored<CSiftParHit> {
        let len = self.len.load(SeqCst) as usize;
        Stored::new(self.at.load(Relaxed), len)
    }

    pub fn set_streams(&self, streams: bool) {
        self.streams.store(streams, SeqCst);
    }

    pub fn streams(&self) -> bool {
        self.streams.load(SeqCst)
    }

    /// Hands a chunk to the emitter.
    pub fn offer(&self, hits: Stored<CSiftParHit>) {
        self.put(hits);
        self.chunk.store(FILLED, SeqCst);
    }

    /// The chunk the emitter may read, `Some(None)` once the stream is over.
    pub fn offered(&self) -> Option<Option<Stored<CSiftParHit>>> {
        match self.chunk.load(SeqCst) {
            FILLING => None,
            FILLED => Some(Some(self.hits())),
            _ => Some(None),
        }
    }

    pub fn waits_for_emitter(&self) -> bool {
        self.chunk.load(SeqCst) == FILLED
    }

    /// Gives the room of a chunk back to its participant.
    pub fn take(&self) {
        let _was_offered = self.chunk.compare_exchange(FILLED, FILLING, SeqCst, SeqCst).is_ok();
    }

    pub fn end(&self) {
        self.chunk.store(ENDED, SeqCst);
    }
}
