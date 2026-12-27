pub mod orphan_queue;
pub mod orphan_worker;
pub use orphan_worker as b2_drop_worker;
pub mod drop;
pub mod dv;
pub mod row_changes;
pub mod rows;
#[allow(clippy::module_inception)]
pub mod track;
pub mod transaction_hooks;
pub use crate::abi::consts::SIFT_TOMB_UPDATE;
pub use crate::consts::SIFT_TOMB_LOCK;
pub(crate) use crate::dml::core_orch::SIFT_TOMB_DELETE;
use core::ffi::{c_int, c_void};
use core::mem::{offset_of, size_of};
pub const SIFT_TOMB_COMPLETE: u32 = 0x0001;
pub const SIFT_TOMB_FIXED: u32 = 0x0002;
pub const SIFT_TOMB_CURRENT: u32 = SIFT_TOMB_COMPLETE | SIFT_TOMB_FIXED;
pub const SIFT_COL_FORMAT_TOMBDV: u8 = 52;
pub(crate) use crate::store::eng::{SIFT_XID_ABORTED, SIFT_XID_COMMITTED};
pub use sift_abi::pg::{FIRST_NORMAL_XID, INVALID_OID, INVALID_XID};
pub use sift_pg_col::host::types::SiftTombC;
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
pub use crate::col::am::tramps_c::sift_col_track_ctid;
pub use crate::col::pg_prim::{
    sift_cpg_rel_indrelid as sift_r3_trk_index_heapoid, sift_cpg_rel_oid as sift_r3_trk_relid,
};
pub use crate::root::rowkey::sift_col_track_on;
pub(crate) use transaction_hooks::{
    sift_r3_trk_async_maint_ok, sift_r3_trk_baseline, sift_r3_trk_can_reuse_origin,
    sift_r3_trk_catmemo_begin, sift_r3_trk_catmemo_slot, sift_r3_trk_catmemo_valid,
    sift_r3_trk_check_err, sift_r3_trk_check_rowkey_valid, sift_r3_trk_current_xid,
    sift_r3_trk_hear_channel, sift_r3_trk_hear_has_any, sift_r3_trk_index_close,
    sift_r3_trk_index_get_relation, sift_r3_trk_index_is_valid, sift_r3_trk_index_open,
    sift_r3_trk_index_ready, sift_r3_trk_install_triggers, sift_r3_trk_is_heap_am,
    sift_r3_trk_log_create, sift_r3_trk_log_get, sift_r3_trk_log_read_chan,
    sift_r3_trk_log_set_chan, sift_r3_trk_naptime_ms, sift_r3_trk_notice_concurrent_incomplete,
    sift_r3_trk_notice_ctid_queue, sift_r3_trk_now_us, sift_r3_trk_open_heap_briefly,
    sift_r3_trk_rearm_apply, sift_r3_trk_rearm_if_missing, sift_r3_trk_rearmable,
    sift_r3_trk_rechain_rel, sift_r3_trk_reconcile_remove, sift_r3_trk_recovery_in_progress,
    sift_r3_trk_rel_nblocks, sift_r3_trk_repack_witness, sift_r3_trk_request_rearm,
    sift_r3_trk_snap_check, sift_r3_trk_table_close, sift_r3_trk_test_hold_gate,
    sift_r3_trk_track_deaf, sift_r3_trk_xid_is_current, sift_r3_trk_xid_state,
};
#[unsafe(no_mangle)]
pub static sift_vtbl_f1_track: sift_pg_base::FnTable<11> = sift_pg_base::FnTable([
    drop::sift_rs_col_track_concurrent_valid as *const ::core::ffi::c_void,
    drop::sift_rs_col_track_convert as *const ::core::ffi::c_void,
    drop::sift_rs_col_track_gone_xact as *const ::core::ffi::c_void,
    orphan_worker::sift_col_dead_add as *const ::core::ffi::c_void,
    orphan_worker::sift_col_dead_begin as *const ::core::ffi::c_void,
    orphan_worker::sift_col_dead_end as *const ::core::ffi::c_void,
    orphan_worker::sift_col_dead_note_row as *const ::core::ffi::c_void,
    orphan_worker::sift_col_track_check as *const ::core::ffi::c_void,
    orphan_worker::sift_col_track_delete_trigger as *const ::core::ffi::c_void,
    orphan_worker::sift_col_track_orphan_fired as *const ::core::ffi::c_void,
    orphan_worker::sift_col_track_rebaseline as *const ::core::ffi::c_void,
]);
