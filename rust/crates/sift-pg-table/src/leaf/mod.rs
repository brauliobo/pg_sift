use crate::am::opts::sift_tbl_f2_load_options;
use crate::types::CSiftColDeltaPartMap;
use sift_pg_base::host_result;
use sift_pg_base::pg::{McxtOps, McxtRef};
use sift_pg_base::zero::FromZeros;
pub mod am;
pub mod aux;
pub mod cache;
pub mod cd;
pub mod cd_disk;
pub mod cd_exec;
pub mod cd_fold;
pub mod cd_maint;
pub mod ddl;
pub mod dispatch;
pub mod dml;
pub mod helpers;
pub use crate::leaf::helpers::*;
pub mod lock;
pub mod lock_ops;
pub use crate::leaf::lock_ops::*;
pub mod mvcc;
pub mod page_smp;
pub mod scan;
pub mod scan_prune;
pub mod slot_fetch;
#[cfg(feature = "testing")]
pub mod test_sql;
pub mod vac;
pub mod vm;
pub mod wide_spill;
use crate::host::visit_range_inner;
use crate::types::CSiftF2Store;
use core::cell::UnsafeCell;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::offset_of;
use sift_abi::ffi::CRelFileLocator;
pub use sift_abi::format::{SIFT_PART_EXT_REMOTE, SIFT_PART_FLAG_DV_SETTLED};
pub use sift_abi::pg::FIRST_NORMAL_XID;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f2_manifest::bounds::BoundBytes;
use sift_f2_manifest::partlist_stream::EntryVisitor;
use sift_f2_manifest::wire::SiftPartitionEntry;
use sift_host::SiftError;
pub const SIFT_TBL_ROWS_PER_VBLOCK: u32 = 291;
pub use crate::common::{SIFT_PD_TID_SUCC, SIFT_TBL_OFFMASK_WORDS, SIFT_XSTAT_COMMITTED};
pub const SIFT_XSTAT_SELF: i32 = 4;
/// Mirror of `SiftTblTidPool` (`src/col/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftTblTidPool {
    pub next_vblock: u64,
    pub end_vblock: u64,
    pub ensure_nrows: u64,
    pub ensure_epoch: u64,
    pub refill_vblocks: u32,
    pub next_off: u16,
    pub _pad: u16,
}
sift_pg_base::from_zeros!(CSiftTblTidPool);
const _: () = assert!(core::mem::size_of::<CSiftTblTidPool>() == 40);
/// Prefix mirror of `SiftTblF2Extra` (`src/col/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftTblF2ExtraPrefix {
    pub pool: CSiftTblTidPool,
    pub initialized: bool,
    pub has_wide: bool,
    pub has_unique: bool,
    pub has_exclusion: bool,
    pub _pad: u32,
    pub key_attrs: *mut c_void,
    pub hot_blocking_attrs: *mut c_void,
    pub summarized_attrs: *mut c_void,
    pub protected_attrs: *mut c_void,
    pub bulk: *mut c_void,
    pub path_parts: *mut std::collections::HashSet<u64>,
    pub defaults: *mut c_void,
}
sift_pg_base::from_zeros!(CSiftTblF2ExtraPrefix);
const _: () = assert!(offset_of!(CSiftTblF2ExtraPrefix, pool) == 0);
const _: () = assert!(offset_of!(CSiftTblF2ExtraPrefix, initialized) == 40);
/// Mirror of `SiftF2PackedTry` (`src/table/f2/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftF2PackedTry {
    pub hit: *const c_void,
    pub arg: *mut c_void,
    pub manifest_ver: u64,
    pub found: bool,
    pub _pad: [u8; 7],
}
const _: () = assert!(core::mem::size_of::<CSiftF2PackedTry>() == 32);
const _: () = assert!(offset_of!(CSiftF2PackedTry, found) == 24);
/// Mirror of `SiftPendDelIndex` (`src/col/f2/del/pend.h`).
pub use crate::types::CSiftPendDelIndex;
const _: () = assert!(offset_of!(CSiftPendDelIndex, mask) == 28);
const _: () = assert!(offset_of!(CSiftPendDelIndex, htab) == 32);
#[inline]
pub fn tbl_extra(store: &crate::types::CSiftF2Store) -> &UnsafeCell<CSiftTblF2ExtraPrefix> {
    // SAFETY: the host data of a table store starts with this prefix and lives as long as the store.
    unsafe { &*store.host_data.cast() }
}
#[inline]
pub fn pdel_idx_may_hit_granule(px: &CSiftPendDelIndex, ti: &sift_abi::ffi::CSiftTidIndexEntry) -> bool {
    ti.tid_max >= px.tid_min && ti.tid_min <= px.tid_max && (ti.blk_bloom & px.blk_bloom) != 0
}
#[inline]
pub unsafe fn pdel_idx_has(px: &CSiftPendDelIndex, tid: u64) -> bool {
    unsafe { crate::host::sift_f2d_pdel_idx_has(core::ptr::from_ref(px).cast(), tid) }
}
#[inline]
pub fn dvd_part_takes(d: &sift_pg_base::abi::sift_types::CSiftPartDesc) -> bool {
    d.dv_blk != crate::common::INVALID_BLOCK_NUMBER
        && (u32::from(d.flags) & SIFT_PART_FLAG_DV_SETTLED) == 0
        && d.ndead > 0
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftF2PgIo {
    pub p0: *mut c_void,
    pub p1: *mut c_void,
    pub p2: *mut c_void,
    pub p3: *mut c_void,
    pub p4: *mut c_void,
    pub cp0: *const c_void,
    pub cp1: *const c_void,
    pub u0: u64,
    pub u1: u64,
    pub u2: u64,
    pub i0: i64,
    pub i1: i64,
    pub a: u32,
    pub b: u32,
    pub c: u32,
    pub b0: bool,
    pub b1: bool,
    pub b2: bool,
}
sift_pg_base::from_zeros!(CSiftF2PgIo);
impl Default for CSiftF2PgIo {
    fn default() -> Self {
        FromZeros::new_zeroed()
    }
}
pub(crate) fn check_interrupts() -> Result<(), SiftError> {
    unsafe { host_result!(crate::host::sift_f2_pg_check_interrupts_try()) }
}
fn read_col_meta(rel: &HostRel) -> Result<sift_f2_manifest::wire::SiftColMetaPageData, SiftError> {
    let meta =
        sift_pg_base::guard::host_out(sift_f2_manifest::wire::SiftColMetaPageData::default(), |output, eb| unsafe {
            crate::host::sift_f2_pg_col_meta_read_try(rel, output, eb)
        })?;
    Ok(meta)
}
/// Hands the partitions that hold keys of `[lo, hi)` to `visit`, in key order.
pub fn visit_partitions(
    rel: &HostRel,
    lo: Option<&BoundBytes>,
    hi: Option<&BoundBytes>,
    visit: EntryVisitor<'_>,
) -> Result<(), SiftError> {
    let meta = read_col_meta(rel)?;
    if meta.partdir_root_blk != INVALID_BLOCK_NUMBER {
        visit_range_inner(rel, meta.partdir_root_blk, meta.partdir_level as u16, lo, hi, false, visit)?;
    }
    Ok(())
}
pub fn partitions(
    rel: &HostRel,
    lo: Option<&BoundBytes>,
    hi: Option<&BoundBytes>,
) -> Result<Vec<SiftPartitionEntry>, SiftError> {
    let mut found = Vec::new();
    visit_partitions(rel, lo, hi, &mut |entry| {
        found.push(*entry);
        Ok(())
    })?;
    Ok(found)
}
pub fn alloc_mcxt<'a>(
    parent: sift_pg_base::pg::McxtRef<'a>,
    name: &'static CStr,
) -> Result<sift_pg_base::pg::McxtRef<'a>, SiftError> {
    let cx = crate::f2::pg::allocset(parent.as_ptr(), name.as_ptr())?;
    // SAFETY: the new context is a child of `parent`.
    unsafe { cx.as_ref() }.ok_or_else(|| SiftError::invariant("no memory context"))
}
pub fn def_att_info(rel: &HostRel, att: c_int) -> Result<(u64, &CStr), SiftError> {
    let info = crate::f2::pg::def_attr(rel.as_ptr(), att)?;
    // SAFETY: the name is in the tuple descriptor of the open relation.
    Ok((info.flags, unsafe { CStr::from_ptr(info.name) }))
}
pub unsafe fn stage_add_packed(
    rel: &HostRel,
    ts: &mut crate::types::CTxnStage,
    key: &[u8; sift_abi::format::SIFT_BOUND_BYTES],
    tid: u64,
    by: crate::types::CStageBy,
    cells: &[sift_pg_base::abi::sift_types::CSiftCell],
    elems: &[Option<&sift_pg_base::abi::sift_types::CSiftCell>],
) -> Result<(), SiftError> {
    let groups = if elems.is_empty() { core::ptr::null() } else { elems.as_ptr().cast() };
    unsafe { crate::host::sift_r3_stage_add(rel.as_ptr(), ts, key.as_ptr(), tid, by, cells.as_ptr().cast(), groups) }
}
pub fn col_delta_part_map_ref(map: Option<PgRef<'_, CSiftColDeltaPartMap>>) {
    if let Some(m) = map.map(|m| unsafe { &mut *m.as_ptr() }) {
        if m.refcnt == 1 {
            for owner in m.owners {
                if !owner.is_null() {
                    unsafe { sift_r3_lru_hold(owner) };
                }
            }
        }
        m.refcnt += 1;
    }
}
pub use crate::leaf::dispatch::cd::*;
pub use crate::leaf::dispatch::d::*;
use crate::types::{CSiftF2GranuleBuf, CSiftF2Loc, CSiftF2PartPin};
use sift_pg_base::pg::borrow::PgRef;
enum Hold<'a> {
    Granule(PgRef<'a, CSiftF2GranuleBuf>),
    Pin(PgRef<'a, CSiftF2PartPin>),
    SharedGranule(PgRef<'a, CSiftF2GranuleBuf>),
}
fn hold(resource: Hold<'_>) -> Result<(), SiftError> {
    match resource {
        Hold::Granule(g) => crate::f2::pg::gbuf_hold(g.as_ptr().cast()).map(|_| ()),
        Hold::Pin(pin) => crate::f2::pg::pin_hold(pin.as_ptr().cast()).map(|_| ()),
        Hold::SharedGranule(g) => crate::f2::pg::gbuf_hold_ref(g.as_ptr().cast()).map(|_| ()),
    }
}
fn hold_location(loc: &CSiftF2Loc) -> Result<(), SiftError> {
    let gb =
        unsafe { PgRef::from_raw(loc.gb.cast()) }.ok_or_else(|| SiftError::invariant("missing location granule"))?;
    hold(Hold::Granule(gb))
}
pub use sift_pg_core::sys::root::extent::SiftExtVec as CExtVec;
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CMetaCommon {
    pub magic: u32,
    pub format_major: u16,
    pub format_minor: u16,
    pub am_kind: u16,
    pub struct_size: u16,
    pub crc32c: u32,
    pub compat_flags: u64,
    pub ro_compat_flags: u64,
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CColHostVis {
    pub vis: *mut sift_abi::handles::SiftVis,
    pub guard: *mut sift_abi::handles::SiftVisF2Guard,
}
use crate::common::CSiftF2ColMap;
use crate::types::CSiftColRemap;
use sift_abi::HostMemCtx;
use sift_pg_col::host::types::{CGranuleView, CSiftPart, CTidIndexEntry};
#[repr(C)]
#[derive(Debug)]
pub struct CSiftF2HostOps {
    pub host_kind: c_int,
    pub am_kind: c_int,
    pub base_compat_flags: u64,
    pub hot_tier: bool,
    pub build_col_map: Option<
        unsafe extern "C" fn(
            *const CSiftF2Store,
            *mut HostRel,
            *const CSiftPart,
            *mut HostMemCtx,
        ) -> *mut CSiftF2ColMap,
    >,
    pub reclaim_dead_blobs:
        Option<unsafe extern "C" fn(*mut HostRel, *const CSiftF2Store, *const CGranuleView, *const u64, *mut CExtVec)>,
    pub release_wide_ref: Option<unsafe extern "C" fn(*mut HostRel, *const c_char, u32, *mut CExtVec)>,
    pub filter_granule_vis:
        Option<unsafe extern "C" fn(*mut CColHostVis, *const CTidIndexEntry, *const u64, u16, *mut u64) -> u16>,
    pub needs_heap_vet: Option<unsafe extern "C" fn(*const CSiftF2Store, *const CMetaCommon) -> bool>,
    pub read_wide_blob:
        Option<unsafe extern "C" fn(*mut HostRel, *const c_char, u32, u32, i16, *mut HostMemCtx) -> usize>,
    pub on_stage_written: Option<unsafe extern "C" fn(*mut HostRel)>,
    pub load_options: unsafe extern "C" fn(*mut HostRel, *mut CSiftF2Store, *mut HostMemCtx),
    pub build_col_remap: Option<
        unsafe extern "C" fn(
            *const CSiftF2Store,
            *mut HostRel,
            *const CSiftPart,
            *mut HostMemCtx,
        ) -> *const CSiftColRemap,
    >,
    pub reset_shred_keys: unsafe extern "C" fn(*mut HostRel, *const CSiftF2Store),
    pub key_leaf: Option<unsafe extern "C" fn(*const CSiftF2Store, c_int, *const c_char, c_int) -> c_int>,
}
const _: () = assert!(core::mem::size_of::<CSiftF2HostOps>() == 112);
unsafe extern "C" fn tbl_reset_shred_keys_rs(_rel: *mut HostRel, store: *const CSiftF2Store) {
    unsafe { crate::host::sift_col_shred_reset_keys((*store).paths.cast()) };
}
#[unsafe(no_mangle)]
pub static sift_tbl_host_ops: CSiftF2HostOps = CSiftF2HostOps {
    host_kind: 1,
    am_kind: 3,
    base_compat_flags: (1 << 0) | (1 << 1) | (1 << 2) | (1 << 6),
    hot_tier: false,
    build_col_map: Some(crate::f2::api_ddl::sift_tbl_f2_build_col_map),
    reclaim_dead_blobs: Some(crate::f2::api_ddl::sift_tbl_blob_reclaim),
    release_wide_ref: Some(crate::f2::api_ddl::sift_tbl_blob_release_ref),
    filter_granule_vis: None,
    needs_heap_vet: None,
    read_wide_blob: Some(crate::f2::api_ddl::sift_tbl_blob_read),
    on_stage_written: Some(crate::lock::api::sift_tbl_rowlock_staged_written),
    load_options: sift_tbl_f2_load_options,
    build_col_remap: Some(crate::f2::api_ddl::sift_tbl_f2_build_col_remap),
    reset_shred_keys: tbl_reset_shred_keys_rs,
    key_leaf: Some(crate::f2::api_ddl::sift_tbl_f2_key_leaf_c),
};
#[inline]
pub fn cd_callback_op(io: &mut CSiftF2PgIo) -> Result<(), SiftError> {
    unsafe { host_result!(sift_f2_pg_lock_op_try(15, io)) }
}
pub use crate::leaf::dispatch::slot_pack_tid as sift_f2_pg_slot_tid;
#[inline]
pub fn sift_f2_pg_point(name: &core::ffi::CStr) {
    let mut io = CSiftF2PgIo { a: 0, cp0: name.as_ptr().cast(), ..Default::default() };
    unsafe { sift_f2_pg_misc_op(&mut io) };
}
#[inline]
pub unsafe fn sift_f2_pg_gate(phase: c_int) {
    let mut io = CSiftF2PgIo { a: 1, b: phase as u32, ..Default::default() };
    unsafe { sift_f2_pg_misc_op(&mut io) };
}
#[inline]
pub unsafe fn sift_f2_pg_phase_visit_tbl(which: c_int) {
    let mut io = CSiftF2PgIo { a: 2, b: which as u32, ..Default::default() };
    unsafe { sift_f2_pg_misc_op(&mut io) };
}
#[inline]
/// # Safety
/// The context is not used past the transaction.
pub unsafe fn sift_f2_pg_top_xact_cx<'a>() -> McxtRef<'a> {
    let mut io = CSiftF2PgIo { a: 4, ..Default::default() };
    unsafe { sift_f2_pg_misc_op(&mut io) };
    unsafe { McxtRef::from_raw(io.p1.cast()) }
}
enum Serializable<'a> {
    Needed(&'a sift_abi::HostSnap),
    ConflictOut(&'a sift_abi::HostSnap, u32),
    Relation(&'a sift_abi::HostSnap),
    Page(&'a sift_abi::HostSnap, u64),
    ConflictIn(u64),
}
fn ser_op(rel: &HostRel, check: Serializable<'_>) -> Result<bool, SiftError> {
    match check {
        Serializable::Needed(s) => crate::f2::pg::serial_needed(rel.as_ptr(), s.as_ptr()),
        Serializable::ConflictOut(s, xid) => crate::f2::pg::serial_out(rel.as_ptr(), xid, s.as_ptr()).map(|()| false),
        Serializable::Relation(s) => crate::f2::pg::serial_rel(rel.as_ptr(), s.as_ptr()).map(|()| false),
        Serializable::Page(s, tid) => {
            crate::f2::pg::serial_page(rel.as_ptr(), (tid >> 16) as u32, s.as_ptr()).map(|()| false)
        }
        Serializable::ConflictIn(tid) => {
            crate::f2::pg::check_conflict(rel.as_ptr(), core::ptr::null_mut(), (tid >> 16) as u32).map(|()| false)
        }
    }
}
pub fn sys_rel_gone(relid: u32, rnum: u32) -> Result<bool, SiftError> {
    crate::f2::pg::rel_gone(relid, rnum)
}
pub fn col_meta_shm(rel: &HostRel) -> Result<(u64, u32, u32), SiftError> {
    let meta = read_col_meta(rel)?;
    let peek = crate::f2::pg::meta_shm(rel.as_ptr(), core::ptr::from_ref(&meta).cast())?;
    Ok((peek.total, peek.visible, peek.frozen))
}
pub fn pd_lock_page(rel: &HostRel, blk: u32, pid: u32) -> Result<i32, SiftError> {
    crate::f2::pg::pd_lock(rel.as_ptr(), blk, pid)
}
unsafe extern "C" {
    pub fn sift_f2_pg_misc_op(io: &mut CSiftF2PgIo);
    fn sift_f2_pg_rel_info(
        rel: &HostRel,
        loc: Option<&mut CRelFileLocator>,
        relid: Option<&mut u32>,
        relhash: Option<&mut u32>,
        flags: Option<&mut u8>,
    );
    pub fn sift_f2_pg_xid_nonmvcc_sees(s: &sift_abi::HostSnap, xid: u32, ins: bool) -> bool;
    pub fn sift_f2_pg_pr_init_hook();
}
#[derive(Debug, Default)]
pub struct HostRelFacts {
    pub loc: CRelFileLocator,
    pub relid: u32,
    pub relhash: u32,
    pub flags: u8,
}
pub fn rel_info(rel: &HostRel) -> HostRelFacts {
    let mut i = HostRelFacts::default();
    let (loc, relid, relhash, flags) = (&mut i.loc, &mut i.relid, &mut i.relhash, &mut i.flags);
    unsafe { sift_f2_pg_rel_info(rel, Some(loc), Some(relid), Some(relhash), Some(flags)) };
    i
}
pub(crate) fn file_locator(rel: &HostRel) -> CRelFileLocator {
    let mut loc = CRelFileLocator::default();
    unsafe { sift_f2_pg_rel_info(rel, Some(&mut loc), None, None, None) };
    loc
}
pub(crate) fn rel_flags(rel: &HostRel) -> u8 {
    let mut flags = 0;
    unsafe { sift_f2_pg_rel_info(rel, None, None, None, Some(&mut flags)) };
    flags
}
#[inline]
pub unsafe fn sift_f2_pg_xid_flags(xid: u32) -> u8 {
    unsafe {
        u8::from(sift_pg_sys::pg::TransactionIdIsCurrentTransactionId(xid))
            | (u8::from(sift_pg_base::pg::externs::TransactionIdIsInProgress(xid)) << 1)
            | (u8::from(sift_pg_base::pg::externs::TransactionIdDidCommit(xid)) << 2)
    }
}
sift_pg_base::pg_status! {
    pub fn sift_f2_pg_lock_op_try(op: c_int, io: &mut CSiftF2PgIo);
}
use crate::host::sift_r3_lru_hold;
