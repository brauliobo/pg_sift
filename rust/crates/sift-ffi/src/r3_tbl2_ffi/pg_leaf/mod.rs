//! Direct Rust implementations replacing the 16 `src/host_pg/table_f2_*_pg.c`
//! C middle-layer files.
//!
//! All orchestration, loops, bitmasks, visibility, VM sweep, caching, DML,
//! scan/prune, slot-fetch, vacuum, col-delta, and row-lock logic lives here
//! (and in `#![forbid(unsafe_code)]` `sift-table-f2` / `sift-table-am`),
//! calling ONLY thin `SIFT_HOST_TRY`-guarded PG C-API leaf primitives in
//! `src/host_pg/table_f2_pg*.c`.

pub(crate) mod am;
pub(crate) mod aux;
pub(crate) mod cache;
pub(crate) mod cd_disk;
pub(crate) mod cd_exec;
pub(crate) mod cd_fold;
pub(crate) mod cd_helpers;
pub(crate) mod cd_maint;
pub(crate) mod ddl;
pub(crate) mod dispatch;
pub(crate) mod dml;
pub(crate) mod helpers;
pub(crate) mod lock;
pub(crate) use helpers::*;
pub(crate) mod mvcc;
pub(crate) mod page_smp;
pub(crate) mod scan;
pub(crate) mod scan_prune;
pub(crate) mod slot_fetch;
#[cfg(feature = "testing")]
pub(crate) mod test_sql;
pub(crate) mod vac;
pub(crate) mod vm;

use core::ffi::{c_char, c_int, c_void};
use core::mem::offset_of;

use sift_abi::ffi::CRelFileLocator;
pub use sift_abi::format::{SIFT_PART_EXT_REMOTE, SIFT_PART_FLAG_DV_SETTLED};
pub use sift_abi::pg::FIRST_NORMAL_XID;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::f2d_storage_ffi::abi_structs::CSiftF2Store;
use crate::guard::host_try;

pub const SIFT_TBL_ROWS_PER_VBLOCK: u32 = 291;
pub const SIFT_TBL_OFFMASK_WORDS: usize = 5;
pub const SIFT_PD_TID_SUCC: u64 = 1u64 << 62;
pub const SIFT_XSTAT_COMMITTED: i32 = 1;
pub const SIFT_XSTAT_SELF: i32 = 4;

/// Mirror of `SiftTblTidPool` (`src/table/f2/tbl.h`).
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
const _: () = assert!(core::mem::size_of::<CSiftTblTidPool>() == 40);

/// Prefix mirror of `SiftTblF2Extra` (`src/table/f2/tbl.h`).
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

/// Mirror of `SiftF2PackedTry` (`src/table/f2/gcache.h`).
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
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPendDelIndex {
    pub tid_min: u64,
    pub tid_max: u64,
    pub blk_bloom: u64,
    pub n: u32,
    pub mask: u32,
    pub htab: *mut u64,
    pub lookup: Option<unsafe extern "C" fn(*mut c_void, u64) -> bool>,
    pub arg: *mut c_void,
    pub parent: *const CSiftPendDelIndex,
}
const _: () = assert!(offset_of!(CSiftPendDelIndex, mask) == 28);
const _: () = assert!(offset_of!(CSiftPendDelIndex, htab) == 32);

/// Returns `*mut CSiftTblF2ExtraPrefix` from a `*const CSiftF2Store`.
#[inline]
pub(crate) unsafe fn tbl_extra(store: *const c_void) -> *mut CSiftTblF2ExtraPrefix {
    unsafe { (*store.cast::<CSiftF2Store>()).host_data.cast() }
}

/// Pure Rust equivalent of `sift_pdel_idx_may_hit_granule`.
#[inline]
pub(crate) fn pdel_idx_may_hit_granule(
    px: &CSiftPendDelIndex,
    ti: &sift_abi::ffi::CSiftTidIndexEntry,
) -> bool {
    ti.tid_max >= px.tid_min && ti.tid_min <= px.tid_max && (ti.blk_bloom & px.blk_bloom) != 0
}

/// Pure Rust equivalent of `sift_pdel_idx_has`.
#[inline]
pub(crate) unsafe fn pdel_idx_has(px: *const CSiftPendDelIndex, tid: u64) -> bool {
    unsafe { crate::r3_f2_gp_ffi::f2d_rust_hooks_c::sift_f2d_pdel_idx_has(px.cast(), tid) }
}

/// Pure Rust equivalent of `sift_dvd_part_takes`.
#[inline]
pub(crate) fn dvd_part_takes(d: &crate::f2d_storage_ffi::abi_structs::CSiftPartDesc) -> bool {
    d.dv_blk != crate::r3_tbl2_ffi::INVALID_BLOCK_NUMBER
        && (u32::from(d.flags) & SIFT_PART_FLAG_DV_SETTLED) == 0
        && d.ndead > 0
}

/// Shared flat argument/result block for `sift_f2_pg_c_op_try`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub(crate) struct CSiftF2PgIo {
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

impl Default for CSiftF2PgIo {
    fn default() -> Self {
        unsafe { core::mem::zeroed() }
    }
}

pub(crate) fn alloc_mcxt(
    parent: *mut c_void,
    name: &core::ffi::CStr,
) -> Result<*mut c_void, SiftError> {
    let mut cx: *mut c_void = core::ptr::null_mut();
    host_try(|eb| unsafe {
        sift_f2_pg_gc_op_try(
            11,
            core::ptr::null_mut(),
            parent,
            name.as_ptr().cast_mut().cast(),
            0,
            0,
            core::ptr::from_mut(&mut cx).cast(),
            core::ptr::null_mut(),
            core::ptr::null_mut(),
            core::ptr::null_mut(),
            eb,
        )
    })?;
    Ok(cx)
}

pub(crate) fn def_att_info(
    rel: *mut c_void,
    att: c_int,
) -> Result<(u64, *const c_char), SiftError> {
    let mut flags = 0u64;
    let mut nm: *const c_char = core::ptr::null();
    host_try(|eb| unsafe {
        sift_f2_pg_def_pth_op_try(
            2,
            rel,
            core::ptr::null_mut(),
            core::ptr::null_mut(),
            att,
            0,
            core::ptr::from_mut(&mut nm).cast(),
            core::ptr::null_mut(),
            &mut flags,
            core::ptr::null_mut(),
            eb,
        )
    })?;
    Ok((flags, nm))
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn vm_call_u64_b(
    rel: *mut c_void,
    op: c_int,
    a: u64,
    b: u64,
    u0: u32,
    u1: u32,
    p0: *mut c_void,
    p1: *mut c_void,
    cp0: *const c_void,
    cp1: *const c_void,
) -> Result<(u64, bool), SiftError> {
    let mut out_u64 = 0u64;
    let mut out_b = false;
    host_try(|eb| unsafe {
        sift_f2_pg_vm_op_try(
            rel,
            op,
            a,
            b,
            u0,
            u1,
            p0,
            p1,
            cp0,
            cp1,
            &mut out_u64,
            &mut out_b,
            eb,
        )
    })?;
    Ok((out_u64, out_b))
}

pub(crate) fn stage_add_packed(
    rel: *mut c_void,
    ts: *mut c_void,
    key: *const u8,
    tid: u64,
    by: crate::r3_f2_gp_ffi::l0_ffi::CStageBy,
    cells: *const c_void,
    elems: *const c_void,
) -> Result<(), SiftError> {
    host_try(|eb| unsafe {
        crate::r3_f2_gp_ffi::l0_ffi::stage::stage_exports::sift_r3_stage_add(
            rel,
            ts,
            key,
            tid,
            by,
            cells.cast(),
            elems.cast(),
            eb,
        )
    })
}

pub(crate) unsafe fn cd_cb_read_try(
    fn_ptr: *mut c_void,
    ctx: *mut c_void,
    blk: u32,
    dst: *mut c_char,
    why_out: *mut *const c_char,
    err: *mut SiftErrBuf,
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

pub(crate) unsafe fn col_delta_part_map_ref(map: *mut c_void) -> *mut c_void {
    if !map.is_null() {
        let m = unsafe {
            &mut *map.cast::<crate::r3_f2_fm_ffi::col_delta_overlay::CSiftColDeltaPartMap>()
        };
        if m.refcnt == 1 {
            for owner in m.owners {
                if !owner.is_null() {
                    unsafe { sift_r3_lru_hold(owner) };
                }
            }
        }
        m.refcnt += 1;
    }
    map
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn cd_cb_bool_try(
    a: u32,
    fn_ptr: *mut c_void,
    ctx: *mut c_void,
    cp0: *const c_void,
    b: u32,
    c: u32,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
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

#[inline]
pub(crate) fn c_op(op: c_int, io: &mut CSiftF2PgIo) -> Result<(), SiftError> {
    dispatch::c_op_dispatch(op, io)
}

#[inline]
pub(crate) fn d_op(op: c_int, io: &mut CSiftF2PgIo) -> Result<(), SiftError> {
    dispatch::d_op_dispatch(op, io)
}

#[inline]
pub(crate) fn d2_op(op: c_int, io: &mut CSiftF2PgIo) -> Result<(), SiftError> {
    dispatch::d2_op_dispatch(op, io)
}

pub(crate) fn lock_op(op: c_int, io: &mut CSiftF2PgIo) -> Result<(), SiftError> {
    host_try(|eb| unsafe { sift_f2_pg_lock_op_try(op, io, eb) })
}

pub(crate) fn cd_op(op: c_int, io: &mut CSiftF2PgIo) -> Result<(), SiftError> {
    dispatch::cd_op_dispatch(op, io)
}

#[inline]
pub(crate) fn hold_gbuf_try(gb: *mut c_void) -> Result<*mut c_void, SiftError> {
    let mut out = core::ptr::null_mut();
    host_try(|eb| unsafe { sift_f2_pg_hold_res_try(0, gb, &mut out, eb) })?;
    Ok(out)
}

#[inline]
pub(crate) fn hold_pin_try(pin: *mut c_void) -> Result<*mut c_void, SiftError> {
    let mut out = core::ptr::null_mut();
    host_try(|eb| unsafe { sift_f2_pg_hold_res_try(1, pin, &mut out, eb) })?;
    Ok(out)
}

#[repr(C)]
pub struct CSiftF2HostOps {
    pub host_kind: c_int,
    pub am_kind: c_int,
    pub base_compat_flags: u64,
    pub hot_tier: bool,
    pub _pad: [u8; 7],
    pub build_col_map: *const c_void,
    pub reclaim_dead_blobs: *const c_void,
    pub release_wide_ref: *const c_void,
    pub on_vacuum_dead_tids: *const c_void,
    pub filter_granule_vis: *const c_void,
    pub needs_heap_vet: *const c_void,
    pub read_wide_blob: *const c_void,
    pub spill_wide_blobs: *const c_void,
    pub on_stage_written: *const c_void,
    pub load_options: *const c_void,
    pub build_col_remap: unsafe extern "C" fn(
        *const c_void,
        *mut c_void,
        *const c_void,
        *mut c_void,
    ) -> *const c_void,
    pub reset_shred_keys: *const c_void,
    pub key_leaf: *const c_void,
}
unsafe impl Sync for CSiftF2HostOps {}
const _: () = assert!(core::mem::size_of::<CSiftF2HostOps>() == 128);

unsafe extern "C" fn tbl_reset_shred_keys_rs(_rel: *mut c_void, store: *const CSiftF2Store) {
    unsafe {
        crate::flip7_core_root::col_jsonb::sift_col_shred_reset_keys((*store).paths.cast());
    }
}

unsafe extern "C" {
    fn sift_tbl_f2_load_options(rel: *mut c_void, store: *mut c_void, cx: *mut c_void);
}

#[unsafe(no_mangle)]
pub static sift_tbl_host_ops: CSiftF2HostOps = CSiftF2HostOps {
    host_kind: 1,
    am_kind: 3,
    base_compat_flags: (1 << 0) | (1 << 1) | (1 << 2) | (1 << 6),
    hot_tier: false,
    _pad: [0; 7],
    build_col_map: crate::r3_tbl2_ffi::tbl_f2_api_aux::sift_tbl_f2_build_col_map as *const c_void,
    reclaim_dead_blobs: crate::r3_tbl2_ffi::tbl_f2_api_aux::sift_tbl_blob_reclaim as *const c_void,
    release_wide_ref: crate::r3_tbl2_ffi::tbl_f2_api_aux::sift_tbl_blob_release_ref
        as *const c_void,
    on_vacuum_dead_tids: crate::r3_tbl2_ffi::tbl_f2_api_slot_vac::sift_tbl_f2_vacuum_dead_tids
        as *const c_void,
    filter_granule_vis: core::ptr::null(),
    needs_heap_vet: core::ptr::null(),
    read_wide_blob: crate::r3_tbl2_ffi::tbl_f2_api_aux::sift_tbl_blob_read as *const c_void,
    spill_wide_blobs: crate::r3_tbl2_ffi::tbl_f2_api_aux::sift_tbl_blob_spill_rows as *const c_void,
    on_stage_written: crate::flip4_table_f2::lock_api::sift_tbl_rowlock_staged_written
        as *const c_void,
    load_options: sift_tbl_f2_load_options as *const c_void,
    build_col_remap: crate::r3_tbl2_ffi::tbl_f2_api_aux::sift_tbl_f2_build_col_remap,
    reset_shred_keys: tbl_reset_shred_keys_rs as *const c_void,
    key_leaf: crate::r3_tbl2_ffi::tbl_f2_api_aux::sift_tbl_f2_key_leaf_c as *const c_void,
};

pub(crate) unsafe fn sift_f2_pg_cd_op_try(
    op: c_int,
    io_p: *mut CSiftF2PgIo,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if op == 3 {
        return unsafe { sift_f2_pg_lock_op_try(15, io_p, err) };
    }
    unsafe { sift_f2_pg_c_op_try(230 + op, io_p, err) }
}

#[inline]
pub(crate) unsafe fn sift_f2_pg_slot_tid(slot: *const c_void) -> u64 {
    unsafe { dispatch::slot_pack_tid(slot) }
}

#[inline]
pub(crate) unsafe fn sift_f2_pg_snap_info(
    s: *mut c_void,
    snap_type: *mut c_int,
    curcid: *mut u32,
    xmin: *mut u32,
    xmax: *mut u32,
    spec_tok: *mut u32,
) {
    unsafe { dispatch::snap_info_raw(s, snap_type, curcid, xmin, xmax, spec_tok) };
}

#[inline]
pub(crate) unsafe fn sift_f2_pg_snap_set_dirty(
    s: *mut c_void,
    xmin: u32,
    xmax: u32,
    spec_tok: u32,
) {
    unsafe { dispatch::snap_set_dirty_raw(s, xmin, xmax, spec_tok) };
}

#[inline]
pub(crate) unsafe fn sift_f2_pg_point(name: *const c_char) {
    let mut io = CSiftF2PgIo {
        a: 0,
        cp0: name.cast(),
        ..Default::default()
    };
    unsafe { sift_f2_pg_misc_op(&mut io) };
}

#[inline]
pub(crate) unsafe fn sift_f2_pg_gate(phase: c_int) {
    let mut io = CSiftF2PgIo {
        a: 1,
        b: phase as u32,
        ..Default::default()
    };
    unsafe { sift_f2_pg_misc_op(&mut io) };
}

#[inline]
pub(crate) unsafe fn sift_f2_pg_phase_visit_tbl(which: c_int) {
    let mut io = CSiftF2PgIo {
        a: 2,
        b: which as u32,
        ..Default::default()
    };
    unsafe { sift_f2_pg_misc_op(&mut io) };
}

#[inline]
pub(crate) unsafe fn sift_f2_pg_my_db() -> u32 {
    let mut io = CSiftF2PgIo {
        a: 3,
        ..Default::default()
    };
    unsafe { sift_f2_pg_misc_op(&mut io) };
    io.b
}

#[inline]
pub(crate) unsafe fn sift_f2_pg_top_xact_cx() -> *mut c_void {
    let mut io = CSiftF2PgIo {
        a: 4,
        ..Default::default()
    };
    unsafe { sift_f2_pg_misc_op(&mut io) };
    io.p1
}

#[inline]
pub(crate) unsafe fn sift_f2_pg_module_version() -> *const c_char {
    let mut io = CSiftF2PgIo {
        a: 5,
        ..Default::default()
    };
    unsafe { sift_f2_pg_misc_op(&mut io) };
    io.cp1.cast()
}

pub(crate) unsafe fn sift_f2_pg_ser_op_try(
    rel: *mut c_void,
    s: *mut c_void,
    arg: u64,
    op: c_int,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut io = CSiftF2PgIo {
        p0: rel,
        p1: s,
        u0: arg,
        a: op as u32,
        ..Default::default()
    };
    let st = unsafe { sift_f2_pg_c_op_try(124, &mut io, err) };
    if st == SiftStatus::Ok && !out.is_null() {
        unsafe { *out = io.b0 };
    }
    st
}

pub(crate) unsafe fn sift_f2_pg_hold_res_try(
    kind: c_int,
    ptr_arg: *mut c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut io = CSiftF2PgIo {
        a: kind as u32,
        p1: ptr_arg,
        ..Default::default()
    };
    let st = unsafe { sift_f2_pg_c_op_try(125, &mut io, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = io.p2 };
    }
    st
}

pub(crate) unsafe fn sift_f2_pg_sys_rel_gone_try(
    relid: u32,
    rnum: u32,
    out_gone: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut io = CSiftF2PgIo {
        a: relid,
        b: rnum,
        ..Default::default()
    };
    let st = unsafe { sift_f2_pg_c_op_try(126, &mut io, err) };
    if st == SiftStatus::Ok {
        unsafe { *out_gone = io.b0 };
    }
    st
}

pub(crate) unsafe fn sift_f2_pg_col_meta_shm_try(
    rel: *mut c_void,
    tot: *mut u64,
    vis: *mut u32,
    frz: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut meta = sift_f2_manifest::wire::SiftColMetaPageData::default();
    let st = unsafe {
        crate::f2_fsm_manifest_ffi::pg_io::sift_f2_pg_col_meta_read_try(rel, &mut meta, err)
    };
    if st != SiftStatus::Ok {
        return st;
    }
    let mut io = CSiftF2PgIo {
        p0: rel,
        cp0: core::ptr::from_ref(&meta).cast(),
        ..Default::default()
    };
    let st2 = unsafe { sift_f2_pg_c_op_try(127, &mut io, err) };
    if st2 == SiftStatus::Ok {
        unsafe {
            *tot = io.u0;
            *vis = io.a;
            *frz = io.b;
        }
    }
    st2
}

pub(crate) unsafe fn sift_f2_pg_pd_lock_page_try(
    rel: *mut c_void,
    blk: u32,
    pid: u32,
    buf_out: *mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut io = CSiftF2PgIo {
        p0: rel,
        a: blk,
        b: pid,
        ..Default::default()
    };
    let st = unsafe { sift_f2_pg_c_op_try(128, &mut io, err) };
    if st == SiftStatus::Ok {
        unsafe { *buf_out = io.i0 as i32 };
    }
    st
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2_pg_gc_op_try(
    op: c_int,
    rel: *mut c_void,
    p0: *mut c_void,
    p1: *mut c_void,
    u0: u32,
    _u1: u32,
    out0: *mut c_void,
    _out1: *mut c_void,
    _out_u64: *mut u64,
    _out_b: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut io = CSiftF2PgIo {
        p0: rel,
        p1: p0,
        p2: p1,
        a: op as u32,
        b: u0,
        ..Default::default()
    };
    let st = unsafe { sift_f2_pg_c_op_try(129, &mut io, err) };
    if st == SiftStatus::Ok && !out0.is_null() {
        unsafe { *out0.cast::<*mut c_void>() = io.p3 };
    }
    st
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2_pg_vm_op_try(
    rel: *mut c_void,
    op: c_int,
    a: u64,
    b: u64,
    u0: u32,
    u1: u32,
    p0: *mut c_void,
    p1: *mut c_void,
    cp0: *const c_void,
    cp1: *const c_void,
    out_u64: *mut u64,
    out_b: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut io = CSiftF2PgIo {
        p0: rel,
        p1: p0,
        p2: p1,
        cp0,
        cp1,
        u0: a,
        u1: b,
        a: op as u32,
        b: u0,
        c: u1,
        ..Default::default()
    };
    let st = unsafe { sift_f2_pg_c_op_try(221, &mut io, err) };
    if st == SiftStatus::Ok {
        if !out_u64.is_null() {
            unsafe { *out_u64 = io.u2 };
        }
        if !out_b.is_null() {
            unsafe { *out_b = io.b0 };
        }
    }
    st
}

pub(crate) unsafe fn sift_f2_pg_upg_op_try(
    op: c_int,
    relid: u32,
    rel: *mut c_void,
    msg: *const c_char,
    out0: *mut c_void,
    out_u64: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let u0_in = if !out_u64.is_null() {
        unsafe { *out_u64 }
    } else {
        0
    };
    let mut io = CSiftF2PgIo {
        p0: rel,
        a: op as u32,
        b: relid,
        cp0: msg.cast(),
        u0: u0_in,
        ..Default::default()
    };
    let st = unsafe { sift_f2_pg_c_op_try(130, &mut io, err) };
    if st == SiftStatus::Ok {
        if !out0.is_null() {
            unsafe { *out0.cast::<*mut c_void>() = io.p1 };
        }
        if !out_u64.is_null() {
            unsafe { *out_u64 = io.u0 };
        }
    }
    st
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2_pg_def_pth_op_try(
    op: c_int,
    rel: *mut c_void,
    p0: *mut c_void,
    p1: *mut c_void,
    a: c_int,
    b: c_int,
    out0: *mut c_void,
    out1: *mut c_void,
    out_u64: *mut u64,
    out_b: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut io = CSiftF2PgIo {
        p0: rel,
        p1: p0,
        p2: p1,
        p3: out0,
        p4: out1,
        a: op as u32,
        b: a as u32,
        c: b as u32,
        ..Default::default()
    };
    let st = unsafe { sift_f2_pg_c_op_try(131, &mut io, err) };
    if st == SiftStatus::Ok {
        if !out_u64.is_null() {
            unsafe { *out_u64 = io.u0 };
        }
        if !out_b.is_null() {
            unsafe { *out_b = io.b0 };
        }
    }
    st
}

unsafe extern "C" {
    pub(crate) fn sift_f2_pg_misc_op(io: *mut CSiftF2PgIo);
    pub(crate) fn sift_f2_pg_rel_info(
        rel: *mut c_void,
        loc: *mut CRelFileLocator,
        relid: *mut u32,
        relhash: *mut u32,
        flags: *mut u8,
    );
    pub(crate) fn sift_f2_pg_xid_nonmvcc_sees(s: *mut c_void, xid: u32, ins: bool) -> bool;
    pub(crate) fn sift_f2_pg_xid_flags(xid: u32) -> u8;
    pub(crate) fn sift_f2_pg_c_op_try(
        op: c_int,
        io: *mut CSiftF2PgIo,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_f2_pg_lock_op_try(
        op: c_int,
        io: *mut CSiftF2PgIo,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_f2_pg_pr_init_hook();
}
use crate::r3_f2_fm_ffi::fm_leaf::sift_r3_lru_hold;
