//! Rust cutover of `src/core/memtrack.c`.

pub(crate) use crate::r3_core_ffi::crt::cache_prog::{
    sift_r3_host_mcxt_delete, sift_r3_host_mcxt_register_cb,
};
pub(crate) use crate::r3_core_ffi::crt::runtime_ext::{
    sift_r3_host_guc_autovac_work_mem, sift_r3_host_guc_maint_work_mem,
    sift_r3_host_guc_max_server_mem_kb, sift_r3_host_guc_sift_maint_work_mem,
    sift_r3_host_guc_work_mem, sift_r3_host_hash_mem_limit, sift_r3_host_have_mallinfo2,
    sift_r3_host_heap_free_bytes, sift_r3_host_maint_is_autovacuum, sift_r3_host_malloc_trim,
    sift_r3_host_mcxt_alloc_nooom, sift_r3_host_mcxt_reset, sift_r3_host_memtrack_begin,
    sift_r3_host_memtrack_note,
};
pub(crate) use crate::r3_core_ffi::crt::shm_budget_host::{
    sift_shm_mem_admit, sift_shm_mem_pressure, sift_shm_mem_release,
};
use crate::r3_core_ffi::worker::sift_worker_paced;
use core::cell::Cell;
use core::ffi::{c_char, c_void};
use sift_abi::pg::USECS_PER_SEC;
use sift_abi::{SiftErrBuf, SiftStatus};

use super::{
    R3PhaseVisit, cstr_or_empty, set_err, sift_r3_host_now_us, sift_r3_host_phase_visit,
    sift_r3_host_xact_touch,
};

const SIFT_BUDGET_HASH_MEM: i32 = 1;
const SIFT_BUDGET_MAINT_MEM: i32 = 2;

const SIFT_MEM_OK: i32 = 0;
const SIFT_MEM_SOFT: i32 = 1;
const SIFT_MEM_HARD: i32 = 2;

const SIFT_ADMIT_SPILL: i32 = 1;
const SIFT_ADMIT_DENY: i32 = 2;

const SIFT_MEM_MIN_QUERY_BYTES: usize = 256 * 1024;
const SIFT_MEM_MIN_MAINT_BYTES: usize = 1024 * 1024;
const SIFT_MEM_MIN_SORT_KB: i32 = 64;
const SIFT_MEM_EXACT_BLOCK: usize = 2 * 1024;
const SIFT_MEM_SOFT_PCT: usize = 80;
const SIFT_MEM_HARD_PCT: usize = 95;
const SIFT_MEM_ADMIT_STEP: usize = 64 * 1024;
const TRIM_PEAK_BYTES: usize = 1024 * 1024;
const TRIM_ACCUM_BYTES: usize = 2 * 1024 * 1024;
const MAX_ALLOC_SIZE: usize = 0x3FFF_FFFF;

#[repr(C)]
#[derive(Debug)]
pub struct CMemContextCallback {
    pub func: Option<unsafe extern "C" fn(*mut c_void)>,
    pub arg: *mut c_void,
    pub next: *mut CMemContextCallback,
}

#[repr(C)]
#[derive(Debug)]
pub struct CMemGrant {
    pub cleanup: CMemContextCallback,
    pub held: usize,
}

#[repr(C)]
#[derive(Debug)]
pub struct CMemTracker {
    pub name: *const c_char,
    pub root_cx: *mut c_void,
    pub cls: i32,
    pub budget: usize,
    pub soft_limit: usize,
    pub hard_limit: usize,
    pub peak_bytes: usize,
    pub checks: u64,
    pub sample_mask: u32,
    pub sample_cnt: u32,
    pub last_used: usize,
    pub admitted_bytes: usize,
    pub admit_denied: bool,
    pub owns_cx: bool,
    pub parent: *mut CMemTracker,
    pub base: usize,
}

thread_local! {
    static TRIM_ACCUM: Cell<usize> = const { Cell::new(0) };
    static IDLE_FREED: Cell<usize> = const { Cell::new(0) };
    static IDLE_TRIM_AT: Cell<i64> = const { Cell::new(0) };
    static MAINT_SLICE_KB: Cell<i32> = const { Cell::new(0) };
    static TRIM_FREE_FLOOR: Cell<usize> = const { Cell::new(0) };
}

unsafe extern "C" {
    fn sift_r3_host_mcxt_allocated(cx: *mut c_void, recurse: bool) -> usize;
    fn sift_r3_host_alloc_exact_cx(
        parent: *mut c_void,
        name: *const c_char,
        out_cx: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}

#[inline]
const fn maxalign(n: usize) -> usize {
    (n + 7) & !7
}

#[inline]
const fn mem_fits(limit: usize, held: usize, extra: usize) -> bool {
    held <= limit && extra <= limit - held
}

#[inline]
fn share(raw: usize, participants: i32, operators: i32) -> usize {
    raw / (participants.max(1) as usize) / (operators.max(1) as usize)
}

/// Replaces `sift_mem_note_freed` from `src/core/memtrack.c`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_mem_note_freed(freed: usize) {
    let total = IDLE_FREED.with(|c| {
        let next = c.get().wrapping_add(freed);
        c.set(next);
        next
    });
    if total >= TRIM_ACCUM_BYTES {
        // SAFETY: `sift_xact_touch` is infallible.
        unsafe { sift_r3_host_xact_touch() };
    }
}

/// Replaces `sift_mem_idle_trim_due` from `src/core/memtrack.c`.
pub(crate) extern "C" fn sift_mem_idle_trim_due() -> bool {
    if IDLE_FREED.with(Cell::get) < TRIM_ACCUM_BYTES {
        return false;
    }
    // SAFETY: `GetCurrentTimestamp` is infallible.
    let now = unsafe { sift_r3_host_now_us() };
    let at = IDLE_TRIM_AT.with(|c| {
        if c.get() == 0 {
            c.set(now);
        }
        c.get()
    });
    if now - at < 15 * USECS_PER_SEC {
        return false;
    }
    IDLE_TRIM_AT.with(|c| c.set(now));
    IDLE_FREED.with(|c| c.set(0));
    true
}

/// Replaces `sift_maint_set_slice_kb` from `src/core/memtrack.c`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_maint_set_slice_kb(kb: i32) -> i32 {
    MAINT_SLICE_KB.with(|c| {
        let prev = c.get();
        c.set(kb);
        prev
    })
}

/// Replaces `sift_mem_maint_kb` from `src/core/memtrack.c`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_mem_maint_kb() -> i32 {
    let slice = MAINT_SLICE_KB.with(Cell::get);
    if slice > 0 {
        return slice;
    }
    // SAFETY: reading PG GUCs and worker pace state is infallible.
    unsafe {
        let sift_mwm = sift_r3_host_guc_sift_maint_work_mem();
        if sift_mwm > 0 && sift_worker_paced() {
            return sift_mwm;
        }
        if sift_r3_host_maint_is_autovacuum() {
            sift_r3_host_guc_autovac_work_mem()
        } else {
            sift_r3_host_guc_maint_work_mem()
        }
    }
}

/// Replaces `sift_mem_raw_bytes` from `src/core/memtrack.c`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_mem_raw_bytes(cls: i32) -> usize {
    // SAFETY: reading PG GUCs / `get_hash_memory_limit` is infallible.
    unsafe {
        match cls {
            SIFT_BUDGET_HASH_MEM => sift_r3_host_hash_mem_limit(),
            SIFT_BUDGET_MAINT_MEM => (sift_mem_maint_kb() as usize) * 1024,
            _ => (sift_r3_host_guc_work_mem() as usize) * 1024,
        }
    }
}

/// Replaces `sift_mem_par_budget` from `src/core/memtrack.c`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_mem_par_budget(cls: i32, nparticipants: i32, noperators: i32) -> usize {
    let raw = sift_mem_raw_bytes(cls);
    share(raw, nparticipants, noperators).max(raw.min(SIFT_MEM_EXACT_BLOCK))
}

/// Replaces `sift_mem_budget_bytes` from `src/core/memtrack.c`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_mem_budget_bytes(cls: i32, nparticipants: i32, noperators: i32) -> usize {
    let raw = sift_mem_raw_bytes(cls);
    let floor = if cls == SIFT_BUDGET_MAINT_MEM {
        SIFT_MEM_MIN_MAINT_BYTES
    } else {
        SIFT_MEM_MIN_QUERY_BYTES
    };
    share(raw, nparticipants, noperators).max(raw.min(floor))
}

/// Replaces `sift_mem_init_slice` from `src/core/memtrack.c`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_mem_init_slice(
    t: *mut CMemTracker,
    name: *const c_char,
    cx: *mut c_void,
    owns_cx: bool,
    cls: i32,
    budget: usize,
) {
    // SAFETY: caller passes valid writable `SiftMemTracker`.
    unsafe {
        *t = CMemTracker {
            name,
            root_cx: cx,
            cls,
            budget,
            soft_limit: (budget / 100) * SIFT_MEM_SOFT_PCT,
            hard_limit: (budget / 100) * SIFT_MEM_HARD_PCT,
            peak_bytes: 0,
            checks: 0,
            sample_mask: 255,
            sample_cnt: 0,
            last_used: 0,
            admitted_bytes: 0,
            admit_denied: false,
            owns_cx,
            parent: core::ptr::null_mut(),
            base: 0,
        };
        sift_r3_host_memtrack_begin(t);
    }
}

/// Fallible Rust core of `sift_mem_init`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub(crate) unsafe extern "C" fn sift_rs_r3_mem_init(
    t: *mut CMemTracker,
    name: *const c_char,
    parent_cx: *mut c_void,
    create_child: bool,
    cls: i32,
    nparticipants: i32,
    noperators: i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let budget = share(sift_mem_raw_bytes(cls), nparticipants, noperators);
    // SAFETY: reading PG GUC is infallible.
    let max_srv = unsafe { sift_r3_host_guc_max_server_mem_kb() };
    let charge = create_child && max_srv > 0;
    // SAFETY: `name` is NUL-terminated.
    let name_str = unsafe { cstr_or_empty(name) };

    if create_child && budget < SIFT_MEM_EXACT_BLOCK {
        let msg = format!("{name_str} cannot fit its memory context in {budget} bytes");
        let detail = format!("The first block needs {SIFT_MEM_EXACT_BLOCK} bytes.");
        // SAFETY: populates caller error buffer.
        return unsafe { set_err(err, SiftStatus::ErrLimit, &msg, Some(&detail), None) };
    }
    // SAFETY: `sift_shm_mem_admit` is infallible.
    if charge && !unsafe { sift_shm_mem_admit(SIFT_MEM_EXACT_BLOCK) } {
        let msg =
            format!("{name_str} cannot start within sift.max_server_memory_usage ({max_srv} kB)");
        // SAFETY: populates caller error buffer.
        return unsafe { set_err(err, SiftStatus::ErrOom, &msg, None, None) };
    }
    let mut cx = parent_cx;
    if create_child {
        // SAFETY: creates child exact AllocSet inside `SIFT_HOST_TRY`.
        let st = unsafe { sift_r3_host_alloc_exact_cx(parent_cx, name, &mut cx, err) };
        if st != SiftStatus::Ok {
            if charge {
                // SAFETY: returns admitted bytes on failure.
                unsafe { sift_shm_mem_release(SIFT_MEM_EXACT_BLOCK) };
            }
            return st;
        }
    }
    // SAFETY: `t` is valid and writable.
    unsafe {
        sift_mem_init_slice(t, name, cx, create_child, cls, budget);
        if charge {
            (*t).admitted_bytes = SIFT_MEM_EXACT_BLOCK;
        }
    }
    SiftStatus::Ok
}

/// Replaces `sift_mem_init_sub` from `src/core/memtrack.c`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_mem_init_sub(
    t: *mut CMemTracker,
    name: *const c_char,
    cx: *mut c_void,
    owns_cx: bool,
    slice_bytes: usize,
) {
    // SAFETY: forwards to `sift_mem_init_slice`.
    unsafe { sift_mem_init_slice(t, name, cx, owns_cx, SIFT_BUDGET_MAINT_MEM, slice_bytes) };
}

unsafe extern "C" fn release_grant_cb(arg: *mut c_void) {
    // SAFETY: phase visit + `arg` points to `CMemGrant`.
    unsafe {
        sift_r3_host_phase_visit(R3PhaseVisit::ReleaseGrant as i32);
        let grant = &mut *arg.cast::<CMemGrant>();
        sift_shm_mem_release(grant.held);
        grant.held = 0;
    }
}

/// Fallible Rust core of `sift_mem_commit`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub(crate) unsafe extern "C" fn sift_rs_r3_mem_commit(
    grant: *mut CMemGrant,
    cx: *mut c_void,
    bytes: usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: reading PG GUC is infallible.
    let max_srv = unsafe { sift_r3_host_guc_max_server_mem_kb() };
    if max_srv == 0 {
        return SiftStatus::Ok;
    }
    // SAFETY: `grant` is valid writable `SiftMemGrant`.
    let g = unsafe { &mut *grant };
    if g.cleanup.func.is_none() {
        g.cleanup = CMemContextCallback {
            func: Some(release_grant_cb),
            arg: grant.cast::<c_void>(),
            next: core::ptr::null_mut(),
        };
        // SAFETY: `MemoryContextRegisterResetCallback` is infallible.
        unsafe { sift_r3_host_mcxt_register_cb(cx, &raw mut g.cleanup) };
    }
    if bytes < g.held {
        // SAFETY: releases excess grant.
        unsafe { sift_shm_mem_release(g.held - bytes) };
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    } else if !unsafe { sift_shm_mem_admit(bytes - g.held) } {
        let msg = format!(
            "cannot reserve {bytes} bytes within sift.max_server_memory_usage ({max_srv} kB)"
        );
        // SAFETY: populates error buffer.
        return unsafe { set_err(err, SiftStatus::ErrOom, &msg, None, None) };
    }
    g.held = bytes;
    SiftStatus::Ok
}

fn mem_sync_admit(t: &mut CMemTracker, used: usize) {
    // SAFETY: reading GUC is infallible.
    if unsafe { sift_r3_host_guc_max_server_mem_kb() } <= 0 || !t.parent.is_null() {
        return;
    }
    if used >= t.admitted_bytes.saturating_add(SIFT_MEM_ADMIT_STEP) {
        let delta = used - t.admitted_bytes;
        // SAFETY: `sift_shm_mem_admit` is infallible.
        if unsafe { sift_shm_mem_admit(delta) } {
            t.admitted_bytes += delta;
            t.admit_denied = false;
        } else {
            t.admit_denied = true;
        }
    } else if t.admitted_bytes >= used.saturating_add(SIFT_MEM_ADMIT_STEP) {
        let delta = t.admitted_bytes - used;
        // SAFETY: `sift_shm_mem_release` is infallible.
        unsafe { sift_shm_mem_release(delta) };
        t.admitted_bytes -= delta;
        t.admit_denied = false;
    }
}

/// Replaces `sift_mem_used` from `src/core/memtrack.c`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_mem_used(t: *mut CMemTracker) -> usize {
    // SAFETY: `t` is valid; `MemoryContextMemAllocated` is infallible.
    let tr = unsafe { &mut *t };
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let raw = unsafe { sift_r3_host_mcxt_allocated(tr.root_cx, true) };
    let used = raw.saturating_sub(tr.base);
    tr.checks = tr.checks.wrapping_add(1);
    tr.last_used = used;
    tr.peak_bytes = tr.peak_bytes.max(used);
    mem_sync_admit(tr, used);
    // SAFETY: notifies test hook if enabled.
    unsafe { sift_r3_host_memtrack_note(t, used) };
    used
}

/// Replaces `sift_mem_shared_pressure` from `src/core/memtrack.c`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_mem_shared_pressure(t: *const CMemTracker) -> i32 {
    // SAFETY: `t` is valid.
    if unsafe { (*t).admit_denied } {
        return SIFT_MEM_HARD;
    }
    // SAFETY: GUC & shm pressure checks are infallible.
    if unsafe { sift_r3_host_guc_max_server_mem_kb() } > 0 {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let st = unsafe { sift_shm_mem_pressure(0) };
        if st == SIFT_ADMIT_DENY {
            return SIFT_MEM_HARD;
        }
        if st == SIFT_ADMIT_SPILL {
            return SIFT_MEM_SOFT;
        }
    }
    SIFT_MEM_OK
}

/// Replaces `sift_mem_pressure` from `src/core/memtrack.c`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_mem_pressure(t: *mut CMemTracker, exact: bool) -> i32 {
    // SAFETY: `t` is valid.
    let tr = unsafe { &mut *t };
    let cnt = tr.sample_cnt;
    tr.sample_cnt = cnt.wrapping_add(1);
    let used = if exact || (cnt & tr.sample_mask) == 0 {
        // SAFETY: `t` is valid.
        unsafe { sift_mem_used(t) }
    } else {
        tr.last_used
    };
    let local = if used >= tr.hard_limit {
        SIFT_MEM_HARD
    } else if used >= tr.soft_limit {
        SIFT_MEM_SOFT
    } else {
        SIFT_MEM_OK
    };
    // SAFETY: `t` is valid.
    local.max(unsafe { sift_mem_shared_pressure(t) })
}

#[inline]
fn server_denies(extra: usize) -> bool {
    // SAFETY: GUC & shm pressure checks are infallible.
    unsafe {
        sift_r3_host_guc_max_server_mem_kb() > 0 && sift_shm_mem_pressure(extra) == SIFT_ADMIT_DENY
    }
}

/// Replaces `sift_mem_would_exceed` from `src/core/memtrack.c`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_mem_would_exceed(t: *mut CMemTracker, extra: usize) -> bool {
    // SAFETY: `t` is valid.
    let used = unsafe { sift_mem_used(t) };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let hard = unsafe { (*t).hard_limit };
    !mem_fits(hard, used, extra) || server_denies(extra)
}

/// Replaces `sift_mem_sort_kb` from `src/core/memtrack.c`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_mem_sort_kb(want_kb: i32) -> i32 {
    if server_denies((want_kb.max(0) as usize) * 1024) {
        SIFT_MEM_MIN_SORT_KB
    } else {
        want_kb.max(SIFT_MEM_MIN_SORT_KB)
    }
}

/// Fallible Rust core of `sift_mem_alloc`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub(crate) unsafe extern "C" fn sift_rs_r3_mem_alloc(
    t: *mut CMemTracker,
    cx: *mut c_void,
    bytes: usize,
    out_ptr: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `t` is valid.
    let tr = unsafe { &mut *t };
    // SAFETY: reading PG GUCs is infallible.
    let max_srv = unsafe { sift_r3_host_guc_max_server_mem_kb() };
    let hint_guc = if tr.cls != SIFT_BUDGET_MAINT_MEM {
        "work_mem"
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    } else if unsafe { sift_r3_host_maint_is_autovacuum() } {
        "autovacuum_work_mem"
    } else {
        "maintenance_work_mem"
    };
    // SAFETY: `tr.name` is NUL-terminated.
    let name_str = unsafe { cstr_or_empty(tr.name) };
    let mut credit = 0usize;

    if !tr.owns_cx {
        if bytes > MAX_ALLOC_SIZE || bytes > tr.budget {
            let msg = format!(
                "{name_str} needs an allocation of {bytes} bytes, more than its memory budget of {} bytes",
                tr.budget
            );
            let hint = format!("Raise {hint_guc}.");
            // SAFETY: populates error buffer.
            return unsafe { set_err(err, SiftStatus::ErrLimit, &msg, None, Some(&hint)) };
        }
        if max_srv > 0 && bytes >= SIFT_MEM_ADMIT_STEP {
            // SAFETY: `sift_shm_mem_admit` is infallible.
            if !unsafe { sift_shm_mem_admit(bytes) } {
                let msg = format!(
                    "{name_str} needs {bytes} bytes, exceeding sift.max_server_memory_usage ({max_srv} kB)"
                );
                // SAFETY: populates error buffer.
                return unsafe {
                    set_err(
                        err,
                        SiftStatus::ErrOom,
                        &msg,
                        None,
                        Some(
                            "Raise sift.max_server_memory_usage or reduce concurrent query memory.",
                        ),
                    )
                };
            }
            credit = bytes;
        }
    } else {
        let growth = if bytes > MAX_ALLOC_SIZE {
            usize::MAX
        } else {
            SIFT_MEM_EXACT_BLOCK.max(maxalign(bytes) + 128)
        };
        // SAFETY: `MemoryContextMemAllocated` is infallible.
        let held = unsafe { sift_r3_host_mcxt_allocated(tr.root_cx, true) };
        if !mem_fits(tr.budget, held, growth) {
            let msg = format!(
                "{name_str} cannot grow by {bytes} bytes with {held} of {} bytes held",
                tr.budget
            );
            let hint = format!("Raise {hint_guc}.");
            // SAFETY: populates error buffer.
            return unsafe { set_err(err, SiftStatus::ErrLimit, &msg, None, Some(&hint)) };
        }
        if max_srv > 0 && held.saturating_add(growth) > tr.admitted_bytes {
            credit = held + growth - tr.admitted_bytes;
            // SAFETY: `sift_shm_mem_admit` is infallible.
            if !unsafe { sift_shm_mem_admit(credit) } {
                let msg = format!("{name_str} exceeds sift.max_server_memory_usage ({max_srv} kB)");
                // SAFETY: populates error buffer.
                return unsafe { set_err(err, SiftStatus::ErrOom, &msg, None, None) };
            }
        }
    }

    // SAFETY: `MemoryContextAllocExtended(..., MCXT_ALLOC_NO_OOM)` returns null on OOM.
    let ptr = unsafe { sift_r3_host_mcxt_alloc_nooom(cx, bytes) };
    if ptr.is_null() {
        // SAFETY: releases credit on OOM.
        unsafe { sift_shm_mem_release(credit) };
        // SAFETY: populates error buffer.
        return unsafe { set_err(err, SiftStatus::ErrOom, "out of memory", None, None) };
    }
    tr.admitted_bytes += credit;
    if tr.owns_cx && tr.admitted_bytes > 0 {
        // SAFETY: `MemoryContextMemAllocated` is infallible.
        let used = unsafe { sift_r3_host_mcxt_allocated(tr.root_cx, true) };
        if used <= tr.admitted_bytes {
            // SAFETY: releases over-admitted bytes.
            unsafe { sift_shm_mem_release(tr.admitted_bytes - used) };
            tr.admitted_bytes = used;
        }
    }
    // SAFETY: `out_ptr` is writable.
    unsafe { *out_ptr = ptr };
    SiftStatus::Ok
}

/// Replaces `sift_mem_rebase` from `src/core/memtrack.c`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_mem_rebase(t: *mut CMemTracker) {
    // SAFETY: `t` is valid; `MemoryContextMemAllocated` is infallible.
    unsafe {
        (*t).base = sift_r3_host_mcxt_allocated((*t).root_cx, true);
    }
}

/// Replaces `sift_mem_end` from `src/core/memtrack.c`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_mem_end(t: *mut CMemTracker) {
    // SAFETY: `t` is valid.
    let tr = unsafe { &mut *t };
    let mut freed = 0usize;
    tr.admit_denied = false;
    if tr.owns_cx && !tr.root_cx.is_null() {
        // SAFETY: deletes owned child context.
        unsafe {
            freed = sift_r3_host_mcxt_allocated(tr.root_cx, true);
            sift_r3_host_mcxt_delete(tr.root_cx);
        }
    }
    if tr.admitted_bytes > 0 {
        // SAFETY: releases admitted server memory.
        unsafe { sift_shm_mem_release(tr.admitted_bytes) };
        tr.admitted_bytes = 0;
    }
    tr.root_cx = core::ptr::null_mut();
    sift_mem_note_freed(freed);
    sift_mem_release_os(freed);
}

/// Replaces `sift_mem_trim_os` from `src/core/memtrack.c`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_mem_trim_os() {
    // SAFETY: `malloc_trim(0)` is safe.
    unsafe { sift_r3_host_malloc_trim() };
    TRIM_ACCUM.with(|c| c.set(0));
    // SAFETY: `mallinfo2` query is safe.
    let floor = unsafe {
        if sift_r3_host_have_mallinfo2() {
            sift_r3_host_heap_free_bytes()
        } else {
            0
        }
    };
    TRIM_FREE_FLOOR.with(|c| c.set(floor));
}

/// Replaces `sift_mem_trim_if_free` from `src/core/memtrack.c`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_mem_trim_if_free(min_free_bytes: usize) {
    // SAFETY: `mallinfo2` query is safe.
    if !unsafe { sift_r3_host_have_mallinfo2() } {
        return;
    }
    // SAFETY: `mallinfo2` query is safe.
    let free_bytes = unsafe { sift_r3_host_heap_free_bytes() };
    let floor = TRIM_FREE_FLOOR.with(Cell::get);
    if free_bytes < floor {
        TRIM_FREE_FLOOR.with(|c| c.set(free_bytes));
        return;
    }
    if free_bytes >= min_free_bytes && free_bytes.saturating_sub(floor) >= min_free_bytes {
        sift_mem_trim_os();
    }
}

/// Replaces `sift_mem_reset_release` from `src/core/memtrack.c`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_mem_reset_release(cx: *mut c_void) {
    // SAFETY: `cx` is a valid `MemoryContext`.
    let freed = unsafe {
        let f = sift_r3_host_mcxt_allocated(cx, true);
        sift_r3_host_mcxt_reset(cx);
        f
    };
    sift_mem_release_os(freed);
}

/// Replaces `sift_mem_delete_release` from `src/core/memtrack.c`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_mem_delete_release(cx: *mut c_void) {
    // SAFETY: `cx` is a valid `MemoryContext`.
    let freed = unsafe {
        let f = sift_r3_host_mcxt_allocated(cx, true);
        sift_r3_host_mcxt_delete(cx);
        f
    };
    sift_mem_release_os(freed);
}

/// Replaces `sift_mem_release_os` from `src/core/memtrack.c`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_mem_release_os(freed_bytes: usize) {
    if freed_bytes == 0 {
        return;
    }
    let maint_bytes = (sift_mem_maint_kb().max(0) as usize) * 1024;
    let peak_thresh = if maint_bytes <= (4usize << 20) {
        256 * 1024
    } else {
        TRIM_PEAK_BYTES.max((16 * 1024 * 1024).min(maint_bytes / 16))
    };
    let accum_thresh = if maint_bytes <= (4usize << 20) {
        peak_thresh * 2
    } else {
        TRIM_ACCUM_BYTES.max(peak_thresh * 2)
    };
    let accum = TRIM_ACCUM.with(|c| {
        let next = c.get().saturating_add(freed_bytes);
        c.set(next);
        next
    });
    if freed_bytes >= peak_thresh || accum >= accum_thresh {
        // SAFETY: `mallinfo2` query is safe.
        if unsafe { sift_r3_host_have_mallinfo2() } {
            if maint_bytes <= (4usize << 20)
                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                || unsafe { sift_r3_host_heap_free_bytes() } >= TRIM_PEAK_BYTES
            {
                sift_mem_trim_os();
            } else {
                TRIM_ACCUM.with(|c| c.set(0));
            }
        } else {
            sift_mem_trim_os();
        }
    }
}

/// Replaces `sift_mem_rss_anon_bytes` from `src/core/memtrack.c`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_mem_rss_anon_bytes() -> u64 {
    #[cfg(target_os = "linux")]
    {
        let Ok(text) = std::fs::read_to_string("/proc/self/status") else {
            return 0;
        };
        for line in text.lines() {
            if let Some(rest) = line.strip_prefix("RssAnon:") {
                let digits = rest.trim_start();
                let mut kb = 0u64;
                for b in digits.bytes() {
                    if b.is_ascii_digit() {
                        kb = kb.saturating_mul(10).saturating_add(u64::from(b - b'0'));
                    } else {
                        break;
                    }
                }
                return kb.saturating_mul(1024);
            }
        }
        0
    }
    #[cfg(not(target_os = "linux"))]
    {
        0
    }
}

/// Replaces `sift_mem_heap_free_bytes` from `src/core/memtrack.c`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_mem_heap_free_bytes() -> usize {
    // SAFETY: `mallinfo2` query is safe.
    unsafe { sift_r3_host_heap_free_bytes() }
}
