//! A job that the threads of one process share: they take its items from a queue or a ring, and then its parts.

use crate::abi::consts::{SIFT_ERR_ARENA_FULL, SIFT_ERR_SERIAL};
use crate::csys::par_pool::{self, SIFT_PAR_MAX_THREADS, sift_par_pool_drain, sift_par_pool_start};
use crate::runtime::shm_par::{CShmArena, CShmErr};
use core::ffi::{c_int, c_void};
use core::ptr;
use core::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering};
use sift_host::SiftError;
use sift_pg_base::abi::consts::SIFT_ERR_WORK_MEM;
use sift_pg_base::pg::{check_interrupts, pg_try_call};
pub use sift_pg_f2_scope::shared::{CParArenas, CParCfg, CParOps, CParRange, CParThreadArenas, ParEnd};
use sift_shm::morsel::{LocalMorselQueue, MorselHead};
use std::sync::{Condvar, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Duration;

pub const SIFT_PAR_RING_MAX: usize = 512;
const _: () = assert!(SIFT_PAR_RING_MAX == 2 * SIFT_PAR_MAX_THREADS);
pub const SIFT_PAR_MODE_RING: u32 = 1;
const RING_POLL: Duration = Duration::from_millis(50);
const ITEM_RUNS: u8 = 0;
const DONE: u8 = 1;
const REPLAY: u8 = 2;
const FAILED: u8 = 3;
const NO_ERROR: CShmErr = CShmErr { code: 0, arg0: 0, arg1: 0, hint: ptr::null(), msg: [0; 96] };

pub extern "C" fn sift_morsel_size(n_parts: u32) -> usize {
    MorselHead::size_for(n_parts)
}

/// Items that the leader fills while the helpers work, and whose slots it uses again.
struct Ring {
    lock: Mutex<()>,
    work: Condvar,
    reclaim: Condvar,
    slots: u32,
    published: AtomicU32,
    claimed: AtomicU32,
    released: AtomicU32,
    ended: AtomicBool,
    helpers_waiting: AtomicU32,
    leader_waiting: AtomicBool,
    states: [AtomicU8; SIFT_PAR_RING_MAX],
}

impl Ring {
    fn new(slots: u32) -> Box<Self> {
        Box::new(Self {
            lock: Mutex::new(()),
            work: Condvar::new(),
            reclaim: Condvar::new(),
            slots,
            published: AtomicU32::new(0),
            claimed: AtomicU32::new(0),
            released: AtomicU32::new(0),
            ended: AtomicBool::new(false),
            helpers_waiting: AtomicU32::new(0),
            leader_waiting: AtomicBool::new(false),
            states: core::array::from_fn(|_| AtomicU8::new(ITEM_RUNS)),
        })
    }

    fn lock(&self) -> MutexGuard<'_, ()> {
        self.lock.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn state(&self, item: u32) -> &AtomicU8 {
        &self.states[(item % self.slots) as usize]
    }

    fn try_claim(&self) -> Option<u32> {
        let next = |item| (item < self.published.load(Ordering::Acquire)).then_some(item + 1);
        self.claimed.try_update(Ordering::AcqRel, Ordering::Relaxed, next).ok()
    }

    fn publish(&self, item: u32) {
        self.state(item).store(ITEM_RUNS, Ordering::Relaxed);
        self.published.store(item + 1, Ordering::SeqCst);
        if self.helpers_waiting.load(Ordering::SeqCst) > 0 {
            let _locked = self.lock();
            self.work.notify_one();
        }
    }

    fn end(&self) {
        self.ended.store(true, Ordering::Release);
        let _locked = self.lock();
        self.work.notify_all();
    }

    /// The items that are published and not released. Only the leader changes both ends.
    fn unreleased(&self) -> core::ops::Range<u32> {
        self.released.load(Ordering::Relaxed)..self.published.load(Ordering::Relaxed)
    }
}

enum Source {
    Queue(LocalMorselQueue<2>),
    Ring(Box<Ring>),
}

struct ParRun {
    ops: CParOps,
    ctx: *mut c_void,
    arenas: *mut CParArenas,
    source: Source,
    nthreads: u32,
    /// The first error with which a thread refused to go on.
    refused: OnceLock<CShmErr>,
    halt: AtomicBool,
    next_part: AtomicU32,
    nparts: u32,
    left: [AtomicU64; SIFT_PAR_MAX_THREADS],
}

/// What one thread does in a phase. The leader is worker 0, and only it gets errors of PostgreSQL.
type Work = fn(&ParRun, worker: c_int) -> Result<(), SiftError>;

impl ParRun {
    fn halted(&self) -> bool {
        self.halt.load(Ordering::Relaxed)
    }

    fn halt(&self) {
        self.halt.store(true, Ordering::Relaxed);
        if let Source::Ring(ring) = &self.source {
            let _locked = ring.lock();
            ring.work.notify_all();
            ring.reclaim.notify_one();
        }
    }

    fn refuse(&self, err: CShmErr) {
        self.refused.get_or_init(|| err);
        self.halt();
    }

    /// Runs a function of the job that may raise an error of PostgreSQL. Only the leader does this.
    fn lead<T>(call: impl FnOnce() -> T) -> Result<T, SiftError> {
        // SAFETY: the callers pass only a call of one function with plain arguments.
        unsafe { pg_try_call(call) }
    }

    /// Runs the first phase on the items from `first` to `end`. An error comes with the number of items done.
    fn phase1(&self, worker: c_int, first: u32, end: u32) -> Result<(), (u32, CShmErr)> {
        let Some(phase1) = self.ops.phase1 else { return Ok(()) };
        let (mut done, mut err) = (0, NO_ERROR);
        // SAFETY: the job came with its argument, and every worker has arenas of its own.
        let is_done = unsafe {
            let scratch: *mut CShmArena = &raw mut (*self.arenas).w[worker as usize].scratch;
            (*scratch).used = 0;
            phase1(self.ctx, worker, first, end, scratch, &mut done, &mut err)
        };
        if is_done { Ok(()) } else { Err((done, err)) }
    }

    fn work_queue(&self, queue: &LocalMorselQueue<2>, worker: c_int) -> Result<(), SiftError> {
        let queue = queue.queue();
        while !self.halted()
            && let Some(items) = queue.claim(worker as u32)
        {
            let end = items.first + items.n;
            if let Err((done, err)) = self.phase1(worker, items.first, end) {
                let left = u64::from(items.first + done) | u64::from(end) << 32;
                self.left[worker as usize].store(left, Ordering::Relaxed);
                self.refuse(err);
                break;
            }
            if worker == 0 {
                check_interrupts()?;
            }
        }
        Ok(())
    }

    fn work_item(&self, ring: &Ring, worker: c_int, item: u32) -> u8 {
        let state = match self.phase1(worker, item, item + 1) {
            Ok(()) => DONE,
            Err((_, err)) if matches!(err.code, SIFT_ERR_ARENA_FULL | SIFT_ERR_SERIAL) => REPLAY,
            Err((_, err)) => {
                self.refuse(err);
                FAILED
            }
        };
        ring.state(item).store(state, Ordering::SeqCst);
        state
    }

    fn help_ring(&self, ring: &Ring, worker: c_int) {
        while !self.halted() {
            let ended = ring.ended.load(Ordering::Acquire);
            if let Some(item) = ring.try_claim() {
                self.work_item(ring, worker, item);
                if ring.leader_waiting.load(Ordering::SeqCst) {
                    let _locked = ring.lock();
                    ring.reclaim.notify_one();
                }
                continue;
            }
            if ended {
                break;
            }
            let locked = ring.lock();
            ring.helpers_waiting.fetch_add(1, Ordering::SeqCst);
            let is_idle = |_: &mut ()| {
                !self.halted()
                    && !ring.ended.load(Ordering::Acquire)
                    && ring.claimed.load(Ordering::Acquire) >= ring.published.load(Ordering::SeqCst)
            };
            let _locked = ring.work.wait_while(locked, is_idle).unwrap_or_else(PoisonError::into_inner);
            ring.helpers_waiting.fetch_sub(1, Ordering::SeqCst);
        }
    }

    /// The leader takes back the slot of an item, and first does the item itself when `replay` is set.
    fn release(&self, ring: &Ring, item: u32, replay: bool) -> Result<(), SiftError> {
        let ctx = self.ctx;
        if let Some(fallback) = self.ops.fallback_item.filter(|_| replay) {
            // SAFETY: the job came with its argument.
            Self::lead(|| unsafe { fallback(ctx, item) })?;
        }
        if let Some(release) = self.ops.release_slot {
            // SAFETY: as above.
            Self::lead(|| unsafe { release(ctx, item) })?;
        }
        ring.released.store(item + 1, Ordering::Release);
        Ok(())
    }

    fn release_done(&self, ring: &Ring) -> Result<(), SiftError> {
        for item in ring.unreleased() {
            match ring.state(item).load(Ordering::Acquire) {
                ITEM_RUNS | FAILED => break,
                state => self.release(ring, item, state == REPLAY)?,
            }
        }
        Ok(())
    }

    fn feed(&self, item: u32) -> Result<bool, SiftError> {
        let (feed, ctx) = (self.ops.feed_slot, self.ctx);
        check_interrupts()?;
        // SAFETY: the job came with its argument.
        feed.map_or(Ok(false), |feed| Self::lead(|| unsafe { feed(ctx, item) }))
    }

    fn may_feed(&self) -> Result<bool, SiftError> {
        let (may_feed, ctx) = (self.ops.may_feed, self.ctx);
        // SAFETY: the job came with its argument.
        may_feed.map_or(Ok(true), |may_feed| Self::lead(|| unsafe { may_feed(ctx) }))
    }

    fn wait_for_helpers(&self, ring: &Ring) -> Result<(), SiftError> {
        let locked = ring.lock();
        ring.leader_waiting.store(true, Ordering::SeqCst);
        let mut unreleased = ring.unreleased();
        let is_ready = unreleased.next().is_some_and(|item| ring.state(item).load(Ordering::SeqCst) != ITEM_RUNS);
        if !self.halted() && !is_ready {
            drop(ring.reclaim.wait_timeout(locked, RING_POLL));
        }
        ring.leader_waiting.store(false, Ordering::Relaxed);
        check_interrupts()
    }

    fn lead_ring(&self, ring: &Ring) -> Result<(), SiftError> {
        while !self.halted() {
            self.release_done(ring)?;
            let (unreleased, ended) = (ring.unreleased(), ring.ended.load(Ordering::Relaxed));
            if !ended && (unreleased.len() as u32) < ring.slots && self.may_feed()? {
                if self.feed(unreleased.end)? {
                    ring.publish(unreleased.end);
                } else {
                    ring.end();
                }
            } else if let Some(item) = ring.try_claim() {
                self.work_item(ring, 0, item);
            } else if ended && unreleased.is_empty() {
                break;
            } else {
                self.wait_for_helpers(ring)?;
            }
        }
        Ok(())
    }

    fn work_ring_alone(&self, ring: &Ring) -> Result<(), SiftError> {
        for item in 0.. {
            if self.halted() || !self.feed(item)? {
                break;
            }
            ring.publish(item);
            match self.work_item(ring, 0, item) {
                FAILED => break,
                state => self.release(ring, item, state == REPLAY)?,
            }
        }
        Ok(())
    }

    fn first_phase(&self, worker: c_int) -> Result<(), SiftError> {
        match &self.source {
            Source::Queue(queue) => self.work_queue(queue, worker),
            Source::Ring(ring) if self.nthreads <= 1 => self.work_ring_alone(ring),
            Source::Ring(ring) if worker == 0 => self.lead_ring(ring),
            Source::Ring(ring) => {
                self.help_ring(ring, worker);
                Ok(())
            }
        }
    }

    fn next_part(&self, end: u32) -> Option<u32> {
        (!self.halted()).then(|| self.next_part.fetch_add(1, Ordering::Relaxed)).filter(|&part| part < end)
    }

    fn prepare(&self, _worker: c_int) -> Result<(), SiftError> {
        let Some(prepare) = self.ops.prepare else { return Ok(()) };
        while let Some(thread) = self.next_part(self.nthreads) {
            let mut err = NO_ERROR;
            // SAFETY: the job came with its argument.
            if !unsafe { prepare(self.ctx, thread as c_int, &mut err) } {
                self.refuse(err);
            }
        }
        Ok(())
    }

    fn second_phase(&self, worker: c_int) -> Result<(), SiftError> {
        let Some(phase2) = self.ops.phase2 else { return Ok(()) };
        while let Some(part) = self.next_part(self.nparts) {
            let mut err = NO_ERROR;
            // SAFETY: the job came with its argument, and every worker has arenas of its own.
            let is_done = unsafe {
                let work: *mut CShmArena = &raw mut (*self.arenas).w[worker as usize].work;
                let used = (*work).used;
                let is_done = phase2(self.ctx, worker, part, work, &mut err);
                (*work).used = used;
                is_done
            };
            if !is_done {
                self.refuse(err);
                break;
            }
            if worker == 0 {
                check_interrupts()?;
            }
        }
        Ok(())
    }

    fn seal(&mut self) -> Result<(), SiftError> {
        let Some(seal) = self.ops.seal else { return Ok(()) };
        let (ctx, nparts, mut err) = (self.ctx, &mut self.nparts, NO_ERROR);
        // SAFETY: the job came with its argument.
        if !Self::lead(|| unsafe { seal(ctx, nparts, &mut err) })? {
            self.refuse(err);
        }
        Ok(())
    }

    fn run_phases(&mut self) -> Result<(), SiftError> {
        Phase { run: self, work: Self::first_phase }.run()?;
        if !self.halted() {
            self.seal()?;
        }
        if self.nparts > 0 && self.ops.prepare.is_some() && !self.halted() {
            Phase { run: self, work: Self::prepare }.run()?;
            self.next_part = AtomicU32::new(0);
        }
        if self.nparts > 0 && !self.halted() {
            Phase { run: self, work: Self::second_phase }.run()?;
        }
        Ok(())
    }

    /// Takes back all slots. A job whose slots emit rows when they are released only gets back those of a whole run.
    fn close_ring(&self, is_whole: bool, replay: bool) -> Result<(), SiftError> {
        let Source::Ring(ring) = &self.source else { return Ok(()) };
        if self.ops.release_emits && (!is_whole || self.refused.get().is_some()) {
            return Ok(());
        }
        ring.unreleased().try_for_each(|item| {
            let is_done = ring.state(item).load(Ordering::Relaxed) == DONE;
            self.release(ring, item, replay && !is_done)
        })
    }

    /// The items of the queue that no thread has done.
    fn leftover(&self) -> Vec<CParRange> {
        let Source::Queue(queue) = &self.source else { return Vec::new() };
        let begun =
            self.left.iter().map(|left| left.load(Ordering::Relaxed)).map(|left| (left as u32, (left >> 32) as u32));
        let left = begun.filter(|(lo, hi)| lo < hi).chain(queue.queue().unclaimed());
        left.map(|(lo, hi)| CParRange { lo, hi }).collect()
    }
}

struct Phase<'a> {
    run: &'a ParRun,
    work: Work,
}

/// The helpers of a phase. They have stopped when this is dropped.
struct Helpers<'a>(&'a ParRun);

impl Drop for Helpers<'_> {
    fn drop(&mut self) {
        self.0.halt();
        sift_par_pool_drain();
    }
}

impl Phase<'_> {
    fn run(&self) -> Result<(), SiftError> {
        if self.run.nthreads <= 1 {
            return (self.work)(self.run, 0);
        }
        let phase = ptr::from_ref(self).cast_mut().cast();
        // SAFETY: both functions take a phase, and this one stays until its helpers have stopped.
        unsafe { sift_par_pool_start(self.run.nthreads as c_int, help, stop, phase) };
        let helpers = Helpers(self.run);
        (self.work)(self.run, 0)?;
        core::mem::forget(helpers);
        par_pool::wait()
    }
}

unsafe extern "C" fn help(worker: c_int, phase: *mut c_void) {
    // SAFETY: `Phase::run` passes itself.
    let phase = unsafe { &*phase.cast::<Phase<'_>>() };
    sift_pg_base::ffi_catch_keep!(
        (),
        if let Err(error) = (phase.work)(phase.run, worker) {
            sift_pg_base::kept::keep(error);
        }
    );
}

unsafe extern "C" fn stop(phase: *mut c_void) {
    // SAFETY: as in `help`.
    unsafe { &*phase.cast::<Phase<'_>>() }.run.halt();
}

/// Runs a job with the threads of this process.
///
/// # Safety
/// The functions of the job must accept `ctx`, also from other threads, and `arenas` must have one for each thread.
pub unsafe fn sift_rs_par_run(
    cfg: &CParCfg,
    ops: &CParOps,
    ctx: *mut c_void,
    arenas: *mut CParArenas,
) -> Result<ParEnd, SiftError> {
    let source = if cfg.mode == SIFT_PAR_MODE_RING {
        let default = (2 * cfg.nthreads).min(SIFT_PAR_RING_MAX as u32);
        Source::Ring(Ring::new(if cfg.ring_slots > 0 { cfg.ring_slots } else { default }))
    } else {
        let queue = LocalMorselQueue::default();
        queue.queue().init(&[cfg.items], None, cfg.nthreads);
        Source::Queue(queue)
    };
    let mut run = ParRun {
        ops: *ops,
        ctx,
        arenas,
        source,
        nthreads: cfg.nthreads,
        refused: OnceLock::new(),
        halt: AtomicBool::new(false),
        next_part: AtomicU32::new(0),
        nparts: 0,
        left: core::array::from_fn(|_| AtomicU64::new(0)),
    };
    let phases = run.run_phases();
    let is_whole = phases.is_ok();
    let refused = run.refused.get().copied();
    let drain = ops.overflow_drain.filter(|_| refused.is_some_and(|err| err.code == SIFT_ERR_WORK_MEM));
    if !is_whole || drain.is_none() {
        phases.and(run.close_ring(is_whole, false))?;
    }
    if let Some(drain) = drain {
        run.close_ring(is_whole, true)?;
        let left = run.leftover();
        let (left, n) = (left.as_ptr(), left.len() as u32);
        // SAFETY: as the caller promises.
        ParRun::lead(|| unsafe { drain(ctx, left, n) })?;
        return Ok(ParEnd::Drained);
    }
    if let Some(err) = refused {
        return Ok(ParEnd::Refused(err));
    }
    if let Some(finish) = ops.finish {
        // SAFETY: as the caller promises.
        ParRun::lead(|| unsafe { finish(ctx) })?;
    }
    Ok(ParEnd::Whole)
}
