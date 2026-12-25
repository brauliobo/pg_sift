//! Rust orchestration and unified leaf adapters replacing `src/host_pg/core_cache_prog.c`.

use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use super::{
    ERRCODE_INVALID_PARAM, ERRCODE_OBJECT_NOT_IN_PREREQ, OP_CACHE_EVICT_ALL, OP_CACHE_EVICT_ONE,
    OP_CACHE_OLDEST, OP_DATUM_CSTR_TEXT, OP_DATUM_NUM_U64, OP_DATUM_NUMERIC_SUB,
    OP_DATUM_TEXT_ARR_CSV, OP_EXPLAIN_CLOSE_GRP, OP_EXPLAIN_OPEN_GRP, OP_EXPLAIN_PROP_INT,
    OP_EXPLAIN_PROP_TEXT, OP_EXPLAIN_PROP_UINT, OP_INIT_SUBSYS, OP_LIM_DEFAULTS_ARR, OP_MCXT_ALLOC,
    OP_MCXT_ALLOC_ZERO, OP_MCXT_CREATE_ALLOCSET, OP_MCXT_CREATE_CACHE_IN,
    OP_MCXT_CREATE_CACHE_ROOT, OP_MCXT_CREATE_SLAB, OP_PROG_GATE_BUILD, OP_PROG_GATE_MAINT,
    OP_PROG_NOTICE, OP_PROG_PHASE_INPUTS, OP_PROG_PHASE_TOTAL, OP_PROG_RES_BOUND,
    OP_PROG_ROW_VIS_SYS, OP_PROG_TEST_OPEN, OP_SRF_INIT, OP_TUPLESTORE_PUT, Q_BOUNDS_DIGEST,
    Q_BOUNDS_VER, Q_CACHE_GUC_KB, Q_CACHE_MAX_CONNS, Q_CACHE_STEP_LOOKUP, Q_CACHE_STRESS,
    Q_DSM_CODE_ID, Q_EXPLAIN_IS_TEXT, Q_HASH_DESTROY, Q_MAY_READ_STATS, Q_MCXT_DELETE,
    Q_MCXT_FIRSTCHILD, Q_MCXT_NEXTCHILD, Q_MCXT_PARENT, Q_MCXT_REG_CB, Q_MCXT_RESET,
    Q_MCXT_SET_PARENT, Q_MCXT_SWITCH, Q_MY_DB, Q_PHASE_VISIT, Q_PHASES_PTR, Q_PROG_AM_OP,
    Q_PROG_CLOSE_REL, Q_PROG_CONSTS, Q_PROG_MUTANT1, Q_PROG_NOTICES_ON, Q_PROG_PHASE_COUNT,
    Q_PROG_PHASE_OP, Q_PROG_READ_IO, Q_PROG_REG_HOOKS, Q_PROG_REL_NAME_AM, Q_PROG_REL_START,
    Q_PROG_RES_COUNT, Q_PROG_RES_PHASE, Q_PROG_SLOTS_LIMIT, Q_PROG_TABLE_FIND, Q_PROG_TABLE_TRY,
    Q_PROG_TEST_GATE, Q_PROG_TEST_OFF, Q_RES_LABELS_PTR, Q_RESOURCES_PTR, Q_USER_IDS,
    Q_WAIT_EVENT_NAME, crt_call, crt_q, crt_q_bool, crt_q_ptr, crt_ret_bool, crt_ret_ptr,
    crt_ret_u64, crt_void, set_pg_err, sift_fc_host_my_pid, sift_par_host_pfree,
    sift_r3_host_cache_create_child, sift_r3_host_mcxt_allocated, sift_r3_host_mcxt_chunk_ctx,
    sift_shm_host_spin_lock, sift_shm_host_spin_unlock,
};
use crate::r3_core_ffi::cachebudget::{CCacheKind, CMemContextCallback};
use crate::r3_core_ffi::cachebudget_evict::{
    sift_rs_r3_cache_assign, sift_rs_r3_cache_commit, sift_rs_r3_cache_discard_all,
    sift_rs_r3_cache_reclaim_for_admit, sift_rs_r3_cache_room, sift_rs_r3_cache_total_bytes,
    sift_rs_r3_cache_xact_end,
};
use crate::r3_core_ffi::cachebudget_ops::{
    sift_rs_r3_cache_adopt_in, sift_rs_r3_cache_create_context, sift_rs_r3_cache_destroy_hash,
    sift_rs_r3_cache_free, sift_rs_r3_cache_resync_context, sift_rs_r3_cache_retire_context,
    sift_rs_r3_cache_root_context,
};
use crate::r3_core_ffi::progress::{
    CBoundValue, CProgressHandle, CProgressRow, CProgressSample, CProgressShm, CRelStartInfo,
    IO_COUNT, IO_PAGES, IO_WAL_BYTES, IO_WAL_RECORDS, PROGRESS_HISTORY, PROGRESS_PARTICIPANTS,
    PROGRESS_SPILLING, PROGRESS_TRUNCATED, PROGRESS_WAITING, SIFT_JOB_NONE, SIFT_JOB_ROLLUP,
    SlockT, sift_progress_last, sift_progress_visit, sift_rs_r3_progress_exit,
    sift_rs_r3_progress_subxact, sift_rs_r3_progress_xact_end,
};
#[cfg(feature = "testing")]
use crate::r3_core_ffi::progress_ops::sift_progress_test_state;
use crate::r3_core_ffi::progress_ops::{
    sift_progress_attach, sift_progress_build, sift_progress_build_end, sift_progress_build_rows,
    sift_progress_detach, sift_progress_end, sift_progress_enter, sift_progress_inputs,
    sift_progress_page, sift_progress_reservation, sift_rs_r3_progress_set_waiting,
};
use crate::r3_core_ffi::progress_sql::{
    sift_progress_sum, sift_rs_r3_prog_count_workers, sift_rs_r3_prog_format_reason,
    sift_rs_r3_prog_operation, sift_rs_r3_prog_pages_to_bytes,
};
use crate::r3_core_ffi::worker::sift_job_name;
use crate::r3_core_ffi::{R3PhaseVisit, cstr_or_empty, pg_rs_call, st_try};
use crate::r3_f2_pc_ffi::pg_rs_call_out;

// ---- C struct mirrors for `SiftPhase`, `SiftResource`, `R3ResLabels` ----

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
pub(crate) unsafe fn sift_r3_host_mcxt_parent(cx: *mut c_void) -> *mut c_void {
    // SAFETY: non-throwing PG MemoryContext field query.
    unsafe { crt_q_ptr(Q_MCXT_PARENT, cx, ptr::null(), 0) }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_mcxt_firstchild(cx: *mut c_void) -> *mut c_void {
    // SAFETY: non-throwing PG MemoryContext field query.
    unsafe { crt_q_ptr(Q_MCXT_FIRSTCHILD, cx, ptr::null(), 0) }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_mcxt_nextchild(cx: *mut c_void) -> *mut c_void {
    // SAFETY: non-throwing PG MemoryContext field query.
    unsafe { crt_q_ptr(Q_MCXT_NEXTCHILD, cx, ptr::null(), 0) }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_mcxt_set_parent(cx: *mut c_void, parent: *mut c_void) {
    // SAFETY: non-throwing PG MemoryContextSetParent.
    unsafe {
        crt_q(Q_MCXT_SET_PARENT, cx, parent, 0);
    }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_mcxt_delete(cx: *mut c_void) {
    // SAFETY: non-throwing PG MemoryContextDelete.
    unsafe {
        crt_q(Q_MCXT_DELETE, cx, ptr::null(), 0);
    }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_mcxt_register_cb(cx: *mut c_void, cb: *mut CMemContextCallback) {
    // SAFETY: non-throwing PG MemoryContextRegisterResetCallback.
    unsafe {
        crt_q(Q_MCXT_REG_CB, cx, cb.cast(), 0);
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
        crt_q(Q_HASH_DESTROY, hash, ptr::null(), 0);
    }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_cache_step_lookup() {
    // SAFETY: increments test step counter under `SIFT_TESTING`.
    unsafe {
        crt_q(Q_CACHE_STEP_LOOKUP, ptr::null(), ptr::null(), 0);
    }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_cache_guc_kb() -> i32 {
    // SAFETY: reads `sift_backend_cache_kb`.
    unsafe { crt_q(Q_CACHE_GUC_KB, ptr::null(), ptr::null(), 0) as i32 }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_cache_max_conns() -> i32 {
    // SAFETY: reads `MaxConnections`.
    unsafe { crt_q(Q_CACHE_MAX_CONNS, ptr::null(), ptr::null(), 0) as i32 }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_cache_stress() -> bool {
    // SAFETY: reads `sift_cache_stress`.
    unsafe { crt_q_bool(Q_CACHE_STRESS, ptr::null(), ptr::null(), 0) }
}

pub(crate) unsafe fn sift_r3_host_cache_create_slab(
    slot_size: usize,
    out_cx: *mut *mut c_void,
    out_hdr: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `OP_MCXT_CREATE_SLAB` creates SlabContext under `SIFT_HOST_TRY`.
    match unsafe { crt_call(OP_MCXT_CREATE_SLAB, &[], &[slot_size as u64], &[], err) } {
        Ok(a) => {
            // SAFETY: callers pass writable out pointers.
            unsafe {
                *out_cx = a.ret as usize as *mut c_void;
                *out_hdr = a.u[1] as usize;
            }
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

pub(crate) unsafe fn sift_r3_host_cache_slab_alloc(
    track_cx: *mut c_void,
    slot_size: usize,
    out_ptr: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: allocates zeroed slab entry under `SIFT_HOST_TRY`.
    unsafe {
        crt_ret_ptr(
            OP_MCXT_ALLOC_ZERO,
            &[track_cx],
            &[slot_size as u64],
            &[],
            out_ptr,
            err,
        )
    }
}

pub(crate) unsafe fn sift_r3_host_cache_create_root(
    out_cx: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: creates backend cache root context under `SIFT_HOST_TRY`.
    unsafe { crt_ret_ptr(OP_MCXT_CREATE_CACHE_ROOT, &[], &[], &[], out_cx, err) }
}

pub(crate) unsafe fn sift_r3_host_cache_create_retired(
    out_cx: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    const NAME: &CStr = c"SiftCacheRetiredContext";
    // SAFETY: calls `sift_host_pg_mcxt_create_small` via `OP_MCXT_CREATE_CACHE_IN`? Use primitives directly.
    unsafe extern "C" {
        fn sift_host_pg_mcxt_create_small(
            parent: *mut c_void,
            name: *const c_char,
            out: *mut *mut c_void,
            err: *mut SiftErrBuf,
        ) -> SiftStatus;
    }
    // SAFETY: `TopMemoryContext` is passed via `Q_MCXT_PARENT(NULL)` -> NULL sentinel handled by C helper, or query TopMemoryContext.
    let top = unsafe { crt_q_ptr(Q_MCXT_PARENT, ptr::null(), ptr::null(), 1) };
    // SAFETY: `sift_host_pg_mcxt_create_small` uses `SIFT_HOST_TRY`.
    unsafe { sift_host_pg_mcxt_create_small(top, NAME.as_ptr(), out_cx, err) }
}

pub(crate) unsafe fn sift_r3_host_cache_call_oldest(
    kind: *const CCacheKind,
    out_tick: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: invokes `kind->oldest` under `SIFT_HOST_TRY`.
    unsafe {
        crt_ret_u64(
            OP_CACHE_OLDEST,
            &[kind.cast_mut().cast()],
            &[],
            &[],
            out_tick,
            err,
        )
    }
}

pub(crate) unsafe fn sift_r3_host_cache_call_evict_one(
    kind: *const CCacheKind,
    out_did: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: invokes `kind->evict_one` under `SIFT_HOST_TRY`.
    unsafe {
        crt_ret_bool(
            OP_CACHE_EVICT_ONE,
            &[kind.cast_mut().cast()],
            &[],
            &[],
            out_did,
            err,
        )
    }
}

pub(crate) unsafe fn sift_r3_host_cache_call_evict_all(
    kind: *const CCacheKind,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: invokes `sift_cache_kind_evict_all` under `SIFT_HOST_TRY`.
    unsafe { crt_void(OP_CACHE_EVICT_ALL, &[kind.cast_mut().cast()], &[], &[], err) }
}

// ---- Progress host adapters ----

#[inline]
pub(crate) unsafe fn sift_r3_host_prog_phase_count() -> i32 {
    // SAFETY: returns `SIFT_PHASE_COUNT`.
    unsafe { crt_q(Q_PROG_PHASE_COUNT, ptr::null(), ptr::null(), 0) as i32 }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_prog_resource_count() -> i32 {
    // SAFETY: returns `SIFT_RESOURCE_COUNT`.
    unsafe { crt_q(Q_PROG_RES_COUNT, ptr::null(), ptr::null(), 0) as i32 }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_prog_slots_limit() -> i32 {
    // SAFETY: returns `sift_limit(progress_slots, PROGRESS_SLOTS)`.
    unsafe { crt_q(Q_PROG_SLOTS_LIMIT, ptr::null(), ptr::null(), 0) as i32 }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_prog_table_try() -> *mut CProgressShm {
    // SAFETY: attaches/creates `sift_progress_3` DSM table.
    unsafe { crt_q_ptr(Q_PROG_TABLE_TRY, ptr::null(), ptr::null(), 0).cast() }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_prog_table_find(out_size: *mut usize) -> *mut CProgressShm {
    // SAFETY: finds existing `sift_progress_3` DSM table.
    unsafe { crt_q_ptr(Q_PROG_TABLE_FIND, out_size.cast(), ptr::null(), 0).cast() }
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
    unsafe { crt_q(Q_MY_DB, ptr::null(), ptr::null(), 0) as u32 }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_prog_register_hooks() {
    // SAFETY: registers exit/xact/subxact hooks for progress.
    unsafe {
        crt_q(Q_PROG_REG_HOOKS, ptr::null(), ptr::null(), 0);
    }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_prog_read_io(out_io13: *mut u64, out_xlog: *mut u64) {
    // SAFETY: copies `pgBufferUsage`/`pgWalUsage` and `sift_xlog_pages_written`.
    unsafe {
        crt_q(Q_PROG_READ_IO, out_io13.cast(), out_xlog.cast(), 0);
    }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_prog_rel_start_info(rel: *mut c_void, out: *mut CRelStartInfo) {
    // SAFETY: fills `CRelStartInfo` from PG relation and globals.
    unsafe {
        crt_q(Q_PROG_REL_START, rel, out.cast(), 0);
    }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_prog_test_off() -> bool {
    // SAFETY: reads `sift_test_progress_off`.
    unsafe { crt_q_bool(Q_PROG_TEST_OFF, ptr::null(), ptr::null(), 0) }
}

pub(crate) unsafe fn sift_r3_host_prog_phase_total_for(
    index: *mut c_void,
    phase: *const c_char,
) -> CBoundValue {
    let mut out = CBoundValue::unknown();
    // SAFETY: computes phase total bound via `OP_PROG_PHASE_TOTAL`.
    unsafe {
        pg_rs_call(index, |eb| {
            crt_void(
                OP_PROG_PHASE_TOTAL,
                &[index, phase.cast_mut().cast(), (&raw mut out).cast()],
                &[],
                &[],
                eb,
            )
        });
    }
    out
}

#[inline]
pub(crate) unsafe fn sift_r3_host_prog_rel_name_am(
    index: *mut c_void,
    out_name: *mut c_char,
    out_am: *mut u32,
) {
    // SAFETY: reads relation name and `relam`.
    unsafe {
        crt_q(
            Q_PROG_REL_NAME_AM,
            index,
            out_name.cast(),
            out_am as usize as i64,
        );
    }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_prog_resource_phase(res_id: i32) -> i32 {
    // SAFETY: returns `sift_resources[res_id].phase`.
    unsafe {
        crt_q(
            Q_PROG_RES_PHASE,
            ptr::null(),
            ptr::null(),
            i64::from(res_id),
        ) as i32
    }
}

pub(crate) unsafe fn sift_r3_host_prog_resource_bound(
    res_id: i32,
    inputs: *const c_void,
) -> CBoundValue {
    let mut out = CBoundValue::unknown();
    // SAFETY: evaluates `sift_resource_bound`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crt_void(
                OP_PROG_RES_BOUND,
                &[inputs.cast_mut(), (&raw mut out).cast()],
                &[],
                &[i64::from(res_id)],
                eb,
            )
        });
    }
    out
}

pub(crate) unsafe fn sift_r3_host_prog_copy_row(
    cx: *mut c_void,
    row: *const CProgressRow,
) -> *mut CProgressRow {
    let mut dst: *mut c_void = ptr::null_mut();
    let sz = core::mem::size_of::<CProgressRow>() as u64;
    // SAFETY: allocates `CProgressRow` in `cx` and copies `*row`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crt_ret_ptr(OP_MCXT_ALLOC, &[cx], &[sz], &[], &mut dst, eb)
        });
        ptr::copy_nonoverlapping(row, dst.cast::<CProgressRow>(), 1);
    }
    dst.cast()
}

pub(crate) unsafe fn sift_r3_host_prog_gate_check_maint(phase_seq: u64) {
    // SAFETY: checks testing progress gate for maintenance worker.
    let gate = unsafe { crt_q(Q_PROG_TEST_GATE, ptr::null(), ptr::null(), 0) as i32 };
    let is_bgw = unsafe { crt_q_bool(Q_PROG_TEST_GATE, ptr::null(), ptr::null(), 1) };
    if gate > 0 && gate == phase_seq as i32 && is_bgw {
        sift_rs_r3_progress_set_waiting(true);
        // SAFETY: waits on test gate 12.
        unsafe {
            pg_rs_call(ptr::null_mut(), |eb| {
                crt_void(OP_PROG_GATE_MAINT, &[], &[phase_seq], &[], eb)
            });
        }
        sift_rs_r3_progress_set_waiting(false);
    }
}

pub(crate) unsafe fn sift_r3_host_prog_gate_check_build(key: i32) {
    // SAFETY: checks testing progress gate for build.
    let gate = unsafe { crt_q(Q_PROG_TEST_GATE, ptr::null(), ptr::null(), 0) as i32 };
    if gate == 10 {
        sift_rs_r3_progress_set_waiting(true);
        // SAFETY: waits on test gate `key`.
        unsafe {
            pg_rs_call(ptr::null_mut(), |eb| {
                crt_void(OP_PROG_GATE_BUILD, &[], &[], &[i64::from(key)], eb)
            });
        }
        sift_rs_r3_progress_set_waiting(false);
    }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_prog_mutant1() -> bool {
    // SAFETY: checks `SIFT_TEST_MUTANT(1)`.
    unsafe { crt_q_bool(Q_PROG_MUTANT1, ptr::null(), ptr::null(), 0) }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_prog_notices_enabled() -> bool {
    // SAFETY: checks `sift_progress_notices && message_level_is_interesting(NOTICE)`.
    unsafe { crt_q_bool(Q_PROG_NOTICES_ON, ptr::null(), ptr::null(), 0) }
}

pub(crate) unsafe fn sift_r3_host_prog_emit_notice(msg: *const c_char) {
    // SAFETY: emits `NOTICE` message.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crt_void(OP_PROG_NOTICE, &[msg.cast_mut().cast()], &[], &[], eb)
        });
    }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_prog_phase_op(phase: i32) -> *const c_char {
    // SAFETY: returns `sift_phases[phase].operation`.
    unsafe { crt_q_ptr(Q_PROG_PHASE_OP, ptr::null(), ptr::null(), i64::from(phase)).cast() }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_prog_am_op(am: u32) -> *const c_char {
    // SAFETY: maps AM OID to build operation name.
    unsafe { crt_q_ptr(Q_PROG_AM_OP, ptr::null(), ptr::null(), i64::from(am)).cast() }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_phase_visit(which: i32) {
    // SAFETY: bumps backend visit counter under `SIFT_TESTING`.
    unsafe {
        crt_q(Q_PHASE_VISIT, ptr::null(), ptr::null(), i64::from(which));
    }
}

// ---- Direct public C-ABI entrypoints replacing `core_cache_prog.c` ----

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cache_create_context_in(
    parent: *mut c_void,
    name: *const c_char,
) -> *mut c_void {
    // SAFETY: creates AllocSet child context via shared helper.
    unsafe { super::crt_create_mcxt(OP_MCXT_CREATE_CACHE_IN, parent, name) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cache_root_context() -> *mut c_void {
    // SAFETY: returns or creates backend cache root context.
    unsafe {
        pg_rs_call_out(ptr::null_mut(), ptr::null_mut(), |out, eb| {
            sift_rs_r3_cache_root_context(out, eb)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cache_create_context(name: *const c_char) -> *mut c_void {
    // SAFETY: creates tracked cache context.
    unsafe {
        pg_rs_call_out(ptr::null_mut(), ptr::null_mut(), |out, eb| {
            sift_rs_r3_cache_create_context(name, out, eb)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cache_adopt_in(cx: *mut c_void, parent: *mut c_void) {
    // SAFETY: adopts `cx` under `parent`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_r3_cache_adopt_in(cx, parent, eb)
        })
    };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cache_adopt(cx: *mut c_void) {
    // SAFETY: adopts `cx` under cache root context.
    let root = unsafe { sift_cache_root_context() };
    // SAFETY: forwards validated contexts.
    unsafe { sift_cache_adopt_in(cx, root) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cache_retire_context(cx: *mut c_void) {
    // SAFETY: retires `cx` from cache budget tracking.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_r3_cache_retire_context(cx, eb)
        })
    };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cache_resync_context(cx: *mut c_void) {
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
pub unsafe extern "C" fn sift_cache_destroy_hash(hash: *mut c_void) {
    // SAFETY: destroys HTAB and updates cache budget tracking.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_r3_cache_destroy_hash(hash, eb)
        })
    };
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

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cache_budget_define_gucs() {
    // SAFETY: registers xact/reclaim callbacks and `sift.backend_cache_kb` GUC.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crt_void(OP_INIT_SUBSYS, &[], &[], &[0], eb)
        })
    };
}

// ---- Callback entrypoints invoked from thin C hook wrappers in `core_rt_pg.c` ----

pub(crate) unsafe extern "C" fn sift_crt_cache_xact_end(err: *mut SiftErrBuf) -> SiftStatus {
    // SAFETY: forwards to `sift_rs_r3_cache_xact_end`.
    unsafe { sift_rs_r3_cache_xact_end(err) }
}

pub(crate) unsafe extern "C" fn sift_crt_cache_reclaim(err: *mut SiftErrBuf) -> SiftStatus {
    // SAFETY: forwards to `sift_rs_r3_cache_reclaim_for_admit`.
    unsafe { sift_rs_r3_cache_reclaim_for_admit(err) }
}

pub(crate) unsafe extern "C" fn sift_crt_cache_assign(
    newval: c_int,
    is_explicit: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: forwards to `sift_rs_r3_cache_assign`.
    unsafe { sift_rs_r3_cache_assign(newval, is_explicit, err) }
}

pub(crate) unsafe extern "C" fn sift_crt_prog_exit() {
    sift_rs_r3_progress_exit();
}

pub(crate) unsafe extern "C" fn sift_crt_prog_xact_end(is_abort: bool) {
    sift_rs_r3_progress_xact_end(is_abort);
}

pub(crate) unsafe extern "C" fn sift_crt_prog_subxact(is_abort: bool, sub: u32, parent: u32) {
    sift_rs_r3_progress_subxact(is_abort, sub, parent);
}
