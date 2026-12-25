//! Rust orchestration and unified leaf adapters replacing `src/host_pg/core_runtime.c`
//! and `src/host_pg/core_runtime_ext.c`.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use core::sync::atomic::AtomicU64;

use sift_abi::{SiftErrBuf, SiftStatus};

use super::{
    OP_CAT_PRIME, OP_CHECK_DIRECT, OP_CHECK_DISPATCH_REL, OP_CHECK_ONE_EXEC, OP_CHECK_PUT_PROB,
    OP_CHECK_RETHROW, OP_CHECK_SUBXACT, OP_EXTEND_BY_BATCH, OP_EXTEND_ZEROED_BAS,
    OP_HORIZON_COMPUTE, OP_HORIZON_REM, OP_LOCK_REL_EXT, OP_LWLOCK_ACQ_MODE, OP_MC_SUBMIT,
    OP_MCXT_CREATE_ALLOCSET, OP_MCXT_CREATE_GEN, OP_PART_APPENDS, OP_PART_LOCK_ACQ,
    OP_PART_STRIPES, OP_PSTRDUP, OP_QUOTE_IDENT, OP_READS_CALL_MET, OP_READS_META_UPD,
    OP_TEST_DISK_FULL, OP_VAC_LOCK_SHARE, Q_CHECK_IS_PROB, Q_CUR_SUBXID, Q_DIR_TEST_UNLK,
    Q_ERRCTX_CAN_LK, Q_ERRCTX_GET, Q_ERRCTX_LK_NAME, Q_ERRCTX_REPORT, Q_ERRCTX_SET, Q_EXT_HELD,
    Q_GUC_AUTOVAC_WM, Q_GUC_MAINT_WM, Q_GUC_MAX_SRV_MEM, Q_GUC_SIFT_MWM, Q_GUC_WORK_MEM,
    Q_HAS_OWN_XID, Q_HASH_MEM_LIM, Q_HAVE_MALLINFO2, Q_HEAP_FREE_BYTES, Q_IN_PAR_MODE,
    Q_LWLOCK_COND, Q_MAINT_AUTOVAC, Q_MAINT_RING, Q_MALLOC_TRIM, Q_MCXT_ALLOC_NOOOM, Q_MCXT_RESET,
    Q_META_READS_GET, Q_PART_LOCK_HELD, Q_PART_LOCK_MODE_HELD, Q_PART_LOCK_REL, Q_PRNG_RANGE,
    Q_PROC_NEEDS_RG, Q_REG_HOR_CBS, Q_REL_LOCK_ID, Q_SNAP_IS_MVCC, Q_STANDBY_FB, Q_STANDBY_FLOOR,
    Q_SUBXACT_MUST_RETHROW, Q_TEST_DISK_CHECK, Q_UNLOCK_REL_EXT, Q_VAC_COND_EXCL, Q_VAC_LOCK_HELD,
    Q_VAC_UNLOCK_LR, Q_VAC_UNLOCK_SHARE, Q_XACT_TOUCH, Q_XID_FOREIGN_STAT, Q_XID_MVCC_STAT,
    crt_call, crt_q, crt_q_bool, crt_q_ptr, crt_ret_bool, crt_ret_i32, crt_ret_ptr, crt_ret_u32,
    crt_ret_u64, crt_void, sift_r3_host_alloc_exact_cx, sift_r3_host_check_interrupts,
    sift_shm_host_lwlock_rel,
};
use crate::r3_core_ffi::errctx_extlock::{
    CCheck, CCheckStepFn, CErrorContextCallback, sift_rs_r3_check_relation, sift_rs_r3_check_step,
    sift_rs_r3_check_validate_max, sift_rs_r3_errctx_name, sift_rs_r3_extend_zeroed_locked_to,
    sift_rs_r3_extend_zeroed_to, sift_rs_r3_extend_zeroed_to_bas, sift_rs_r3_extension_lock,
    sift_rs_r3_extension_prepare,
};
use crate::r3_core_ffi::horizon::{
    sift_rs_r3_horizon, sift_rs_r3_horizon_read_guard, sift_rs_r3_horizon_removable,
    sift_rs_r3_horizon_subxact, sift_rs_r3_horizon_vac_acquire, sift_rs_r3_horizon_xact_end,
};
use crate::r3_core_ffi::manifest_combiner::{
    CCombArena, CCombHdr, CManifestEntryDelta, CMcAdapter, CMcPublishFn, sift_rs_r3_mc_commit,
    sift_rs_r3_mc_extract_deltas, sift_rs_r3_mc_finish_batch, sift_rs_r3_mc_init,
    sift_rs_r3_mc_same_relation,
};
use crate::r3_core_ffi::memtrack::{
    CMemGrant, CMemTracker, sift_rs_r3_mem_alloc, sift_rs_r3_mem_commit, sift_rs_r3_mem_init,
};
use crate::r3_core_ffi::part_lock::{
    CAppendSlot, sift_rs_r3_part_append_counter, sift_rs_r3_part_appends_read,
    sift_rs_r3_part_lock, sift_rs_r3_part_lock_acquire, sift_rs_r3_part_lock_conditional,
    sift_rs_r3_part_lock_pair, sift_rs_r3_part_unlock, sift_rs_r3_part_unlock_pair,
};
use crate::r3_core_ffi::reads::{
    CMetaReads, CReadsMetFn, CReadsPendingItem, sift_rs_r3_reads_apply_meta, sift_rs_r3_reads_flush,
};
use crate::r3_core_ffi::{CFullTransactionId, CLockRelId, CRelFileLocator, pg_rs_call, st_try};
use crate::r3_f2_pc_ffi::pg_rs_call_out;

// ---- Shared / xid_cache host adapters ----

#[inline]
pub(crate) unsafe fn sift_r3_host_xact_touch() {
    unsafe {
        crt_q(Q_XACT_TOUCH, ptr::null(), ptr::null(), 0);
    }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_snap_is_mvcc(snap: *mut c_void) -> bool {
    unsafe { crt_q_bool(Q_SNAP_IS_MVCC, snap, ptr::null(), 0) }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_has_own_xid() -> bool {
    unsafe { crt_q_bool(Q_HAS_OWN_XID, ptr::null(), ptr::null(), 0) }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_xid_mvcc_status(
    xid: u32,
    snap: *mut c_void,
    has_own_xid: bool,
) -> i32 {
    let packed = i64::from(xid) | (i64::from(has_own_xid) << 32);
    unsafe { crt_q(Q_XID_MVCC_STAT, snap, ptr::null(), packed) as i32 }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_xid_foreign_status(xid: u32) -> i32 {
    unsafe { crt_q(Q_XID_FOREIGN_STAT, ptr::null(), ptr::null(), i64::from(xid)) as i32 }
}

// ---- Manifest Combiner host adapters & direct C-ABI exports ----

pub(crate) unsafe fn sift_r3_host_mc_submit(
    arena: *const CCombArena,
    queue: *mut c_void,
    adapter: *mut CMcAdapter,
    req: *mut CCombHdr,
    used: usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crt_void(
            OP_MC_SUBMIT,
            &[arena.cast_mut().cast(), queue, adapter.cast(), req.cast()],
            &[used as u64],
            &[],
            err,
        )
    }
}

pub(crate) unsafe extern "C" fn sift_crt_mc_same_relation(
    lead: *const CCombHdr,
    other: *const CCombHdr,
) -> bool {
    unsafe { sift_rs_r3_mc_same_relation(lead, other) }
}

pub(crate) unsafe extern "C" fn sift_crt_mc_extract_deltas(
    batch: *const *mut CCombHdr,
    n: u32,
    out: *mut *const CManifestEntryDelta,
) {
    unsafe { sift_rs_r3_mc_extract_deltas(batch, n, out) };
}

pub(crate) unsafe extern "C" fn sift_crt_mc_finish_batch(
    batch: *const *mut CCombHdr,
    n: u32,
    version: u64,
) {
    unsafe { sift_rs_r3_mc_finish_batch(batch, n, version) };
}

#[repr(C)]
struct CMcLayout {
    total: usize,
    qoff: usize,
    qstride: usize,
    soff: usize,
}

#[inline]
unsafe fn mc_layout() -> CMcLayout {
    let mut l = CMcLayout {
        total: 0,
        qoff: 0,
        qstride: 0,
        soff: 0,
    };
    // SAFETY: queries compile-time C struct offsets for `SiftManifestCommitCombiner`.
    unsafe {
        crt_q(Q_PART_LOCK_HELD, (&raw mut l).cast(), ptr::null(), 1);
    }
    l
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_mc_init(mc: *mut c_void, tranche_id: c_int) {
    let l = unsafe { mc_layout() };
    unsafe { sift_rs_r3_mc_init(mc, tranche_id, l.total, l.qoff, l.qstride) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_mc_commit(
    mc: *mut c_void,
    rel: *const CRelFileLocator,
    delta: *const CManifestEntryDelta,
    publish: CMcPublishFn,
    ctx: *mut c_void,
) -> u64 {
    let l = unsafe { mc_layout() };
    unsafe {
        pg_rs_call_out(ptr::null_mut(), 0u64, |out, eb| {
            sift_rs_r3_mc_commit(
                mc, l.qoff, l.qstride, l.soff, rel, delta, publish, ctx, out, eb,
            )
        })
    }
}

// ---- PartLock host adapters & direct C-ABI exports ----

pub(crate) unsafe fn sift_r3_host_part_stripes(
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crt_ret_ptr(OP_PART_STRIPES, &[], &[], &[], out, err) }
}

pub(crate) unsafe fn sift_r3_host_part_append_slots(
    out: *mut *mut CAppendSlot,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crt_ret_ptr(OP_PART_APPENDS, &[], &[], &[], out.cast(), err) }
}

pub(crate) unsafe fn sift_r3_host_lwlock_acquire(
    lock: *mut c_void,
    mode: i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crt_void(OP_LWLOCK_ACQ_MODE, &[lock], &[], &[i64::from(mode)], err) }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_lwlock_cond_acquire(lock: *mut c_void, mode: i32) -> bool {
    unsafe { crt_q_bool(Q_LWLOCK_COND, lock, ptr::null(), i64::from(mode)) }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_lwlock_release(lock: *mut c_void) {
    unsafe { sift_shm_host_lwlock_rel(lock) };
}

pub(crate) unsafe fn sift_r3_host_part_lock_acquire(
    rel: *mut c_void,
    part_id: u32,
    kind: i32,
    mode: i32,
    nowait: bool,
    out_ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crt_ret_bool(
            OP_PART_LOCK_ACQ,
            &[rel],
            &[u64::from(part_id), u64::from(nowait)],
            &[i64::from(kind), i64::from(mode)],
            out_ok,
            err,
        )
    }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_part_lock_release(
    rel: *mut c_void,
    part_id: u32,
    kind: i32,
    mode: i32,
) {
    let packed = (i64::from(kind) << 32) | (i64::from(mode) & 0xFFFF_FFFF);
    unsafe {
        crt_q(
            Q_PART_LOCK_REL,
            rel,
            part_id as usize as *const c_void,
            packed,
        );
    }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_part_lock_mode_held(
    rel: *mut c_void,
    part_id: u32,
    kind: i32,
    mode: i32,
) -> bool {
    let packed = (i64::from(kind) << 32) | (i64::from(mode) & 0xFFFF_FFFF);
    unsafe {
        crt_q_bool(
            Q_PART_LOCK_MODE_HELD,
            rel,
            part_id as usize as *const c_void,
            packed,
        )
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_part_stripes() -> *mut c_void {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), ptr::null_mut(), |out, eb| {
            sift_r3_host_part_stripes(out, eb)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_part_lock(loc: *const CRelFileLocator, part_id: u32, mode: c_int) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_r3_part_lock(loc, part_id, mode, eb)
        })
    };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_part_lock_conditional(
    loc: *const CRelFileLocator,
    part_id: u32,
    mode: c_int,
) -> bool {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), false, |out, eb| {
            sift_rs_r3_part_lock_conditional(loc, part_id, mode, out, eb)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_part_unlock(loc: *const CRelFileLocator, part_id: u32) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_r3_part_unlock(loc, part_id, eb)
        })
    };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_part_lock_pair(loc: *const CRelFileLocator, a: u32, b: u32) {
    // LW_EXCLUSIVE == 0 in PostgreSQL
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_r3_part_lock_pair(loc, a, b, 0, eb)
        })
    };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_part_unlock_pair(loc: *const CRelFileLocator, a: u32, b: u32) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_r3_part_unlock_pair(loc, a, b, eb)
        })
    };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_part_lock_acquire(
    rel: *mut c_void,
    part_id: u32,
    kind: c_int,
    mode: c_int,
    nowait: bool,
) -> bool {
    unsafe {
        pg_rs_call_out(rel, false, |out, eb| {
            sift_rs_r3_part_lock_acquire(rel, part_id, kind, mode, nowait, out, eb)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_part_append_counter(
    loc: *const CRelFileLocator,
    part_id: u32,
) -> *mut AtomicU64 {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), ptr::null_mut(), |out, eb| {
            sift_rs_r3_part_append_counter(loc, part_id, false, out, eb)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_part_appends(loc: *const CRelFileLocator, part_id: u32) -> u64 {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), 0u64, |out, eb| {
            sift_rs_r3_part_appends_read(loc, part_id, false, out, eb)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_part_cd_append_counter(
    loc: *const CRelFileLocator,
    part_id: u32,
) -> *mut AtomicU64 {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), ptr::null_mut(), |out, eb| {
            sift_rs_r3_part_append_counter(loc, part_id, true, out, eb)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_part_cd_appends(loc: *const CRelFileLocator, part_id: u32) -> u64 {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), 0u64, |out, eb| {
            sift_rs_r3_part_appends_read(loc, part_id, true, out, eb)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_part_lock_held() -> bool {
    unsafe { crt_q_bool(Q_PART_LOCK_HELD, ptr::null(), ptr::null(), 0) }
}

// ---- Reads host adapters & direct C-ABI exports ----

#[inline]
pub(crate) unsafe fn sift_r3_host_prng_range(lo: u64, hi: u64) -> u64 {
    unsafe {
        crt_q(
            Q_PRNG_RANGE,
            (&raw const lo).cast(),
            (&raw const hi).cast(),
            0,
        )
    }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_meta_reads_get(meta: *const c_void, kind: i32) -> CMetaReads {
    let mut out = CMetaReads { gen_id: 0, paid: 0 };
    unsafe {
        crt_q(
            Q_META_READS_GET,
            meta,
            (&raw mut out).cast(),
            i64::from(kind),
        );
    }
    out
}

pub(crate) unsafe fn sift_r3_host_call_met(
    fn_ptr: unsafe extern "C" fn(*mut c_void) -> bool,
    index: *mut c_void,
    out_met: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crt_ret_bool(
            OP_READS_CALL_MET,
            &[fn_ptr as *mut c_void, index],
            &[],
            &[],
            out_met,
            err,
        )
    }
}

pub(crate) unsafe fn sift_r3_host_reads_meta_update(
    index: *mut c_void,
    items: *const CReadsPendingItem,
    n: i32,
    scans: *mut CMetaReads,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crt_void(
            OP_READS_META_UPD,
            &[index, items.cast_mut().cast(), scans.cast()],
            &[],
            &[i64::from(n)],
            err,
        )
    }
}

pub(crate) unsafe extern "C" fn sift_crt_reads_apply_meta(
    reads: *mut CMetaReads,
    items: *const CReadsPendingItem,
    n: c_int,
    scans: *mut CMetaReads,
) -> bool {
    unsafe { sift_rs_r3_reads_apply_meta(reads, items, n, scans) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_reads_flush(
    index: *mut c_void,
    wbuf_met: CReadsMetFn,
    marks_met: CReadsMetFn,
    scans: *mut CMetaReads,
) {
    unsafe {
        pg_rs_call(index, |eb| {
            sift_rs_r3_reads_flush(index, wbuf_met, marks_met, scans, eb)
        })
    };
}

// ---- Horizon host adapters & direct C-ABI exports ----

pub(crate) unsafe fn sift_r3_host_horizon_removable(
    index: *mut c_void,
    xid: u64,
    out_rem: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crt_ret_bool(OP_HORIZON_REM, &[index], &[xid], &[], out_rem, err) }
}

pub(crate) unsafe fn sift_r3_host_horizon_compute(
    index: *mut c_void,
    out_fxid: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crt_ret_u64(OP_HORIZON_COMPUTE, &[index], &[], &[], out_fxid, err) }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_rel_lock_id(rel: *mut c_void) -> CLockRelId {
    let mut lr = CLockRelId::default();
    unsafe {
        crt_q(Q_REL_LOCK_ID, rel, (&raw mut lr).cast(), 0);
    }
    lr
}

#[inline]
pub(crate) unsafe fn sift_r3_host_vac_lock_held(lr: CLockRelId) -> bool {
    unsafe { crt_q_bool(Q_VAC_LOCK_HELD, (&raw const lr).cast(), ptr::null(), 0) }
}

pub(crate) unsafe fn sift_r3_host_vac_lock_share(
    index: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crt_void(OP_VAC_LOCK_SHARE, &[index], &[], &[], err) }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_vac_unlock_share(index: *mut c_void) {
    unsafe {
        crt_q(Q_VAC_UNLOCK_SHARE, index, ptr::null(), 0);
    }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_vac_unlock_share_lr(lr: CLockRelId) {
    unsafe {
        crt_q(Q_VAC_UNLOCK_LR, (&raw const lr).cast(), ptr::null(), 0);
    }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_vac_cond_lock_excl_and_unlock(index: *mut c_void) -> bool {
    unsafe { crt_q_bool(Q_VAC_COND_EXCL, index, ptr::null(), 0) }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_register_horizon_cbs() {
    unsafe {
        crt_q(Q_REG_HOR_CBS, ptr::null(), ptr::null(), 0);
    }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_current_subxid() -> u32 {
    unsafe { crt_q(Q_CUR_SUBXID, ptr::null(), ptr::null(), 0) as u32 }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_proc_needs_read_guard() -> bool {
    unsafe { crt_q_bool(Q_PROC_NEEDS_RG, ptr::null(), ptr::null(), 0) }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_in_parallel_mode() -> bool {
    unsafe { crt_q_bool(Q_IN_PAR_MODE, ptr::null(), ptr::null(), 0) }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_standby_replay_floor() -> u64 {
    unsafe { crt_q(Q_STANDBY_FLOOR, ptr::null(), ptr::null(), 0) }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_standby_feedback_horizon() -> u64 {
    unsafe { crt_q(Q_STANDBY_FB, ptr::null(), ptr::null(), 0) }
}

pub(crate) extern "C" fn sift_crt_horizon_xact_end() {
    sift_rs_r3_horizon_xact_end();
}

pub(crate) extern "C" fn sift_crt_horizon_subxact(
    is_abort: bool,
    my_subid: u32,
    parent_subid: u32,
) {
    sift_rs_r3_horizon_subxact(is_abort, my_subid, parent_subid);
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_horizon_removable(
    index: *mut c_void,
    xid: CFullTransactionId,
) -> bool {
    unsafe {
        pg_rs_call_out(index, false, |out, eb| {
            sift_rs_r3_horizon_removable(index, xid.value, out, eb)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_horizon(index: *mut c_void) -> CFullTransactionId {
    let v = unsafe { pg_rs_call_out(index, 0u64, |out, eb| sift_rs_r3_horizon(index, out, eb)) };
    CFullTransactionId { value: v }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_horizon_vacuum_read_begin(index: *mut c_void) {
    unsafe { pg_rs_call(index, |eb| sift_rs_r3_horizon_vac_acquire(index, false, eb)) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_horizon_vacuum_read_pin(index: *mut c_void) {
    unsafe { pg_rs_call(index, |eb| sift_rs_r3_horizon_vac_acquire(index, true, eb)) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_horizon_read_guard(index: *mut c_void) -> bool {
    unsafe {
        pg_rs_call_out(index, false, |out, eb| {
            sift_rs_r3_horizon_read_guard(index, out, eb)
        })
    }
}
