//! Unified `pub(crate)` PG leaf wrappers for `mf_io` (`sift_mf_pg_*`).

#![allow(dead_code, clippy::too_many_arguments, clippy::missing_safety_doc)]

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::{HostMemCtx, SIFT_RS_BLCKSZ, SiftErrBuf, SiftStatus};
use sift_f2_manifest::wire::{SiftColDeltaAnchor, SiftColMetaPageData, SiftPartitionEntry};
use sift_f2_wire::page::SIFT_PAGE_DATA_OFFSET;
use sift_host::SiftError;

use super::CSiftPartTailView;
use super::core_f2_dsm_rt;
use super::core_f2_leaf::*;
use super::core_f2_wrap_pg::*;
use super::mf_io::{
    CSiftManifestEntryDelta, CSiftManifestPublish, CSiftPlanTailStats, SiftMcPublishFn,
};
use super::pg_io::CSiftXlog;
use crate::f2::manifest::tail_xlog::CSiftXlPartTailSet;
use crate::guard::write_err_buf;

use crate::f2::manifest::common::EXCLUSIVE_LOCK;
use crate::f2::manifest::common::SHARE_LOCK;
use crate::f2::manifest::common::SIFT_CDLA_INDEXED_DIR;
use crate::f2::manifest::common::SIFT_F2_SPLIT_LOCK_BLKNO;
use crate::f2::manifest::common::SIFT_PART_CHANGE;

#[inline]
fn res_to_status(res: Result<(), SiftError>, err: *mut SiftErrBuf) -> SiftStatus {
    match res {
        Ok(()) => SiftStatus::Ok,
        Err(e) => write_err_buf(err, &e),
    }
}

/* ---- `mf_io` wrappers (`sift_mf_pg_*`) ---- */

#[inline]
pub(crate) unsafe fn sift_mf_pg_part_lock_try(
    rel: *mut c_void,
    part_id: u64,
    excl: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftCoreF2PgArgs::default();
    a.p[0] = rel;
    a.u[0] = part_id;
    a.b[0] = excl;
    unsafe { cf2_op(37, &mut a, err) }
}
#[inline]
pub(crate) unsafe fn sift_mf_pg_part_lock_release(rel: *mut c_void, part_id: u64, excl: bool) {
    unsafe {
        crate::r3_core_ffi::part_lock::sift_part_lock_release(
            rel,
            part_id as u32,
            SIFT_PART_CHANGE as i32,
            if excl { EXCLUSIVE_LOCK } else { SHARE_LOCK },
        );
    }
}
#[inline]
pub(crate) unsafe fn sift_mf_pg_part_lock_held(rel: *mut c_void, part_id: u64) -> bool {
    unsafe {
        crate::r3_core_ffi::part_lock::sift_part_lock_mode_held(
            rel,
            part_id as u32,
            SIFT_PART_CHANGE as i32,
            EXCLUSIVE_LOCK,
        ) || crate::r3_core_ffi::part_lock::sift_part_lock_mode_held(
            rel,
            part_id as u32,
            SIFT_PART_CHANGE as i32,
            SHARE_LOCK,
        )
    }
}
#[inline]
pub(crate) unsafe fn sift_mf_pg_split_lock_try(
    rel: *mut c_void,
    excl: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftCoreF2PgArgs::default();
    a.p[0] = rel;
    a.b[0] = excl;
    unsafe { cf2_op(36, &mut a, err) }
}
#[inline]
pub(crate) unsafe fn sift_mf_pg_split_unlock(rel: *mut c_void, excl: bool) {
    unsafe {
        UnlockPage(
            rel,
            SIFT_F2_SPLIT_LOCK_BLKNO,
            if excl { EXCLUSIVE_LOCK } else { SHARE_LOCK },
        )
    };
}
#[inline]
pub(crate) unsafe fn sift_mf_pg_usage(out_pages: *mut u64, out_wal: *mut u64) {
    let mut a = SiftCoreF2PgArgs::default();
    unsafe {
        cf2_q(7, &mut a);
        *out_pages = a.u[0];
        *out_wal = a.u[1];
    }
}
#[inline]
pub(crate) unsafe fn sift_mf_pg_bump_appends(rel: *mut c_void, parts: *const u64, n: c_int) {
    for i in 0..n.max(0) as usize {
        let mut a = SiftCoreF2PgArgs::default();
        a.p[0] = rel;
        a.n[0] = unsafe { *parts.add(i) } as u32;
        unsafe { cf2_q(8, &mut a) };
    }
}
#[inline]
pub(crate) unsafe fn sift_mf_pg_part_appends(rel: *mut c_void, part_id: u32) -> u64 {
    unsafe { sift_part_appends(sift_f2_pg_rel_locator(rel), part_id) }
}
#[inline]
pub(crate) unsafe fn sift_mf_pg_take_preferred_page_try(
    rel: *mut c_void,
    out_blk: *mut u32,
    out_ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftCoreF2PgArgs::default();
    a.p[0] = rel;
    let st = unsafe { cf2_op(40, &mut a, err) };
    unsafe {
        *out_ok = st == SiftStatus::Ok && a.b[0];
        if *out_ok {
            *out_blk = a.n[0];
        }
    }
    st
}
#[inline]
pub(crate) unsafe fn sift_mf_pg_dv_stream_len_try(
    rel: *mut c_void,
    blk: u32,
    out_len: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftCoreF2PgArgs::default();
    a.p[0] = rel;
    a.n[0] = blk;
    let st = unsafe { cf2_op(15, &mut a, err) };
    unsafe { *out_len = if st == SiftStatus::Ok { a.n[1] } else { 0 } };
    st
}
unsafe fn mf_stream_file_op(
    cf2_code: u32,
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
        let mut a = SiftCoreF2PgArgs::default();
        a.n[0] = op as u32;
        a.p[0] = handle.cast();
        a.p[1] = buf;
        a.u[0] = len as u64;
        cf2_op(cf2_code, &mut a, err)
    }
}

pub(crate) unsafe fn sift_mf_pg_spool_op_try(
    op: c_int,
    sp: *mut *mut c_void,
    buf: *mut c_void,
    len: usize,
    out_len: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let st = mf_stream_file_op(41, op, sp, buf, len, sift_spool_close, err);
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
    unsafe { mf_stream_file_op(42, op, handle, buf.cast(), len, BufFileClose, err) }
}
#[inline]
pub(crate) unsafe fn sift_mf_pg_mcxt_enter_try(
    name: *const c_char,
    out_old: *mut *mut HostMemCtx,
    out_cx: *mut *mut HostMemCtx,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftCoreF2PgArgs::default();
    a.p[0] = name.cast_mut().cast();
    let st = unsafe { cf2_op(38, &mut a, err) };
    unsafe {
        *out_old = if st == SiftStatus::Ok {
            a.p[1].cast()
        } else {
            ptr::null_mut()
        };
        *out_cx = if st == SiftStatus::Ok {
            a.p[2].cast()
        } else {
            ptr::null_mut()
        };
    }
    st
}
#[inline]
pub(crate) unsafe fn sift_mf_pg_mcxt_reset(cx: *mut HostMemCtx) {
    unsafe { MemoryContextReset(cx.cast()) };
}
#[inline]
pub(crate) unsafe fn sift_mf_pg_mcxt_leave(old: *mut HostMemCtx, cx: *mut HostMemCtx) {
    unsafe {
        if !old.is_null() {
            sift_mf_pg_mcxt_switch(old);
        }
        if !cx.is_null() {
            MemoryContextDelete(cx.cast());
        }
    }
}
#[inline]
pub(crate) unsafe fn sift_mf_pg_mcxt_switch(cx: *mut HostMemCtx) -> *mut HostMemCtx {
    let mut a = SiftCoreF2PgArgs::default();
    a.p[0] = cx.cast();
    unsafe { cf2_q(1, &mut a) };
    a.p[1].cast()
}
#[inline]
pub(crate) unsafe fn sift_mf_pg_rs_own_try(
    ptr_val: *mut c_void,
    drop_fn: unsafe extern "C" fn(*mut c_void),
    out_owned: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftCoreF2PgArgs::default();
    a.p[0] = ptr_val;
    a.p[1] = (drop_fn as usize) as *mut c_void;
    let st = unsafe { cf2_op(43, &mut a, err) };
    unsafe {
        *out_owned = if st == SiftStatus::Ok {
            a.p[2]
        } else {
            ptr::null_mut()
        }
    };
    st
}
#[inline]
pub(crate) unsafe fn sift_mf_pg_rs_owned_drop(owned: *mut c_void) {
    unsafe { sift_rs_owned_drop(owned) };
}
#[inline]
pub(crate) unsafe fn sift_mf_pg_publish_lock_try(
    rel: *mut c_void,
    excl: bool,
    out: *mut CSiftManifestPublish,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftCoreF2PgArgs::default();
    a.p[0] = rel;
    a.p[1] = out.cast();
    a.b[0] = excl;
    unsafe { cf2_op(44, &mut a, err) }
}
#[inline]
pub(crate) unsafe fn sift_mf_pg_col_meta_read_inline_try(
    rel: *mut c_void,
    out_meta: *mut SiftColMetaPageData,
    out_inl: *mut *mut SiftPartitionEntry,
    out_ninl: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftCoreF2PgArgs::default();
    a.p[0] = rel;
    a.p[1] = out_meta.cast();
    a.p[2] = out_inl.cast();
    a.p[3] = out_ninl.cast();
    unsafe { cf2_op(17, &mut a, err) }
}
#[inline]
pub(crate) unsafe fn sift_mf_pg_col_meta_copy_inline_try(
    buf: i32,
    out_inl: *mut *mut SiftPartitionEntry,
    out_ninl: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftCoreF2PgArgs::default();
    a.i[0] = i64::from(buf);
    a.p[0] = out_inl.cast();
    a.p[1] = out_ninl.cast();
    unsafe { cf2_op(18, &mut a, err) }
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
    rel: *mut c_void,
    out_ver: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftCoreF2PgArgs::default();
    a.p[0] = rel;
    let st = unsafe { cf2_op(19, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe { *out_ver = a.u[0] };
    }
    st
}
#[inline]
pub(crate) unsafe fn sift_mf_pg_struct_epoch_enter(rel: *mut c_void) -> bool {
    unsafe { sift_struct_epoch_enter(rel) }
}
#[inline]
pub(crate) unsafe fn sift_mf_pg_struct_epoch_leave(rel: *mut c_void) {
    unsafe { sift_struct_epoch_leave(rel) };
}
#[inline]
pub(crate) unsafe fn sift_mf_pg_bump_meta_locks() {
    let mut a = SiftCoreF2PgArgs::default();
    a.n[0] = 5;
    unsafe { cf2_q(5, &mut a) };
}
#[inline]
pub(crate) unsafe fn sift_mf_pg_holdoff() -> u32 {
    unsafe { InterruptHoldoffCount }
}
#[inline]
pub(crate) unsafe fn sift_mf_pg_xlog_catch_release_buf(holdoff: u32, buf: i32) {
    let mut xl = CSiftXlog::default();
    unsafe { super::rt_io_meta::sift_xlog_catch_release(&mut xl, holdoff, buf) };
}
#[inline]
pub(crate) unsafe fn sift_mf_pg_rel_unshared(rel: *mut c_void) -> bool {
    (unsafe { cf2_rel_flags(rel).n[0] } & 32) != 0
}
#[inline]
pub(crate) unsafe fn sift_mf_pg_waits_own_xid(rel: *mut c_void, nrel: c_int) -> bool {
    unsafe {
        nrel > 0
            && !sift_mf_pg_rel_unshared(rel)
            && (cf2_env_flags().n[0] & 2) == 0
            && !IsInParallelMode()
            && GetTopFullTransactionIdIfAny() != 0
    }
}
#[inline]
pub(crate) unsafe fn sift_mf_pg_get_top_xid_try(
    out_xid: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftCoreF2PgArgs::default();
    let st = unsafe { cf2_op(45, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe { *out_xid = a.u[0] };
    }
    st
}
#[inline]
pub(crate) unsafe fn sift_mf_pg_max_standby_delay() -> c_int {
    unsafe { max_standby_streaming_delay }
}
#[inline]
pub(crate) unsafe fn sift_mf_pg_limit(which: c_int, def: i64) -> i64 {
    let mut a = SiftCoreF2PgArgs::default();
    a.i[0] = i64::from(which);
    a.i[2] = def;
    unsafe { cf2_q(9, &mut a) };
    a.i[1]
}
#[inline]
pub(crate) unsafe fn sift_mf_pg_phase_visit(which: c_int) {
    let mut a = SiftCoreF2PgArgs::default();
    a.n[0] = 1;
    a.n[1] = which as u32;
    unsafe { cf2_q(0, &mut a) };
}
#[inline]
pub(crate) unsafe fn sift_mf_pg_gate_try(which: c_int, err: *mut SiftErrBuf) -> SiftStatus {
    let mut a = SiftCoreF2PgArgs::default();
    a.n[0] = (which + 1) as u32;
    unsafe { cf2_op(26, &mut a, err) }
}
#[inline]
pub(crate) unsafe fn sift_mf_pg_test_fault_try(which: c_int, err: *mut SiftErrBuf) -> SiftStatus {
    let mut a = SiftCoreF2PgArgs::default();
    a.n[0] = which as u32;
    unsafe { cf2_op(56, &mut a, err) }
}
#[inline]
pub(crate) unsafe fn sift_mf_pg_test_postwal_fault() {
    let mut a = SiftCoreF2PgArgs::default();
    a.n[0] = 0;
    unsafe { cf2_q(12, &mut a) };
}
#[inline]
pub(crate) unsafe fn sift_mf_pg_log_scope_guarded(guarded: bool) {
    let mut a = SiftCoreF2PgArgs::default();
    a.n[0] = 1;
    a.b[0] = guarded;
    unsafe { cf2_q(12, &mut a) };
}
#[inline]
pub(crate) unsafe fn sift_mf_pg_store_open_meta_try(
    rel: *mut c_void,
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
        super::rt_io_meta::store_open_meta_inner(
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
pub(crate) unsafe fn sift_mf_pg_page_expect_snap_try(
    rel: *mut c_void,
    page: *const u8,
    blk: u32,
    ptype: u16,
    generation: u64,
    part_id: u32,
    snap_ver: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    res_to_status(
        super::rt_io_meta::page_expect_snap_inner(
            rel, page, blk, ptype, generation, part_id, snap_ver,
        ),
        err,
    )
}
#[inline]
pub(crate) unsafe fn sift_mf_pg_standby_recycled(
    rel: *mut c_void,
    blk: u32,
    stamp: u64,
    snap_ver: u64,
) -> bool {
    super::rt_io_meta::standby_recycled_inner(rel, blk, stamp, snap_ver).unwrap_or(false)
}
#[inline]
pub(crate) unsafe fn sift_mf_pg_standby_recycled_cd(
    rel: *mut c_void,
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
    rel: *mut c_void,
    n: u32,
    grow: unsafe extern "C" fn(*mut c_void, u64, *mut u64) -> u64,
    out_gen: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftCoreF2PgArgs::default();
    a.p[0] = rel;
    a.p[1] = (grow as usize) as *mut c_void;
    a.n[0] = n;
    let st = unsafe { cf2_op(46, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe { *out_gen = a.u[0] };
    }
    st
}
#[inline]
pub(crate) unsafe fn sift_mf_pg_write_image_try(
    rel: *mut c_void,
    blk: u32,
    img: *const u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftCoreF2PgArgs::default();
    a.p[0] = rel;
    a.p[1] = img.cast_mut().cast();
    a.n[0] = blk;
    unsafe { cf2_op(47, &mut a, err) }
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
    rel: *mut c_void,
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
                super::rt_bulk::pages_write_inner(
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
#[inline]
pub(crate) unsafe fn sift_mf_pg_write_part_tail_xlog_try(
    rel: *mut c_void,
    buf: i32,
    rec: *const CSiftXlPartTailSet,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    res_to_status(
        unsafe { super::vm_xlog_rt::part_tail_write_xlog_inner(rel, buf, rec) },
        err,
    )
}
pub(crate) unsafe fn sift_mf_pg_cddir_load_try(
    rel: *mut c_void,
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
        let run_cd_op =
            |mcxt_p: *mut c_void, indexed: bool| -> Result<SiftCoreF2PgArgs, SiftStatus> {
                let mut a = SiftCoreF2PgArgs::default();
                a.p[0] = rel;
                a.p[1] = v.cast();
                a.p[2] = mcxt_p;
                a.n[0] = part_id;
                a.u[0] = snap_ver;
                a.b[0] = indexed;
                let st = cf2_op(49, &mut a, err);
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
            let dir_blks = a.p[3].cast::<u32>();
            let why = a.p[4].cast::<c_char>();
            if !why.is_null() {
                return res_to_status(
                    super::mf_rt_tail::cddir_handle_error_inner(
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
    rel: *mut c_void,
    m: *const SiftColMetaPageData,
    mcxt: *mut HostMemCtx,
    check_match: bool,
    out_plan: *mut *const c_void,
    out_matched: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftCoreF2PgArgs {
        b: [check_match, false, false, false],
        ..SiftCoreF2PgArgs::default()
    };
    a.p[0] = rel;
    a.p[1] = m.cast_mut().cast();
    a.p[2] = mcxt.cast();
    let st = unsafe { cf2_op(50, &mut a, err) };
    unsafe {
        let hit = st == SiftStatus::Ok && a.b[1];
        *out_matched = hit;
        if hit {
            *out_plan = a.p[3];
        }
    }
    st
}
pub(crate) unsafe fn sift_mf_pg_plan_snap_view(
    plan: *const c_void,
    ver: *mut u64,
    nparts: *mut c_int,
    parts: *mut *const SiftPartitionEntry,
    tails: *mut *const CSiftPartTailView,
    cacheable: *mut bool,
    stats_cached: *mut bool,
    tail_appends: *mut u64,
    stats: *mut CSiftPlanTailStats,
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
    out_copy: *mut *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftCoreF2PgArgs::default();
    a.p[0] = mcxt.cast();
    a.u[0] = 608;
    let st = unsafe { cf2_op(1, &mut a, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    unsafe {
        let dst = a.p[1].cast::<u8>();
        ptr::copy_nonoverlapping(src.cast::<u8>(), dst, 608);
        *dst.add(104).cast::<*mut CSiftPartTailView>() = tails;
        *out_copy = dst.cast();
    }
    SiftStatus::Ok
}
#[inline]
pub(crate) unsafe fn sift_mf_pg_match_cb_try(
    rel: *mut c_void,
    e: *const SiftPartitionEntry,
    cb: *const c_void,
    arg: *mut c_void,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftCoreF2PgArgs::default();
    a.p[0] = rel;
    a.p[1] = e.cast_mut().cast();
    a.p[2] = cb.cast_mut();
    a.p[3] = arg;
    let st = unsafe { cf2_op(52, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = a.b[0] };
    }
    st
}
#[inline]
pub(crate) unsafe fn sift_mf_pg_plan_match_cb_try(
    e: *const SiftPartitionEntry,
    cb: *const c_void,
    arg: *mut c_void,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftCoreF2PgArgs::default();
    a.p[0] = e.cast_mut().cast();
    a.p[1] = cb.cast_mut();
    a.p[2] = arg;
    let st = unsafe { cf2_op(53, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = a.b[0] };
    }
    st
}
#[inline]
pub(crate) unsafe fn sift_mf_pg_visit_part_cb_try(
    rel: *mut c_void,
    e: *const SiftPartitionEntry,
    tv: *const CSiftPartTailView,
    ver: u64,
    cb: *const c_void,
    arg: *mut c_void,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftCoreF2PgArgs::default();
    a.p[0] = rel;
    a.p[1] = e.cast_mut().cast();
    a.p[2] = tv.cast_mut().cast();
    a.p[3] = cb.cast_mut();
    a.p[4] = arg;
    a.u[0] = ver;
    unsafe { cf2_op_bool(54, a, out, err) }
}
#[inline]
pub(crate) unsafe fn sift_mf_pg_owner_visit_cb_try(
    cb: *const c_void,
    arg: *mut c_void,
    blk: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftCoreF2PgArgs::default();
    a.p[0] = cb.cast_mut();
    a.p[1] = arg;
    a.n[0] = blk;
    unsafe { cf2_op(55, &mut a, err) }
}
#[inline]
pub(crate) unsafe fn sift_mf_pg_combine_available() -> bool {
    core_f2_dsm_rt::combine_available()
}
#[inline]
pub(crate) unsafe fn sift_mf_pg_combine_submit_try(
    rel: *mut c_void,
    d: *const CSiftManifestEntryDelta,
    publish: SiftMcPublishFn,
    ctx: *mut c_void,
    out_ver: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { core_f2_dsm_rt::combine_submit_try(rel, d, publish, ctx, out_ver, err) }
}
