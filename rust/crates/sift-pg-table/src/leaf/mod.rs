use crate::am::opts::sift_tbl_f2_load_options;
use crate::types::CSiftColDeltaPartMap;
use sift_pg_base::host_result;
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
pub mod lock;
pub use crate::leaf::helpers::*;
pub mod mvcc;
pub mod page_smp;
pub mod scan;
pub mod scan_prune;
pub mod slot_fetch;
#[cfg(feature = "testing")]
pub mod test_sql;
pub mod vac;
pub mod vm;
use crate::types::CSiftF2Store;
use core::ffi::{c_char, c_int, c_void};
use core::mem::offset_of;
use sift_abi::ffi::CRelFileLocator;
pub use sift_abi::format::{SIFT_PART_EXT_REMOTE, SIFT_PART_FLAG_DV_SETTLED};
pub use sift_abi::pg::FIRST_NORMAL_XID;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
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
    pub path_parts: *mut c_void,
    pub defaults: *mut c_void,
}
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
pub fn tbl_extra(store: &crate::types::CSiftF2Store) -> *mut CSiftTblF2ExtraPrefix {
    store.host_data.cast()
}
#[inline]
pub fn pdel_idx_may_hit_granule(
    px: &CSiftPendDelIndex,
    ti: &sift_abi::ffi::CSiftTidIndexEntry,
) -> bool {
    ti.tid_max >= px.tid_min && ti.tid_min <= px.tid_max && (ti.blk_bloom & px.blk_bloom) != 0
}
#[inline]
pub unsafe fn pdel_idx_has(px: *const CSiftPendDelIndex, tid: u64) -> bool {
    unsafe { crate::host::sift_f2d_pdel_idx_has(px.cast(), tid) }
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
fn read_col_meta(
    rel: *mut HostRel,
) -> Result<sift_f2_manifest::wire::SiftColMetaPageData, SiftError> {
    let meta = sift_pg_base::guard::host_out(
        sift_f2_manifest::wire::SiftColMetaPageData::default(),
        |output, eb| unsafe { crate::host::sift_f2_pg_col_meta_read_try(rel, output, eb) },
    )?;
    Ok(meta)
}
pub fn alloc_mcxt(
    parent: *mut sift_abi::HostMemCtx,
    name: &core::ffi::CStr,
) -> Result<*mut c_void, SiftError> {
    let mut io = CSiftF2PgIo {
        a: 11,
        p1: parent.cast(),
        p2: name.as_ptr().cast_mut().cast(),
        ..Default::default()
    };
    crate::leaf::dispatch::pg_call(129, &mut io)?;
    Ok(io.p3)
}
pub fn def_att_info(rel: *mut HostRel, att: c_int) -> Result<(u64, *const c_char), SiftError> {
    let mut nm = core::ptr::null::<c_char>();
    let mut io = CSiftF2PgIo {
        p0: rel.cast(),
        p3: core::ptr::from_mut(&mut nm).cast(),
        a: 2,
        b: att as u32,
        ..Default::default()
    };
    def_pth_op(&mut io)?;
    Ok((io.u0, nm))
}
pub fn stage_add_packed(
    rel: *mut HostRel,
    ts: *mut sift_abi::HostTransactionStage,
    key: *const u8,
    tid: u64,
    by: crate::types::CStageBy,
    cells: *const c_void,
    elems: *const c_void,
) -> Result<(), SiftError> {
    unsafe { crate::host::sift_r3_stage_add(rel, ts, key, tid, by, cells.cast(), elems.cast()) }
}
pub unsafe fn cd_cb_read_try(
    fn_ptr: *mut c_void,
    ctx: *mut c_void,
    blk: u32,
    dst: *mut c_char,
    why_out: *mut *const c_char,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut io = CSiftF2PgIo {
        a: 0,
        p1: fn_ptr,
        p2: ctx,
        p3: dst.cast(),
        b: blk,
        ..Default::default()
    };
    let st = unsafe { sift_f2_pg_cd_op_try(3, &mut io, err) };
    if st == SiftStatus::Ok {
        unsafe { *why_out = io.cp1.cast() };
    }
    st
}
pub unsafe fn col_delta_part_map_ref(map: *mut CSiftColDeltaPartMap) -> *mut c_void {
    if !map.is_null() {
        let m = unsafe { &mut *map };
        if m.refcnt == 1 {
            for owner in m.owners {
                if !owner.is_null() {
                    unsafe { sift_r3_lru_hold(owner) };
                }
            }
        }
        m.refcnt += 1;
    }
    map.cast()
}
pub unsafe fn cd_cb_bool_try(
    a: u32,
    cb: (*mut c_void, *mut c_void),
    cp0: *const c_void,
    b: u32,
    c: u32,
    out: *mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let (fn_ptr, ctx) = cb;
    let mut io = CSiftF2PgIo {
        a,
        p1: fn_ptr,
        p2: ctx,
        cp0,
        b,
        c,
        ..Default::default()
    };
    let st = unsafe { sift_f2_pg_cd_op_try(3, &mut io, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = io.b0 };
    }
    st
}
pub use crate::leaf::dispatch::c_op_dispatch as c_op;
pub use crate::leaf::dispatch::d_op_dispatch as d_op;
pub use crate::leaf::dispatch::d2_op_dispatch as d2_op;
pub fn lock_op(op: c_int, io: &mut CSiftF2PgIo) -> Result<(), SiftError> {
    unsafe { host_result!(sift_f2_pg_lock_op_try(op, io)) }
}
#[inline]
pub(crate) fn lock_op_a(op: c_int, a: u32) -> Result<CSiftF2PgIo, SiftError> {
    let mut io = CSiftF2PgIo {
        a,
        ..Default::default()
    };
    lock_op(op, &mut io)?;
    Ok(io)
}
pub use crate::leaf::dispatch::cd_op_dispatch as cd_op;
#[inline]
pub(crate) fn cd_op_u2(op: c_int) -> u64 {
    let mut env = CSiftF2PgIo::default();
    let _ = cd_op(op, &mut env);
    env.u2
}
#[inline]
pub(crate) fn cd_op_ab(op: c_int, a: u32, b: u32) {
    let _ = cd_op(
        op,
        &mut CSiftF2PgIo {
            a,
            b,
            ..Default::default()
        },
    );
}
fn hold_resource(kind: u32, resource: *mut c_void) -> Result<*mut c_void, SiftError> {
    let mut io = CSiftF2PgIo {
        a: kind,
        p1: resource,
        ..Default::default()
    };
    crate::leaf::dispatch::pg_call(125, &mut io)?;
    Ok(io.p2)
}
fn hold_gbuf_ref(gb: *mut c_void) -> Result<*mut c_void, SiftError> {
    hold_resource(2, gb)
}
#[inline]
pub fn hold_gbuf_try(gb: *mut c_void) -> Result<*mut c_void, SiftError> {
    hold_resource(0, gb)
}
#[inline]
pub fn hold_pin_try(pin: *mut c_void) -> Result<*mut c_void, SiftError> {
    hold_resource(1, pin)
}
#[repr(C)]
#[derive(Debug)]
pub struct CExtVec {
    pub ext: *mut sift_abi::ffi::CSiftExtent,
    pub n: c_int,
    pub cap: c_int,
}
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
use crate::types::{CSiftColRemap, CSiftRowBuf};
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
    pub reclaim_dead_blobs: Option<
        unsafe extern "C" fn(
            *mut HostRel,
            *const CSiftF2Store,
            *const CGranuleView,
            *const u64,
            *mut CExtVec,
        ),
    >,
    pub release_wide_ref:
        Option<unsafe extern "C" fn(*mut HostRel, *const c_char, u32, *mut CExtVec)>,
    pub on_vacuum_dead_tids: Option<unsafe extern "C" fn(*mut vac::VacCtx, *const u64, u32)>,
    pub filter_granule_vis: Option<
        unsafe extern "C" fn(
            *mut CColHostVis,
            *const CTidIndexEntry,
            *const u64,
            u16,
            *mut u64,
        ) -> u16,
    >,
    pub needs_heap_vet:
        Option<unsafe extern "C" fn(*const CSiftF2Store, *const CMetaCommon) -> bool>,
    pub read_wide_blob: Option<
        unsafe extern "C" fn(*mut HostRel, *const c_char, u32, u32, i16, *mut HostMemCtx) -> usize,
    >,
    pub spill_wide_blobs: Option<unsafe extern "C" fn(*mut HostRel, *mut CSiftRowBuf)>,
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
    pub key_leaf:
        Option<unsafe extern "C" fn(*const CSiftF2Store, c_int, *const c_char, c_int) -> c_int>,
}
const _: () = assert!(core::mem::size_of::<CSiftF2HostOps>() == 128);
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
    on_vacuum_dead_tids: Some(crate::f2::api_slot_vac::sift_tbl_f2_vacuum_dead_tids),
    filter_granule_vis: None,
    needs_heap_vet: None,
    read_wide_blob: Some(crate::f2::api_ddl::sift_tbl_blob_read),
    spill_wide_blobs: Some(crate::f2::api_ddl::sift_tbl_blob_spill_rows),
    on_stage_written: Some(crate::lock::api::sift_tbl_rowlock_staged_written),
    load_options: sift_tbl_f2_load_options,
    build_col_remap: Some(crate::f2::api_ddl::sift_tbl_f2_build_col_remap),
    reset_shred_keys: tbl_reset_shred_keys_rs,
    key_leaf: Some(crate::f2::api_ddl::sift_tbl_f2_key_leaf_c),
};
pub unsafe fn sift_f2_pg_cd_op_try(
    op: c_int,
    io_p: *mut CSiftF2PgIo,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    if op == 3 {
        return unsafe { sift_f2_pg_lock_op_try(15, io_p, err) };
    }
    unsafe { sift_f2_pg_c_op_try(230 + op, io_p, err) }
}
pub use crate::leaf::dispatch::slot_pack_tid as sift_f2_pg_slot_tid;
#[inline]
pub unsafe fn sift_f2_pg_snap_info(
    s: *mut c_void,
    snap_type: *mut c_int,
    curcid: *mut u32,
    xmin: *mut u32,
    xmax: *mut u32,
    spec_tok: *mut u32,
) {
    unsafe { crate::leaf::dispatch::snap_info_raw(s, snap_type, curcid, xmin, xmax, spec_tok) };
}
#[inline]
pub unsafe fn sift_f2_pg_snap_set_dirty(s: *mut c_void, xmin: u32, xmax: u32, spec_tok: u32) {
    unsafe { crate::leaf::dispatch::snap_set_dirty_raw(s, xmin, xmax, spec_tok) };
}
#[inline]
pub unsafe fn sift_f2_pg_point(name: *const c_char) {
    let mut io = CSiftF2PgIo {
        a: 0,
        cp0: name.cast(),
        ..Default::default()
    };
    unsafe { sift_f2_pg_misc_op(&mut io) };
}
#[inline]
pub unsafe fn sift_f2_pg_gate(phase: c_int) {
    let mut io = CSiftF2PgIo {
        a: 1,
        b: phase as u32,
        ..Default::default()
    };
    unsafe { sift_f2_pg_misc_op(&mut io) };
}
#[inline]
pub unsafe fn sift_f2_pg_phase_visit_tbl(which: c_int) {
    let mut io = CSiftF2PgIo {
        a: 2,
        b: which as u32,
        ..Default::default()
    };
    unsafe { sift_f2_pg_misc_op(&mut io) };
}
#[inline]
pub unsafe fn sift_f2_pg_my_db() -> u32 {
    let mut io = CSiftF2PgIo {
        a: 3,
        ..Default::default()
    };
    unsafe { sift_f2_pg_misc_op(&mut io) };
    io.b
}
#[inline]
pub unsafe fn sift_f2_pg_top_xact_cx() -> *mut c_void {
    let mut io = CSiftF2PgIo {
        a: 4,
        ..Default::default()
    };
    unsafe { sift_f2_pg_misc_op(&mut io) };
    io.p1
}
#[inline]
pub unsafe fn sift_f2_pg_module_version() -> *const c_char {
    let mut io = CSiftF2PgIo {
        a: 5,
        ..Default::default()
    };
    unsafe { sift_f2_pg_misc_op(&mut io) };
    io.cp1.cast()
}
pub(crate) unsafe fn serializable_check(
    rel: *mut HostRel,
    snapshot: *mut sift_abi::HostSnap,
    arg: u64,
    op: c_int,
) -> Result<(), SiftError> {
    ser_op(rel, snapshot.cast(), arg, op).map(|_| ())
}
pub fn ser_op(rel: *mut HostRel, s: *mut c_void, arg: u64, op: c_int) -> Result<bool, SiftError> {
    let mut io = CSiftF2PgIo {
        p0: rel.cast(),
        p1: s,
        u0: arg,
        a: op as u32,
        ..Default::default()
    };
    c_op(124, &mut io)?;
    Ok(io.b0)
}
pub fn sys_rel_gone(relid: u32, rnum: u32) -> Result<bool, SiftError> {
    let mut io = CSiftF2PgIo {
        a: relid,
        b: rnum,
        ..Default::default()
    };
    c_op(126, &mut io)?;
    Ok(io.b0)
}
pub fn col_meta_shm(rel: *mut HostRel) -> Result<(u64, u32, u32), SiftError> {
    let meta = read_col_meta(rel)?;
    let mut io = CSiftF2PgIo {
        p0: rel.cast(),
        cp0: core::ptr::from_ref(&meta).cast(),
        ..Default::default()
    };
    c_op(127, &mut io)?;
    Ok((io.u0, io.a, io.b))
}
pub fn pd_lock_page(rel: *mut HostRel, blk: u32, pid: u32) -> Result<i32, SiftError> {
    let mut io = CSiftF2PgIo {
        p0: rel.cast(),
        a: blk,
        b: pid,
        ..Default::default()
    };
    c_op(128, &mut io)?;
    Ok(io.i0 as i32)
}
pub fn vm_op(io: &mut CSiftF2PgIo) -> Result<(), SiftError> {
    c_op(221, io)
}
pub fn upg_op(
    op: c_int,
    relid: u32,
    rel: *mut HostRel,
    u0: u64,
) -> Result<(*mut c_void, u64), SiftError> {
    let mut io = CSiftF2PgIo {
        p0: rel.cast(),
        a: op as u32,
        b: relid,
        u0,
        ..Default::default()
    };
    c_op(130, &mut io)?;
    Ok((io.p1, io.u0))
}
pub fn def_pth_op(io: &mut CSiftF2PgIo) -> Result<(), SiftError> {
    c_op(131, io)
}
unsafe extern "C" {
    pub fn sift_f2_pg_misc_op(io: *mut CSiftF2PgIo);
    pub fn sift_f2_pg_rel_info(
        rel: *mut HostRel,
        loc: *mut CRelFileLocator,
        relid: *mut u32,
        relhash: *mut u32,
        flags: *mut u8,
    );
    pub fn sift_f2_pg_xid_nonmvcc_sees(s: *mut sift_abi::HostSnap, xid: u32, ins: bool) -> bool;
    pub fn sift_f2_pg_pr_init_hook();
}
#[inline]
pub unsafe fn sift_f2_pg_xid_flags(xid: u32) -> u8 {
    unsafe {
        u8::from(sift_pg_base::pg::externs::TransactionIdIsCurrentTransactionId(xid))
            | (u8::from(sift_pg_base::pg::externs::TransactionIdIsInProgress(xid)) << 1)
            | (u8::from(sift_pg_base::pg::externs::TransactionIdDidCommit(xid)) << 2)
    }
}
sift_pg_base::pg_status! {
    pub fn sift_f2_pg_c_op_try(op: c_int, io: *mut CSiftF2PgIo);
    pub fn sift_f2_pg_lock_op_try(op: c_int, io: *mut CSiftF2PgIo);
}
use crate::host::sift_r3_lru_hold;
