//! What the sessions share with the worker of the device, and how a session hands it a job.
use crate::gpu::settings;
use core::ffi::c_int;
use core::fmt;
use core::time::Duration;
use sift_gpu::job::{Answer, Fault, JobSpec, Report, Status};
use sift_gpu::shm::{GpuSlotState, GpuWorkerState, SIFT_GPU_SLOTS, SIFT_GPU_STAGE_BYTES};
use sift_gpu::wire::{JobShape, Parcel};
use sift_gpu::worker_proto::{EnsureWorkerAction, ensure_worker_action};
use sift_host::SiftError;
use sift_pg_base::pg::latch::{self, Process, WaitEvent};
use sift_pg_base::pg::shmem::{ShmGuard, ShmLock};
use sift_pg_base::pg::worker::{StartAt, WorkerSpec};
use sift_vulkan::Caps;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

/// How long a wait lasts at most before its condition is looked at again.
pub(crate) const WAIT_SLICE: Duration = Duration::from_millis(crate::consts::WAIT_SLICE_MS as u64);
/// How long a session waits for a free slot.
const SLOT_WAIT: Duration = Duration::from_millis(20);
const WORKER_GONE: &str = "the GPU worker is gone";

/// A short text in shared memory; a longer one is cut.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct SharedText<const N: usize> {
    len: usize,
    bytes: [u8; N],
}
impl<const N: usize> Default for SharedText<N> {
    fn default() -> Self {
        Self { len: 0, bytes: [0; N] }
    }
}
impl<const N: usize> From<&str> for SharedText<N> {
    fn from(text: &str) -> Self {
        let len = (0..=N.min(text.len())).rfind(|&len| text.is_char_boundary(len)).unwrap_or(0);
        let mut bytes = [0; N];
        bytes[..len].copy_from_slice(&text.as_bytes()[..len]);
        Self { len, bytes }
    }
}
impl<const N: usize> fmt::Display for SharedText<N> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&String::from_utf8_lossy(&self.bytes[..self.len.min(N)]))
    }
}
impl<const N: usize> fmt::Debug for SharedText<N> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

/// The device that the settings of a session ask for.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct Want {
    cache_mb: u32,
    pub software: bool,
    pub device: SharedText<64>,
}
impl Want {
    pub fn of_session() -> Self {
        Self {
            cache_mb: settings::cache_mb().max(0) as u32,
            software: settings::is_forced(),
            device: settings::device().as_str().into(),
        }
    }
    pub fn cache_bytes(&self) -> u64 {
        u64::from(self.cache_mb) << 20
    }
}

#[repr(u32)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum Kind {
    #[default]
    Run = 0,
    /// Which chunks are on the device?
    Resident = 1,
}
/// What a session asks of the worker. The bytes go through the pages.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Ask {
    pub want: Want,
    pub kind: Kind,
    pub spec: JobSpec,
    pub shape: JobShape,
    /// For chunks on the device: the bytes of the tables that they must leave room for.
    pub tables: u64,
    pub bytes: u64,
}
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Reply {
    pub status: Status,
    pub answer: Answer,
    pub accs: usize,
    pub candidates: usize,
    pub why: SharedText<160>,
}
impl Reply {
    pub fn refusal(status: Status, why: &str) -> Self {
        Self { status, why: why.into(), ..Self::default() }
    }
}
/// A job on its way. The state says who may use the page.
#[repr(C)]
#[derive(Debug)]
pub struct Slot {
    pub(crate) state: GpuSlotState,
    /// The session does not wait for the answer any more.
    pub(crate) cancelled: bool,
    pub(crate) owner: Process,
    pub(crate) ask: Ask,
    pub(crate) reply: Reply,
    pub(crate) used: usize,
    pub(crate) page: [u8; SIFT_GPU_STAGE_BYTES],
}
impl Slot {
    /// Passes the page on: to the worker with `Submitted` and `Running`, to the session with the other states.
    pub(crate) fn pass(&mut self, state: GpuSlotState, to: Process) {
        self.state = state;
        to.wake();
    }
    pub(crate) fn fill(&mut self, parcel: &mut Parcel<'_>) {
        self.used = parcel.fill(&mut self.page);
    }
    pub(crate) fn filled(&self) -> &[u8] {
        &self.page[..self.used.min(SIFT_GPU_STAGE_BYTES)]
    }
    /// Ends the job: the session reads the last page, or nobody does.
    pub(crate) fn finish(&mut self) {
        let is_awaited = !self.cancelled && self.owner.is_alive();
        self.pass(if is_awaited { GpuSlotState::Done } else { GpuSlotState::Free }, self.owner);
    }
}
#[repr(C)]
#[derive(Debug)]
pub(crate) struct Board {
    pub state: GpuWorkerState,
    pub worker: Process,
    pub failed_at_us: u64,
    /// The device to open first.
    pub want: Want,
    pub caps: Caps,
    /// Why there is no worker.
    pub why: SharedText<160>,
}
#[repr(C)]
#[derive(Debug)]
pub struct GpuShared {
    pub tranche: c_int,
    pub(crate) board: ShmLock<Board>,
    pub(crate) slots: [ShmLock<Slot>; SIFT_GPU_SLOTS],
}
impl GpuShared {
    /// # Safety
    /// No other process may use this segment before initialization finishes.
    pub unsafe fn init(storage: &mut core::mem::MaybeUninit<Self>, tranche: c_int) {
        let at = storage.as_mut_ptr();
        const { assert!(core::mem::offset_of!(Slot, page) + SIFT_GPU_STAGE_BYTES == size_of::<Slot>()) };
        let head = size_of::<ShmLock<Slot>>() - SIFT_GPU_STAGE_BYTES;
        // SAFETY: the memory is that of the value, and zero bytes are valid for all but the locks. The page is the end of
        // a slot and has only bytes, so it can stay as it is, and the server gives it memory when a job needs it.
        unsafe {
            (*at).tranche = tranche;
            (&raw mut (*at).board).write_bytes(0, 1);
            ShmLock::init(&raw mut (*at).board, tranche, |_| ());
            for slot in 0..SIFT_GPU_SLOTS {
                let slot = &raw mut (*at).slots[slot];
                slot.cast::<u8>().write_bytes(0, head);
                ShmLock::init(slot, tranche, |_| ());
            }
        }
    }
    fn is_ready(&self) -> bool {
        let board = self.board.read();
        board.state == GpuWorkerState::Ready && board.worker.is_alive()
    }
    fn wake_worker(&self) {
        let worker = self.board.read().worker;
        worker.wake();
    }
    /// Gives up a start that no worker answers; false when one runs.
    fn abandon_start(&self, why: &str) -> bool {
        let mut board = self.board.lock();
        let is_abandoned = board.state == GpuWorkerState::Starting && !board.worker.is_alive();
        if is_abandoned {
            (board.state, board.why) = (GpuWorkerState::Stopped, why.into());
        }
        is_abandoned
    }
    fn start_worker(&self) -> Result<bool, SiftError> {
        let worker = WorkerSpec {
            entry: c"sift_gpu_worker_main",
            name: "sift gpu worker",
            kind: "sift gpu",
            database: false,
            start: StartAt::Consistent,
            restart: None,
            arg: 0,
            extra: &[],
        };
        let is_started = || match worker.start()? {
            Some(worker) => Ok(worker.wait_started()?.is_some()),
            None => Ok(false),
        };
        let started = is_started().inspect_err(|_: &SiftError| {
            self.abandon_start("");
        })?;
        Ok(started || !self.abandon_start("no background worker could be started (max_worker_processes)"))
    }
    /// The device of the worker, which it starts when there is none, or why there is no worker.
    pub fn ensure_worker(&self) -> Result<Result<Caps, String>, SiftError> {
        let start = Instant::now();
        loop {
            let mut board = self.board.lock();
            let waited = start.elapsed().as_millis() as i32;
            match ensure_worker_action(board.state, board.worker.is_alive(), board.failed_at_us, now_us(), waited) {
                EnsureWorkerAction::Ready => return Ok(Ok(board.caps)),
                EnsureWorkerAction::FailedCached => return Ok(Err(board.why.to_string())),
                EnsureWorkerAction::ClaimAndRegister => {
                    (board.state, board.want, board.why) =
                        (GpuWorkerState::Starting, Want::of_session(), SharedText::default());
                    drop(board);
                    if !self.start_worker()? {
                        return Ok(Err(self.board.read().why.to_string()));
                    }
                }
                EnsureWorkerAction::WaitSlice => {
                    drop(board);
                    latch::wait(Some(WAIT_SLICE), WaitEvent::EXTENSION)?;
                }
                EnsureWorkerAction::Timeout => {
                    drop(board);
                    let why = "the GPU worker did not start in time";
                    self.abandon_start(why);
                    return Ok(Err(why.into()));
                }
            }
        }
    }
    fn claim(&'static self, ask: Ask) -> Result<Option<Claim>, SiftError> {
        let start = Instant::now();
        loop {
            for slot in &self.slots {
                let Some(mut taken) = slot.try_lock() else { continue };
                let is_left = matches!(taken.state, GpuSlotState::Claimed | GpuSlotState::Done);
                if taken.state == GpuSlotState::Free || is_left && !taken.owner.is_alive() {
                    (taken.state, taken.cancelled) = (GpuSlotState::Claimed, false);
                    (taken.owner, taken.ask) = (Process::me(), ask);
                    return Ok(Some(Claim { shared: self, slot }));
                }
            }
            if start.elapsed() >= SLOT_WAIT {
                return Ok(None);
            }
            latch::wait(Some(WAIT_SLICE), WaitEvent::EXTENSION)?;
        }
    }
    /// Has the worker answer; a refusal is an answer too.
    pub(crate) fn ask(&'static self, ask: Ask, parcel: Parcel<'_>) -> Result<Report, SiftError> {
        let Some(claim) = self.claim(Ask { bytes: parcel.left() as u64, ..ask })? else {
            return Ok(refused(Status::Failed, "every slot of the GPU worker is busy"));
        };
        claim.ask(parcel)
    }
}
pub(crate) fn now_us() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |since| since.as_micros() as u64)
}
pub(crate) fn refused(status: Status, why: &str) -> Report {
    Fault { status, why: why.into() }.into()
}

/// A slot of this session, until it is dropped.
#[derive(Debug)]
struct Claim {
    shared: &'static GpuShared,
    slot: &'static ShmLock<Slot>,
}
impl Claim {
    /// Waits until the page is this session's again; `None` when the worker is gone.
    fn turn(&self) -> Result<Option<ShmGuard<'static, Slot>>, SiftError> {
        loop {
            let slot = self.slot.lock();
            if matches!(slot.state, GpuSlotState::ReqPage | GpuSlotState::Page | GpuSlotState::Done) {
                return Ok(Some(slot));
            }
            drop(slot);
            if !self.shared.is_ready() {
                return Ok(None);
            }
            latch::wait(Some(WAIT_SLICE), WaitEvent::EXTENSION)?;
        }
    }
    fn ask(&self, mut parcel: Parcel<'_>) -> Result<Report, SiftError> {
        let mut words: Vec<i64> = Vec::new();
        let mut state = GpuSlotState::Submitted;
        let mut slot = self.slot.lock();
        slot.fill(&mut parcel);
        loop {
            slot.state = state;
            drop(slot);
            self.shared.wake_worker();
            let Some(next) = self.turn()? else {
                return Ok(refused(Status::Lost, WORKER_GONE));
            };
            (slot, state) = (next, GpuSlotState::Running);
            if slot.state == GpuSlotState::ReqPage {
                if parcel.left() == 0 {
                    return Ok(refused(Status::Lost, "the GPU worker asked for a page past the end of the job"));
                }
                slot.fill(&mut parcel);
                continue;
            }
            words.extend(slot.filled().as_chunks().0.iter().map(|&word| i64::from_ne_bytes(word)));
            if slot.state == GpuSlotState::Done {
                let Reply { status, answer, accs, candidates, why } = slot.reply;
                let report = Report::new(status, why.to_string(), answer, words, accs, candidates);
                return Ok(report.unwrap_or_else(|| refused(Status::Lost, "the answer of the GPU worker is not whole")));
            }
        }
    }
}
impl Drop for Claim {
    fn drop(&mut self) {
        let is_ready = self.shared.is_ready();
        let mut slot = self.slot.lock();
        match slot.state {
            GpuSlotState::Free => {}
            GpuSlotState::Claimed | GpuSlotState::Done => slot.state = GpuSlotState::Free,
            GpuSlotState::Submitted if !is_ready => slot.state = GpuSlotState::Free,
            _ => {
                slot.cancelled = true;
                drop(slot);
                self.shared.wake_worker();
            }
        }
    }
}
