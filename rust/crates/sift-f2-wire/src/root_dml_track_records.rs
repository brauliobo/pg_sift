//! Pure-Rust data records and constants extracted from `sift-pg-f2-storage` (`#![forbid(unsafe_code)]`).

use core::ffi::c_int;

pub const SIFT_SCOPE_TRACKING_UNSEALED: c_int = 3;

pub const SIFT_SCOPE_STAGED: c_int = 5;

pub const UNCHANGED_NOTES_PER_KB: usize = 4;

pub const TRIGGER_MEMO_N: usize = 4;

#[derive(Copy, Clone, Default, Debug)]
pub struct CTrackWitness {
    pub id: u32,
    pub xmin: u32,
}

#[repr(C)]
#[derive(Debug, Copy, Clone)]
pub struct UnchangedKey {
    pub spc_oid: u32,
    pub db_oid: u32,
    pub rel_number: u32,
    pub tid: [u32; 2],
}

#[derive(Debug)]
#[repr(C)]
pub struct UnchangedNote {
    pub key: UnchangedKey,
    pub subid: u32,
    pub cid: u32,
}

#[derive(Debug, Copy, Clone, Default)]
pub struct TriggerMemo {
    pub heap: u32,
    pub index: u32,
    pub r#gen: u64,
    pub whole: bool,
    pub witness: CTrackWitness,
}

#[derive(Copy, Clone, Default, Debug)]
pub struct CTrackReadinessInfo {
    pub serializable: bool,
    pub snap_mvcc: bool,
    pub meta_ok: bool,
    pub manifest_version: u64,
    pub state_flags: u32,
    pub track_witness: u32,
    pub track_xid: u32,
    pub indisvalid: bool,
    pub inline_seal: bool,
    pub can_inline_try: bool,
    pub index_out: bool,
    pub xid_ended_before: bool,
    pub after_trig_pending: bool,
}
