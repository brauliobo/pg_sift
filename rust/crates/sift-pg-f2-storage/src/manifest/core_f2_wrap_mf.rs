#![allow(clippy::too_many_arguments, clippy::missing_safety_doc)]
use super::pg_io::CSiftXlog;
use super::{CSiftPartTailView, core_f2_dsm_rt};
use crate::f2::manifest::common::{SIFT_CDLA_INDEXED_DIR, SIFT_F2_SPLIT_LOCK_BLKNO};
use crate::guard::write_err_buf;
use crate::manifest::core_f2::*;
use crate::manifest::core_f2::{
    Cf2Gate, Cf2Lease, Cf2Publish, Cf2TailView, Cf2TestPoint, PeekLimit, PeekPhase, PeekPhaseLog, PeekRuntime,
};
use crate::manifest::core_f2_wrap::*;
use crate::manifest::mf::io::{CSiftManifestPublish, CSiftPlanTailStats};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::{HostF2Scan, HostMemCtx, HostRel, SIFT_RS_BLCKSZ, SiftErrBuf, SiftStatus};
use sift_f2_manifest::wire::{SiftColDeltaAnchor, SiftColMetaPageData, SiftPartitionEntry};
use sift_f2_wire::page::SIFT_PAGE_DATA_OFFSET;
use sift_host::SiftError;
use sift_pg_base::pg::{HeavyLock, LockMode, PartLock, RelFields};
use sift_pg_base::pg_leaf;
use sift_pg_sys::pg::{InterruptHoldoffCount, hash_bytes_extended};
#[inline]
pub(crate) fn res_to_status(res: Result<(), SiftError>, err: *mut SiftErrBuf) -> SiftStatus {
    match res {
        Ok(()) => SiftStatus::Ok,
        Err(e) => write_err_buf(err, &e),
    }
}
/* ---- `mf_io` wrappers (`sift_mf_pg_*`) ---- */
#[inline]
pub(crate) fn sift_mf_pg_part_lock_held(rel: &HostRel, part_id: u64) -> bool {
    let lock = PartLock::Change.of(rel, part_id);
    lock.held(LockMode::EXCLUSIVE) || lock.held(LockMode::SHARE)
}
/// Held while partitions split or join, and shared by those who must find the same partition twice.
pub(crate) fn split_lock(rel: &HostRel) -> HeavyLock {
    HeavyLock::page(rel.lock_id(), SIFT_F2_SPLIT_LOCK_BLKNO)
}
#[inline]
pub(crate) fn sift_mf_pg_usage() -> (u64, u64) {
    unsafe {
        (
            (sift_pg_base::pg::externs::pgBufferUsage.shared_blks_hit
                + sift_pg_base::pg::externs::pgBufferUsage.shared_blks_read) as u64,
            sift_pg_base::pg::externs::pgWalUsage.wal_bytes,
        )
    }
}
#[inline]
pub(crate) unsafe fn sift_mf_pg_bump_appends(rel: &HostRel, parts: *const u64, n: c_int) {
    unsafe {
        let at = rel.locator();
        let loc = &raw const at;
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
pub(crate) unsafe fn sift_mf_pg_part_appends(rel: &HostRel, part_id: u32) -> u64 {
    unsafe { sift_part_appends(&rel.locator(), part_id) }
}
#[inline]
pub(crate) fn sift_mf_pg_take_preferred_page_try(rel: &HostRel) -> Result<Option<u32>, SiftError> {
    let mut blk = 0u32;
    let ok = unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            crate::f2::storage::part::preferred::sift_part_take_preferred_page(rel, &mut blk)
        })
    }?;
    Ok(ok.then_some(blk))
}
#[inline]
pub(crate) fn sift_mf_pg_dv_stream_len_try(rel: &HostRel, blk: u32) -> Result<u32, SiftError> {
    unsafe { sift_pg_base::pg::pg_try_call(|| crate::f2::storage::l0::delvec::api::sift_dv_stream_len(rel, blk)) }
}
unsafe fn mf_stream_file_op<T>(
    write: impl FnOnce(*mut c_void, *mut c_void, u64, u32) -> Result<(), SiftError>,
    op: c_int,
    handle: *mut *mut T,
    buf: *mut u8,
    len: usize,
    close_fn: unsafe extern "C" fn(*mut T),
) -> Result<(), SiftError> {
    unsafe {
        if op == 4 {
            if !(*handle).is_null() {
                close_fn(*handle);
                *handle = ptr::null_mut();
            }
            return Ok(());
        }
        write(handle.cast(), buf.cast(), len as u64, op as u32)
    }
}
pub(crate) unsafe fn sift_mf_pg_spool_op_try(
    op: c_int,
    sp: &mut *mut sift_abi::handles::SiftSpool,
    buf: *mut u8,
    len: usize,
) -> Result<u64, SiftError> {
    unsafe {
        mf_stream_file_op(
            |p0, p1, u0, n0| {
                sift_pg_base::pg::pg_try_call(|| {
                    let sp = p0.cast::<*mut sift_abi::handles::SiftSpool>();
                    if n0 == 0 {
                        *sp = sift_pg_core::sys::runtime::spool::sift_spool_budget(256);
                    } else if n0 == 1 {
                        sift_pg_core::sys::runtime::spool::sift_spool_write(*sp, p1.cast(), u0 as usize);
                    } else if n0 == 2 {
                        sift_pg_core::sys::runtime::spool::sift_spool_rewind(*sp);
                    } else {
                        sift_pg_core::sys::runtime::spool::sift_spool_read(*sp, p1.cast(), u0 as usize);
                    }
                })
            },
            op,
            sp,
            buf.cast(),
            len,
            sift_spool_close,
        )?;
        Ok(if op == 2 { sift_spool_len(*sp) } else { 0 })
    }
}
pub(crate) unsafe fn sift_mf_pg_owner_spill_op_try(
    op: c_int,
    handle: *mut *mut c_void,
    buf: *mut u8,
    len: usize,
) -> Result<(), SiftError> {
    unsafe {
        mf_stream_file_op(
            |p0, p1, u0, n0| {
                let h = p0.cast::<*mut sift_abi::HostBufFile>();
                if n0 == 2 {
                    let rc = sift_pg_base::pg::pg_try_call(|| sift_pg_base::pg::server::BufFileSeek(*h, 0, 0, 0))?;
                    if rc == 0 {
                        Ok(())
                    } else {
                        Err(SiftError::host_sqlstate(
                            sift_col_am::am_orch::make_sqlstate(b'5', b'8', b'0', b'3', b'0') as u32,
                            "could not rewind packed ownership run",
                        ))
                    }
                } else {
                    sift_pg_base::pg::pg_try_call(|| match n0 {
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
        )
    }
}
#[inline]
pub(crate) unsafe fn sift_mf_pg_mcxt_create_try(name: *const c_char) -> Result<*mut HostMemCtx, SiftError> {
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            crate::host::sift_mem_allocset_create(sift_pg_base::pg::externs::CurrentMemoryContext, name)
        })
    }
}
#[inline]
pub(crate) unsafe fn sift_mf_pg_mcxt_reset(cx: *mut HostMemCtx) {
    unsafe { MemoryContextReset(cx) };
}
#[inline]
pub(crate) unsafe fn sift_mf_pg_mcxt_delete(cx: *mut HostMemCtx) {
    unsafe {
        if !cx.is_null() {
            MemoryContextDelete(cx);
        }
    }
}
#[inline]
pub(crate) unsafe fn sift_mf_pg_rs_own_try(
    ptr_val: *mut c_void,
    drop_fn: unsafe extern "C" fn(*mut c_void),
    out_owned: &mut *mut c_void,
) -> Result<(), SiftError> {
    unsafe {
        sift_pg_base::pg::pg_try_out(out_owned, ptr::null_mut(), || {
            sift_pg_base::pg::server::sift_rs_own(sift_pg_base::pg::externs::CurrentMemoryContext, ptr_val, drop_fn)
        })
    }
}
#[inline]
pub(crate) unsafe fn sift_mf_pg_rs_owned_drop(owned: *mut c_void) {
    unsafe { sift_rs_owned_drop(owned.cast()) };
}
#[inline]
pub(crate) unsafe fn sift_mf_pg_publish_lock_try(
    rel: &HostRel,
    excl: bool,
    out: *mut CSiftManifestPublish,
) -> Result<(), SiftError> {
    let mut a = Cf2Publish { p1: out.cast(), p0: rel.as_ptr().cast(), b0: excl };
    unsafe { a.try_call() }
}
#[inline]
pub(crate) unsafe fn sift_mf_pg_col_meta_read_inline_try(
    rel: &HostRel,
    out_meta: *mut SiftColMetaPageData,
    out_inl: *mut *mut SiftPartitionEntry,
    out_ninl: *mut c_int,
) -> Result<(), SiftError> {
    unsafe {
        let m = sift_pg_base::pg::pg_try_call(|| {
            crate::f2::storage::root::rel::meta_ops::sift_col_meta_read_inline(rel.as_ptr(), out_inl.cast(), out_ninl)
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
pub(crate) unsafe fn sift_mf_pg_col_meta_set_inline(page: *mut u8, ents: *const SiftPartitionEntry, n: c_int) {
    unsafe { sift_col_meta_set_inline(page, ents.cast(), n) };
}
#[inline]
pub(crate) fn sift_mf_pg_col_meta_recheck_ver_try(rel: &HostRel, out_ver: &mut u64) -> Result<(), SiftError> {
    *out_ver = unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            crate::f2::storage::root::rel::meta_api::sift_col_meta_recheck_version(rel.as_ptr())
        })?
    };
    Ok(())
}
#[inline]
pub(crate) unsafe fn sift_mf_pg_struct_epoch_enter(rel: &HostRel) -> bool {
    unsafe { sift_struct_epoch_enter(rel.as_ptr()) }
}
#[inline]
pub(crate) unsafe fn sift_mf_pg_struct_epoch_leave(rel: &HostRel) {
    unsafe { sift_struct_epoch_leave(rel.as_ptr()) };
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
pub(crate) fn sift_mf_pg_rel_unshared(rel: &HostRel) -> bool {
    rel.made_here().relation || rel.index().is_some_and(|index| !index.ready)
}
#[inline]
pub(crate) fn sift_mf_pg_waits_own_xid(rel: &HostRel, nrel: u32) -> bool {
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
    let mut a = PeekPhase { n1: which as u32, n0: 1 };
    unsafe { a.read() };
}
#[inline]
pub(crate) fn sift_mf_pg_gate_try(which: c_int) -> Result<(), SiftError> {
    let mut a = Cf2Gate { n0: (which + 1) as u32 };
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
pub(crate) unsafe fn sift_mf_pg_store_open_meta_try(rel: &HostRel, page: *const u8) -> Result<(), SiftError> {
    let am_kind = unsafe { (*page.add(SIFT_PAGE_DATA_OFFSET).cast::<SiftColMetaPageData>()).common.am_kind };
    crate::manifest::rt::io_meta::store_open_meta_inner(
        rel,
        unsafe { &*page.cast() },
        u32::from(am_kind),
        core::mem::size_of::<SiftColMetaPageData>(),
        false,
    )
    .map(|_| ())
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
            unsafe { &*rel },
            unsafe { &*page.cast() },
            blk,
            ptype,
            generation,
            part_id,
            snap_ver,
        ),
        err,
    )
}
#[inline]
pub(crate) fn sift_mf_pg_standby_recycled(rel: &HostRel, blk: u32, stamp: u64, snap_ver: u64) -> bool {
    crate::manifest::rt::io_meta::standby_recycled_inner(rel, blk, stamp, snap_ver).unwrap_or(false)
}
#[inline]
pub(crate) unsafe fn sift_mf_pg_standby_recycled_cd(
    rel: &HostRel,
    cd: *const SiftColDeltaAnchor,
    snap_ver: u64,
) -> bool {
    unsafe {
        let a = &*cd;
        let stamp = hash_bytes_extended(cd.cast(), core::mem::size_of::<SiftColDeltaAnchor>() as c_int, 0);
        sift_mf_pg_standby_recycled(rel, a.delta_head_blkno, stamp, snap_ver)
    }
}
#[inline]
pub(crate) unsafe fn sift_mf_pg_lease_take_gen_try(
    rel: &HostRel,
    n: u32,
    grow: unsafe extern "C" fn(*mut c_void, u64, *mut u64) -> u64,
) -> Result<u64, SiftError> {
    let mut a = pg_leaf!(Cf2Lease; p1: (grow as usize) as *mut u8, p0: rel.as_ptr(), n0: n);
    unsafe { a.try_call()? };
    Ok(a.u0)
}
#[inline]
pub(crate) unsafe fn sift_mf_pg_write_image_try(rel: &HostRel, blk: u32, img: *const u8) -> Result<(), SiftError> {
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            crate::f2::storage::root::entry::sift_mf_write_image(rel, blk, img.cast());
        })
    }
}
unsafe extern "C" fn mf_copy_page_cb(img: *mut c_char, p: c_int, _blks: *const u32, _n: c_int, arg: *mut c_void) {
    unsafe {
        sift_pg_base::guard::copy_opt(arg.cast::<u8>().add((p as usize) * SIFT_RS_BLCKSZ), img.cast(), SIFT_RS_BLCKSZ);
    }
}
pub(crate) unsafe fn sift_mf_pg_write_pages_try(
    rel: &HostRel,
    blks: *const u32,
    imgs: *const u8,
    n: c_int,
) -> Result<(), SiftError> {
    unsafe {
        if n == 1 {
            sift_mf_pg_write_image_try(rel, *blks, imgs)
        } else if n > 1 {
            let sl = sift_pg_base::guard::opt_slice(blks, n as usize);
            crate::manifest::rt::bulk::pages_write_inner(rel, sl, mf_copy_page_cb, imgs.cast_mut().cast())
        } else {
            Ok(())
        }
    }
}
pub(crate) use super::vm_xlog_rt::part_tail_write_xlog_inner as sift_mf_pg_write_part_tail_xlog_try;

pub(crate) unsafe fn sift_mf_pg_cddir_load_try(
    rel: &HostRel,
    part_id: u32,
    snap_ver: u64,
    v: *mut CSiftPartTailView,
    mcxt: *mut HostMemCtx,
    inputs_mode: bool,
    inputs: u64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let vr = &mut *v;
        let run_cd_op = |mcxt_p: *mut c_void, indexed: bool| -> Result<Cf2TailView, SiftError> {
            let mut a =
                pg_leaf!(Cf2TailView; p2: mcxt_p, p1: v, p0: rel.as_ptr(), n0: part_id, u0: snap_ver, b0: indexed);
            a.try_call()?;
            Ok(a)
        };
        if inputs_mode && vr.has_col_delta {
            if inputs == 0 {
                return Ok(());
            }
            run_cd_op(ptr::null_mut(), false)?;
            let mask = (inputs | (inputs >> 32)) as u32;
            if (vr.cd_mask & mask) == 0 {
                return Ok(());
            }
        }
        if vr.has_col_delta && (vr.col_delta.flags & SIFT_CDLA_INDEXED_DIR) != 0 {
            let a = run_cd_op(mcxt.cast(), true)?;
            let dir_blks = a.p3.cast::<u32>();
            let why = a.p4.cast::<c_char>();
            if !why.is_null() {
                return crate::manifest::mf::rt_tail::cddir_handle_error_inner(
                    rel,
                    &vr.col_delta,
                    part_id,
                    snap_ver,
                    dir_blks,
                    why,
                );
            }
        }
        Ok(())
    }
}
#[inline]
pub(crate) unsafe fn sift_mf_pg_plan_cache_get_try(
    rel: &HostRel,
    m: *const SiftColMetaPageData,
    mcxt: *mut HostMemCtx,
    check_match: bool,
    out_plan: &mut *const CSiftPlanSnapshot,
    out_matched: &mut bool,
) -> Result<(), SiftError> {
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            let meta = crate::storage::root::rel::meta_api::sift_col_meta_shm(rel.as_ptr(), m);
            let hit = !check_match || crate::storage::root::cache::sift_plan_cache_matches(rel, &meta);
            *out_matched = hit;
            if hit {
                use sift_pg_base::pg::{McxtOps, McxtRef};
                *out_plan =
                    crate::storage::root::cache::sift_plan_cache_get_meta(rel, &meta, McxtRef::from_raw(mcxt)).cast();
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
        (*plan).tail_stats = sift_pg_table::types::CPlanTailStats { addr_frac: stats.addr_frac, has_l0: stats.has_l0 };
        (*plan).tail_stats_cached = true;
    }
}
pub(crate) unsafe fn sift_mf_pg_plan_snap_clone_try(
    src: *const CSiftPlanSnapshot,
    tails: *mut CSiftPartTailView,
    mcxt: *mut HostMemCtx,
) -> Result<*const CSiftPlanSnapshot, SiftError> {
    unsafe {
        let dst = sift_pg_base::pg::pg_try_call(|| {
            let cx = if mcxt.is_null() { sift_pg_base::pg::externs::CurrentMemoryContext } else { mcxt };
            sift_pg_base::pg::externs::MemoryContextAllocExtended(cx, core::mem::size_of::<CSiftPlanSnapshot>(), 0)
        })?
        .cast::<CSiftPlanSnapshot>();
        sift_pg_base::guard::copy_opt(src, dst, 1);
        (*dst).tails = tails;
        Ok(dst)
    }
}
#[inline]
pub(crate) unsafe fn sift_mf_pg_match_cb_try(
    rel: &HostRel,
    e: *const SiftPartitionEntry,
    cb: *const c_void,
    arg: *mut c_void,
    out: &mut bool,
) -> Result<(), SiftError> {
    type MatchFn = unsafe extern "C" fn(*mut HostRel, *const SiftPartitionEntry, *mut c_void) -> bool;
    unsafe {
        let f: MatchFn = *(&raw const cb).cast();
        *out = sift_pg_base::pg::pg_try_call(|| f(rel.as_ptr(), e, arg))?;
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
    rel: &HostRel,
    e: *const SiftPartitionEntry,
    tv: *const CSiftPartTailView,
    ver: u64,
    cb: sift_pg_table::types::ManifestPartVisit,
    arg: *mut c_void,
    out: &mut bool,
) -> Result<(), SiftError> {
    *out = unsafe { sift_pg_base::pg::pg_try_call(|| cb(rel.as_ptr(), e.cast(), tv.cast(), ver, arg))? };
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
