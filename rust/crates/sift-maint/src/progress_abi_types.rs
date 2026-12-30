//! Pure-Rust C-ABI value structs for progress reporting (`#![forbid(unsafe_code)]`).

use crate::progress_consts::{
    IO_COUNT, PROGRESS_CELLS, PROGRESS_HISTORY, PROGRESS_PARTICIPANTS,
};
use core::ffi::c_char;

#[cfg(target_arch = "x86_64")]
pub type SlockT = u8;
#[cfg(not(target_arch = "x86_64"))]
pub type SlockT = core::ffi::c_int;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CProgressHandle {
    pub generation: u64,
    pub epoch: i64,
    pub slot: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CBoundValue {
    pub value: u64,
    pub known: bool,
}

impl CBoundValue {
    #[inline]
    pub const fn known(v: u64) -> Self {
        Self {
            value: v,
            known: true,
        }
    }

    #[inline]
    pub const fn unknown() -> Self {
        Self {
            value: 0,
            known: false,
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct CProgressSample {
    pub pid: i32,
    pub state: i32,
    pub seq: u64,
    pub updated: i64,
    pub done: u64,
    pub bytes: u64,
    pub mem_bytes: u64,
    pub mem_budget: u64,
    pub spills: u64,
    pub io: [u64; IO_COUNT],
    pub value: [u64; PROGRESS_CELLS],
    pub peak: [u64; PROGRESS_CELLS],
    pub reserved: [u64; PROGRESS_CELLS],
    pub measured: u8,
    pub grants: u8,
    pub loss: i32,
    pub wait_event: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct CProgressRow {
    pub handle: CProgressHandle,
    pub parent: u64,
    pub seq: u64,
    pub phase_seq: u64,
    pub pass: u64,
    pub prior_bytes: u64,
    pub db: u32,
    pub role: u32,
    pub session: u32,
    pub rel: u32,
    pub heap: u32,
    pub file: u32,
    pub leader: i32,
    pub proc_num: i32,
    pub leader_start: i64,
    pub started: i64,
    pub planned: i32,
    pub launched: i32,
    pub job: i32,
    pub phase: i32,
    pub label: [c_char; 16],
    pub subphase: [c_char; 20],
    pub refresh_recorded: bool,
    pub inputs_recorded: bool,
    pub step_more: bool,
    pub goal: CBoundValue,
    pub ids: [i32; PROGRESS_CELLS],
    pub ncells: i32,
    pub bounds: [CBoundValue; PROGRESS_CELLS],
    pub prior_temp: u64,
    pub prior_spills: u64,
    pub copied: u64,
    pub carried: u64,
    pub inputs_published: u64,
    pub inputs_remaining: u64,
    pub candidate_granules: u32,
    pub decoded_granules: u32,
    pub candidate_bytes: u64,
    pub decoded_bytes: u64,
    pub unique_written_bytes: u64,
    pub am: u32,
    pub rebuild_reasons: u16,
    pub defer_reasons: u16,
    pub participants: [CProgressSample; PROGRESS_PARTICIPANTS],
}

impl Default for CProgressRow {
    fn default() -> Self {
        Self {
            handle: CProgressHandle::default(),
            parent: 0,
            seq: 0,
            phase_seq: 0,
            pass: 0,
            prior_bytes: 0,
            db: 0,
            role: 0,
            session: 0,
            rel: 0,
            heap: 0,
            file: 0,
            leader: 0,
            proc_num: 0,
            leader_start: 0,
            started: 0,
            planned: 0,
            launched: 0,
            job: 0,
            phase: 0,
            label: [0; 16],
            subphase: [0; 20],
            refresh_recorded: false,
            inputs_recorded: false,
            step_more: false,
            goal: CBoundValue::default(),
            ids: [0; PROGRESS_CELLS],
            ncells: 0,
            bounds: [CBoundValue::default(); PROGRESS_CELLS],
            prior_temp: 0,
            prior_spills: 0,
            copied: 0,
            carried: 0,
            inputs_published: 0,
            inputs_remaining: 0,
            candidate_granules: 0,
            decoded_granules: 0,
            candidate_bytes: 0,
            decoded_bytes: 0,
            unique_written_bytes: 0,
            am: 0,
            rebuild_reasons: 0,
            defer_reasons: 0,
            participants: [CProgressSample::default(); PROGRESS_PARTICIPANTS],
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct CProgressHistory {
    pub sub: u32,
    pub count: i32,
    pub truncated: bool,
    pub rows: [CProgressRow; PROGRESS_HISTORY],
}

impl Default for CProgressHistory {
    fn default() -> Self {
        Self {
            sub: 0,
            count: 0,
            truncated: false,
            rows: [CProgressRow::default(); PROGRESS_HISTORY],
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct CProgressSlotData {
    pub lock: SlockT,
    pub version: u64,
    pub row: CProgressRow,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct CProgressHeaderData {
    pub epoch: i64,
    pub lock: SlockT,
    pub generation: u64,
    pub loss: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct CRelStartInfo {
    pub db: u32,
    pub role: u32,
    pub session: u32,
    pub rel: u32,
    pub heap: u32,
    pub file: u32,
    pub leader: i32,
    pub proc_num: i32,
    pub leader_start: i64,
    pub name: [c_char; 64],
    pub am: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PublishMode {
    CheckpointOnly,
    FreezePhase,
    RetireOperation,
}

#[inline]
pub fn same_operation(r: &CProgressRow, key: CProgressHandle) -> bool {
    r.handle.generation == key.generation && r.handle.epoch == key.epoch
}
