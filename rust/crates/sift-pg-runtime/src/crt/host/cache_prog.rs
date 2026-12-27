//! Rust orchestration and unified leaf adapters replacing `src/host_pg/core_cache_prog.c`.

use super::pg;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;

use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};

use super::{
    sift_fc_host_my_pid, sift_par_host_pfree, sift_shm_host_spin_lock, sift_shm_host_spin_unlock,
};
use crate::crt::cachebudget::{CCacheKind, CMemContextCallback};
use crate::crt::cachebudget_evict::{
    sift_rs_r3_cache_assign, sift_rs_r3_cache_commit, sift_rs_r3_cache_discard_all,
    sift_rs_r3_cache_reclaim_for_admit, sift_rs_r3_cache_room, sift_rs_r3_cache_total_bytes,
    sift_rs_r3_cache_xact_end,
};
use crate::crt::cachebudget_ops::{
    sift_rs_r3_cache_adopt_in, sift_rs_r3_cache_create_context, sift_rs_r3_cache_free,
    sift_rs_r3_cache_resync_context, sift_rs_r3_cache_retire_context,
    sift_rs_r3_cache_root_context,
};
use crate::crt::pg_rs_call;
use crate::crt::progress::{
    CBoundValue, CProgressRow, CProgressShm, CRelStartInfo, SlockT, sift_rs_r3_progress_exit,
    sift_rs_r3_progress_subxact, sift_rs_r3_progress_xact_end,
};
use crate::crt::progress_ops::sift_rs_r3_progress_set_waiting;
use crate::pg::externs::sift_host_pg_mcxt_create_small;
use sift_pg_f2_storage::storage::common::pg_rs_call_out;

// ---- C struct mirrors for `SiftPhase`, `SiftResource`, `ResLabels` ----

#[repr(C)]
#[derive(Copy, Clone)]
pub(crate) struct CSiftPhase {
    pub id: *const c_char,
    pub budget: c_int,
    pub windows: u64,
    pub operation: *const c_char,
    pub phase: *const c_char,
    pub source: *const c_char,
    pub test_id: *const c_char,
    pub fixture: *const c_char,
    pub entry: *const c_char,
    pub site: *const c_char,
    pub dimensions: *const c_char,
    pub variant: *const c_char,
    pub participants: *const c_char,
    pub lifecycle: *const c_char,
    pub pass: *const c_char,
    pub owners: *const c_char,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub(crate) struct CSiftResource {
    pub phase: c_int,
    pub unit: c_int,
    pub kind: c_int,
    pub unit_name: *const c_char,
    pub kind_name: *const c_char,
    pub reduction: c_int,
    pub role: c_int,
    pub id: *const c_char,
    pub expression: *const c_char,
    pub action: *const c_char,
    pub site: *const c_char,
    pub limits: *const c_char,
}

// ---- Direct Rust host adapters replacing C `sift_r3_host_*` in `core_cache_prog.c` ----

#[inline]
pub(crate) unsafe fn sift_r3_host_mcxt_parent(cx: *mut HostMemCtx) -> *mut HostMemCtx {
    // SAFETY: non-throwing PG MemoryContext field query.
    unsafe { super::leaf_q::mcxt_parent(cx, 0) as usize as *mut HostMemCtx }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_mcxt_firstchild(cx: *mut HostMemCtx) -> *mut HostMemCtx {
    // SAFETY: non-throwing PG MemoryContext field query.
    unsafe { pg::sift_crt_pg_first_child(cx) as usize as *mut HostMemCtx }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_mcxt_nextchild(cx: *mut HostMemCtx) -> *mut HostMemCtx {
    // SAFETY: non-throwing PG MemoryContext field query.
    unsafe { pg::sift_crt_pg_next_child(cx) as usize as *mut HostMemCtx }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_mcxt_set_parent(cx: *mut HostMemCtx, parent: *mut HostMemCtx) {
    // SAFETY: non-throwing PG MemoryContextSetParent.
    unsafe {
        super::leaf_q::mcxt_set_parent(cx, parent.cast());
    }
}

#[inline]
pub unsafe fn sift_r3_host_mcxt_delete(cx: *mut HostMemCtx) {
    // SAFETY: non-throwing PG MemoryContextDelete.
    unsafe {
        super::leaf_q::mcxt_delete(cx);
    }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_mcxt_register_cb(
    cx: *mut HostMemCtx,
    cb: *mut CMemContextCallback,
) {
    // SAFETY: non-throwing PG MemoryContextRegisterResetCallback.
    unsafe {
        super::leaf_q::mcxt_reg_cb(cx, cb.cast());
    }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_pfree(ptr: *mut c_void) {
    // SAFETY: forwards to preserved C `pfree` leaf.
    unsafe { sift_par_host_pfree(ptr) };
}

#[inline]
pub(crate) unsafe fn sift_r3_host_hash_destroy(hash: *mut c_void) {
    // SAFETY: non-throwing PG `hash_destroy`.
    unsafe {
        super::leaf_q::pg_hash_destroy(hash);
    }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_cache_step_lookup() {
    // SAFETY: increments test step counter under `SIFT_TESTING`.
    unsafe {
        pg::sift_crt_pg_track_lookup();
    }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_cache_guc_kb() -> i32 {
    // SAFETY: reads `sift_backend_cache_kb`.
    unsafe { super::pg_syms::sift_backend_cache_kb }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_cache_max_conns() -> i32 {
    // SAFETY: reads `MaxConnections`.
    unsafe { super::pg_syms::MaxConnections }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_cache_stress() -> bool {
    // SAFETY: reads `sift_cache_stress`.
    unsafe { super::leaf_q::cache_stress() != 0 }
}

pub(crate) unsafe fn sift_r3_host_cache_create_slab(
    slot_size: usize,
    out_cx: &mut *mut HostMemCtx,
    out_hdr: &mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    match unsafe {
        super::outputs(|(result_ret, result_u1)| {
            super::leaf_op::mcxt_create_slab(slot_size as u64, result_ret, result_u1, err)
        })
    } {
        Ok((result_ret, result_u1)) => {
            *out_cx = result_ret as usize as *mut HostMemCtx;
            *out_hdr = result_u1 as usize;
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

pub(crate) unsafe fn sift_r3_host_cache_slab_alloc(
    track_cx: *mut HostMemCtx,
    slot_size: usize,
    out_ptr: &mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: allocates zeroed slab entry under `SIFT_HOST_TRY`.
    unsafe {
        super::return_value(out_ptr, |result| {
            pg::sift_crt_pg_alloc_zero(track_cx, slot_size as u64, result, err)
        })
    }
}

pub(crate) unsafe fn sift_r3_host_cache_create_root(
    out_cx: &mut *mut HostMemCtx,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: creates backend cache root context under `SIFT_HOST_TRY`.
    unsafe {
        super::return_value(out_cx, |result| {
            pg::sift_crt_pg_create_cache_root(result, err)
        })
    }
}

pub(crate) unsafe fn sift_r3_host_cache_create_retired(
    out_cx: *mut *mut HostMemCtx,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    const NAME: &CStr = c"SiftCacheRetiredContext";

    let top = unsafe { super::leaf_q::mcxt_parent(ptr::null(), 1) as usize as *mut c_void };
    // SAFETY: `sift_host_pg_mcxt_create_small` uses `SIFT_HOST_TRY`.
    unsafe { sift_host_pg_mcxt_create_small(top.cast(), NAME.as_ptr(), out_cx, err) }
}

pub(crate) unsafe fn sift_r3_host_cache_call_oldest(
    kind: *const CCacheKind,
    out_tick: &mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: invokes `kind->oldest` under `SIFT_HOST_TRY`.
    unsafe {
        super::return_value(out_tick, |result| {
            pg::sift_crt_pg_cache_oldest(kind.cast_mut().cast(), result, err)
        })
    }
}

pub(crate) unsafe fn sift_r3_host_cache_call_evict_one(
    kind: *const CCacheKind,
    out_did: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: invokes `kind->evict_one` under `SIFT_HOST_TRY`.
    unsafe {
        super::return_value(out_did, |result| {
            pg::sift_crt_pg_evict_one(kind.cast_mut().cast(), result, err)
        })
    }
}

pub(crate) unsafe fn sift_r3_host_cache_call_evict_all(
    kind: *const CCacheKind,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: invokes `sift_cache_kind_evict_all` under `SIFT_HOST_TRY`.
    unsafe { pg::sift_crt_pg_evict_all(kind.cast_mut().cast(), err) }
}

// ---- Progress host adapters ----

#[inline]
pub(crate) unsafe fn sift_r3_host_prog_phase_count() -> i32 {
    // SAFETY: returns `SIFT_PHASE_COUNT`.
    unsafe { pg::sift_crt_pg_phase_count() as i32 }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_prog_resource_count() -> i32 {
    // SAFETY: returns `SIFT_RESOURCE_COUNT`.
    unsafe { pg::sift_crt_pg_resource_count() as i32 }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_prog_slots_limit() -> i32 {
    // SAFETY: returns `sift_limit(progress_slots, PROGRESS_SLOTS)`.
    unsafe { pg::sift_crt_pg_progress_slots() as i32 }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_prog_table_try() -> *mut CProgressShm {
    // SAFETY: attaches/creates `sift_progress_3` DSM table.
    unsafe { (super::leaf_q::prog_table_try() as usize as *mut c_void).cast() }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_prog_table_find(out_size: *mut usize) -> *mut CProgressShm {
    // SAFETY: finds existing `sift_progress_3` DSM table.
    unsafe { (super::leaf_q::prog_table_find(out_size.cast()) as usize as *mut c_void).cast() }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_spin_lock(lock: *mut SlockT) {
    // SAFETY: forwards to preserved C spinlock acquire leaf.
    unsafe { sift_shm_host_spin_lock(lock.cast()) };
}

#[inline]
pub(crate) unsafe fn sift_r3_host_spin_unlock(lock: *mut SlockT) {
    // SAFETY: forwards to preserved C spinlock release leaf.
    unsafe { sift_shm_host_spin_unlock(lock.cast()) };
}

#[inline]
pub(crate) unsafe fn sift_r3_host_my_pid() -> i32 {
    // SAFETY: returns `MyProcPid`.
    unsafe { sift_fc_host_my_pid() }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_my_db() -> u32 {
    // SAFETY: returns `MyDatabaseId`.
    unsafe { u64::from(super::pg_syms::MyDatabaseId) as u32 }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_prog_register_hooks() {
    // SAFETY: registers exit/xact/subxact hooks for progress.
    unsafe {
        super::leaf_q::prog_reg_hooks();
    }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_prog_read_io(out_io13: *mut u64, out_xlog: *mut u64) {
    // SAFETY: copies `pgBufferUsage`/`pgWalUsage` and `sift_xlog_pages_written`.
    unsafe {
        pg::sift_crt_pg_read_usage(out_io13.cast(), out_xlog.cast());
    }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_prog_rel_start_info(rel: *mut HostRel, out: *mut CRelStartInfo) {
    // SAFETY: fills `CRelStartInfo` from PG relation and globals.
    unsafe {
        super::leaf_q::prog_rel_start(rel.cast(), out.cast());
    }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_prog_test_off() -> bool {
    // SAFETY: reads `sift_test_progress_off`.
    unsafe { super::leaf_q::prog_test_off() != 0 }
}

pub(crate) unsafe fn sift_r3_host_prog_phase_total_for(
    index: *mut HostRel,
    phase: *const c_char,
) -> CBoundValue {
    let mut out = CBoundValue::unknown();

    unsafe {
        pg_rs_call(index, |eb| {
            pg::sift_crt_pg_phase_total(
                index.cast(),
                phase.cast_mut().cast(),
                (&raw mut out).cast(),
                eb,
            )
        });
    }
    out
}

#[inline]
pub(crate) unsafe fn sift_r3_host_prog_rel_name_am(
    index: *mut HostRel,
    out_name: *mut c_char,
    out_am: *mut u32,
) {
    // SAFETY: reads relation name and `relam`.
    unsafe {
        super::leaf_q::prog_rel_name_am(index.cast(), out_name.cast(), out_am as usize as i64);
    }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_prog_resource_phase(res_id: i32) -> i32 {
    // SAFETY: returns `sift_resources[res_id].phase`.
    unsafe { super::leaf_q::prog_res_phase(i64::from(res_id)) as i32 }
}

pub(crate) unsafe fn sift_r3_host_prog_resource_bound(
    res_id: i32,
    inputs: *const c_void,
) -> CBoundValue {
    let mut out = CBoundValue::unknown();
    // SAFETY: evaluates `sift_resource_bound`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            super::leaf_op::prog_res_bound(
                inputs.cast_mut(),
                (&raw mut out).cast(),
                i64::from(res_id),
                eb,
            )
        });
    }
    out
}

pub(crate) unsafe fn sift_r3_host_prog_copy_row(
    cx: *mut c_void,
    row: &CProgressRow,
) -> *mut CProgressRow {
    let mut dst: *mut c_void = ptr::null_mut();
    let sz = core::mem::size_of::<CProgressRow>() as u64;
    // SAFETY: allocates `CProgressRow` in `cx` and copies `*row`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            super::return_value(&mut dst, |result| pg::sift_crt_pg_alloc(cx, sz, result, eb))
        });
        ptr::copy_nonoverlapping(row, dst.cast::<CProgressRow>(), 1);
    }
    dst.cast()
}

pub(crate) unsafe fn sift_r3_host_prog_gate_check_maint(phase_seq: u64) {
    // SAFETY: checks testing progress gate for maintenance worker.
    let gate = unsafe { super::leaf_q::prog_test_gate() as i32 };
    let is_bgw = unsafe { !pg::sift_crt_pg_worker_type().is_null() };
    if gate > 0 && gate == phase_seq as i32 && is_bgw {
        sift_rs_r3_progress_set_waiting(true);
        // SAFETY: waits on test gate 12.
        unsafe {
            pg_rs_call(ptr::null_mut(), |eb| pg::sift_crt_pg_test_wait(12, eb));
        }
        sift_rs_r3_progress_set_waiting(false);
    }
}

pub(crate) unsafe fn sift_r3_host_prog_gate_check_build(key: i32) {
    // SAFETY: checks testing progress gate for build.
    let gate = unsafe { super::leaf_q::prog_test_gate() as i32 };
    if gate == 10 {
        sift_rs_r3_progress_set_waiting(true);
        // SAFETY: waits on test gate `key`.
        unsafe {
            pg_rs_call(ptr::null_mut(), |eb| {
                pg::sift_crt_pg_test_wait(i64::from(key), eb)
            });
        }
        sift_rs_r3_progress_set_waiting(false);
    }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_prog_mutant1() -> bool {
    // SAFETY: checks `SIFT_TEST_MUTANT(1)`.
    unsafe { pg::sift_crt_pg_progress_mutant() != 0 }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_prog_notices_enabled() -> bool {
    // SAFETY: checks `sift_progress_notices && message_level_is_interesting(NOTICE)`.
    unsafe { pg::sift_crt_pg_notices() != 0 }
}

pub(crate) unsafe fn sift_r3_host_prog_emit_notice(msg: *const c_char) {
    // SAFETY: emits `NOTICE` message.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            pg::sift_crt_pg_notice(msg.cast_mut().cast(), eb)
        });
    }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_prog_phase_op(phase: i32) -> *const c_char {
    // SAFETY: returns `sift_phases[phase].operation`.
    unsafe { (super::leaf_q::prog_phase_op(i64::from(phase)) as usize as *mut c_void).cast() }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_prog_am_op(am: u32) -> *const c_char {
    // SAFETY: maps AM OID to build operation name.
    unsafe { (super::leaf_q::prog_am_op(i64::from(am)) as usize as *mut c_void).cast() }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_phase_visit(which: i32) {
    // SAFETY: bumps backend visit counter under `SIFT_TESTING`.
    unsafe {
        super::leaf_q::phase_visit(i64::from(which));
    }
}

// ---- Direct public C-ABI entrypoints replacing `core_cache_prog.c` ----

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cache_create_context_in(
    parent: *mut HostMemCtx,
    name: *const c_char,
) -> *mut HostMemCtx {
    // SAFETY: creates AllocSet child context via shared helper.
    unsafe { super::create_context(parent, name, pg::sift_crt_pg_create_cache_child) }
}

pub unsafe fn sift_cache_root_context() -> *mut HostMemCtx {
    // SAFETY: returns or creates backend cache root context.
    unsafe {
        pg_rs_call_out(ptr::null_mut(), ptr::null_mut(), |out, eb| {
            sift_rs_r3_cache_root_context(out, eb)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cache_create_context(name: *const c_char) -> *mut HostMemCtx {
    // SAFETY: creates tracked cache context.
    unsafe {
        pg_rs_call_out(ptr::null_mut(), ptr::null_mut(), |out, eb| {
            sift_rs_r3_cache_create_context(name, out, eb)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cache_adopt_in(cx: *mut HostMemCtx, parent: *mut HostMemCtx) {
    // SAFETY: adopts `cx` under `parent`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_r3_cache_adopt_in(cx, parent, eb)
        })
    };
}

pub unsafe extern "C" fn sift_cache_adopt(cx: *mut HostMemCtx) {
    // SAFETY: adopts `cx` under cache root context.
    let root = unsafe { sift_cache_root_context() };
    // SAFETY: forwards validated contexts.
    unsafe { sift_cache_adopt_in(cx, root) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cache_retire_context(cx: *mut HostMemCtx) {
    // SAFETY: retires `cx` from cache budget tracking.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_r3_cache_retire_context(cx, eb)
        })
    };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cache_resync_context(cx: *mut HostMemCtx) {
    // SAFETY: resyncs `cx` tracked bytes.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_r3_cache_resync_context(cx, eb)
        })
    };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cache_free(ptr: *mut c_void) {
    // SAFETY: frees pointer and updates cache budget tracking.
    unsafe { pg_rs_call(ptr::null_mut(), |eb| sift_rs_r3_cache_free(ptr, eb)) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cache_total_bytes() -> usize {
    // SAFETY: returns total tracked cache bytes.
    unsafe {
        pg_rs_call_out(ptr::null_mut(), 0usize, |out, eb| {
            sift_rs_r3_cache_total_bytes(out, eb)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cache_room(need: usize) -> bool {
    // SAFETY: checks/reclaims cache room for `need` bytes.
    unsafe {
        pg_rs_call_out(ptr::null_mut(), false, |out, eb| {
            sift_rs_r3_cache_room(need, out, eb)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cache_commit() -> bool {
    // SAFETY: commits current statement cache additions.
    unsafe {
        pg_rs_call_out(ptr::null_mut(), false, |out, eb| {
            sift_rs_r3_cache_commit(out, eb)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cache_discard_all() {
    // SAFETY: discards all tracked backend cache entries.
    unsafe { pg_rs_call(ptr::null_mut(), |eb| sift_rs_r3_cache_discard_all(eb)) };
}

static PG_CACHE_READY: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

#[inline]
pub(crate) fn pg_cache_ready() -> bool {
    use sift_pg_base::pg::externs::sift_in_vacuum;
    // SAFETY: readiness establishes a live PostgreSQL backend.
    PG_CACHE_READY.load(core::sync::atomic::Ordering::Acquire) && !unsafe { sift_in_vacuum() }
}

pub unsafe fn sift_cache_budget_define_gucs() {
    PG_CACHE_READY.store(true, core::sync::atomic::Ordering::Release);
    // SAFETY: registers xact/reclaim callbacks and `sift.backend_cache_kb` GUC.
    unsafe { super::leaf_op_par::init_cache() };
}

// ---- Callback entrypoints invoked from thin C hook wrappers in `core_rt_pg.c` ----

pub(crate) unsafe fn sift_crt_cache_xact_end(err: *mut SiftErrBuf) -> SiftStatus {
    // SAFETY: forwards to `sift_rs_r3_cache_xact_end`.
    unsafe { sift_rs_r3_cache_xact_end(err) }
}

pub(crate) unsafe fn sift_crt_cache_reclaim(err: *mut SiftErrBuf) -> SiftStatus {
    // SAFETY: forwards to `sift_rs_r3_cache_reclaim_for_admit`.
    unsafe { sift_rs_r3_cache_reclaim_for_admit(err) }
}

pub(crate) unsafe fn sift_crt_cache_assign(
    newval: c_int,
    is_explicit: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards to `sift_rs_r3_cache_assign`.
    unsafe { sift_rs_r3_cache_assign(newval, is_explicit, err) }
}

pub(crate) fn sift_crt_prog_exit() {
    sift_rs_r3_progress_exit();
}

pub(crate) fn sift_crt_prog_xact_end(is_abort: bool) {
    sift_rs_r3_progress_xact_end(is_abort);
}

pub(crate) fn sift_crt_prog_subxact(is_abort: bool, sub: u32, parent: u32) {
    sift_rs_r3_progress_subxact(is_abort, sub, parent);
}
