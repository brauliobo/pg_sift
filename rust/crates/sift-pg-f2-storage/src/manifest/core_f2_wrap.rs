use crate::guard::write_err_buf;
use crate::manifest::core_f2::*;
use crate::manifest::core_f2::{
    Cf2Blocks, Cf2Fence, Cf2MetaPage, Cf2Point, Cf2ReuseLog, Cf2TryRelation, Cf2WalFinish,
    Cf2WalRegister, Cf2WalStart, PeekPage, PeekPhase, PeekReport, PeekRuntime,
};
use crate::manifest::core_f2_dsm_rt;
use crate::manifest::pg_io::{CFsmCtx, CSiftFsmSlabDir, CSiftXlog, SiftF2BlockEmitFn};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::ffi::CRelFileLocator;
use sift_abi::pg::INVALID_BUFFER;
use sift_abi::{HostRel, SIFT_RS_BLCKSZ, SiftErrBuf, SiftStatus};
use sift_f2_fsm::wire::SiftFsmExtent;
use sift_f2_manifest::wire::SiftColMetaPageData;
use sift_pg_base::pg_leaf;
const SIFT_F2_LOAD_LOCK_BLKNO: u32 = 0xFFFF_F801;
use crate::abi::consts::SIFT_F2_VACUUM_READ_LOCK_BLKNO;
use crate::f2::manifest::common::EXCLUSIVE_LOCK;
/* ---- `pg_io` wrappers (`sift_f2_pg_*`) ---- */
#[inline]
pub unsafe fn sift_f2_pg_blk_read_try(
    rel: *mut HostRel,
    blk: u32,
    lockmode: c_int,
    out_buf: *mut i32,
    out_page: *mut *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *out_buf = INVALID_BUFFER;
        sift_pg_base::guard::write_opt(out_page, ptr::null_mut());
        match crate::manifest::rt::io_meta::blk_read_inner(rel, blk, lockmode) {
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
    rel: *mut HostRel,
    blk: u32,
    out_buf: &mut i32,
    out_page: *mut *mut u8,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *out_buf = INVALID_BUFFER;
        sift_pg_base::guard::write_opt(out_page, ptr::null_mut());
        match crate::manifest::rt::io_meta::blk_new_inner(rel, blk) {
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
pub unsafe fn sift_f2_pg_col_meta_lock_try(
    rel: *mut HostRel,
    lockmode: c_int,
    out_buf: *mut i32,
    out_page: *mut *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = pg_leaf!(Cf2MetaPage; p0: rel, i0: i64::from(lockmode));
    unsafe {
        *out_buf = INVALID_BUFFER;
        sift_pg_base::guard::write_opt(out_page, ptr::null_mut());
        let st = a.call(err);
        if st == SiftStatus::Ok {
            *out_buf = a.i1 as i32;
            if !out_page.is_null() {
                *out_page = a.p1.cast();
            }
        }
        st
    }
}
#[inline]
pub unsafe fn sift_f2_pg_col_meta_read_try(
    rel: *mut HostRel,
    out_meta: *mut SiftColMetaPageData,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        match {
            sift_pg_base::pg::pg_try_call(|| {
                crate::f2::storage::root::rel::meta_ops::sift_col_meta_read(rel)
            })
        } {
            Ok(m) => {
                *out_meta = m;
                SiftStatus::Ok
            }
            Err(e) => write_err_buf(err, &e),
        }
    }
}
#[inline]
pub unsafe fn sift_f2_pg_buf_unlock_release(buf: i32) {
    if buf != INVALID_BUFFER {
        unsafe { UnlockReleaseBuffer(buf) };
    }
}
#[inline]
pub unsafe fn sift_f2_pg_buf_page(buf: i32) -> *mut u8 {
    let mut a = pg_leaf!(PeekPage; i0: i64::from(buf));
    unsafe { a.read() };
    a.p0.cast()
}
#[inline]
pub unsafe fn sift_f2_pg_buf_blkno(buf: i32) -> u32 {
    unsafe { BufferGetBlockNumber(buf) }
}
#[inline]
pub unsafe fn sift_f2_pg_xlog_start_try(
    rel: *mut HostRel,
    x: *mut CSiftXlog,
) -> Result<(), sift_host::SiftError> {
    let mut a = Cf2WalStart {
        p1: x.cast(),
        p0: rel.cast(),
    };
    unsafe { a.try_call() }
}
#[inline]
pub unsafe fn sift_f2_pg_xlog_register_try(
    x: *mut CSiftXlog,
    buf: i32,
    flags: c_int,
    out_page: *mut *mut u8,
) -> Result<(), sift_host::SiftError> {
    let mut a = pg_leaf!(Cf2WalRegister; p0: x, i1: i64::from(flags), i0: i64::from(buf));
    unsafe {
        sift_pg_base::guard::write_opt(out_page, ptr::null_mut());
        a.try_call()?;
        if !out_page.is_null() {
            *out_page = a.p1.cast();
        }
    }
    Ok(())
}
#[inline]
pub unsafe fn sift_f2_pg_xlog_finish_try(x: *mut CSiftXlog, err: *mut SiftErrBuf) -> SiftStatus {
    let mut a = Cf2WalFinish { p0: x.cast() };
    unsafe { a.call(err) }
}
#[inline]
pub(crate) fn sift_f2_pg_xlog_abort(x: &mut CSiftXlog) {
    unsafe { sift_xlog_abort(x) };
}
#[inline]
pub(crate) fn sift_f2_pg_xlog_release_except(x: &mut CSiftXlog, keep_buf: i32) {
    if keep_buf != 0 {
        sift_f2_pg_phase_visit(2);
    }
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
pub unsafe fn sift_f2_pg_page_expect_try(
    rel: *mut HostRel,
    page: *const u8,
    blk: u32,
    ptype: u16,
    generation: u64,
    part_id: u32,
) -> Result<(), sift_host::SiftError> {
    crate::manifest::rt::io_meta::page_expect_snap_inner(
        rel, page, blk, ptype, generation, part_id, 0,
    )
}
pub(crate) use crate::manifest::rt::io_meta::newlog_write_inner as sift_f2_pg_newlog_write_try;
#[inline]
pub(crate) unsafe fn sift_f2_pg_rel_nblocks_try(
    rel: *mut HostRel,
    out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    let mut a = pg_leaf!(Cf2Blocks; p0: rel);
    unsafe { a.try_call() }?;
    *out = a.n0;
    Ok(())
}
#[inline]
pub(crate) unsafe fn sift_f2_pg_rel_locator(rel: *mut HostRel) -> *const CRelFileLocator {
    unsafe { cf2_rel_flags(rel).p1.cast() }
}
#[inline]
pub(crate) unsafe fn sift_f2_pg_rel_name(rel: *mut HostRel) -> *const c_char {
    unsafe { cf2_rel_flags(rel).p2.cast() }
}
#[inline]
pub(crate) unsafe fn sift_f2_pg_rel_is_index(rel: *mut HostRel) -> bool {
    (unsafe { cf2_rel_flags(rel).n0 } & 1) != 0
}
#[inline]
pub unsafe fn sift_f2_pg_rel_needs_wal(rel: *mut HostRel) -> bool {
    (unsafe { cf2_rel_flags(rel).n0 } & 2) != 0
}
#[inline]
pub(crate) unsafe fn sift_f2_pg_rel_is_derived(rel: *mut HostRel) -> bool {
    (unsafe { cf2_rel_flags(rel).n0 } & 4) != 0
}
#[inline]
pub(crate) unsafe fn sift_f2_pg_rel_is_new_file(rel: *mut HostRel) -> bool {
    (unsafe { cf2_rel_flags(rel).n0 } & 8) != 0
}
#[inline]
pub(crate) unsafe fn sift_f2_pg_rel_can_sweep(rel: *mut HostRel) -> bool {
    (unsafe { cf2_rel_flags(rel).n0 } & 16) != 0
}
#[inline]
pub(crate) fn sift_f2_pg_recovery() -> bool {
    unsafe { RecoveryInProgress() }
}
#[inline]
pub(crate) fn sift_f2_pg_now_us() -> i64 {
    unsafe { GetCurrentTimestamp() }
}
#[inline]
pub(crate) fn sift_f2_pg_top_fxid() -> u64 {
    unsafe { GetTopFullTransactionIdIfAny() }
}
#[inline]
pub(crate) fn sift_f2_pg_next_fxid() -> u64 {
    unsafe { ReadNextFullTransactionId() }
}
#[inline]
pub(crate) fn sift_f2_pg_f24_write_allowed() -> bool {
    sift_f24_ext_write_allowed()
}
#[inline]
pub(crate) fn sift_f2_pg_format_version() -> c_int {
    cf2_env_flags().i0 as i32
}
pub(crate) use crate::host::sift_standby_replay_floor as sift_f2_pg_standby_replay_floor;
#[inline]
pub(crate) fn sift_f2_pg_standby_conflicts() -> bool {
    (cf2_env_flags().n0 & 32) != 0
}
pub(crate) use crate::host::sift_maint_standby_blocks_tail as sift_f2_pg_standby_blocks_tail;
pub(crate) use crate::host::sift_maint_standby_streams as sift_f2_pg_standby_streams;
#[inline]
pub(crate) fn sift_f2_pg_is_foreground() -> bool {
    (cf2_env_flags().n0 & 1) != 0
}
#[inline]
pub(crate) fn sift_f2_pg_xid_unassignable() -> bool {
    unsafe { sift_xid_unassignable() }
}
#[inline]
pub(crate) fn sift_f2_pg_feedback_horizon() -> u64 {
    crate::host::sift_standby_feedback_horizon().value
}
#[inline]
pub(crate) fn sift_f2_pg_note_block0_x(which: c_int) {
    let mut a = pg_leaf!(PeekRuntime; n0: 2, i0: i64::from(which));
    unsafe { a.read() };
}
#[inline]
pub(crate) unsafe fn sift_f2_pg_point_try(name: *const c_char) -> Result<(), sift_host::SiftError> {
    let mut a = Cf2Point {
        p0: name.cast_mut().cast(),
    };
    unsafe { a.try_call() }
}
#[inline]
pub(crate) fn sift_f2_pg_phase_visit(which: c_int) {
    let mut a = PeekPhase {
        n1: which as u32,
        n0: 0,
    };
    unsafe { a.read() };
}
pub(crate) unsafe fn sift_f2_pg_horizon_try(
    rel: *mut HostRel,
    out_h: &mut u64,
    out_vac: &mut bool,
    out_stby_lag: &mut u64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *out_h = 0;
        *out_vac = false;
        *out_stby_lag = 0;
        let mut h = match sift_pg_base::pg::pg_try_call(|| crate::host::sift_horizon(rel).value) {
            Ok(v) => v,
            Err(e) => return write_err_buf(err, &e),
        };
        crate::host::sift_f2s_bridge_attach();
        let mut self_fence = sift_pg_core::sys::common::CFullTransactionId { value: 0 };
        let vac = crate::host::sift_horizon_vacuum_reading_other(rel, &mut self_fence);
        if !vac && self_fence.value != 0 && self_fence.value < h {
            h = self_fence.value;
        }
        *out_h = h;
        *out_vac = vac;
        if sift_f2_pg_standby_streams() {
            match sift_pg_base::pg::pg_try_call(|| {
                crate::host::sift_standby_safe_horizon(rel, false)
            }) {
                Ok(v) => *out_stby_lag = v,
                Err(e) => return write_err_buf(err, &e),
            }
        }
        SiftStatus::Ok
    }
}
#[inline]
pub(crate) unsafe fn sift_f2_pg_standby_safe_horizon_try(
    rel: *mut HostRel,
    out_h: &mut u64,
) -> Result<(), sift_host::SiftError> {
    match unsafe {
        sift_pg_base::pg::pg_try_call(|| crate::host::sift_standby_safe_horizon(rel, false))
    } {
        Ok(v) => {
            *out_h = v;
            Ok(())
        }
        Err(e) => {
            *out_h = 0;
            Err(e)
        }
    }
}
#[inline]
pub(crate) unsafe fn sift_f2_pg_wal_conflict_try(
    rel: *mut HostRel,
    fxid: u64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            let _ = crate::host::sift_wal_snapshot_conflict(
                rel,
                sift_abi::pg::INVALID_BLOCK_NUMBER,
                fxid,
            );
        })
    }
}
#[inline]
pub(crate) unsafe fn sift_f2_pg_struct_reuse_log_try(
    rel: *mut HostRel,
    ext: *const SiftFsmExtent,
    n: u32,
) -> Result<(), sift_host::SiftError> {
    let mut a = Cf2ReuseLog {
        p1: ext.cast_mut().cast(),
        p0: rel.cast(),
        n0: n,
    };
    unsafe { a.try_call() }
}
#[inline]
pub(crate) unsafe fn sift_f2_pg_struct_epoch_floor(rel: *mut HostRel) -> u64 {
    unsafe { sift_struct_epoch_floor(rel) }
}
#[inline]
pub(crate) fn sift_f2_pg_struct_epoch_advance(prev: u64) -> u64 {
    unsafe { sift_struct_epoch_advance(prev) }
}
#[inline]
pub(crate) fn sift_f2_pg_struct_epoch_attach() -> bool {
    unsafe { sift_struct_epoch_attach() }
}
#[inline]
pub(crate) fn sift_f2_pg_struct_epoch_bump_stat(kind: c_int) {
    let mut a = pg_leaf!(PeekRuntime; n0: if kind == 1 { 3 } else { 4 });
    unsafe { a.read() };
}
#[inline]
pub(crate) unsafe fn sift_f2_pg_meta_memo_inval(rel: *mut HostRel) {
    unsafe { crate::host::sift_meta_memo_inval(rel) };
}
#[inline]
pub(crate) unsafe fn sift_f2_pg_maint_request_try(
    rel: *mut HostRel,
    derived: bool,
) -> Result<(), sift_host::SiftError> {
    let kind = if derived {
        sift_pg_base::abi::consts::SIFT_MK_DERIVED_REFRESH as i32
    } else {
        crate::f2::consts::SIFT_MK_TAIL_SHRINK
    };
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            let _ = crate::storage::compact::runner::vac::req_plan_api::sift_f2_maint_request(
                rel,
                kind,
                0,
                core::ptr::null(),
            );
        })
    }
}
#[inline]
pub(crate) unsafe fn sift_f2_pg_bridge_fence_try(
    rel: *mut HostRel,
    start: u32,
    nblocks: u32,
    fxid: u64,
    out_v: &mut u64,
) -> Result<(), sift_host::SiftError> {
    let mut a = pg_leaf!(Cf2Fence; p0: rel, n1: nblocks, n0: start, u0: fxid);
    unsafe { a.try_call() }?;
    *out_v = a.u1;
    Ok(())
}
pub(crate) use core_f2_dsm_rt::orphan_hints_get as sift_f2_pg_orphan_hints_get;
pub(crate) use core_f2_dsm_rt::swept_clean_op as sift_f2_pg_swept_clean_op;
#[inline]
pub(crate) unsafe fn sift_f2_pg_log(level: c_int, msg: *const c_char) {
    let mut a = pg_leaf!(PeekReport; n0: if level == 0 { 0 } else { 1 }, p0: msg.cast_mut());
    unsafe { a.read() };
}
#[inline]
pub(crate) fn sift_f2_pg_register_alloc_cbs(
    xact_cb: unsafe extern "C" fn(c_int),
    subxact_cb: unsafe extern "C" fn(bool, u32, u32),
    exit_cb: unsafe extern "C" fn(bool),
) {
    unsafe { sift_cf2_rt_register_alloc_cbs(xact_cb, subxact_cb, exit_cb) };
}
#[inline]
pub(crate) fn sift_f2_pg_in_xact() -> bool {
    unsafe { IsTransactionState() }
}
#[inline]
pub(crate) fn sift_f2_pg_cur_subxid() -> u32 {
    unsafe {
        if IsTransactionState() {
            GetCurrentSubTransactionId()
        } else {
            0
        }
    }
}
pub(crate) use crate::host::sift_xact_touch as sift_f2_pg_xact_touch;
pub(crate) unsafe fn sift_f2_pg_sweep_lock_try(
    rel: *mut HostRel,
    out_had_rel: &mut bool,
    out_got: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *out_had_rel = false;
        *out_got = false;
        let had = CheckRelationLockedByMe(rel, EXCLUSIVE_LOCK, true);
        *out_had_rel = had;
        if !had {
            let mut a = pg_leaf!(Cf2TryRelation; p0: rel);
            a.b1 = false;
            let st = a.call(err);
            if st != SiftStatus::Ok || !a.b0 {
                return st;
            }
        }
        let got_load = match sift_pg_base::pg::pg_try_call(|| {
            sift_pg_base::pg::externs::ConditionalLockPage(
                rel,
                SIFT_F2_LOAD_LOCK_BLKNO,
                EXCLUSIVE_LOCK,
            )
        }) {
            Ok(ok) => ok,
            Err(e) => {
                if !had {
                    UnlockRelation(rel, EXCLUSIVE_LOCK);
                }
                return write_err_buf(err, &e);
            }
        };
        if !got_load {
            if !had {
                UnlockRelation(rel, EXCLUSIVE_LOCK);
            }
            return SiftStatus::Ok;
        }
        match sift_pg_base::pg::pg_try_call(|| {
            sift_pg_base::pg::externs::ConditionalLockPage(
                rel,
                SIFT_F2_VACUUM_READ_LOCK_BLKNO,
                EXCLUSIVE_LOCK,
            )
        }) {
            Ok(true) => {
                UnlockPage(rel, SIFT_F2_VACUUM_READ_LOCK_BLKNO, EXCLUSIVE_LOCK);
                *out_got = true;
                return SiftStatus::Ok;
            }
            Ok(false) => {
                UnlockPage(rel, SIFT_F2_LOAD_LOCK_BLKNO, EXCLUSIVE_LOCK);
                if !had {
                    UnlockRelation(rel, EXCLUSIVE_LOCK);
                }
                return SiftStatus::Ok;
            }
            Err(e) => {
                UnlockPage(rel, SIFT_F2_LOAD_LOCK_BLKNO, EXCLUSIVE_LOCK);
                if !had {
                    UnlockRelation(rel, EXCLUSIVE_LOCK);
                }
                return write_err_buf(err, &e);
            }
        }
    }
}
#[inline]
pub(crate) unsafe fn sift_f2_pg_sweep_unlock(rel: *mut HostRel, had_rel: bool, got_load: bool) {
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
    out_old: &mut *mut c_void,
    out_cx: &mut *mut sift_abi::HostMemCtx,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    match unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            let cx = crate::host::sift_mem_allocset_create(
                sift_pg_base::pg::externs::CurrentMemoryContext,
                c"sift orphan sweep".as_ptr(),
            );
            let old = sift_pg_base::pg::mcxt_switch(cx);
            (old, cx)
        })
    } {
        Ok((old, cx)) => {
            *out_old = old.cast();
            *out_cx = cx;
            SiftStatus::Ok
        }
        Err(e) => {
            *out_old = ptr::null_mut();
            *out_cx = ptr::null_mut();
            write_err_buf(err, &e)
        }
    }
}
#[inline]
pub(crate) unsafe fn sift_f2_pg_sweep_mcxt_leave(
    old: *mut sift_abi::HostMemCtx,
    cx: *mut sift_abi::HostMemCtx,
) {
    unsafe {
        if !old.is_null() {
            sift_pg_base::pg::mcxt::mcxt_switch(old.cast());
        }
        if !cx.is_null() {
            MemoryContextDelete(cx);
        }
    }
}

pub(crate) unsafe fn sift_f2_pg_sweep_walk_try(
    rel: *mut HostRel,
    emit: SiftF2BlockEmitFn,
    ctx: *mut c_void,
    out_meta_bytes: *mut u8,
    meta_cap: usize,
    out_root: *mut u8,
    out_slabs: &mut CSiftFsmSlabDir,
    out_why: &mut *const c_char,
    out_ok: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *out_ok = false;
        *out_why = ptr::null();
        let mut meta = SiftColMetaPageData::default();
        sift_pg_base::try_status!(sift_f2_pg_col_meta_read_try(rel, &mut meta, err));
        if meta_cap >= core::mem::size_of::<SiftColMetaPageData>() {
            ptr::copy_nonoverlapping(
                (&raw const meta).cast::<u8>(),
                out_meta_bytes,
                core::mem::size_of::<SiftColMetaPageData>(),
            );
        }
        let mut w = crate::manifest::rt::walk::CSiftF2BlockWalk {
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
            slabs: core::default::Default::default(),
            pool_lo: 0,
            pool_mask: 0,
            pool_seen: 0,
            packed: ptr::null_mut(),
            npacked: 0,
            max_packed: 0,
            cx: ptr::null_mut(),
            open_cx: ptr::null_mut(),
        };
        match crate::manifest::rt::walk::walk_blocks_inner(&mut w) {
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
) -> Result<(), sift_host::SiftError> {
    unsafe { sift_pg_base::pg::pg_try_call(|| fn_ptr(c, arg)) }
}
