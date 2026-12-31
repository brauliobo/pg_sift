pub mod drop;
pub mod dv;
pub mod orphan_queue;
pub mod orphan_worker;
pub use orphan_worker as b2_drop_worker;
pub mod row_changes;
pub mod rows;
pub mod track;
pub mod transaction_hooks;
pub use crate::abi::consts::SIFT_TOMB_UPDATE;
use crate::bm25::SiftSegEntry;
pub use crate::consts::SIFT_TOMB_LOCK;
use core::ffi::{c_int, c_void};
use core::mem::{offset_of, size_of};
use core::ptr;
use sift_abi::{HostCallInfo, HostRel, PgBitmapset};
pub(crate) use sift_pg_col::host::types::SIFT_TOMB_DELETE;
use sift_pg_sys::pg::HeapTupleData;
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
#[derive(Copy, Clone, Debug)]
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
    _pad0: u16,
    tg_relation: *mut HostRel,
    tg_trigtuple: *mut HeapTupleData,
    tg_oldtable: *mut c_void,
    tg_updatedcols: *mut PgBitmapset,
}
impl Default for TrackTriggerEventC {
    fn default() -> Self {
        Self {
            called_as_trigger: false,
            fired_after: false,
            fired_for_row: false,
            fired_by_insert: false,
            fired_by_update: false,
            has_oldtable: false,
            hot_new: false,
            trig_is_heap_only: false,
            tg_oid: 0,
            tg_relid: 0,
            trig_blk: 0,
            trig_off: 0,
            _pad0: 0,
            tg_relation: ptr::null_mut(),
            tg_trigtuple: ptr::null_mut(),
            tg_oldtable: ptr::null_mut(),
            tg_updatedcols: ptr::null_mut(),
        }
    }
}
impl TrackTriggerEventC {
    /// Unpacks a PostgreSQL trigger `FunctionCallInfo` into a `TrackTriggerEventC`.
    ///
    /// # Safety
    /// `fcinfo` must be a live PostgreSQL `FunctionCallInfo` for the trigger call.
    pub(super) unsafe fn unpack(fcinfo: *mut HostCallInfo) -> Self {
        let mut ev = Self::default();
        unsafe { sift_col_f1_unpack_trigger(fcinfo.cast(), &raw mut ev) };
        ev
    }
    pub(super) fn tg_relation(&self) -> Option<&HostRel> {
        unsafe { self.tg_relation.as_ref() }
    }
    pub(super) fn tg_trigtuple(&self) -> Option<&HeapTupleData> {
        unsafe { self.tg_trigtuple.as_ref() }
    }
    pub(super) fn tg_oldtable(&self) -> *mut c_void {
        self.tg_oldtable
    }
    pub(super) fn tg_updatedcols(&self) -> Option<&PgBitmapset> {
        unsafe { self.tg_updatedcols.as_ref() }
    }
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub(super) struct TrackSegInfoC {
    pub(super) seg_gen: u64,
    pub(super) ndocs: u64,
    pub(super) kind: u8,
    pub(super) format: u8,
    pub(super) flags: u16,
    entry_ptr: *const SiftSegEntry,
}
impl TrackSegInfoC {
    pub(super) fn from_entry(e: &SiftSegEntry) -> Self {
        Self {
            seg_gen: e.seg_gen,
            ndocs: e.ndocs,
            kind: e.kind,
            format: e.format,
            flags: e.flags,
            entry_ptr: ptr::from_ref(e),
        }
    }
    pub(super) fn entry_ptr(&self) -> *const SiftSegEntry {
        self.entry_ptr
    }
}
const _: () = assert!(size_of::<SiftTombC>() == 32);
const _: () = assert!(offset_of!(SiftTombC, key) == 0);
const _: () = assert!(offset_of!(SiftTombC, xid) == 8);
const _: () = assert!(offset_of!(SiftTombC, succ) == 16);
const _: () = assert!(offset_of!(SiftTombC, kind) == 24);
const _: () = assert!(size_of::<SiftTombChanC>() == 16);
const _: () = assert!(size_of::<HearC>() == 16);
const _: () = assert!(offset_of!(HearC, witness) == 8);
pub use crate::common::xid_is_normal;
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
unsafe extern "C" {
    fn sift_col_f1_unpack_trigger(fcinfo: *mut c_void, ev: *mut TrackTriggerEventC);
}
#[unsafe(no_mangle)]
pub static sift_vtbl_f1_track: sift_pg_base::FnTable<11> = sift_pg_base::FnTable([
    drop::sift_rs_col_track_concurrent_valid as *const (),
    drop::sift_rs_col_track_convert as *const (),
    drop::sift_rs_col_track_gone_xact as *const (),
    orphan_worker::sift_col_dead_add as *const (),
    orphan_worker::sift_col_dead_begin as *const (),
    orphan_worker::sift_col_dead_end as *const (),
    orphan_worker::sift_col_dead_note_row as *const (),
    orphan_worker::sift_col_track_check as *const (),
    orphan_worker::sift_col_track_delete_trigger as *const (),
    orphan_worker::sift_col_track_orphan_fired as *const (),
    orphan_worker::sift_col_track_rebaseline as *const (),
]);
