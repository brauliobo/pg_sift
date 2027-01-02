//! The background worker that runs the jobs of all sessions on one device.
use crate::gpu::device;
use crate::gpu::shared::{Ask, GpuShared, Kind, Reply, Slot, WAIT_SLICE, Want, now_us};
use crate::host::{gpu_shared, sift_mem_release_os, sift_shm_register_before_exit};
use core::ffi::c_int;
use core::time::Duration;
use sift_gpu::job::{Outcome, Status};
use sift_gpu::shm::{GpuSlotState, GpuWorkerState, SIFT_GPU_STAGE_BYTES};
use sift_gpu::wire::{Arrived, Parcel, read_keys};
use sift_gpu::worker_proto::{WorkerIdleAction, is_unanswered, worker_idle_action, worker_wire_limit};
use sift_host::SiftError;
use sift_pg_base::pg::latch::{self, Process, WaitEvent};
use sift_pg_base::pg::shmem::ShmLock;
use sift_pg_base::pg::worker::Worker;
use sift_pg_base::pg::{PgError, check_interrupts, pg_entry};
use sift_vulkan::Caps;
use std::time::Instant;

const IDLE_WAIT: Duration = Duration::from_secs(1);
const ENDED: &str = "the GPU worker ended";

impl GpuShared {
    /// Makes this process the worker; `None` when there is one.
    fn enter(&self) -> Option<Want> {
        let mut board = self.board.lock();
        if board.worker.is_alive() {
            return None;
        }
        board.worker = Process::me();
        Some(board.want)
    }
    /// Says whether the device is open; false when no session waits for it.
    fn settle(&self, opened: Result<Caps, String>) -> bool {
        let mut board = self.board.lock();
        if board.state != GpuWorkerState::Starting {
            return false;
        }
        match opened {
            Ok(caps) => (board.state, board.caps) = (GpuWorkerState::Ready, caps),
            Err(why) => {
                (board.state, board.failed_at_us, board.why) = (GpuWorkerState::Failed, now_us(), why.as_str().into());
            }
        }
        board.state == GpuWorkerState::Ready
    }
    /// Answers what is still open, then says that there is no worker.
    fn leave(&self) {
        if self.board.read().worker != Process::me() {
            return;
        }
        for slot in &self.slots {
            let mut slot = slot.lock();
            if is_unanswered(slot.state) {
                (slot.reply, slot.used) = (Reply::refusal(Status::Lost, ENDED), 0);
                slot.finish();
            }
        }
        let mut board = self.board.lock();
        board.worker = Process::NONE;
        if board.state != GpuWorkerState::Failed {
            board.state = GpuWorkerState::Stopped;
        }
    }
}
extern "C" fn at_exit(_code: c_int, _arg: usize) {
    match gpu_shared(false) {
        Ok(Some(shared)) => shared.leave(),
        Ok(None) => {}
        Err(error) => sift_pg_base::kept::keep(error),
    }
    device::close();
}

/// A slot whose job runs.
#[derive(Debug)]
struct Running<'a> {
    shared: &'a GpuShared,
    slot: &'a ShmLock<Slot>,
}
impl<'a> Running<'a> {
    fn take(shared: &'a GpuShared, slot: &'a ShmLock<Slot>) -> Option<Self> {
        let mut taken = slot.lock();
        if taken.state != GpuSlotState::Submitted {
            return None;
        }
        taken.state = if taken.cancelled { GpuSlotState::Free } else { GpuSlotState::Running };
        (!taken.cancelled).then_some(Self { shared, slot })
    }
    fn is_cancelled(&self) -> bool {
        latch::is_ending() || self.slot.read().cancelled
    }
    /// Passes the page to the session and waits to get it back; false when that never comes.
    fn exchange(&self, state: GpuSlotState) -> Result<bool, SiftError> {
        {
            let mut slot = self.slot.lock();
            let owner = slot.owner;
            slot.pass(state, owner);
        }
        loop {
            {
                let mut slot = self.slot.lock();
                if slot.state == GpuSlotState::Running {
                    return Ok(true);
                }
                if latch::is_ending() || slot.cancelled || !slot.owner.is_alive() {
                    slot.state = GpuSlotState::Running;
                    slot.reply = Reply::refusal(Status::Lost, ENDED);
                    return Ok(false);
                }
            }
            latch::wait_uninterrupted(Some(WAIT_SLICE), WaitEvent::EXTENSION)?;
        }
    }
    /// All bytes of the job; `None` when the session went away.
    fn read(&self, bytes: usize) -> Result<Option<Vec<u8>>, SiftError> {
        let mut job = Vec::new();
        if job.try_reserve_exact(bytes).is_err() {
            self.refuse("out of memory for a job");
            return Ok(None);
        }
        loop {
            let before = job.len();
            job.extend_from_slice(self.slot.read().filled());
            if job.len() >= bytes || job.len() == before {
                return Ok(Some(job));
            }
            if !self.exchange(GpuSlotState::ReqPage)? {
                return Ok(None);
            }
        }
    }
    fn refuse(&self, why: &str) {
        let mut slot = self.slot.lock();
        (slot.reply, slot.used) = (Reply::refusal(Status::Failed, why), 0);
    }
    /// Leaves the last page of the answer in the slot.
    fn answer(&self, reply: Reply, mut parcel: Parcel<'_>) -> Result<(), SiftError> {
        self.slot.lock().reply = reply;
        loop {
            self.slot.lock().fill(&mut parcel);
            if parcel.left() == 0 || !self.exchange(GpuSlotState::Page)? {
                return Ok(());
            }
        }
    }
    fn answer_run(&self, out: &Outcome<'_>) -> Result<(), SiftError> {
        if out.status == Status::Cancelled && latch::is_ending() {
            return self.answer(Reply::refusal(Status::Lost, ENDED), Parcel::default());
        }
        let reply = Reply {
            status: out.status,
            answer: out.answer,
            accs: out.accs.len(),
            candidates: out.candidates.len(),
            why: out.why.as_str().into(),
        };
        self.answer(reply, if out.status.has_data() { Parcel::answer(out) } else { Parcel::default() })
    }
    fn run(&self, ask: &Ask) -> Result<(), SiftError> {
        let limit = worker_wire_limit(ask.spec.host_budget, crate::consts::MAX_ALLOC_SIZE as u64);
        if ask.bytes > limit.max(SIFT_GPU_STAGE_BYTES as u64) {
            self.refuse(TOO_LONG);
            return Ok(());
        }
        let Some(bytes) = self.read(ask.bytes as usize)? else { return Ok(()) };
        let Some(job) = Arrived::read(&ask.shape, &bytes) else {
            self.refuse("the job of a session is not whole");
            return Ok(());
        };
        let granules = job.granules();
        let ran = device::with(|gpu| self.answer_run(&gpu.run(&job.job(ask.spec, &granules), &|| self.is_cancelled())));
        ran.unwrap_or_else(|| {
            self.refuse("no device is open");
            Ok(())
        })
    }
    fn resident(&self, ask: &Ask) -> Result<(), SiftError> {
        let keys = read_keys(self.slot.read().filled());
        let found = device::with(|gpu| gpu.fit_cache(ask.tables).then(|| gpu.resident(&keys))).flatten();
        let status = if found.is_some() { Status::Ok } else { Status::Failed };
        self.answer(Reply { status, ..Reply::default() }, Parcel::bytes(found.unwrap_or_default()))
    }
    fn serve(&self) -> Result<(), SiftError> {
        let ask = self.slot.read().ask;
        match device::follow(&ask.want) {
            Err(why) => self.refuse(&why),
            Ok(caps) => {
                self.shared.board.lock().caps = caps;
                if caps.software && !ask.want.software {
                    self.refuse("the only device is a software one, which sift.gpu = on alone may use");
                } else {
                    match ask.kind {
                        Kind::Run => self.run(&ask)?,
                        Kind::Resident => self.resident(&ask)?,
                    }
                }
            }
        }
        self.slot.lock().finish();
        sift_mem_release_os(ask.bytes as usize);
        Ok(())
    }
}
pub(crate) const TOO_LONG: &str = "the job exceeds the wire transfer limit";

fn serve_all(shared: &GpuShared) -> Result<(), SiftError> {
    let (mut last, mut is_released) = (Instant::now(), false);
    loop {
        let mut has_run = false;
        for slot in &shared.slots {
            if let Some(job) = Running::take(shared, slot) {
                job.serve()?;
                has_run = true;
            }
        }
        check_interrupts()?;
        if has_run {
            (last, is_released) = (Instant::now(), false);
            continue;
        }
        match worker_idle_action(last.elapsed().as_micros() as i64, 0, is_released) {
            WorkerIdleAction::Exit => return Ok(()),
            WorkerIdleAction::ReleaseDevice => {
                device::close();
                sift_mem_release_os(usize::MAX);
                is_released = true;
            }
            WorkerIdleAction::Wait => {}
        }
        latch::wait(Some(IDLE_WAIT), WaitEvent::EXTENSION)?;
    }
}
#[pg_entry]
pub fn sift_tgv_gpu_worker_main() -> Result<(), PgError> {
    Worker::enter()?;
    let Some(shared) = gpu_shared(true)? else { return Ok(()) };
    let Some(want) = shared.enter() else { return Ok(()) };
    // SAFETY: the callback stays as long as the process.
    sift_shm_register_before_exit(at_exit, 0);
    if shared.settle(device::follow(&want)) { Ok(serve_all(shared)?) } else { Ok(()) }
}
