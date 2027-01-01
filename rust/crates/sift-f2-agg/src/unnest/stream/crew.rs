//! Threads that fold batches of facts for the leader of the scan.

use super::batch::{Piece, StreamBatch};
use super::cells::{ByWords, Cell, FIRST_CELLS, Groups, Stop};
use super::fold::{Halt, Leader, StreamTarget};
use super::outer::{OuterBatch, OuterShape};
use super::slice::StreamSlice;
use super::{StreamShape, Words};
use crate::unnest::parallel_streams::two_stream_par_budget;
use crate::unnest::two_stream_exec::par_arm_cap;
use sift_host::SiftError;
use sift_host::lru_cache::lock_unpoison;
use sift_vec::VEC_LEN;
use std::collections::VecDeque;
use std::sync::{Arc, Condvar, Mutex, PoisonError};

/// The rows of whole facts that are worth a batch.
const TARGET_ROWS: usize = 1024;
/// Fewer rows than this at the end of a short scan are not worth a thread.
const CREW_MIN_ROWS: usize = 128;
const MAX_BATCHES: i32 = 8;
const MAX_CELLS: u32 = 512;
const MAX_LONG_CELLS: u32 = 1024;

/// What the crew may use.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub threads: i32,
    pub batch_bytes: u64,
    pub hash_bytes: u64,
    /// The leader folds batches itself while it waits.
    pub leader_folds: bool,
}

#[derive(Debug)]
struct Queue {
    todo: VecDeque<Box<StreamBatch>>,
    done: Vec<Box<StreamBatch>>,
    /// The batches that the leader has not got back.
    out: usize,
    stopped: bool,
}

/// The fact that is folded in pieces, one after another.
#[derive(Debug)]
struct LongFact {
    groups: Groups<Words>,
    next: u64,
    failed: bool,
}

/// What the leader and the threads share.
#[derive(Debug)]
pub struct Crew {
    shape: Arc<StreamShape>,
    queue: Mutex<Queue>,
    work: Condvar,
    ready: Condvar,
    long: Mutex<LongFact>,
    turn: Condvar,
    workers: Vec<Mutex<Groups<u16>>>,
    leader_folds: bool,
}

impl Crew {
    pub fn threads(&self) -> usize {
        self.workers.len()
    }

    /// Folds batches until the crew stops. The caller stops it when a thread fails, since its batch is lost.
    pub fn work(&self, worker: usize) {
        while let Some(mut batch) = self.take() {
            self.fold(&mut batch, worker);
            lock_unpoison(&self.queue).done.push(batch);
            self.ready.notify_one();
        }
    }

    /// Waits for the next batch, unless the crew stops.
    fn take(&self) -> Option<Box<StreamBatch>> {
        let idle = |queue: &mut Queue| !queue.stopped && queue.todo.is_empty();
        let mut queue = self.work.wait_while(lock_unpoison(&self.queue), idle).unwrap_or_else(PoisonError::into_inner);
        if queue.stopped { None } else { queue.todo.pop_front() }
    }

    pub fn stop(&self) {
        lock_unpoison(&self.queue).stopped = true;
        self.work.notify_all();
        self.ready.notify_all();
        drop(lock_unpoison(&self.long));
        self.turn.notify_all();
    }

    fn fold(&self, batch: &mut StreamBatch, worker: usize) {
        match batch.piece {
            None => batch.fold(&self.shape, &mut lock_unpoison(&self.workers[worker])),
            Some((piece, at)) => batch.rejected = self.fold_piece(batch, piece, at).is_err(),
        }
    }

    fn fold_piece(&self, batch: &mut StreamBatch, piece: Piece, at: u64) -> Result<(), Stop> {
        let early = |long: &mut LongFact| long.next != at && !lock_unpoison(&self.queue).stopped;
        let mut guard = self.turn.wait_while(lock_unpoison(&self.long), early).unwrap_or_else(PoisonError::into_inner);
        let long = &mut *guard;
        if long.next != at {
            return Err(Stop::Full);
        }
        if piece == Piece::First {
            long.groups.reset();
            long.failed = false;
        }
        let result = if long.failed { Err(Stop::Full) } else { batch.fold_long(&self.shape, &mut long.groups, piece) };
        long.failed = result.is_err();
        long.next += 1;
        self.turn.notify_all();
        result
    }

    fn send(&self, batch: Box<StreamBatch>) {
        let mut queue = lock_unpoison(&self.queue);
        queue.todo.push_back(batch);
        queue.out += 1;
        self.work.notify_one();
    }

    /// A folded batch, if there is one already.
    fn ready(&self) -> Option<Box<StreamBatch>> {
        let mut queue = lock_unpoison(&self.queue);
        let batch = queue.done.pop()?;
        queue.out -= 1;
        Some(batch)
    }

    /// Waits for a folded batch; `None` when no batch is out.
    fn wait(&self) -> Result<Option<Box<StreamBatch>>, SiftError> {
        let mut queue = lock_unpoison(&self.queue);
        while queue.out > 0 {
            if let Some(batch) = queue.done.pop() {
                queue.out -= 1;
                return Ok(Some(batch));
            }
            if queue.stopped {
                return Err(SiftError::invariant("a worker of the parallel fold stopped early"));
            }
            if let Some(mut batch) = queue.todo.pop_front_if(|_| self.leader_folds) {
                drop(queue);
                self.fold(&mut batch, 0);
                queue = lock_unpoison(&self.queue);
                queue.out -= 1;
                return Ok(Some(batch));
            }
            queue = self.ready.wait(queue).unwrap_or_else(PoisonError::into_inner);
        }
        Ok(None)
    }
}

/// The leader's side: fills batches, sends them and takes the groups.
#[derive(Debug)]
pub(crate) struct Sender {
    crew: Arc<Crew>,
    stage: Box<StreamBatch>,
    /// The stage goes on with a fact whose first rows were sent.
    long: bool,
    free: Vec<Box<StreamBatch>>,
    pieces: u64,
    started: bool,
    pub(crate) batches: u64,
}

impl Sender {
    /// `None` when the limits leave no room for two threads.
    pub(crate) fn new(shape: &Arc<StreamShape>, outer: Option<&Arc<OuterShape>>, limits: Limits) -> Option<Self> {
        let arms = shape.arms.len();
        let worker_bytes = (arms * FIRST_CELLS * size_of::<Cell<u16>>()) as u64;
        let outer_bytes = outer.map_or(0, |outer| outer.bytes() as u64);
        let (sent, threads, with_outer) = two_stream_par_budget(
            limits.threads,
            limits.batch_bytes,
            size_of::<Crew>() as u64,
            StreamBatch::bytes(shape) as u64,
            worker_bytes,
            outer_bytes,
            MAX_BATCHES,
        )?;
        let half = limits.hash_bytes / 2;
        let cap = |bytes: u64, cell, max| par_arm_cap(bytes.max(worker_bytes), arms as i32, cell, max) as usize;
        let cells = cap(half / threads as u64, size_of::<Cell<u16>>(), MAX_CELLS);
        let long_cells = cap(half, size_of::<Cell<Words>>(), MAX_LONG_CELLS);
        let sealed_bytes = (outer_bytes * 4).max(limits.hash_bytes / (sent as u64 + 1));
        let outer = outer.filter(|_| with_outer);
        let batch = || {
            let outer = outer.map(|outer| OuterBatch::new(Arc::clone(outer), sealed_bytes));
            Box::new(StreamBatch::new(shape, outer))
        };
        let crew = Crew {
            shape: Arc::clone(shape),
            queue: Mutex::new(Queue { todo: VecDeque::new(), done: Vec::new(), out: 0, stopped: false }),
            work: Condvar::new(),
            ready: Condvar::new(),
            long: Mutex::new(LongFact { groups: Groups::fixed(arms, long_cells), next: 0, failed: false }),
            turn: Condvar::new(),
            workers: (0..threads).map(|_| Mutex::new(Groups::fixed(arms, cells))).collect(),
            leader_folds: limits.leader_folds,
        };
        Some(Self {
            crew: Arc::new(crew),
            stage: batch(),
            long: false,
            free: (0..sent).map(|_| batch()).collect(),
            pieces: 0,
            started: false,
            batches: 0,
        })
    }

    pub(crate) const fn merges_outer(&self) -> bool {
        self.stage.outer.is_some()
    }

    fn retire<T: StreamTarget>(&mut self, mut batch: Box<StreamBatch>, leader: &mut Leader<T>) -> Result<(), Halt> {
        leader.target.check_interrupts()?;
        self.batches += 1;
        leader.emit(&batch)?;
        batch.clear();
        self.free.push(batch);
        Ok(())
    }

    fn retire_ready<T: StreamTarget>(&mut self, leader: &mut Leader<T>) -> Result<(), Halt> {
        while let Some(batch) = self.crew.ready() {
            self.retire(batch, leader)?;
        }
        Ok(())
    }

    /// An empty batch, for which it may have to wait.
    fn empty<T: StreamTarget>(&mut self, leader: &mut Leader<T>) -> Result<Box<StreamBatch>, Halt> {
        self.retire_ready(leader)?;
        loop {
            if let Some(batch) = self.free.pop() {
                return Ok(batch);
            }
            leader.target.check_interrupts()?;
            let batch =
                self.crew.wait()?.ok_or_else(|| SiftError::invariant("a batch of the parallel fold is lost"))?;
            self.retire(batch, leader)?;
        }
    }

    fn send<T: StreamTarget>(&mut self, next: Box<StreamBatch>, leader: &mut Leader<T>) -> Result<(), Halt> {
        if !self.started {
            leader.target.start(&self.crew)?;
            self.started = true;
        }
        self.crew.send(core::mem::replace(&mut self.stage, next));
        self.retire_ready(leader)
    }

    /// Sends the facts of the stage, but not the last one when the scan may go on with it.
    fn publish<T: StreamTarget>(&mut self, all: bool, leader: &mut Leader<T>) -> Result<(), Halt> {
        let mut next = self.empty(leader)?;
        if !all {
            self.stage.keep_whole_facts(&mut next);
        }
        self.send(next, leader)
    }

    fn publish_piece<T: StreamTarget>(&mut self, piece: Piece, leader: &mut Leader<T>) -> Result<(), Halt> {
        let next = self.empty(leader)?;
        self.stage.piece = Some((piece, self.pieces));
        self.pieces += 1;
        self.long = piece != Piece::Last;
        self.send(next, leader)
    }

    pub(crate) fn push<T: StreamTarget>(
        &mut self,
        slice: &StreamSlice<'_>,
        leader: &mut Leader<T>,
    ) -> Result<(), Halt> {
        self.retire_ready(leader)?;
        let mut at = 0;
        while let Some(run) = slice.runs.get(at) {
            let rows = slice.end(at) - run.start;
            let mut fits = self.stage.rows.len + rows <= VEC_LEN;
            if self.stage.rows.ends_with(run.id) {
                if !fits && !self.long && self.stage.rows.facts.len() > 1 {
                    self.publish(false, leader)?;
                    fits = self.stage.rows.len + rows <= VEC_LEN;
                }
                if !fits {
                    self.publish_piece(if self.long { Piece::Middle } else { Piece::First }, leader)?;
                }
            } else if self.long {
                self.publish_piece(Piece::Last, leader)?;
            } else if !fits {
                self.publish(true, leader)?;
            }
            let room = run.start + VEC_LEN - self.stage.rows.len;
            let more = (at + 1..slice.runs.len()).take_while(|&next| !self.long && slice.end(next) <= room).count();
            let end = at + 1 + more;
            self.stage.rows.append(slice, at..end);
            at = end;
        }
        let whole = self.stage.rows.facts.last().is_some_and(|&start| start >= TARGET_ROWS);
        if whole && !self.long { self.publish(false, leader) } else { Ok(()) }
    }

    /// Sends the rest and waits for all groups.
    pub(crate) fn finish<T: StreamTarget>(&mut self, leader: &mut Leader<T>) -> Result<(), Halt> {
        if self.long {
            self.publish_piece(Piece::Last, leader)?;
        } else if self.stage.rows.len >= CREW_MIN_ROWS || self.started && self.stage.rows.len > 0 {
            self.publish(true, leader)?;
        }
        loop {
            leader.target.check_interrupts()?;
            let Some(batch) = self.crew.wait()? else {
                break;
            };
            self.retire(batch, leader)?;
        }
        leader.fold_rows(&self.stage.rows, 0..self.stage.rows.len)
    }
}

impl StreamBatch {
    /// Folds a piece of a long fact; the last one takes the groups.
    fn fold_long(&mut self, shape: &StreamShape, groups: &mut Groups<Words>, piece: Piece) -> Result<(), Stop> {
        for row in 0..self.rows.len {
            groups.add(shape, &ByWords, &self.rows.row(row), None)?;
        }
        if piece != Piece::Last {
            return Ok(());
        }
        groups.roll_up(shape, &ByWords, None)?;
        if let Some(outer) = &mut self.outer {
            outer.reset();
            outer.begin_fact(groups.len());
        }
        for group in groups.finished(&shape.folding) {
            if let Some(outer) = &mut self.outer {
                outer.add(&group, |key| group.key[key], 1);
            }
            self.long_groups.push(group);
        }
        Ok(())
    }
}
