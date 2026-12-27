//! Unified `pub(crate)` PG leaf wrappers for `mf_io` (`sift_mf_pg_*`).

#![allow(clippy::too_many_arguments, clippy::missing_safety_doc)]

use crate::manifest::core_f2::Cf2Alloc;
use crate::manifest::core_f2::Cf2Allocset;
use crate::manifest::core_f2::Cf2Gate;
use crate::manifest::core_f2::Cf2Lease;
use crate::manifest::core_f2::Cf2ManifestMatch;
use crate::manifest::core_f2::Cf2ManifestWrite;
use crate::manifest::core_f2::Cf2MetaCopy;
use crate::manifest::core_f2::Cf2MetaRead;
use crate::manifest::core_f2::Cf2MetaVersion;
use crate::manifest::core_f2::Cf2Own;
use crate::manifest::core_f2::Cf2PartLock;
use crate::manifest::core_f2::Cf2PartMatch;
use crate::manifest::core_f2::Cf2PlanCache;
use crate::manifest::core_f2::Cf2PreferredPage;
use crate::manifest::core_f2::Cf2Publish;
use crate::manifest::core_f2::Cf2SplitLock;
use crate::manifest::core_f2::Cf2StreamLength;
use crate::manifest::core_f2::Cf2TailView;
use crate::manifest::core_f2::Cf2TestPoint;
use crate::manifest::core_f2::Cf2Transaction;
use crate::manifest::core_f2::Cf2VisitBlock;
use crate::manifest::core_f2::Cf2VisitPart;
use crate::manifest::core_f2::PeekAppendCount;
use crate::manifest::core_f2::PeekLimit;
use crate::manifest::core_f2::PeekPhase;
use crate::manifest::core_f2::PeekPhaseLog;
use crate::manifest::core_f2::PeekRuntime;
use crate::manifest::core_f2::PeekSwitchContext;
use crate::manifest::core_f2::PeekUsage;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_pg_base::pg_leaf;

use sift_abi::{HostF2Scan, HostMemCtx, HostRel, SIFT_RS_BLCKSZ, SiftErrBuf, SiftStatus};
use sift_f2_manifest::wire::{SiftColDeltaAnchor, SiftColMetaPageData, SiftPartitionEntry};
use sift_f2_wire::page::SIFT_PAGE_DATA_OFFSET;
use sift_host::SiftError;

use super::pg_io::CSiftXlog;
use super::{CSiftPartTailView, core_f2_dsm_rt};
use crate::guard::write_err_buf;
use crate::manifest::core_f2::*;
use crate::manifest::core_f2_wrap::*;
use crate::manifest::mf::io::CSiftManifestEntryDelta;
use crate::manifest::mf::io::CSiftManifestPublish;
use crate::manifest::mf::io::CSiftPlanTailStats;
use crate::manifest::mf::io::SiftMcPublishFn;

use crate::f2::manifest::common::{
    EXCLUSIVE_LOCK, SHARE_LOCK, SIFT_CDLA_INDEXED_DIR, SIFT_F2_SPLIT_LOCK_BLKNO, SIFT_PART_CHANGE,
};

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
    let mut a = Cf2PartLock {
        p0: rel.cast(),
        u0: part_id,
        b0: excl,
    };
    unsafe { a.try_call() }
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
    let mut a = Cf2SplitLock {
        p0: rel.cast(),
        b0: excl,
    };
    unsafe { a.try_call() }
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
    let mut a = PeekUsage::default();
    unsafe {
        a.read();
        *out_pages = a.u0;
        *out_wal = a.u1;
    }
}
#[inline]
pub(crate) unsafe fn sift_mf_pg_bump_appends(rel: *mut HostRel, parts: *const u64, n: c_int) {
    for i in 0..n.max(0) as usize {
        let mut a = PeekAppendCount {
            p0: rel.cast(),
            n0: unsafe { *parts.add(i) } as u32,
        };
        unsafe { a.read() };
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
    let mut a = pg_leaf!(Cf2PreferredPage; p0: rel);
    let st = unsafe { a.try_call() };
    {
        *out_ok = st.is_ok() && a.b0;
        if *out_ok {
            *out_blk = a.n0;
        }
    }
    st
}
#[inline]
pub(crate) unsafe fn sift_mf_pg_dv_stream_len_try(
    rel: *mut HostRel,
    blk: u32,
    out_len: &mut u32,
) -> Result<(), SiftError> {
    let mut a = pg_leaf!(Cf2StreamLength; p0: rel, n0: blk);
    let st = unsafe { a.try_call() };
    *out_len = if st.is_ok() { a.n1 } else { 0 };
    st
}
unsafe fn mf_stream_file_op(
    write: impl FnOnce(*mut c_void, *mut c_void, u64, u32, *mut SiftErrBuf) -> SiftStatus,
    op: c_int,
    handle: *mut *mut c_void,
    buf: *mut c_void,
    len: usize,
    close_fn: unsafe extern "C" fn(*mut c_void),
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
        write(handle.cast(), buf, len as u64, op as u32, err)
    }
}

pub(crate) unsafe fn sift_mf_pg_spool_op_try(
    op: c_int,
    sp: &mut *mut c_void,
    buf: *mut c_void,
    len: usize,
    out_len: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let st = mf_stream_file_op(
            |p0, p1, u0, n0, err| crate::manifest::core_f2::Cf2Spool { p0, p1, u0, n0 }.call(err),
            op,
            sp,
            buf,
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
            |p0, p1, u0, n0, err| crate::manifest::core_f2::Cf2File { p0, p1, u0, n0 }.call(err),
            op,
            handle,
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
    let mut a = pg_leaf!(Cf2Allocset; p0: name.cast_mut());
    let st = unsafe { a.try_call() };
    *out_old = if st.is_ok() {
        a.p1.cast()
    } else {
        ptr::null_mut()
    };
    *out_cx = if st.is_ok() {
        a.p2.cast()
    } else {
        ptr::null_mut()
    };
    st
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
    let mut a = pg_leaf!(PeekSwitchContext; p0: cx);
    unsafe { a.read() };
    a.p1.cast()
}
#[inline]
pub(crate) unsafe fn sift_mf_pg_rs_own_try(
    ptr_val: *mut c_void,
    drop_fn: unsafe extern "C" fn(*mut c_void),
    out_owned: &mut *mut c_void,
) -> Result<(), SiftError> {
    let mut a = pg_leaf!(Cf2Own; p1: (drop_fn as usize) as *mut c_void, p0: ptr_val);
    let st = unsafe { a.try_call() };
    *out_owned = if st.is_ok() { a.p2 } else { ptr::null_mut() };
    st
}
#[inline]
pub(crate) unsafe fn sift_mf_pg_rs_owned_drop(owned: *mut c_void) {
    unsafe { sift_rs_owned_drop(owned) };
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
    let mut a = Cf2MetaRead {
        p3: out_ninl.cast(),
        p2: out_inl.cast(),
        p1: out_meta.cast(),
        p0: rel.cast(),
    };
    unsafe { a.try_call() }
}
#[inline]
pub(crate) unsafe fn sift_mf_pg_col_meta_copy_inline_try(
    buf: i32,
    out_inl: *mut *mut SiftPartitionEntry,
    out_ninl: *mut c_int,
) -> Result<(), SiftError> {
    let mut a = Cf2MetaCopy {
        i0: i64::from(buf),
        p1: out_ninl.cast(),
        p0: out_inl.cast(),
    };
    unsafe { a.try_call() }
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
    let mut a = pg_leaf!(Cf2MetaVersion; p0: rel);
    unsafe { a.try_call() }?;

    *out_ver = a.u0;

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
    let mut a = Cf2Transaction::default();
    unsafe { a.try_call() }?;

    *out_xid = a.u0;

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
    err: *mut SiftErrBuf,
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
#[inline]
pub unsafe fn sift_mf_pg_page_expect_snap_try(
    rel: *mut HostRel,
    page: *const u8,
    blk: u32,
    ptype: u16,
    generation: u64,
    part_id: u32,
    snap_ver: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    res_to_status(
        crate::manifest::rt::io_meta::page_expect_snap_inner(
            rel, page, blk, ptype, generation, part_id, snap_ver,
        ),
        err,
    )
}
#[inline]
pub(crate) unsafe fn sift_mf_pg_standby_recycled(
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
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = pg_leaf!(Cf2Lease; p1: (grow as usize) as *mut c_void, p0: rel, n0: n);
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
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = Cf2ManifestWrite {
        p1: img.cast_mut().cast(),
        p0: rel.cast(),
        n0: blk,
    };
    unsafe { a.call(err) }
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
    err: *mut SiftErrBuf,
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
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let vr = &mut *v;
        let run_cd_op = |mcxt_p: *mut c_void, indexed: bool| -> Result<Cf2TailView, SiftStatus> {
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
            let a = match run_cd_op(mcxt.cast(), true) {
                Ok(a) => a,
                Err(st) => return st,
            };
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
}
#[inline]
pub(crate) unsafe fn sift_mf_pg_plan_cache_get_try(
    rel: *mut HostRel,
    m: *const SiftColMetaPageData,
    mcxt: *mut HostMemCtx,
    check_match: bool,
    out_plan: &mut *const c_void,
    out_matched: &mut bool,
) -> Result<(), SiftError> {
    let mut a = pg_leaf!(Cf2PlanCache; b1: false, b0: check_match);
    a.p0 = rel.cast();
    a.p1 = m.cast_mut().cast();
    a.p2 = mcxt.cast();
    let st = unsafe { a.try_call() };
    {
        let hit = st.is_ok() && a.b1;
        *out_matched = hit;
        if hit {
            *out_plan = a.p3;
        }
    }
    st
}
pub(crate) unsafe fn sift_mf_pg_plan_snap_view(
    plan: *const c_void,
    ver: &mut u64,
    nparts: &mut c_int,
    parts: &mut *const SiftPartitionEntry,
    tails: &mut *const CSiftPartTailView,
    cacheable: &mut bool,
    stats_cached: &mut bool,
    tail_appends: &mut u64,
    stats: &mut CSiftPlanTailStats,
) {
    unsafe {
        let base = plan.cast::<u8>();
        *ver = *base.add(16).cast::<u64>();
        *tail_appends = *base.add(56).cast::<u64>();
        *stats = *base.add(64).cast::<CSiftPlanTailStats>();
        *stats_cached = *base.add(80).cast::<bool>();
        *nparts = *base.add(84).cast::<c_int>();
        *parts = *base.add(88).cast::<*const SiftPartitionEntry>();
        let t = *base.add(104).cast::<*const CSiftPartTailView>();
        *tails = t;
        let slabs_im = *base.add(512).cast::<bool>();
        let retired = *base.add(540).cast::<bool>();
        *cacheable = t.is_null() && !slabs_im && !retired && !RecoveryInProgress();
    }
}
pub(crate) unsafe fn sift_mf_pg_plan_snap_cache_stats(
    plan: *mut c_void,
    appends: u64,
    stats: CSiftPlanTailStats,
) {
    unsafe {
        let base = plan.cast::<u8>();
        *base.add(56).cast::<u64>() = appends;
        *base.add(64).cast::<CSiftPlanTailStats>() = stats;
        *base.add(80).cast::<bool>() = true;
    }
}
pub(crate) unsafe fn sift_mf_pg_plan_snap_clone_try(
    src: *const c_void,
    tails: *mut CSiftPartTailView,
    mcxt: *mut HostMemCtx,
    out_copy: &mut *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = pg_leaf!(Cf2Alloc; p0: mcxt, u0: 608);
    let st = unsafe { a.call(err) };
    sift_pg_base::try_status!(st);
    unsafe {
        let dst = a.p1.cast::<u8>();
        ptr::copy_nonoverlapping(src.cast::<u8>(), dst, 608);
        *dst.add(104).cast::<*mut CSiftPartTailView>() = tails;
        *out_copy = dst.cast();
    }
    SiftStatus::Ok
}
#[inline]
pub(crate) unsafe fn sift_mf_pg_match_cb_try(
    rel: *mut HostRel,
    e: *const SiftPartitionEntry,
    cb: *const c_void,
    arg: *mut c_void,
    out: &mut bool,
) -> Result<(), SiftError> {
    let mut a = pg_leaf!(Cf2ManifestMatch; p3: arg, p2: cb.cast_mut(), p1: e.cast_mut(), p0: rel);
    unsafe { a.try_call() }?;

    *out = a.b0;

    Ok(())
}
#[inline]
pub(crate) unsafe fn sift_mf_pg_plan_match_cb_try(
    e: *const SiftPartitionEntry,
    cb: *const c_void,
    arg: *mut HostF2Scan,
    out: &mut bool,
) -> Result<(), SiftError> {
    let mut a = pg_leaf!(Cf2PartMatch; p2: arg, p1: cb.cast_mut(), p0: e.cast_mut());
    unsafe { a.try_call() }?;

    *out = a.b0;

    Ok(())
}
#[inline]
pub(crate) unsafe fn sift_mf_pg_visit_part_cb_try(
    rel: *mut HostRel,
    e: *const SiftPartitionEntry,
    tv: *const CSiftPartTailView,
    ver: u64,
    cb: *const c_void,
    arg: *mut HostF2Scan,
    out: &mut bool,
) -> Result<(), SiftError> {
    let mut a = pg_leaf!(Cf2VisitPart; p4: arg, p3: cb.cast_mut(), p2: tv.cast_mut(), p1: e.cast_mut(), p0: rel, u0: ver);
    unsafe {
        let status = a.try_call();
        if status.is_ok() {
            *out = a.b0;
        }
        status
    }
}
#[inline]
pub(crate) unsafe fn sift_mf_pg_owner_visit_cb_try(
    cb: *const c_void,
    arg: *mut c_void,
    blk: u32,
) -> Result<(), SiftError> {
    let mut a = Cf2VisitBlock {
        p1: arg,
        p0: cb.cast_mut(),
        n0: blk,
    };
    unsafe { a.try_call() }
}
#[inline]
pub(crate) fn sift_mf_pg_combine_available() -> bool {
    core_f2_dsm_rt::combine_available()
}
#[inline]
pub(crate) unsafe fn sift_mf_pg_combine_submit_try(
    rel: *mut HostRel,
    d: &CSiftManifestEntryDelta,
    publish: SiftMcPublishFn,
    ctx: *mut c_void,
    out_ver: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { core_f2_dsm_rt::combine_submit_try(rel, d, publish, ctx, out_ver, err) }
}
