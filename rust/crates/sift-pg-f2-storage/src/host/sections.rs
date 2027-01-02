use crate::f2::storage::abi::structs::CSiftPartDesc;
use crate::f2::storage::root::maint::inspect::{CInspRelInfo, CInspScopeLens};
use core::ffi::{c_char, c_void};
use sift_abi::handles::{SiftApiRel, SiftPart};
use sift_abi::{HostCallInfo, HostRel};
use sift_host::SiftError;

#[derive(Debug)]
pub struct MaintStatusInfo {
    pub heap: u32,
    pub blockers: u64,
    pub has_stats: bool,
    pub vacuumed: bool,
    pub last_vacuum: i64,
    pub changes: i64,
    pub threshold: i64,
}

#[derive(Debug)]
pub struct WorkerStateInfo {
    pub retry: i64,
    pub code: u32,
    pub running: bool,
    pub skipped: bool,
    pub detail: *const c_char,
    pub sqlstate: *const c_char,
}

#[derive(Debug)]
pub struct ShrinkInfo {
    pub blocks: u64,
    pub min_safe: u64,
    pub horizon: u64,
    pub standby_hz: u64,
    pub vac_reading: bool,
    pub standby_blocks: bool,
    pub blocker: *const c_char,
    pub tail: *const c_char,
    pub policy: *const c_char,
}

#[derive(Debug)]
pub struct SectionsHost {
    pub check_relation: fn(*mut c_void, &HostRel) -> Result<(), SiftError>,
    pub check_journal: fn(*mut c_void, &HostRel) -> Result<(), SiftError>,
    pub check_heap: fn(*mut c_void, &HostRel) -> Result<(), SiftError>,
    pub verify: fn(&HostRel, bool) -> Result<(), SiftError>,
    pub diagnostic_open: fn(Option<&HostCallInfo>, u32, *mut c_void) -> Result<(*mut HostRel, bool), SiftError>,
    pub open: fn(&HostCallInfo, i32) -> Result<(*mut HostRel, u32), SiftError>,
    pub srf: fn(&HostCallInfo, i32) -> Result<*mut c_void, SiftError>,
    pub schema: fn(&HostRel) -> Result<(i32, *const c_char), SiftError>,
    pub job_name: fn(i32) -> *const c_char,
    pub check_maintain: fn(&HostRel) -> Result<(), SiftError>,
    pub clustering: fn(&HostCallInfo) -> Result<usize, SiftError>,
    pub maintain: fn(&HostCallInfo) -> Result<usize, SiftError>,
    pub leaf: fn(&HostRel, i32) -> Result<(bool, *const c_char, *const c_char), SiftError>,
    pub column_name: fn(&HostRel, i32) -> Result<*const c_char, SiftError>,
    pub tracking: fn(&HostRel) -> Result<(bool, bool, bool), SiftError>,
    pub plan_cut: fn(&HostRel, *const c_void, i32, u64, bool) -> Result<i32, SiftError>,
    pub maint_status: fn(&HostRel) -> Result<MaintStatusInfo, SiftError>,
    pub worker_state: fn(&HostRel, u32, *const c_char, u32, u32, *const c_char) -> Result<WorkerStateInfo, SiftError>,
    pub shrink: fn(&HostCallInfo, &HostRel, bool) -> Result<ShrinkInfo, SiftError>,
    pub inspect_open: fn(u32) -> Result<(*mut SiftApiRel, CInspRelInfo), SiftError>,
    pub inspect_close: fn(*mut SiftApiRel),
    pub scope_lens: fn(&HostRel, *const SiftPart) -> Result<Option<CInspScopeLens>, SiftError>,
    pub derived_parts: fn(
        &HostRel,
        unsafe extern "C" fn(*mut HostRel, u64, *const CSiftPartDesc, *mut c_void),
        *mut c_void,
    ) -> Result<(), SiftError>,
    pub maint_is_busy: fn(&HostRel) -> bool,
}
