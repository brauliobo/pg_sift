#![allow(clippy::too_many_arguments, clippy::missing_safety_doc)]
use super::pg_io::CSiftXlog;
use super::{CSiftPartTailView, core_f2_dsm_rt};
use crate::f2::manifest::common::{
    EXCLUSIVE_LOCK, SHARE_LOCK, SIFT_CDLA_INDEXED_DIR, SIFT_F2_SPLIT_LOCK_BLKNO, SIFT_PART_CHANGE,
};
use crate::guard::write_err_buf;
use crate::manifest::core_f2::*;
use crate::manifest::core_f2::{
    Cf2Gate, Cf2Lease, Cf2Publish, Cf2TailView, Cf2TestPoint, PeekLimit, PeekPhase, PeekPhaseLog,
    PeekRuntime,
};
use crate::manifest::core_f2_wrap::*;
use crate::manifest::mf::io::{CSiftManifestPublish, CSiftPlanTailStats};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::{HostF2Scan, HostMemCtx, HostRel, SIFT_RS_BLCKSZ, SiftErrBuf, SiftStatus};
use sift_f2_manifest::wire::{SiftColDeltaAnchor, SiftColMetaPageData, SiftPartitionEntry};
use sift_f2_wire::page::SIFT_PAGE_DATA_OFFSET;
use sift_host::SiftError;
use sift_pg_base::pg_leaf;
#[inline]
pub(crate) fn res_to_status(res: Result<(), SiftError>, err: *mut SiftErrBuf) -> SiftStatus {
    match res {
        Ok(()) => SiftStatus::Ok,
        Err(e) => write_err_buf(err, &e),
    }
}
/* ---- `mf_io` wrappers (`sift_mf_pg_*`) ---- */
#[inline]
pub(crate) unsafe fn sift_mf_pg_part_lock_try(
    rel: *mut HostRel,
    part_id: u64,
    excl: bool,
) -> Result<(), SiftError> {
    let mode = if excl { EXCLUSIVE_LOCK } else { SHARE_LOCK };
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            crate::host::sift_part_lock_acquire(rel, part_id as u32, SIFT_PART_CHANGE, mode, false);
        })
    }
}
#[inline]
pub(crate) unsafe fn sift_mf_pg_part_lock_release(rel: *mut HostRel, part_id: u64, excl: bool) {
    unsafe {
        crate::host::sift_part_lock_release(
            rel,
            part_id as u32,
            SIFT_PART_CHANGE,
            if excl { EXCLUSIVE_LOCK } else { SHARE_LOCK },
        );
    }
}
#[inline]
pub(crate) unsafe fn sift_mf_pg_part_lock_held(rel: *mut HostRel, part_id: u64) -> bool {
    unsafe {
        crate::host::sift_part_lock_mode_held(rel, part_id as u32, SIFT_PART_CHANGE, EXCLUSIVE_LOCK)
            || crate::host::sift_part_lock_mode_held(
                rel,
                part_id as u32,
                SIFT_PART_CHANGE,
                SHARE_LOCK,
            )
    }
}
#[inline]
pub(crate) unsafe fn sift_mf_pg_split_lock_try(
    rel: *mut HostRel,
    excl: bool,
) -> Result<(), SiftError> {
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            crate::f2::storage::compact::runner::f2cv_op::LockPage(
                rel,
                SIFT_F2_SPLIT_LOCK_BLKNO,
                if excl { EXCLUSIVE_LOCK } else { SHARE_LOCK },
            );
        })
    }
}
#[inline]
pub(crate) unsafe fn sift_mf_pg_split_unlock(rel: *mut HostRel, excl: bool) {
    unsafe {
        UnlockPage(
            rel,
            SIFT_F2_SPLIT_LOCK_BLKNO,
            if excl { EXCLUSIVE_LOCK } else { SHARE_LOCK },
        )
    };
}
#[inline]
pub(crate) fn sift_mf_pg_usage(out_pages: &mut u64, out_wal: &mut u64) {
    unsafe {
        *out_pages = (sift_pg_base::pg::externs::pgBufferUsage.shared_blks_hit
            + sift_pg_base::pg::externs::pgBufferUsage.shared_blks_read)
            as u64;
        *out_wal = sift_pg_base::pg::externs::pgWalUsage.wal_bytes;
    }
}
#[inline]
pub(crate) unsafe fn sift_mf_pg_bump_appends(rel: *mut HostRel, parts: *const u64, n: c_int) {
    unsafe {
        let loc = sift_f2_pg_rel_locator(rel);
        {
            for i in 0..n.max(0) as usize {
                let pid = (*parts.add(i)) as u32;
                core::sync::atomic::AtomicU64::from_ptr(sift_part_append_counter(loc, pid))
                    .fetch_add(1, core::sync::atomic::Ordering::SeqCst);
                core::sync::atomic::AtomicU64::from_ptr(sift_part_cd_append_counter(loc, pid))
                    .fetch_add(1, core::sync::atomic::Ordering::SeqCst);
            }
        }
    }
}
#[inline]
pub(crate) unsafe fn sift_mf_pg_part_appends(rel: *mut HostRel, part_id: u32) -> u64 {
    unsafe { sift_part_appends(sift_f2_pg_rel_locator(rel), part_id) }
}
#[inline]
pub(crate) unsafe fn sift_mf_pg_take_preferred_page_try(
    rel: *mut HostRel,
    out_blk: &mut u32,
    out_ok: &mut bool,
) -> Result<(), SiftError> {
    let mut blk = 0u32;
    match unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            crate::f2::storage::part::preferred::sift_part_take_preferred_page(rel, &mut blk)
        })
    } {
        Ok(ok) => {
            *out_ok = ok;
            if ok {
                *out_blk = blk;
            }
            Ok(())
        }
        Err(e) => {
            *out_ok = false;
            Err(e)
        }
    }
}
#[inline]
pub(crate) unsafe fn sift_mf_pg_dv_stream_len_try(
    rel: *mut HostRel,
    blk: u32,
    out_len: &mut u32,
) -> Result<(), SiftError> {
    unsafe {
        sift_pg_base::pg::pg_try_out(out_len, 0, || {
            crate::f2::storage::l0::delvec::api::sift_dv_stream_len(rel, blk)
        })
    }
}
unsafe fn mf_stream_file_op<T>(
    write: impl FnOnce(*mut c_void, *mut c_void, u64, u32, &mut SiftErrBuf) -> SiftStatus,
    op: c_int,
    handle: *mut *mut T,
    buf: *mut u8,
    len: usize,
    close_fn: unsafe extern "C" fn(*mut T),
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        if op == 4 {
            if !(*handle).is_null() {
                close_fn(*handle);
                *handle = ptr::null_mut();
            }
            return SiftStatus::Ok;
        }
        write(handle.cast(), buf.cast(), len as u64, op as u32, &mut *err)
    }
}
pub(crate) unsafe fn sift_mf_pg_spool_op_try(
    op: c_int,
    sp: &mut *mut sift_abi::handles::SiftSpool,
    buf: *mut u8,
    len: usize,
    out_len: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let st = mf_stream_file_op(
            |p0, p1, u0, n0, err| {
                sift_pg_base::pg::pg_try_eb(err, || {
                    let sp = p0.cast::<*mut sift_abi::handles::SiftSpool>();
                    if n0 == 0 {
                        *sp = sift_pg_core::sys::runtime::spool::sift_spool_budget(256);
                    } else if n0 == 1 {
                        sift_pg_core::sys::runtime::spool::sift_spool_write(
                            *sp,
                            p1.cast(),
                            u0 as usize,
                        );
                    } else if n0 == 2 {
                        sift_pg_core::sys::runtime::spool::sift_spool_rewind(*sp);
                    } else {
                        sift_pg_core::sys::runtime::spool::sift_spool_read(
                            *sp,
                            p1.cast(),
                            u0 as usize,
                        );
                    }
                })
            },
            op,
            sp,
            buf.cast(),
            len,
            sift_spool_close,
            err,
        );
        if st == SiftStatus::Ok && op == 2 && !out_len.is_null() {
            *out_len = sift_spool_len(*sp);
        }
        st
    }
}
pub(crate) unsafe fn sift_mf_pg_owner_spill_op_try(
    op: c_int,
    handle: *mut *mut c_void,
    buf: *mut u8,
    len: usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        mf_stream_file_op(
            |p0, p1, u0, n0, err| {
                let h = p0.cast::<*mut sift_abi::HostBufFile>();
                if n0 == 2 {
                    match sift_pg_base::pg::pg_try_call(|| {
                        sift_pg_base::pg::server::BufFileSeek(*h, 0, 0, 0)
                    }) {
                        Ok(0) => SiftStatus::Ok,
                        Ok(_) => crate::guard::write_err_buf(
                            err,
                            &SiftError::new(sift_host::SiftErrorKind::HostSqlState {
                                sqlstate: sift_col_am::am_orch::make_sqlstate(
                                    b'5', b'8', b'0', b'3', b'0',
                                ) as u32,
                                msg: "could not rewind packed ownership run".to_owned(),
                                detail: String::new(),
                                hint: String::new(),
                            }),
                        ),
                        Err(e) => crate::guard::write_err_buf(err, &e),
                    }
                } else {
                    sift_pg_base::pg::pg_try_eb(err, || match n0 {
                        0 => *h = sift_pg_base::pg::server::BufFileCreateTemp(false),
                        1 => sift_pg_base::pg::server::BufFileWrite(*h, p1.cast(), u0 as usize),
                        3 => sift_pg_base::pg::server::BufFileReadExact(*h, p1.cast(), u0 as usize),
                        _ => {}
                    })
                }
            },
            op,
            handle.cast(),
            buf.cast(),
            len,
            BufFileClose,
            err,
        )
    }
}
#[inline]
pub(crate) unsafe fn sift_mf_pg_mcxt_enter_try(
    name: *const c_char,
    out_old: &mut *mut HostMemCtx,
    out_cx: &mut *mut HostMemCtx,
) -> Result<(), SiftError> {
    match unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            let cx = crate::host::sift_mem_allocset_create(
                sift_pg_base::pg::externs::CurrentMemoryContext,
                name,
            );
            let old = sift_pg_base::pg::mcxt_switch(cx);
            (old, cx)
        })
    } {
        Ok((old, cx)) => {
            *out_old = old;
            *out_cx = cx;
            Ok(())
        }
        Err(e) => {
            *out_old = ptr::null_mut();
            *out_cx = ptr::null_mut();
            Err(e)
        }
    }
}
#[inline]
pub(crate) unsafe fn sift_mf_pg_mcxt_reset(cx: *mut HostMemCtx) {
    unsafe { MemoryContextReset(cx) };
}
#[inline]
pub(crate) unsafe fn sift_mf_pg_mcxt_leave(old: *mut HostMemCtx, cx: *mut HostMemCtx) {
    unsafe {
        if !old.is_null() {
            sift_mf_pg_mcxt_switch(old);
        }
        if !cx.is_null() {
            MemoryContextDelete(cx);
        }
    }
}
#[inline]
pub(crate) unsafe fn sift_mf_pg_mcxt_switch(cx: *mut HostMemCtx) -> *mut HostMemCtx {
    unsafe { sift_pg_base::pg::mcxt::mcxt_switch(cx.cast()).cast() }
}
#[inline]
pub(crate) unsafe fn sift_mf_pg_rs_own_try(
    ptr_val: *mut c_void,
    drop_fn: unsafe extern "C" fn(*mut c_void),
    out_owned: &mut *mut c_void,
) -> Result<(), SiftError> {
    unsafe {
        sift_pg_base::pg::pg_try_out(out_owned, ptr::null_mut(), || {
            sift_pg_base::pg::server::sift_rs_own(
                sift_pg_base::pg::externs::CurrentMemoryContext,
                ptr_val,
                drop_fn,
            )
        })
    }
}
#[inline]
pub(crate) unsafe fn sift_mf_pg_rs_owned_drop(owned: *mut c_void) {
    unsafe { sift_rs_owned_drop(owned.cast()) };
}
#[inline]
pub(crate) unsafe fn sift_mf_pg_publish_lock_try(
    rel: *mut HostRel,
    excl: bool,
    out: *mut CSiftManifestPublish,
) -> Result<(), SiftError> {
    let mut a = Cf2Publish {
        p1: out.cast(),
        p0: rel.cast(),
        b0: excl,
    };
    unsafe { a.try_call() }
}
#[inline]
pub(crate) unsafe fn sift_mf_pg_col_meta_read_inline_try(
    rel: *mut HostRel,
    out_meta: *mut SiftColMetaPageData,
    out_inl: *mut *mut SiftPartitionEntry,
    out_ninl: *mut c_int,
) -> Result<(), SiftError> {
    unsafe {
        let m = sift_pg_base::pg::pg_try_call(|| {
            crate::f2::storage::root::rel::meta_ops::sift_col_meta_read_inline(
                rel,
                out_inl.cast(),
                out_ninl,
            )
        })?;
        *out_meta = m;
        Ok(())
    }
}
#[inline]
pub(crate) unsafe fn sift_mf_pg_col_meta_copy_inline_try(
    buf: i32,
    out_inl: *mut *mut SiftPartitionEntry,
    out_ninl: *mut c_int,
) -> Result<(), SiftError> {
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            crate::f2::storage::root::rel::meta_api::sift_col_meta_copy_inline(
                sift_f2_pg_buf_page(buf),
                out_inl.cast(),
                out_ninl,
            );
        })
    }
}
#[inline]
pub(crate) unsafe fn sift_mf_pg_col_meta_set_inline(
    page: *mut u8,
    ents: *const SiftPartitionEntry,
    n: c_int,
) {
    unsafe { sift_col_meta_set_inline(page, ents, n) };
}
#[inline]
pub(crate) unsafe fn sift_mf_pg_col_meta_recheck_ver_try(
    rel: *mut HostRel,
    out_ver: &mut u64,
) -> Result<(), SiftError> {
    *out_ver = unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            crate::f2::storage::root::rel::meta_api::sift_col_meta_recheck_version(rel)
        })?
    };
    Ok(())
}
#[inline]
pub(crate) unsafe fn sift_mf_pg_struct_epoch_enter(rel: *mut HostRel) -> bool {
    unsafe { sift_struct_epoch_enter(rel) }
}
#[inline]
pub(crate) unsafe fn sift_mf_pg_struct_epoch_leave(rel: *mut HostRel) {
    unsafe { sift_struct_epoch_leave(rel) };
}
#[inline]
pub(crate) fn sift_mf_pg_bump_meta_locks() {
    let mut a = pg_leaf!(PeekRuntime; n0: 5);
    unsafe { a.read() };
}
#[inline]
pub(crate) fn sift_mf_pg_holdoff() -> u32 {
    unsafe { InterruptHoldoffCount }
}
#[inline]
pub(crate) fn sift_mf_pg_xlog_catch_release_buf(holdoff: u32, buf: i32) {
    let mut xl = CSiftXlog::default();
    unsafe { crate::manifest::rt::io_meta::sift_xlog_catch_release(&mut xl, holdoff, buf) };
}
#[inline]
pub(crate) unsafe fn sift_mf_pg_rel_unshared(rel: *mut HostRel) -> bool {
    (unsafe { cf2_rel_flags(rel).n0 } & 32) != 0
}
#[inline]
pub(crate) unsafe fn sift_mf_pg_waits_own_xid(rel: *mut HostRel, nrel: c_int) -> bool {
    unsafe {
        nrel > 0
            && !sift_mf_pg_rel_unshared(rel)
            && (cf2_env_flags().n0 & 2) == 0
            && !IsInParallelMode()
            && GetTopFullTransactionIdIfAny() != 0
    }
}
#[inline]
pub(crate) fn sift_mf_pg_get_top_xid_try(out_xid: &mut u64) -> Result<(), SiftError> {
    *out_xid = unsafe { sift_pg_base::pg::pg_try_call(|| GetTopFullTransactionId())? };
    Ok(())
}
#[inline]
pub(crate) fn sift_mf_pg_max_standby_delay() -> c_int {
    unsafe { max_standby_streaming_delay }
}
#[inline]
pub(crate) fn sift_mf_pg_limit(which: c_int, def: i64) -> i64 {
    let mut a = pg_leaf!(PeekLimit; i0: i64::from(which));
    a.i2 = def;
    unsafe { a.read() };
    a.i1
}
#[inline]
pub(crate) fn sift_mf_pg_phase_visit(which: c_int) {
    let mut a = PeekPhase {
        n1: which as u32,
        n0: 1,
    };
    unsafe { a.read() };
}
#[inline]
pub(crate) fn sift_mf_pg_gate_try(which: c_int) -> Result<(), SiftError> {
    let mut a = Cf2Gate {
        n0: (which + 1) as u32,
    };
    unsafe { a.try_call() }
}
#[inline]
pub(crate) fn sift_mf_pg_test_fault_try(which: c_int) -> Result<(), SiftError> {
    let mut a = Cf2TestPoint { n0: which as u32 };
    unsafe { a.try_call() }
}
#[inline]
pub(crate) fn sift_mf_pg_test_postwal_fault() -> Result<(), SiftError> {
    sift_mf_pg_test_fault_try(4)
}
#[inline]
pub(crate) fn sift_mf_pg_log_scope_guarded(guarded: bool) {
    let mut a = PeekPhaseLog { b0: guarded };
    unsafe { a.read() };
}
#[inline]
pub(crate) unsafe fn sift_mf_pg_store_open_meta_try(
    rel: *mut HostRel,
    page: *const u8,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let am_kind = unsafe {
        (*page
            .add(SIFT_PAGE_DATA_OFFSET)
            .cast::<SiftColMetaPageData>())
        .common
        .am_kind
    };
    res_to_status(
        crate::manifest::rt::io_meta::store_open_meta_inner(
            rel,
            page,
            u32::from(am_kind),
            core::mem::size_of::<SiftColMetaPageData>(),
            false,
        )
        .map(|_| ()),
        err,
    )
}
#[derive(Debug)]
pub struct SiftMfPgPageExpectSnapTryArgs {
    pub rel: *mut HostRel,
    pub page: *const u8,
    pub blk: u32,
    pub ptype: u16,
    pub generation: u64,
    pub part_id: u32,
    pub snap_ver: u64,
    pub err: *mut SiftErrBuf,
}
#[inline]
pub unsafe fn sift_mf_pg_page_expect_snap_try(
    SiftMfPgPageExpectSnapTryArgs {
        rel,
        page,
        blk,
        ptype,
        generation,
        part_id,
        snap_ver,
        err,
    }: SiftMfPgPageExpectSnapTryArgs,
) -> SiftStatus {
    res_to_status(
        crate::manifest::rt::io_meta::page_expect_snap_inner(
            rel, page, blk, ptype, generation, part_id, snap_ver,
        ),
        err,
    )
}
#[inline]
pub(crate) fn sift_mf_pg_standby_recycled(
    rel: *mut HostRel,
    blk: u32,
    stamp: u64,
    snap_ver: u64,
) -> bool {
    crate::manifest::rt::io_meta::standby_recycled_inner(rel, blk, stamp, snap_ver).unwrap_or(false)
}
#[inline]
pub(crate) unsafe fn sift_mf_pg_standby_recycled_cd(
    rel: *mut HostRel,
    cd: *const SiftColDeltaAnchor,
    snap_ver: u64,
) -> bool {
    unsafe {
        let a = &*cd;
        let stamp = hash_bytes_extended(
            cd.cast(),
            core::mem::size_of::<SiftColDeltaAnchor>() as c_int,
            0,
        );
        sift_mf_pg_standby_recycled(rel, a.delta_head_blkno, stamp, snap_ver)
    }
}
#[inline]
pub(crate) unsafe fn sift_mf_pg_lease_take_gen_try(
    rel: *mut HostRel,
    n: u32,
    grow: unsafe extern "C" fn(*mut c_void, u64, *mut u64) -> u64,
    out_gen: &mut u64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut a = pg_leaf!(Cf2Lease; p1: (grow as usize) as *mut u8, p0: rel, n0: n);
    let st = unsafe { a.call(err) };
    if st == SiftStatus::Ok {
        *out_gen = a.u0;
    }
    st
}
#[inline]
pub(crate) unsafe fn sift_mf_pg_write_image_try(
    rel: *mut HostRel,
    blk: u32,
    img: *const u8,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    match unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            crate::f2::storage::root::entry::sift_mf_write_image(rel, blk, img.cast());
        })
    } {
        Ok(()) => SiftStatus::Ok,
        Err(e) => write_err_buf(err, &e),
    }
}
unsafe extern "C" fn mf_copy_page_cb(
    img: *mut c_char,
    p: c_int,
    _blks: *const u32,
    _n: c_int,
    arg: *mut c_void,
) {
    unsafe {
        ptr::copy_nonoverlapping(
            arg.cast::<u8>().add((p as usize) * SIFT_RS_BLCKSZ),
            img.cast(),
            SIFT_RS_BLCKSZ,
        );
    }
}
pub(crate) unsafe fn sift_mf_pg_write_pages_try(
    rel: *mut HostRel,
    blks: *const u32,
    imgs: *const u8,
    n: c_int,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        if n == 1 {
            sift_mf_pg_write_image_try(rel, *blks, imgs, err)
        } else if n > 1 {
            res_to_status(
                crate::manifest::rt::bulk::pages_write_inner(
                    rel,
                    blks,
                    n,
                    mf_copy_page_cb,
                    imgs.cast_mut().cast(),
                ),
                err,
            )
        } else {
            SiftStatus::Ok
        }
    }
}
pub(crate) use super::vm_xlog_rt::part_tail_write_xlog_inner as sift_mf_pg_write_part_tail_xlog_try;

pub(crate) unsafe fn sift_mf_pg_cddir_load_try(
    rel: *mut HostRel,
    part_id: u32,
    snap_ver: u64,
    v: *mut CSiftPartTailView,
    mcxt: *mut HostMemCtx,
    inputs_mode: bool,
    inputs: u64,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|__eb| {
        let err: *mut sift_abi::SiftErrBuf = __eb;
        unsafe {
            let vr = &mut *v;
            let run_cd_op = |mcxt_p: *mut c_void,
                             indexed: bool|
             -> Result<Cf2TailView, SiftStatus> {
                let mut a = pg_leaf!(Cf2TailView; p2: mcxt_p, p1: v, p0: rel, n0: part_id, u0: snap_ver, b0: indexed);
                let st = a.call(err);
                if st == SiftStatus::Ok { Ok(a) } else { Err(st) }
            };
            if inputs_mode && vr.has_col_delta {
                if inputs == 0 {
                    return SiftStatus::Ok;
                }
                if let Err(st) = run_cd_op(ptr::null_mut(), false) {
                    return st;
                }
                let mask = (inputs | (inputs >> 32)) as u32;
                if (vr.cd_mask & mask) == 0 {
                    return SiftStatus::Ok;
                }
            }
            if vr.has_col_delta && (vr.col_delta.flags & SIFT_CDLA_INDEXED_DIR) != 0 {
                let a = sift_pg_base::try_status!(value, run_cd_op(mcxt.cast(), true));
                let dir_blks = a.p3.cast::<u32>();
                let why = a.p4.cast::<c_char>();
                if !why.is_null() {
                    return res_to_status(
                        crate::manifest::mf::rt_tail::cddir_handle_error_inner(
                            rel,
                            &vr.col_delta,
                            part_id,
                            snap_ver,
                            dir_blks,
                            why,
                        ),
                        err,
                    );
                }
            }
            SiftStatus::Ok
        }
    })
}
#[inline]
pub(crate) unsafe fn sift_mf_pg_plan_cache_get_try(
    rel: *mut HostRel,
    m: *const SiftColMetaPageData,
    mcxt: *mut HostMemCtx,
    check_match: bool,
    out_plan: &mut *const CSiftPlanSnapshot,
    out_matched: &mut bool,
) -> Result<(), SiftError> {
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            let meta = crate::storage::root::rel::meta_api::sift_col_meta_shm(rel, m);
            let hit =
                !check_match || crate::storage::root::cache::sift_plan_cache_matches(rel, &meta);
            *out_matched = hit;
            if hit {
                *out_plan =
                    crate::storage::root::cache::sift_plan_cache_get_meta(rel, &meta, mcxt).cast();
            }
        })
    }
}
use sift_pg_table::types::CSiftPlanSnapshot;
const _: () = {
    assert!(core::mem::size_of::<CSiftPlanSnapshot>() == 608);
    assert!(core::mem::offset_of!(CSiftPlanSnapshot, tail_stats) == 64);
    assert!(core::mem::offset_of!(CSiftPlanSnapshot, tails) == 104);
    assert!(core::mem::offset_of!(CSiftPlanSnapshot, retired) == 540);
};
pub(crate) unsafe fn sift_mf_pg_plan_snap_cache_stats(
    plan: *mut CSiftPlanSnapshot,
    appends: u64,
    stats: CSiftPlanTailStats,
) {
    unsafe {
        (*plan).tail_appends = appends;
        (*plan).tail_stats = sift_pg_table::types::CPlanTailStats {
            addr_frac: stats.addr_frac,
            has_l0: stats.has_l0,
        };
        (*plan).tail_stats_cached = true;
    }
}
pub(crate) unsafe fn sift_mf_pg_plan_snap_clone_try(
    src: *const CSiftPlanSnapshot,
    tails: *mut CSiftPartTailView,
    mcxt: *mut HostMemCtx,
    out_copy: &mut *const CSiftPlanSnapshot,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let dst = match sift_pg_base::pg::pg_try_call(|| {
            let cx = if mcxt.is_null() {
                sift_pg_base::pg::externs::CurrentMemoryContext
            } else {
                mcxt
            };
            sift_pg_base::pg::externs::MemoryContextAllocExtended(
                cx,
                core::mem::size_of::<CSiftPlanSnapshot>(),
                0,
            )
        }) {
            Ok(p) => p.cast::<CSiftPlanSnapshot>(),
            Err(e) => return write_err_buf(err, &e),
        };
        ptr::copy_nonoverlapping(src, dst, 1);
        (*dst).tails = tails;
        *out_copy = dst;
        SiftStatus::Ok
    }
}
#[inline]
pub(crate) unsafe fn sift_mf_pg_match_cb_try(
    rel: *mut HostRel,
    e: *const SiftPartitionEntry,
    cb: *const c_void,
    arg: *mut c_void,
    out: &mut bool,
) -> Result<(), SiftError> {
    type MatchFn =
        unsafe extern "C" fn(*mut HostRel, *const SiftPartitionEntry, *mut c_void) -> bool;
    unsafe {
        let f: MatchFn = *(&raw const cb).cast();
        *out = sift_pg_base::pg::pg_try_call(|| f(rel, e, arg))?;
        Ok(())
    }
}
#[inline]
pub(crate) unsafe fn sift_mf_pg_plan_match_cb_try(
    e: *const SiftPartitionEntry,
    cb: PlanPartMatch,
    arg: *mut HostF2Scan,
    out: &mut bool,
) -> Result<(), SiftError> {
    *out = unsafe { sift_pg_base::pg::pg_try_call(|| cb(e, arg))? };
    Ok(())
}
#[inline]
pub(crate) unsafe fn sift_mf_pg_visit_part_cb_try(
    rel: *mut HostRel,
    e: *const SiftPartitionEntry,
    tv: *const CSiftPartTailView,
    ver: u64,
    cb: sift_pg_table::types::ManifestPartVisit,
    arg: *mut c_void,
    out: &mut bool,
) -> Result<(), SiftError> {
    *out = unsafe { sift_pg_base::pg::pg_try_call(|| cb(rel, e.cast(), tv.cast(), ver, arg))? };
    Ok(())
}
#[inline]
pub(crate) unsafe fn sift_mf_pg_owner_visit_cb_try(
    cb: OwnerVisit,
    arg: *mut c_void,
    blk: u32,
) -> Result<(), SiftError> {
    unsafe { sift_pg_base::pg::pg_try_call(|| cb(arg, blk)) }
}
pub(crate) use core_f2_dsm_rt::combine_available as sift_mf_pg_combine_available;
pub(crate) use core_f2_dsm_rt::combine_submit_try as sift_mf_pg_combine_submit_try;
