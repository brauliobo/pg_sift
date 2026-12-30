//! Pure-Rust C-ABI value types and constants extracted from `sift-pg-f2-storage` (`#![forbid(unsafe_code)]`).

use core::ffi::c_int;

pub const SIFT_KJ_HDR_EMPTY: u32 = 1 << 0;

pub const SIFT_KJ_AGE_MAX: u32 = 1 << 30;

pub const JOURNAL_INCOMPLETE: c_int = 2;

pub const JOURNAL_LINEAGE: c_int = 3;

pub const JOURNAL_TRIMMED: c_int = 4;

pub const JOURNAL_SNAPSHOT: c_int = 5;

pub const JOURNAL_AGED: c_int = 7;

pub const SIFT_JID_OK: c_int = 0;

pub const SIFT_JID_NONE: c_int = 1;

pub const SIFT_JID_NOT_INTEGER: c_int = 2;

pub const SIFT_JID_AMBIGUOUS: c_int = 3;

pub const SIFT_JID_CONFLICT: c_int = 4;

pub const SIFT_KJ_CHG: u32 = 1;

pub const SIFT_KJ_ADD: u32 = 2;

pub const SIFT_KJ_INS: u32 = 3;

pub const SIFT_KJ_MAP: u32 = 4;

pub const SIFT_KJ_MAP_COV: u32 = 5;

pub const SIFT_KJ_ACT_INSERT: u8 = 1;

pub const SIFT_KJ_ACT_UPDATE: u8 = 2;

pub const SIFT_KJ_ACT_DELETE: u8 = 3;

pub const SIFT_KJ_DOM_ENTITY: u8 = 1;

pub const SIFT_KJ_DOM_MAPPING: u8 = 2;

pub const SIFT_KJ_DOM_UNKEYED: u8 = 3;

pub const SIFT_KJ_FL_BEFORE: u16 = 1 << 0;

pub const SIFT_KJ_FL_AFTER: u16 = 1 << 1;

pub const SIFT_KJ_FL_COMPLETE: u16 = 1 << 2;

#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct CJrnlXactInfo {
    pub cur_xid: u32,
    pub cur_subid: u32,
    pub top_xid: u32,
    pub next_xid: u32,
    pub latest_xmin: u32,
    pub in_recovery: bool,
    pub is_serializable: bool,
    pub is_par_worker: bool,
}

#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct CJrnlSnapInfo {
    pub xmin: u32,
    pub is_mvcc: bool,
    pub baseline_in_snap: bool,
}

#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct CJrnlColRelCache {
    pub known: bool,
    pub lineage: u64,
    pub key_att: i16,
    pub hint_lineage: u64,
    pub full_mask: u16,
}
