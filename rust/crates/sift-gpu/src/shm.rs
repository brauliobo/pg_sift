//! 8-slot 4 MiB DSM bgworker protocol (`SiftGpuShm`) mirroring
//! `src/agg/gpu/scan.h` and `src/agg/gpu/slot.{h,c}`.
//!
//! Uses safe `AtomicU64` (`gen << 32 | state`) CAS transitions and exact
//! backend/worker cancellation handshake so neither side leaks a slot.

use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use sift_host::SiftError;

use crate::vk_types::{SIFT_VK_MAXCOLS, VkJob, VkResult, VkStatus};

pub const SIFT_GPU_SHM_MAGIC: u32 = 0x5347_5055; // "SGPU"
pub const SIFT_GPU_SHM_VERSION: u32 = 8;
pub const SIFT_GPU_SLOTS: usize = 8;
pub const SIFT_GPU_STAGE_BYTES: usize = 4 << 20;
pub const SIFT_GPU_LOCAL_BATCH_BYTES: u64 = 128 << 20;
pub const SIFT_GPU_RELEASE_US: u64 = 15_000_000;
pub const SIFT_GPU_IDLE_US: u64 = 60_000_000;
pub const SIFT_GPU_STALE_US: u64 = 10_000_000;
pub const SIFT_GPU_NOT_THERE: u64 = u64::MAX;

/// Wire size of `SiftGpuWireGran` (80 B) + `ncols * SiftGpuWireChunk` (88 B) + optional dead bitmap (1024 B).
#[inline]
pub const fn wire_gran_meta(ncols: u32, has_dead: bool) -> u64 {
    80 + (ncols as u64) * 88 + if has_dead { 1024 } else { 0 }
}

/// Wire size of ops (`nops * 32`) + constant pool (`npool * 4`), 8-byte aligned.
#[inline]
pub const fn wire_job_overhead(nops: u32, npool: u32) -> u64 {
    let ops_b = ((nops as u64) * 32 + 7) & !7;
    let pool_b = ((npool as u64) * 4 + 7) & !7;
    ops_b + pool_b
}

/// Persistent GPU background worker lifecycle state (`SiftGpuWorkerState`).
#[repr(u32)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
pub enum GpuWorkerState {
    #[default]
    Stopped = 0,
    Starting = 1,
    Ready = 2,
    Failed = 3,
    Stopping = 4,
}

impl GpuWorkerState {
    pub const fn from_u32(v: u32) -> Self {
        match v {
            1 => Self::Starting,
            2 => Self::Ready,
            3 => Self::Failed,
            4 => Self::Stopping,
            _ => Self::Stopped,
        }
    }
}

/// State of one DSM slot (`SiftGpuSlotState`).
#[repr(u32)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
pub enum GpuSlotState {
    #[default]
    Free = 0,
    Claimed = 1,
    Submitted = 2,
    Running = 3,
    ReqPage = 4,
    Page = 5,
    Done = 6,
}

impl GpuSlotState {
    pub const fn from_u32(v: u32) -> Self {
        match v {
            1 => Self::Claimed,
            2 => Self::Submitted,
            3 => Self::Running,
            4 => Self::ReqPage,
            5 => Self::Page,
            6 => Self::Done,
            _ => Self::Free,
        }
    }
}

/// Request kind submitted into a slot (`SiftGpuReqKind`).
#[repr(u32)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
pub enum GpuReqKind {
    #[default]
    Run = 0,
    Resident = 1,
}

/// Streaming result partition (`SiftGpuResPart`).
#[repr(u32)]
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum GpuResPart {
    Acc = 0,
    Cand = 1,
    Retry = 2,
}

#[inline]
pub const fn pack_slot_word(slot_gen: u32, st: GpuSlotState) -> u64 {
    ((slot_gen as u64) << 32) | (st as u64)
}

#[inline]
pub const fn slot_word_gen(word: u64) -> u32 {
    (word >> 32) as u32
}

#[inline]
pub const fn slot_word_state(word: u64) -> GpuSlotState {
    GpuSlotState::from_u32(word as u32)
}

/// Claimed slot token guaranteeing the caller carries both `slot_idx` and `slot_gen`.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct SlotClaim {
    pub slot_idx: usize,
    pub slot_gen: u32,
}

/// Slot payload guarded by slot state machine (`word` atomic barrier).
#[derive(Clone, Debug, Default)]
pub struct SlotPayload {
    pub owner_pid: i32,
    pub kind: GpuReqKind,
    pub cache_mb: u32,
    pub software: bool,
    pub device: String,
    pub job: Option<VkJob>,
    pub stage_bytes_used: usize,
    pub status: VkStatus,
    pub result: Option<VkResult>,
    pub error: String,
}

/// One of the `SIFT_GPU_SLOTS` (8) DSM communication slots (`SiftGpuSlot`).
#[derive(Debug)]
pub struct GpuSlot {
    word: AtomicU64,
    cancelled: AtomicU32,
    stage_cap: usize,
    payload: Mutex<SlotPayload>,
}

impl GpuSlot {
    fn new(stage_cap: usize) -> Self {
        Self {
            word: AtomicU64::new(pack_slot_word(1, GpuSlotState::Free)),
            cancelled: AtomicU32::new(0),
            stage_cap,
            payload: Mutex::new(SlotPayload::default()),
        }
    }

    #[inline]
    pub fn read_word(&self) -> u64 {
        self.word.load(Ordering::Acquire)
    }

    #[inline]
    pub fn state(&self) -> GpuSlotState {
        slot_word_state(self.read_word())
    }

    #[inline]
    pub fn generation(&self) -> u32 {
        slot_word_gen(self.read_word())
    }

    #[inline]
    pub fn is_cancelled(&self, slot_gen: u32) -> bool {
        self.cancelled.load(Ordering::Acquire) == slot_gen
    }

    /// CAS move from `(slot_gen, from)` to `(slot_gen, to)` (`sift_gpu_slot_move`).
    pub fn move_state(&self, slot_gen: u32, from: GpuSlotState, to: GpuSlotState) -> bool {
        self.word
            .compare_exchange(
                pack_slot_word(slot_gen, from),
                pack_slot_word(slot_gen, to),
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_ok()
    }

    fn try_claim(&self, owner_pid: i32) -> Option<u32> {
        let cur = self.read_word();
        if slot_word_state(cur) != GpuSlotState::Free {
            return None;
        }
        let prev_gen = slot_word_gen(cur);
        let next_gen = prev_gen.wrapping_add(1).max(1);
        self.word
            .compare_exchange(
                cur,
                pack_slot_word(next_gen, GpuSlotState::Claimed),
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .ok()?;
        if let Ok(mut guard) = self.payload.lock() {
            *guard = SlotPayload {
                owner_pid,
                ..SlotPayload::default()
            };
        }
        Some(next_gen)
    }
}

/// Shared 8-slot DSM coordination segment (`SiftGpuShm`).
#[derive(Debug)]
pub struct SiftGpuShm {
    pub magic: u32,
    pub version: u32,
    pub stage_bytes_per_slot: usize,
    worker_state: AtomicU32,
    worker_pid: AtomicU32,
    heartbeat_us: AtomicU64,
    host_bytes: AtomicU64,
    slots: Vec<GpuSlot>,
}

impl Default for SiftGpuShm {
    fn default() -> Self {
        Self::new()
    }
}

impl SiftGpuShm {
    /// Creates a standard 8-slot 4 MiB-per-slot DSM segment (`SIFT_GPU_SLOTS`, `SIFT_GPU_STAGE_BYTES`).
    pub fn new() -> Self {
        Self::with_stage_bytes(SIFT_GPU_STAGE_BYTES)
    }

    /// Creates an 8-slot DSM segment with custom staging cap per slot (useful in tests).
    pub fn with_stage_bytes(stage_bytes_per_slot: usize) -> Self {
        let slots = (0..SIFT_GPU_SLOTS)
            .map(|_| GpuSlot::new(stage_bytes_per_slot))
            .collect();
        Self {
            magic: SIFT_GPU_SHM_MAGIC,
            version: SIFT_GPU_SHM_VERSION,
            stage_bytes_per_slot,
            worker_state: AtomicU32::new(GpuWorkerState::Stopped as u32),
            worker_pid: AtomicU32::new(0),
            heartbeat_us: AtomicU64::new(0),
            host_bytes: AtomicU64::new(0),
            slots,
        }
    }

    #[inline]
    pub fn slot_count(&self) -> usize {
        self.slots.len()
    }

    #[inline]
    pub fn worker_state(&self) -> GpuWorkerState {
        GpuWorkerState::from_u32(self.worker_state.load(Ordering::Acquire))
    }

    pub fn set_worker_ready(&self, pid: u32, now_us: u64) {
        self.worker_pid.store(pid, Ordering::Release);
        self.heartbeat_us.store(now_us, Ordering::Release);
        self.worker_state
            .store(GpuWorkerState::Ready as u32, Ordering::Release);
    }

    pub fn heartbeat(&self, now_us: u64) {
        self.heartbeat_us.store(now_us, Ordering::Release);
    }

    /// Returns `true` if the worker is `Ready` and its heartbeat is within `SIFT_GPU_STALE_US`.
    pub fn worker_fresh(&self, now_us: u64) -> bool {
        if self.worker_state() != GpuWorkerState::Ready {
            return false;
        }
        let hb = self.heartbeat_us.load(Ordering::Acquire);
        now_us.saturating_sub(hb) <= SIFT_GPU_STALE_US
    }

    #[inline]
    pub fn host_bytes(&self) -> u64 {
        self.host_bytes.load(Ordering::Relaxed)
    }

    /// Claims one of the 8 free slots (`sift_gpu_slot_claim`).
    pub fn claim_slot(&self, owner_pid: i32) -> Option<SlotClaim> {
        for (idx, slot) in self.slots.iter().enumerate() {
            if let Some(slot_gen) = slot.try_claim(owner_pid) {
                return Some(SlotClaim {
                    slot_idx: idx,
                    slot_gen,
                });
            }
        }
        None
    }

    /// Serializes wire-size budget and submits a job into a claimed slot (`CLAIMED -> SUBMITTED`).
    pub fn submit_job(
        &self,
        claim: SlotClaim,
        job: VkJob,
        cache_mb: u32,
        software: bool,
        device: String,
    ) -> Result<(), SiftError> {
        let slot = self
            .slots
            .get(claim.slot_idx)
            .ok_or_else(|| SiftError::InvalidParam {
                msg: format!("invalid GPU slot {}", claim.slot_idx),
            })?;
        let wire_bytes = estimate_job_wire_bytes(&job);
        if wire_bytes > slot.stage_cap as u64 {
            return Err(SiftError::InvalidParam {
                msg: format!(
                    "GPU job wire size {wire_bytes} exceeds slot staging cap {}",
                    slot.stage_cap
                ),
            });
        }
        if let Ok(mut guard) = slot.payload.lock() {
            guard.kind = GpuReqKind::Run;
            guard.cache_mb = cache_mb;
            guard.software = software;
            guard.device = device;
            guard.job = Some(job);
            guard.stage_bytes_used = wire_bytes as usize;
        }
        if !slot.move_state(
            claim.slot_gen,
            GpuSlotState::Claimed,
            GpuSlotState::Submitted,
        ) {
            return Err(SiftError::Invariant {
                msg: "GPU slot generation changed before submit".to_owned(),
            });
        }
        Ok(())
    }

    /// Worker scans for the first `SUBMITTED` slot, transitions it to `RUNNING`, and returns its job.
    pub fn worker_take_next(&self) -> Option<(SlotClaim, VkJob)> {
        for (idx, slot) in self.slots.iter().enumerate() {
            let word = slot.read_word();
            if slot_word_state(word) != GpuSlotState::Submitted {
                continue;
            }
            let slot_gen = slot_word_gen(word);
            if !slot.move_state(slot_gen, GpuSlotState::Submitted, GpuSlotState::Running) {
                continue;
            }
            if slot.is_cancelled(slot_gen) {
                let _ = slot.move_state(slot_gen, GpuSlotState::Running, GpuSlotState::Free);
                continue;
            }
            let job = slot.payload.lock().ok().and_then(|mut g| g.job.take());
            if let Some(j) = job {
                return Some((
                    SlotClaim {
                        slot_idx: idx,
                        slot_gen,
                    },
                    j,
                ));
            }
            let _ = slot.move_state(slot_gen, GpuSlotState::Running, GpuSlotState::Free);
        }
        None
    }

    /// Worker finishes a running slot (`RUNNING -> DONE`), freeing immediately if backend cancelled
    /// (`sift_gpu_slot_finish`).
    pub fn worker_finish(&self, claim: SlotClaim, result: VkResult, error: Option<String>) {
        let Some(slot) = self.slots.get(claim.slot_idx) else {
            return;
        };
        if let Ok(mut guard) = slot.payload.lock() {
            guard.status = result.status;
            guard.result = Some(result);
            guard.error = error.unwrap_or_default();
        }
        let moved = slot.move_state(claim.slot_gen, GpuSlotState::Running, GpuSlotState::Done);
        if moved && slot.is_cancelled(claim.slot_gen) {
            let _ = slot.move_state(claim.slot_gen, GpuSlotState::Done, GpuSlotState::Free);
        }
    }

    /// Backend collects the finished result (`DONE -> FREE`).
    pub fn take_result(&self, claim: SlotClaim) -> Option<(VkStatus, Option<VkResult>, String)> {
        let slot = self.slots.get(claim.slot_idx)?;
        let word = slot.read_word();
        if slot_word_gen(word) != claim.slot_gen || slot_word_state(word) != GpuSlotState::Done {
            return None;
        }
        let out = slot
            .payload
            .lock()
            .ok()
            .map(|mut g| (g.status, g.result.take(), std::mem::take(&mut g.error)));
        let _ = slot.move_state(claim.slot_gen, GpuSlotState::Done, GpuSlotState::Free);
        out
    }

    /// Backend abandons a slot on cancel/error (`sift_gpu_slot_abandon`).
    ///
    /// Exact handshake with `worker_finish`: backend stores `cancelled = slot_gen` then checks state;
    /// if `Claimed` or `Done`, backend frees it directly; if `Submitted`/`Running`, worker frees it.
    pub fn abandon_slot(&self, claim: SlotClaim) {
        let Some(slot) = self.slots.get(claim.slot_idx) else {
            return;
        };
        slot.cancelled.store(claim.slot_gen, Ordering::Release);
        let word = slot.read_word();
        if slot_word_gen(word) != claim.slot_gen {
            return;
        }
        match slot_word_state(word) {
            GpuSlotState::Claimed => {
                let _ = slot.move_state(claim.slot_gen, GpuSlotState::Claimed, GpuSlotState::Free);
            }
            GpuSlotState::Done => {
                let _ = slot.move_state(claim.slot_gen, GpuSlotState::Done, GpuSlotState::Free);
            }
            GpuSlotState::Submitted => {
                if self.worker_state() != GpuWorkerState::Ready {
                    let _ = slot.move_state(
                        claim.slot_gen,
                        GpuSlotState::Submitted,
                        GpuSlotState::Free,
                    );
                }
            }
            GpuSlotState::Running
            | GpuSlotState::ReqPage
            | GpuSlotState::Page
            | GpuSlotState::Free => {}
        }
    }

    pub fn slot_state(&self, slot_idx: usize) -> Option<GpuSlotState> {
        self.slots.get(slot_idx).map(GpuSlot::state)
    }
}

/// Estimates serialized wire size of `job` for DSM staging capacity checks.
pub fn estimate_job_wire_bytes(job: &VkJob) -> u64 {
    let mut total = wire_job_overhead(job.ops.len() as u32, job.pool.len() as u32);
    let ncols = (job.ncols as usize).min(SIFT_VK_MAXCOLS) as u32;
    for g in &job.granules {
        total = total.saturating_add(wire_gran_meta(ncols, g.dead.is_some()));
        for c in g.cols.iter().flatten() {
            if let Some(b) = &c.bytes {
                total = total.saturating_add(((b.len() as u64) + 7) & !7);
            }
        }
    }
    total
}
