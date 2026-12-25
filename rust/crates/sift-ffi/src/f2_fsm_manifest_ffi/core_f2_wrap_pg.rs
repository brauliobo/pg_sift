//! Unified `pub(crate)` PG leaf wrappers for `pg_io`, `mf_io`, and `r3_f2_fm_ffi`,
//! replacing 160+ per-op C `SIFT_HOST_TRY` functions with `sift_core_f2_pg_op` /
//! `sift_core_f2_pg_query` and direct non-throwing PG/sift C symbols.

#![allow(dead_code, clippy::too_many_arguments, clippy::missing_safety_doc)]

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::pg::{INVALID_BLOCK_NUMBER, INVALID_BUFFER};
use sift_abi::{HostMemCtx, SIFT_RS_BLCKSZ, SiftErrBuf, SiftStatus};
use sift_f2_fsm::wire::SiftFsmExtent;
use sift_f2_manifest::bounds::BoundBytes;
use sift_f2_manifest::wire::{
    SiftColDeltaAnchor, SiftColMetaPageData, SiftPartDesc, SiftPartitionEntry,
};
use sift_f2_wire::page::SIFT_PAGE_DATA_OFFSET;
use sift_host::SiftError;

use super::core_f2_dsm_rt;
use super::core_f2_leaf::*;
use super::mf_io::{
    CSiftManifestEntryDelta, CSiftManifestPublish, CSiftPlanTailStats, SiftMcPublishFn,
};
use super::pg_io::{CFsmCtx, CSiftFsmSlabDir, CSiftXlog, SiftF2BlockEmitFn};
use super::{CSiftExtent, CSiftPartTailView};
use crate::guard::write_err_buf;
use crate::r3_core_ffi::CRelFileLocator;
use crate::r3_f2_fm_ffi::manifest_tail_xlog::CSiftXlPartTailSet;

const SIFT_F2_LOAD_LOCK_BLKNO: u32 = 0xFFFF_F801;
const SIFT_F2_VACUUM_READ_LOCK_BLKNO: u32 = 0xFFFF_F804;
const SIFT_F2_SPLIT_LOCK_BLKNO: u32 = 0xFFFF_F803;
const EXCLUSIVE_LOCK: c_int = 7;
const ACCESS_EXCLUSIVE_LOCK: c_int = 8;
const SHARE_LOCK: c_int = 5;
const SIFT_PART_CHANGE: u32 = 0x51FA;

#[inline]
fn res_to_status(res: Result<(), SiftError>, err: *mut SiftErrBuf) -> SiftStatus {
    match res {
        Ok(()) => SiftStatus::Ok,
        Err(e) => write_err_buf(err, &e),
    }
}

/* ---- `pg_io` wrappers (`sift_f2_pg_*`) ---- */

#[inline]
pub(crate) unsafe fn sift_f2_pg_blk_read_try(
    rel: *mut c_void,
    blk: u32,
    lockmode: c_int,
    out_buf: *mut i32,
    out_page: *mut *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *out_buf = INVALID_BUFFER;
        if !out_page.is_null() {
            *out_page = ptr::null_mut();
        }
        match super::f2_rt_io_meta::blk_read_inner(rel, blk, lockmode) {
            Ok(b) => {
                *out_buf = b;
                if !out_page.is_null() {
                    *out_page = sift_f2_pg_buf_page(b);
                }
                SiftStatus::Ok
            }
            Err(e) => write_err_buf(err, &e),
        }
    }
}

#[inline]
pub(crate) unsafe fn sift_f2_pg_blk_new_try(
    rel: *mut c_void,
    blk: u32,
    out_buf: *mut i32,
    out_page: *mut *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *out_buf = INVALID_BUFFER;
        if !out_page.is_null() {
            *out_page = ptr::null_mut();
        }
        match super::f2_rt_io_meta::blk_new_inner(rel, blk) {
            Ok(b) => {
                *out_buf = b;
                if !out_page.is_null() {
                    *out_page = sift_f2_pg_buf_page(b);
                }
                SiftStatus::Ok
            }
            Err(e) => write_err_buf(err, &e),
        }
    }
}

#[inline]
pub(crate) unsafe fn sift_f2_pg_col_meta_lock_try(
    rel: *mut c_void,
    lockmode: c_int,
    out_buf: *mut i32,
    out_page: *mut *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftCoreF2PgArgs::default();
    a.p[0] = rel;
    a.i[0] = i64::from(lockmode);
    unsafe {
        *out_buf = INVALID_BUFFER;
        if !out_page.is_null() {
            *out_page = ptr::null_mut();
        }
        let st = cf2_op(16, &mut a, err);
        if st == SiftStatus::Ok {
            *out_buf = a.i[1] as i32;
            if !out_page.is_null() {
                *out_page = a.p[1].cast();
            }
        }
        st
    }
}

#[inline]
pub(crate) unsafe fn sift_f2_pg_col_meta_read_try(
    rel: *mut c_void,
    out_meta: *mut SiftColMetaPageData,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftCoreF2PgArgs::default();
    a.p[0] = rel;
    a.p[1] = out_meta.cast();
    unsafe { cf2_op(17, &mut a, err) }
}

#[inline]
pub(crate) unsafe fn sift_f2_pg_buf_unlock_release(buf: i32) {
    if buf != INVALID_BUFFER {
        unsafe { UnlockReleaseBuffer(buf) };
    }
}

#[inline]
pub(crate) unsafe fn sift_f2_pg_buf_page(buf: i32) -> *mut u8 {
    let mut a = SiftCoreF2PgArgs::default();
    a.i[0] = i64::from(buf);
    unsafe { cf2_q(2, &mut a) };
    a.p[0].cast()
}

#[inline]
pub(crate) unsafe fn sift_f2_pg_buf_blkno(buf: i32) -> u32 {
    unsafe { BufferGetBlockNumber(buf) }
}

#[inline]
pub(crate) unsafe fn sift_f2_pg_xlog_start_try(
    rel: *mut c_void,
    x: *mut CSiftXlog,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftCoreF2PgArgs::default();
    a.p[0] = rel;
    a.p[1] = x.cast();
    unsafe { cf2_op(21, &mut a, err) }
}

#[inline]
pub(crate) unsafe fn sift_f2_pg_xlog_register_try(
    x: *mut CSiftXlog,
    buf: i32,
    flags: c_int,
    out_page: *mut *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftCoreF2PgArgs::default();
    a.p[0] = x.cast();
    a.i[0] = i64::from(buf);
    a.i[1] = i64::from(flags);
    unsafe {
        if !out_page.is_null() {
            *out_page = ptr::null_mut();
        }
        let st = cf2_op(22, &mut a, err);
        if st == SiftStatus::Ok && !out_page.is_null() {
            *out_page = a.p[1].cast();
        }
        st
    }
}

#[inline]
pub(crate) unsafe fn sift_f2_pg_xlog_finish_try(
    x: *mut CSiftXlog,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftCoreF2PgArgs::default();
    a.p[0] = x.cast();
    unsafe { cf2_op(23, &mut a, err) }
}

#[inline]
pub(crate) unsafe fn sift_f2_pg_xlog_abort(x: *mut CSiftXlog) {
    unsafe { sift_xlog_abort(x) };
}

#[inline]
pub(crate) unsafe fn sift_f2_pg_xlog_release_except(x: *mut CSiftXlog, keep_buf: i32) {
    unsafe {
        let xr = &mut *x;
        for i in 0..xr.n.max(0) as usize {
            if xr.buf[i] != keep_buf {
                UnlockReleaseBuffer(xr.buf[i]);
            }
        }
        xr.n = 0;
    }
}

#[inline]
pub(crate) unsafe fn sift_f2_pg_page_expect_try(
    rel: *mut c_void,
    page: *const u8,
    blk: u32,
    ptype: u16,
    generation: u64,
    part_id: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    res_to_status(
        super::f2_rt_io_meta::page_expect_snap_inner(rel, page, blk, ptype, generation, part_id, 0),
        err,
    )
}

pub(crate) unsafe fn sift_f2_pg_newlog_write_try(
    rel: *mut c_void,
    blks: *const u32,
    imgs: *const u8,
    n: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    res_to_status(
        unsafe { super::f2_rt_io_meta::newlog_write_inner(rel, blks, imgs, n) },
        err,
    )
}

#[inline]
pub(crate) unsafe fn sift_f2_pg_rel_nblocks_try(
    rel: *mut c_void,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftCoreF2PgArgs::default();
    a.p[0] = rel;
    let st = unsafe { cf2_op(24, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = a.n[0] };
    }
    st
}

#[inline]
pub(crate) unsafe fn sift_f2_pg_rel_locator(rel: *mut c_void) -> *const CRelFileLocator {
    unsafe { cf2_rel_flags(rel).p[1].cast() }
}
#[inline]
pub(crate) unsafe fn sift_f2_pg_rel_name(rel: *mut c_void) -> *const c_char {
    unsafe { cf2_rel_flags(rel).p[2].cast() }
}
#[inline]
pub(crate) unsafe fn sift_f2_pg_rel_is_index(rel: *mut c_void) -> bool {
    (unsafe { cf2_rel_flags(rel).n[0] } & 1) != 0
}
#[inline]
pub(crate) unsafe fn sift_f2_pg_rel_needs_wal(rel: *mut c_void) -> bool {
    (unsafe { cf2_rel_flags(rel).n[0] } & 2) != 0
}
#[inline]
pub(crate) unsafe fn sift_f2_pg_rel_is_derived(rel: *mut c_void) -> bool {
    (unsafe { cf2_rel_flags(rel).n[0] } & 4) != 0
}
#[inline]
pub(crate) unsafe fn sift_f2_pg_rel_is_new_file(rel: *mut c_void) -> bool {
    (unsafe { cf2_rel_flags(rel).n[0] } & 8) != 0
}
#[inline]
pub(crate) unsafe fn sift_f2_pg_rel_can_sweep(rel: *mut c_void) -> bool {
    (unsafe { cf2_rel_flags(rel).n[0] } & 16) != 0
}
#[inline]
pub(crate) unsafe fn sift_f2_pg_recovery() -> bool {
    unsafe { RecoveryInProgress() }
}
#[inline]
pub(crate) unsafe fn sift_f2_pg_now_us() -> i64 {
    unsafe { GetCurrentTimestamp() }
}
#[inline]
pub(crate) unsafe fn sift_f2_pg_top_fxid() -> u64 {
    unsafe { GetTopFullTransactionIdIfAny() }
}
#[inline]
pub(crate) unsafe fn sift_f2_pg_next_fxid() -> u64 {
    unsafe { ReadNextFullTransactionId() }
}
#[inline]
pub(crate) unsafe fn sift_f2_pg_f24_write_allowed() -> bool {
    unsafe { sift_f24_ext_write_allowed() }
}
#[inline]
pub(crate) unsafe fn sift_f2_pg_format_version() -> c_int {
    unsafe { cf2_env_flags().i[0] as c_int }
}
#[inline]
pub(crate) unsafe fn sift_f2_pg_standby_replay_floor() -> u64 {
    crate::r3_core_ffi::horizon::sift_standby_replay_floor()
}
#[inline]
pub(crate) unsafe fn sift_f2_pg_standby_conflicts() -> bool {
    (unsafe { cf2_env_flags().n[0] } & 32) != 0
}
#[inline]
pub(crate) unsafe fn sift_f2_pg_standby_streams() -> bool {
    crate::r3_f1_ct_ffi::core_space_ops::sift_maint_standby_streams()
}
#[inline]
pub(crate) unsafe fn sift_f2_pg_standby_blocks_tail() -> bool {
    crate::maint_pg_ffi::pace_crash::sift_maint_standby_blocks_tail()
}
#[inline]
pub(crate) unsafe fn sift_f2_pg_is_foreground() -> bool {
    (unsafe { cf2_env_flags().n[0] } & 1) != 0
}
#[inline]
pub(crate) unsafe fn sift_f2_pg_xid_unassignable() -> bool {
    unsafe { sift_xid_unassignable() }
}
#[inline]
pub(crate) unsafe fn sift_f2_pg_feedback_horizon() -> u64 {
    crate::r3_core_ffi::horizon::sift_standby_feedback_horizon().value
}
#[inline]
pub(crate) unsafe fn sift_f2_pg_note_block0_x(which: c_int) {
    let mut a = SiftCoreF2PgArgs::default();
    a.n[0] = 2;
    a.i[0] = i64::from(which);
    unsafe { cf2_q(5, &mut a) };
}
#[inline]
pub(crate) unsafe fn sift_f2_pg_point_try(name: *const c_char, err: *mut SiftErrBuf) -> SiftStatus {
    let mut a = SiftCoreF2PgArgs::default();
    a.p[0] = name.cast_mut().cast();
    unsafe { cf2_op(25, &mut a, err) }
}
#[inline]
pub(crate) unsafe fn sift_f2_pg_phase_visit(which: c_int) {
    let mut a = SiftCoreF2PgArgs::default();
    a.n[0] = 0;
    a.n[1] = which as u32;
    unsafe { cf2_q(0, &mut a) };
}

pub(crate) unsafe fn sift_f2_pg_horizon_try(
    rel: *mut c_void,
    out_h: *mut u64,
    out_vac: *mut bool,
    out_stby_lag: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *out_h = 0;
        *out_vac = false;
        *out_stby_lag = 0;
        let mut a = SiftCoreF2PgArgs::default();
        a.p[0] = rel;
        let st = cf2_op(27, &mut a, err);
        if st != SiftStatus::Ok {
            return st;
        }
        let mut h = a.u[0];
        crate::f2b_scope_ffi::bridge_rt::sift_f2s_bridge_attach();
        let mut self_fence = crate::r3_core_ffi::CFullTransactionId { value: 0 };
        let vac =
            crate::r3_core_ffi::horizon::sift_horizon_vacuum_reading_other(rel, &mut self_fence);
        if !vac && self_fence.value != 0 && self_fence.value < h {
            h = self_fence.value;
        }
        *out_h = h;
        *out_vac = vac;
        if sift_f2_pg_standby_streams() {
            let mut sa = SiftCoreF2PgArgs::default();
            sa.p[0] = rel;
            sa.b[0] = true;
            let st2 = cf2_op(27, &mut sa, err);
            if st2 != SiftStatus::Ok {
                return st2;
            }
            *out_stby_lag = sa.u[0];
        }
        SiftStatus::Ok
    }
}

#[inline]
pub(crate) unsafe fn sift_f2_pg_standby_safe_horizon_try(
    rel: *mut c_void,
    out_h: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftCoreF2PgArgs::default();
    a.p[0] = rel;
    a.b[0] = true;
    let st = unsafe { cf2_op(27, &mut a, err) };
    unsafe { *out_h = if st == SiftStatus::Ok { a.u[0] } else { 0 } };
    st
}
#[inline]
pub(crate) unsafe fn sift_f2_pg_wal_conflict_try(
    rel: *mut c_void,
    fxid: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftCoreF2PgArgs::default();
    a.p[0] = rel;
    a.u[0] = fxid;
    unsafe { cf2_op(28, &mut a, err) }
}
#[inline]
pub(crate) unsafe fn sift_f2_pg_struct_reuse_log_try(
    rel: *mut c_void,
    ext: *const SiftFsmExtent,
    n: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftCoreF2PgArgs::default();
    a.p[0] = rel;
    a.p[1] = ext.cast_mut().cast();
    a.n[0] = n;
    unsafe { cf2_op(29, &mut a, err) }
}
#[inline]
pub(crate) unsafe fn sift_f2_pg_struct_epoch_floor(rel: *mut c_void) -> u64 {
    unsafe { sift_struct_epoch_floor(rel) }
}
#[inline]
pub(crate) unsafe fn sift_f2_pg_struct_epoch_advance(prev: u64) -> u64 {
    unsafe { sift_struct_epoch_advance(prev) }
}
#[inline]
pub(crate) unsafe fn sift_f2_pg_struct_epoch_attach() -> bool {
    unsafe { sift_struct_epoch_attach() }
}
#[inline]
pub(crate) unsafe fn sift_f2_pg_struct_epoch_bump_stat(kind: c_int) {
    let mut a = SiftCoreF2PgArgs::default();
    a.n[0] = if kind == 1 { 3 } else { 4 };
    unsafe { cf2_q(5, &mut a) };
}
#[inline]
pub(crate) unsafe fn sift_f2_pg_meta_memo_inval(rel: *mut c_void) {
    unsafe { crate::r3_core_ffi::meta_peek::sift_meta_memo_inval(rel) };
}
#[inline]
pub(crate) unsafe fn sift_f2_pg_maint_request_try(
    rel: *mut c_void,
    derived: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftCoreF2PgArgs::default();
    a.p[0] = rel;
    a.b[0] = derived;
    unsafe { cf2_op(30, &mut a, err) }
}
#[inline]
pub(crate) unsafe fn sift_f2_pg_bridge_fence_try(
    rel: *mut c_void,
    start: u32,
    nblocks: u32,
    fxid: u64,
    out_v: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftCoreF2PgArgs::default();
    a.p[0] = rel;
    a.n[0] = start;
    a.n[1] = nblocks;
    a.u[0] = fxid;
    let st = unsafe { cf2_op(31, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe { *out_v = a.u[1] };
    }
    st
}
#[inline]
pub(crate) unsafe fn sift_f2_pg_orphan_hints_get() -> *mut c_void {
    core_f2_dsm_rt::orphan_hints_get()
}
#[inline]
pub(crate) unsafe fn sift_f2_pg_swept_clean_op(loc: *const CRelFileLocator, op: c_int) -> bool {
    unsafe { core_f2_dsm_rt::swept_clean_op(loc, op) }
}
#[inline]
pub(crate) unsafe fn sift_f2_pg_log(level: c_int, msg: *const c_char) {
    let mut a = SiftCoreF2PgArgs::default();
    a.n[0] = if level == 0 { 0 } else { 1 };
    a.p[0] = msg.cast_mut().cast();
    unsafe { cf2_q(11, &mut a) };
}
#[inline]
pub(crate) unsafe fn sift_f2_pg_register_alloc_cbs(
    xact_cb: unsafe extern "C" fn(c_int),
    subxact_cb: unsafe extern "C" fn(bool, u32, u32),
    exit_cb: unsafe extern "C" fn(bool),
) {
    unsafe { sift_cf2_rt_register_alloc_cbs(xact_cb, subxact_cb, exit_cb) };
}
#[inline]
pub(crate) unsafe fn sift_f2_pg_in_xact() -> bool {
    unsafe { IsTransactionState() }
}
#[inline]
pub(crate) unsafe fn sift_f2_pg_cur_subxid() -> u32 {
    unsafe {
        if IsTransactionState() {
            GetCurrentSubTransactionId()
        } else {
            0
        }
    }
}
#[inline]
pub(crate) unsafe fn sift_f2_pg_xact_touch() {
    crate::r3_core_ffi::dispatch::sift_xact_touch();
}
#[inline]
pub(crate) unsafe fn sift_f2_pg_is_exiting() -> bool {
    unsafe { sift_shm_is_exiting() }
}

pub(crate) unsafe fn sift_f2_pg_sweep_lock_try(
    rel: *mut c_void,
    out_had_rel: *mut bool,
    out_got: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *out_had_rel = false;
        *out_got = false;
        let had = CheckRelationLockedByMe(rel, EXCLUSIVE_LOCK, true);
        *out_had_rel = had;
        if !had {
            let mut a = SiftCoreF2PgArgs::default();
            a.p[0] = rel;
            a.b[1] = false;
            let st = cf2_op(32, &mut a, err);
            if st != SiftStatus::Ok || !a.b[0] {
                return st;
            }
        }
        let mut la = SiftCoreF2PgArgs::default();
        la.p[0] = rel;
        la.n[0] = SIFT_F2_LOAD_LOCK_BLKNO;
        let st = cf2_op(35, &mut la, err);
        if st != SiftStatus::Ok || !la.b[0] {
            if !had {
                UnlockRelation(rel, EXCLUSIVE_LOCK);
            }
            return st;
        }
        let mut va = SiftCoreF2PgArgs::default();
        va.p[0] = rel;
        va.n[0] = SIFT_F2_VACUUM_READ_LOCK_BLKNO;
        let st2 = cf2_op(35, &mut va, err);
        if st2 == SiftStatus::Ok && va.b[0] {
            UnlockPage(rel, SIFT_F2_VACUUM_READ_LOCK_BLKNO, EXCLUSIVE_LOCK);
            *out_got = true;
            return SiftStatus::Ok;
        }
        UnlockPage(rel, SIFT_F2_LOAD_LOCK_BLKNO, EXCLUSIVE_LOCK);
        if !had {
            UnlockRelation(rel, EXCLUSIVE_LOCK);
        }
        st2
    }
}

#[inline]
pub(crate) unsafe fn sift_f2_pg_sweep_unlock(rel: *mut c_void, had_rel: bool, got_load: bool) {
    unsafe {
        if got_load {
            UnlockPage(rel, SIFT_F2_LOAD_LOCK_BLKNO, EXCLUSIVE_LOCK);
        }
        if !had_rel {
            UnlockRelation(rel, EXCLUSIVE_LOCK);
        }
    }
}

#[inline]
pub(crate) unsafe fn sift_f2_pg_sweep_mcxt_enter_try(
    out_old: *mut *mut c_void,
    out_cx: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftCoreF2PgArgs::default();
    a.p[0] = c"sift orphan sweep".as_ptr().cast_mut().cast();
    let st = unsafe { cf2_op(38, &mut a, err) };
    unsafe {
        *out_old = if st == SiftStatus::Ok {
            a.p[1]
        } else {
            ptr::null_mut()
        };
        *out_cx = if st == SiftStatus::Ok {
            a.p[2]
        } else {
            ptr::null_mut()
        };
    }
    st
}

#[inline]
pub(crate) unsafe fn sift_f2_pg_sweep_mcxt_leave(old: *mut c_void, cx: *mut c_void) {
    unsafe {
        if !old.is_null() {
            let mut a = SiftCoreF2PgArgs::default();
            a.p[0] = old;
            cf2_q(1, &mut a);
        }
        if !cx.is_null() {
            MemoryContextDelete(cx.cast());
        }
    }
}

pub(crate) unsafe fn sift_f2_pg_sweep_walk_try(
    rel: *mut c_void,
    emit: SiftF2BlockEmitFn,
    ctx: *mut c_void,
    out_meta_bytes: *mut u8,
    meta_cap: usize,
    out_root: *mut u8,
    out_slabs: *mut CSiftFsmSlabDir,
    out_why: *mut *const c_char,
    out_ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *out_ok = false;
        *out_why = ptr::null();
        let mut meta = SiftColMetaPageData::default();
        let st = sift_f2_pg_col_meta_read_try(rel, &mut meta, err);
        if st != SiftStatus::Ok {
            return st;
        }
        if meta_cap >= core::mem::size_of::<SiftColMetaPageData>() {
            ptr::copy_nonoverlapping(
                (&raw const meta).cast::<u8>(),
                out_meta_bytes,
                core::mem::size_of::<SiftColMetaPageData>(),
            );
        }
        let mut w = super::f2_rt_walk::CSiftF2BlockWalk {
            rel,
            meta,
            emit,
            ctx,
            strict: false,
            walk_free: true,
            emit_pool: false,
            keep_slabs: true,
            why: ptr::null(),
            root: [0u8; SIFT_RS_BLCKSZ],
            slabs: CSiftFsmSlabDir::default(),
            pool_lo: 0,
            pool_mask: 0,
            pool_seen: 0,
            packed: ptr::null_mut(),
            npacked: 0,
            max_packed: 0,
            cx: ptr::null_mut(),
            open_cx: ptr::null_mut(),
        };
        match super::f2_rt_walk::walk_blocks_inner(&mut w) {
            Ok(ok) => {
                *out_ok = ok;
                ptr::copy_nonoverlapping(w.root.as_ptr(), out_root, SIFT_RS_BLCKSZ);
                *out_slabs = w.slabs;
                *out_why = w.why;
                SiftStatus::Ok
            }
            Err(e) => write_err_buf(err, &e),
        }
    }
}

#[inline]
pub(crate) unsafe fn sift_f2_pg_run_cb_try(
    fn_ptr: unsafe extern "C" fn(*mut CFsmCtx, *mut c_void),
    c: *mut CFsmCtx,
    arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftCoreF2PgArgs::default();
    a.p[0] = (fn_ptr as usize) as *mut c_void;
    a.p[1] = c.cast();
    a.p[2] = arg;
    unsafe { cf2_op(39, &mut a, err) }
}
