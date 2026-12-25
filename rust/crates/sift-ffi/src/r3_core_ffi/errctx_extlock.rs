//! Rust cutover of `src/core/errctx.c`, `src/core/extlock.c`, `src/core/check.c`, and `src/core/subxact.c`.

pub(crate) use crate::r3_core_ffi::crt::runtime::sift_r3_host_rel_lock_id;
pub(crate) use crate::r3_core_ffi::crt::runtime_ext::{
    sift_r3_host_catalog_prime, sift_r3_host_check_dispatch_rel, sift_r3_host_check_is_problem,
    sift_r3_host_check_put_problem_and_free, sift_r3_host_check_rethrow_edata,
    sift_r3_host_check_run_direct, sift_r3_host_check_run_subxact, sift_r3_host_dir_test_unlocked,
    sift_r3_host_errctx_can_lookup, sift_r3_host_errctx_lookup_name, sift_r3_host_errctx_report,
    sift_r3_host_errctx_stack_get, sift_r3_host_errctx_stack_set, sift_r3_host_ext_held,
    sift_r3_host_extend_by_batch, sift_r3_host_extend_zeroed_to_bas, sift_r3_host_lock_rel_ext,
    sift_r3_host_maint_ring, sift_r3_host_pstrdup_in_cur, sift_r3_host_test_disk_full,
    sift_r3_host_unlock_rel_ext,
};
use core::cell::Cell;
use core::ffi::{c_char, c_void};
use sift_abi::{SiftErrBuf, SiftStatus};

use super::{CLockRelId, INVALID_OID, copy_cstr, set_err, sift_r3_host_check_interrupts};

/* ---- errctx.c ---- */

pub const SIFT_ERRCTX_NAME_LEN: usize = 2 * 64 + 2; // 2 * NAMEDATALEN + 2

#[repr(C)]
#[derive(Debug)]
pub struct CErrorContextCallback {
    pub previous: *mut CErrorContextCallback,
    pub callback: Option<unsafe extern "C" fn(*mut c_void)>,
    pub arg: *mut c_void,
}

#[repr(C)]
#[derive(Debug)]
pub struct CErrCtx {
    pub cb: CErrorContextCallback,
    pub relid: u32,
    pub segment: u64,
    pub segmented: bool,
    pub owner: *const c_void,
    pub what: *const c_char,
    pub name: [c_char; SIFT_ERRCTX_NAME_LEN],
}

static WHAT_INDEX: &[u8] = b"index\0";
static WHAT_TABLE: &[u8] = b"table\0";

fn describe_into(relid: u32, buf: &mut [c_char]) -> *const c_char {
    let mut kind: c_char = 0;
    // SAFETY: host helper safely guards catalog lookup with `errctx_can_lookup()`.
    let ok = unsafe {
        sift_r3_host_errctx_can_lookup()
            && sift_r3_host_errctx_lookup_name(relid, &mut kind, buf.as_mut_ptr(), buf.len())
    };
    if !ok {
        let fallback = format!("OID {relid}");
        copy_cstr(buf, &fallback);
    }
    if kind == b'i' as c_char || kind == 0 {
        WHAT_INDEX.as_ptr().cast::<c_char>()
    } else {
        WHAT_TABLE.as_ptr().cast::<c_char>()
    }
}

#[inline(never)]
unsafe fn run_errctx_cb(arg: *mut c_void, _diag_marker: u8) {
    // SAFETY: `arg` points to a live `CErrCtx` on the stack; black_box keeps normal vs diagnostic callbacks distinct under ICF.
    let _ = core::hint::black_box(_diag_marker);
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let ctx = unsafe { &*arg.cast::<CErrCtx>() };
    let mut tmp: [c_char; SIFT_ERRCTX_NAME_LEN] = [0; SIFT_ERRCTX_NAME_LEN];
    let (what, name_ptr) = if ctx.name[0] != 0 {
        (ctx.what, ctx.name.as_ptr())
    } else {
        let w = describe_into(ctx.relid, &mut tmp);
        (w, tmp.as_ptr())
    };
    // SAFETY: `errcontext(...)` in C host formats into PostgreSQL ErrorData.
    unsafe { sift_r3_host_errctx_report(what, name_ptr, ctx.segmented, ctx.segment) };
}

#[inline(never)]
unsafe extern "C" fn errctx_callback(arg: *mut c_void) {
    // SAFETY: `arg` points to a live `CErrCtx`.
    unsafe { run_errctx_cb(arg, 0) };
}

#[inline(never)]
unsafe extern "C" fn errctx_diagnostic_callback(arg: *mut c_void) {
    // SAFETY: `arg` points to a live `CErrCtx`; distinct constant argument prevents LLVM/LLD ICF merging with `errctx_callback`.
    unsafe { run_errctx_cb(arg, 1) };
}

#[inline]
fn is_our_cb(cb: *const CErrorContextCallback) -> (bool, bool) {
    // SAFETY: `cb` is non-null.
    let Some(func) = (unsafe { (*cb).callback }) else {
        return (false, false);
    };
    let normal = core::ptr::fn_addr_eq(func, errctx_callback as unsafe extern "C" fn(*mut c_void));
    let diag = core::ptr::fn_addr_eq(
        func,
        errctx_diagnostic_callback as unsafe extern "C" fn(*mut c_void),
    );
    (normal || diag, diag)
}

/// Fallible Rust core of `sift_errctx_name`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub(crate) unsafe extern "C" fn sift_rs_r3_errctx_name(
    relid: u32,
    out_ptr: *mut *mut c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut tmp: [c_char; SIFT_ERRCTX_NAME_LEN] = [0; SIFT_ERRCTX_NAME_LEN];
    let _ = describe_into(relid, &mut tmp);
    // SAFETY: duplicates into CurrentMemoryContext inside `SIFT_HOST_TRY`.
    let p = unsafe { sift_r3_host_pstrdup_in_cur(tmp.as_ptr(), err) };
    if p.is_null() {
        return SiftStatus::ErrOom;
    }
    // SAFETY: `out_ptr` is writable.
    unsafe { *out_ptr = p };
    SiftStatus::Ok
}

/// Replaces `sift_errctx_push` from `src/core/errctx.c`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_errctx_push(ctx: *mut CErrCtx, relid: u32) {
    // SAFETY: `ctx` is caller stack storage; updates PostgreSQL `error_context_stack`.
    unsafe {
        let prev = sift_r3_host_errctx_stack_get();
        (*ctx).cb = CErrorContextCallback {
            previous: prev,
            callback: Some(errctx_callback),
            arg: ctx.cast::<c_void>(),
        };
        (*ctx).relid = relid;
        (*ctx).segmented = false;
        (*ctx).owner = core::ptr::null();
        (*ctx).name[0] = 0;
        sift_r3_host_errctx_stack_set(&raw mut (*ctx).cb);
    }
}

/// Replaces `sift_errctx_push_diagnostic` from `src/core/errctx.c`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_errctx_push_diagnostic(ctx: *mut CErrCtx, relid: u32) {
    // SAFETY: pushes normal scope then swaps callback to diagnostic marker.
    unsafe {
        sift_errctx_push(ctx, relid);
        (*ctx).cb.callback = Some(errctx_diagnostic_callback);
    }
}

/// Replaces `sift_errctx_scope` from `src/core/errctx.c`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_errctx_scope(relid: *mut u32, diagnostic: *mut bool) -> bool {
    let mut found = false;
    let mut diag = false;
    // SAFETY: walks PostgreSQL `error_context_stack`.
    let mut cb = unsafe { sift_r3_host_errctx_stack_get() };
    while !cb.is_null() {
        let (ours, is_diag) = is_our_cb(cb);
        if ours {
            // SAFETY: `arg` is `CErrCtx` when callback matches ours.
            let ctx = unsafe { &*(*cb).arg.cast::<CErrCtx>() };
            if !found {
                // SAFETY: `relid` is writable.
                unsafe { *relid = ctx.relid };
            }
            found = true;
            diag |= is_diag;
        }
        // SAFETY: advances along valid linked list.
        cb = unsafe { (*cb).previous };
    }
    // SAFETY: `diagnostic` is writable.
    unsafe { *diagnostic = diag };
    found
}

/// Replaces `sift_errctx_freeze` from `src/core/errctx.c`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_errctx_freeze(owner: *const c_void) {
    // SAFETY: walks PostgreSQL `error_context_stack`.
    let mut cb = unsafe { sift_r3_host_errctx_stack_get() };
    while !cb.is_null() {
        let (ours, _) = is_our_cb(cb);
        if ours {
            // SAFETY: `arg` is mutable `CErrCtx`.
            let ctx = unsafe { &mut *(*cb).arg.cast::<CErrCtx>() };
            if ctx.name[0] == 0 {
                ctx.what = describe_into(ctx.relid, &mut ctx.name);
                ctx.owner = owner;
            }
        }
        // SAFETY: advances along linked list.
        cb = unsafe { (*cb).previous };
    }
}

/// Replaces `sift_errctx_frozen_name` from `src/core/errctx.c`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_errctx_frozen_name(relid: u32) -> *const c_char {
    // SAFETY: walks PostgreSQL `error_context_stack`.
    let mut cb = unsafe { sift_r3_host_errctx_stack_get() };
    while !cb.is_null() {
        let (ours, _) = is_our_cb(cb);
        if ours {
            // SAFETY: `arg` is `CErrCtx`.
            let ctx = unsafe { &*(*cb).arg.cast::<CErrCtx>() };
            if ctx.name[0] != 0 && ctx.relid == relid {
                return ctx.name.as_ptr();
            }
        }
        // SAFETY: advances along linked list.
        cb = unsafe { (*cb).previous };
    }
    core::ptr::null()
}

/// Replaces `sift_errctx_thaw` from `src/core/errctx.c`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_errctx_thaw(owner: *const c_void) {
    // SAFETY: walks PostgreSQL `error_context_stack`.
    let mut cb = unsafe { sift_r3_host_errctx_stack_get() };
    while !cb.is_null() {
        let (ours, _) = is_our_cb(cb);
        if ours {
            // SAFETY: `arg` is mutable `CErrCtx`.
            let ctx = unsafe { &mut *(*cb).arg.cast::<CErrCtx>() };
            if ctx.owner == owner {
                ctx.name[0] = 0;
                ctx.owner = core::ptr::null();
            }
        }
        // SAFETY: advances along linked list.
        cb = unsafe { (*cb).previous };
    }
}

/// Replaces `sift_errctx_pop` from `src/core/errctx.c`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_errctx_pop(ctx: *mut CErrCtx) {
    // SAFETY: restores `error_context_stack` to `ctx->cb.previous`.
    unsafe {
        debug_assert_eq!(sift_r3_host_errctx_stack_get(), &raw mut (*ctx).cb);
        sift_r3_host_errctx_stack_set((*ctx).cb.previous);
    }
}

/* ---- extlock.c ---- */

thread_local! {
    static LAST_EXTENSION: Cell<CLockRelId> = const {
        Cell::new(CLockRelId { rel_id: 0, db_id: 0 })
    };
}

static EXTEND_OWNER_MARKER: u8 = 0;

/// Fallible Rust core of `sift_extension_prepare`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub(crate) unsafe extern "C" fn sift_rs_r3_extension_prepare(
    rel: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: freezes errctx scopes and primes `sift_catalog()`.
    unsafe {
        sift_errctx_freeze(rel);
        sift_r3_host_catalog_prime(err)
    }
}

/// Fallible Rust core of `sift_extension_lock`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub(crate) unsafe extern "C" fn sift_rs_r3_extension_lock(
    rel: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: prepares then acquires relation extension lock inside `SIFT_HOST_TRY`.
    st_try!(unsafe { sift_rs_r3_extension_prepare(rel, err) });
    // SAFETY: acquires relation extension lock.
    st_try!(unsafe { sift_r3_host_lock_rel_ext(rel, err) });
    // SAFETY: reads `rel->rd_lockInfo.lockRelId`.
    let lr = unsafe { sift_r3_host_rel_lock_id(rel) };
    LAST_EXTENSION.with(|c| c.set(lr));
    SiftStatus::Ok
}

/// Replaces `sift_extension_held` from `src/core/extlock.c`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub(crate) unsafe fn sift_extension_held(rel: *mut c_void) -> bool {
    // SAFETY: `LockHeldByMe` is infallible.
    unsafe { sift_r3_host_ext_held(sift_r3_host_rel_lock_id(rel)) }
}

/// Replaces `sift_extension_any_held` from `src/core/extlock.c`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_extension_any_held() -> bool {
    let last = LAST_EXTENSION.with(Cell::get);
    // SAFETY: `LockHeldByMe` is infallible.
    last.rel_id != INVALID_OID && unsafe { sift_r3_host_ext_held(last) }
}

/// Replaces `sift_extension_unlock` from `src/core/extlock.c`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_extension_unlock(rel: *mut c_void) {
    // SAFETY: releases extension lock, thaws errctx, runs test hook.
    unsafe {
        sift_r3_host_unlock_rel_ext(rel);
        sift_errctx_thaw(rel);
        sift_r3_host_dir_test_unlocked();
    }
}

/// Replaces `sift_extension_release` from `src/core/extlock.c`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_extension_release(rel: *mut c_void) {
    // SAFETY: checks whether held and either unlocks or thaws.
    unsafe {
        if sift_extension_held(rel) {
            sift_extension_unlock(rel);
        } else {
            sift_errctx_thaw(rel);
        }
    }
}

/// Fallible Rust core of `sift_extend_zeroed_to_bas`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub(crate) unsafe extern "C" fn sift_rs_r3_extend_zeroed_to_bas(
    rel: *mut c_void,
    nblocks: u32,
    bas: *mut c_void,
    out_buf: *mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: checks test disk-full knob inside `SIFT_HOST_TRY`.
    st_try!(unsafe { sift_r3_host_test_disk_full(nblocks, err) });
    let owner = (&raw const EXTEND_OWNER_MARKER).cast::<c_void>();
    // SAFETY: freezes errctx around `ExtendBufferedRelTo`, always thaws on exit.
    unsafe { sift_errctx_freeze(owner) };
    // SAFETY: `ExtendBufferedRelTo` wrapped in `SIFT_HOST_TRY`.
    let st = unsafe { sift_r3_host_extend_zeroed_to_bas(rel, nblocks, bas, out_buf, err) };
    // SAFETY: always thaws errctx.
    unsafe { sift_errctx_thaw(owner) };
    st
}

/// Fallible Rust core of `sift_extend_zeroed_to`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub(crate) unsafe extern "C" fn sift_rs_r3_extend_zeroed_to(
    rel: *mut c_void,
    nblocks: u32,
    out_buf: *mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: uses `sift_maint_ring` as buffer access strategy.
    unsafe {
        let bas = sift_r3_host_maint_ring();
        sift_rs_r3_extend_zeroed_to_bas(rel, nblocks, bas, out_buf, err)
    }
}

/// Fallible Rust core of `sift_extend_zeroed_locked_to`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub(crate) unsafe extern "C" fn sift_rs_r3_extend_zeroed_locked_to(
    rel: *mut c_void,
    mut eof: u32,
    nblocks: u32,
    out_eof: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: checks test disk-full knob.
    st_try!(unsafe { sift_r3_host_test_disk_full(nblocks, err) });
    while eof < nblocks {
        let want = (nblocks - eof).min(64);
        let mut got = 0u32;
        // SAFETY: `ExtendBufferedRelBy` + `ReleaseBuffer` wrapped in `SIFT_HOST_TRY`.
        st_try!(unsafe { sift_r3_host_extend_by_batch(rel, want, &mut got, err) });
        eof += got;
    }
    // SAFETY: `out_eof` is writable.
    unsafe { *out_eof = eof };
    SiftStatus::Ok
}

/* ---- check.c & subxact.c ---- */

#[repr(C)]
#[derive(Debug)]
pub struct CCheck {
    pub relid: u32,
    pub rows: *mut c_void,
    pub desc: *mut c_void,
    pub max_problems: i32,
    pub nproblems: i32,
    pub cx: *mut c_void,
}

pub type CCheckStepFn = unsafe extern "C" fn(*mut c_void);

/// Fallible Rust core of `sift_check_step`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub(crate) unsafe extern "C" fn sift_rs_r3_check_step(
    ck: *mut CCheck,
    segment: u64,
    step: CCheckStepFn,
    arg: *mut c_void,
    out_ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: checks interrupts inside `SIFT_HOST_TRY`.
    st_try!(unsafe { sift_r3_host_check_interrupts(err) });
    if ck.is_null() {
        // SAFETY: runs step directly inside `SIFT_HOST_TRY`.
        let st = unsafe { sift_r3_host_check_run_direct(step, arg, err) };
        if st == SiftStatus::Ok {
            // SAFETY: `out_ok` is writable.
            unsafe { *out_ok = true };
        }
        return st;
    }
    // SAFETY: `ck` is non-null.
    let c = unsafe { &mut *ck };
    if c.nproblems >= c.max_problems {
        // SAFETY: `out_ok` is writable.
        unsafe { *out_ok = false };
        return SiftStatus::Ok;
    }
    let mut edata: *mut c_void = core::ptr::null_mut();
    let mut sqlerrcode: i32 = 0;
    // SAFETY: runs step inside internal subtransaction.
    st_try!(unsafe {
        sift_r3_host_check_run_subxact(step, arg, c.cx, &mut edata, &mut sqlerrcode, err)
    });
    if edata.is_null() {
        // SAFETY: `out_ok` is writable.
        unsafe { *out_ok = true };
        return SiftStatus::Ok;
    }
    // SAFETY: classifies SQLSTATE.
    if !unsafe { sift_r3_host_check_is_problem(sqlerrcode) } {
        // SAFETY: stashes/rethrows non-corruption ErrorData via `SIFT_HOST_TRY`.
        return unsafe { sift_r3_host_check_rethrow_edata(edata, err) };
    }
    // SAFETY: appends problem row to tuplestore and frees `edata`.
    st_try!(unsafe { sift_r3_host_check_put_problem_and_free(ck, segment, edata, err) });
    c.nproblems += 1;
    // SAFETY: `out_ok` is writable.
    unsafe { *out_ok = false };
    SiftStatus::Ok
}

/// Fallible Rust core of `sift_check_relation`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub(crate) unsafe extern "C" fn sift_rs_r3_check_relation(
    ck: *mut CCheck,
    relid: u32,
    heapallindexed: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: dispatches to table / derived / col / bm25 verifier inside `SIFT_HOST_TRY`.
    unsafe { sift_r3_host_check_dispatch_rel(ck, relid, heapallindexed, err) }
}

/// Validates `max_problems` parameter for `sift_check_one`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub(crate) unsafe extern "C" fn sift_rs_r3_check_validate_max(
    max_problems: i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if max_problems < 1 {
        // SAFETY: populates error buffer.
        return unsafe {
            set_err(
                err,
                SiftStatus::ErrInvalidParam,
                "max_problems must be at least 1",
                None,
                None,
            )
        };
    }
    SiftStatus::Ok
}
