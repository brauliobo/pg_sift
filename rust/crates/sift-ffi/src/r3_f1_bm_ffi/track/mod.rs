//! Format 1 change tracking (`src/col/f1/track/{dv,rows,track,drop}.c` cutover).

pub mod drop;
pub mod dv;
pub mod rows;
#[allow(clippy::module_inception)]
pub mod track;

use core::ffi::{c_char, c_int, c_void};
use core::mem::{offset_of, size_of};

use sift_abi::{SiftErrBuf, SiftStatus};

pub const SIFT_TOMB_DELETE: u16 = 1;
pub const SIFT_TOMB_UPDATE: u16 = 2;
pub const SIFT_TOMB_LOCK: u16 = 3;
pub const SIFT_TOMB_COMPLETE: u32 = 0x0001;
pub const SIFT_TOMB_FIXED: u32 = 0x0002;
pub const SIFT_TOMB_CURRENT: u32 = SIFT_TOMB_COMPLETE | SIFT_TOMB_FIXED;
pub const SIFT_COL_FORMAT_TOMBDV: u8 = 52;
pub const SIFT_XID_COMMITTED: c_int = 1;
pub const SIFT_XID_ABORTED: c_int = 3;
pub use sift_abi::pg::FIRST_NORMAL_XID;
pub use sift_abi::pg::INVALID_OID;
pub use sift_abi::pg::INVALID_XID;

/// C-ABI mirror of `SiftTomb` (32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftTombC {
    pub key: u64,
    pub xid: u32,
    pub cid: u32,
    pub succ: u64,
    pub kind: u16,
    pub flags: u16,
    pub seq: u32,
}

/// C-ABI mirror of `SiftTombChan` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct SiftTombChanC {
    pub flags: u32,
    pub base_xid: u32,
    pub witness: [u32; 2],
}

/// C-ABI mirror of `Hear` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct HearC {
    pub n: c_int,
    pub whole: bool,
    pub ok: bool,
    pub origin: bool,
    pub _pad0: u8,
    pub witness: u32,
    pub frozen: bool,
    pub _pad1: [u8; 3],
}

/// C-ABI mirror of `TrackTrigger` (8 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct TrackTriggerC {
    pub oid: u32,
    pub relid: u32,
}

/// C-ABI summary of `TriggerData` for `sift_col_f1_track_old_rows`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct TrackTriggerEventC {
    pub called_as_trigger: bool,
    pub fired_after: bool,
    pub fired_for_row: bool,
    pub fired_by_insert: bool,
    pub fired_by_update: bool,
    pub has_oldtable: bool,
    pub hot_new: bool,
    pub trig_is_heap_only: bool,
    pub tg_oid: u32,
    pub tg_relid: u32,
    pub trig_blk: u32,
    pub trig_off: u16,
    pub _pad0: u16,
    pub tg_relation: *mut c_void,
    pub tg_trigtuple: *mut c_void,
    pub tg_oldtable: *mut c_void,
    pub tg_updatedcols: *mut c_void,
}

/// Summary of `SiftDirSnapshot` immutable segments for `dv.rs` and `track.rs`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct TrackSegInfoC {
    pub seg_gen: u64,
    pub ndocs: u64,
    pub kind: u8,
    pub format: u8,
    pub flags: u16,
    pub has_xstamp: bool,
    pub _pad0: [u8; 3],
    pub xstamp: u32,
    pub _pad1: u32,
    pub entry_ptr: *const c_void,
}

const _: () = assert!(size_of::<SiftTombC>() == 32);
const _: () = assert!(offset_of!(SiftTombC, key) == 0);
const _: () = assert!(offset_of!(SiftTombC, xid) == 8);
const _: () = assert!(offset_of!(SiftTombC, succ) == 16);
const _: () = assert!(offset_of!(SiftTombC, kind) == 24);
const _: () = assert!(size_of::<SiftTombChanC>() == 16);
const _: () = assert!(size_of::<HearC>() == 16);
const _: () = assert!(offset_of!(HearC, witness) == 8);

#[inline]
pub const fn xid_is_normal(xid: u32) -> bool {
    xid >= FIRST_NORMAL_XID
}

#[inline]
pub const fn xid_is_valid(xid: u32) -> bool {
    xid != INVALID_XID
}

#[inline]
pub const fn oid_is_valid(oid: u32) -> bool {
    oid != INVALID_OID
}

#[inline]
pub const fn tid_to_key(blk: u32, off: u16) -> u64 {
    ((blk as u64) << 16) | (off as u64)
}

unsafe extern "C" {
    // Shared PG helpers in `src/col/f1/track/r3_pg_hooks.c`.
    pub fn sift_r3_trk_current_xid(out: *mut u32, eb: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_r3_trk_stmt_cid(out: *mut u32, eb: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_r3_trk_xid_is_current(xid: u32) -> bool;
    pub fn sift_r3_trk_xid_state(xid: u32, out: *mut c_int, eb: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_r3_trk_recovery_in_progress() -> bool;
    pub fn sift_r3_trk_is_heap_am(rel: *mut c_void) -> bool;
    pub fn sift_r3_trk_rel_is_temp(rel: *mut c_void) -> bool;
    pub fn sift_r3_trk_rel_nblocks(
        rel: *mut c_void,
        out: *mut u32,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_trk_index_is_valid(index: *mut c_void) -> bool;
    pub fn sift_r3_trk_index_ready(index: *mut c_void) -> bool;
    pub fn sift_r3_trk_index_get_relation(
        indexoid: u32,
        out: *mut u32,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_trk_now_us() -> i64;
    pub fn sift_r3_trk_naptime_ms() -> i32;
    pub fn sift_r3_trk_async_maint_ok(index: *mut c_void) -> bool;
    pub fn sift_col_row_key_on(index: *mut c_void) -> bool;
    pub fn sift_col_track_ctid(index: *mut c_void) -> bool;
    pub fn sift_col_track_on(index: *mut c_void) -> bool;
    pub fn sift_r3_trk_track_deaf(
        heap: *mut c_void,
        out_why: *mut *const c_char,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_trk_check_rowkey_valid(
        heap: *mut c_void,
        index: *mut c_void,
        out_ok: *mut bool,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_trk_log_get(
        index: *mut c_void,
        header_only: bool,
        out_log: *mut *mut c_void,
        out_chan: *mut SiftTombChanC,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_trk_log_create(index: *mut c_void, eb: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_r3_trk_log_set_chan(
        index: *mut c_void,
        log: *mut c_void,
        chan: *const SiftTombChanC,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_trk_log_read_chan(log: *const c_void, out_chan: *mut SiftTombChanC);
    pub fn sift_r3_trk_hear_channel(
        heap: *mut c_void,
        index: *mut c_void,
        out_h: *mut HearC,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_trk_baseline(
        index: *mut c_void,
        heap: *mut c_void,
        log: *mut c_void,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_trk_repack_witness(
        heap: *mut c_void,
        index: *mut c_void,
        witness: *mut u32,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_trk_can_reuse_origin(
        heap: *mut c_void,
        index: *mut c_void,
        out_ok: *mut bool,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_trk_install_triggers(
        heap: *mut c_void,
        index: *mut c_void,
        concurrent: bool,
        out_made: *mut bool,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_trk_notice_concurrent_incomplete(
        index: *mut c_void,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_trk_notice_ctid_queue(index: *mut c_void, eb: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_r3_trk_request_rearm(index: *mut c_void, eb: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_r3_trk_rearm_if_missing(
        index: *mut c_void,
        heap: *mut c_void,
        out_needed: *mut bool,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_trk_rearmable(
        index: *mut c_void,
        heap: *mut c_void,
        out_ok: *mut bool,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_trk_rearm_apply(
        index: *mut c_void,
        heap: *mut c_void,
        out_ok: *mut bool,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_trk_rechain_rel(relid: u32, eb: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_r3_trk_reconcile_remove(index: *mut c_void, eb: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_r3_trk_open_heap_briefly(
        index: *mut c_void,
        lockmode: c_int,
        what: *const c_char,
        out_heap: *mut *mut c_void,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_trk_table_close(
        rel: *mut c_void,
        lockmode: c_int,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_trk_index_open(
        oid: u32,
        lockmode: c_int,
        out_idx: *mut *mut c_void,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_trk_index_close(
        rel: *mut c_void,
        lockmode: c_int,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_trk_hear_has_any(
        index: *mut c_void,
        out_has: *mut bool,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_trk_catmemo_begin(ring: *mut c_void) -> u64;
    pub fn sift_r3_trk_catmemo_valid(ring: *mut c_void, memo_gen: u64) -> bool;
    pub fn sift_r3_trk_catmemo_slot(ring: *mut c_void, n: c_int) -> c_int;
    pub fn sift_r3_trk_snap_check(
        indexoid: u32,
        heapoid: u32,
        snap: *mut c_void,
        base_xid: u32,
        own: bool,
        out_ok: *mut bool,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_trk_test_hold_gate(gate_kind: c_int, eb: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_r3_trk_check_err(
        heap: *mut c_void,
        is_ctid: bool,
        why: *const c_char,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_trk_read_stamps(
        index: *mut c_void,
        out_segs: *mut *mut TrackSegInfoC,
        out_n: *mut c_int,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_r3_trk_free_stamps(segs: *mut TrackSegInfoC);
}

pub use crate::r3_col_ffi::pg_prim::{
    sift_cpg_rel_indrelid as sift_r3_trk_index_heapoid, sift_cpg_rel_oid as sift_r3_trk_relid,
};
