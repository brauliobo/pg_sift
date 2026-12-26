//! Typed `SIFT_HOST_TRY` Rust wrappers over PG leaf primitives.

pub(crate) use crate::agg::exec::abi::externs::*;
pub(crate) use crate::agg::exec::abi::inline::*;
pub(crate) use crate::agg::exec::abi::pg_sys::*;
use crate::agg::exec::abi::{par::*, win_topn::*};
use crate::guard::host_try;
use crate::pg::externs::CurrentMemoryContext;
use crate::pg::externs::MemoryContextAllocExtended;
use crate::pg::externs::MyProcPid;
use crate::pg::externs::ParallelWorkerNumber;
use core::ffi::{CStr, c_char, c_void};
use core::mem::MaybeUninit;
use core::ptr;
use sift_abi::HostMemCtx;
use sift_host::SiftError;

pub(crate) use sift_abi::pg::{BLCKSZ, PG_MAX_ALLOC_SIZE};

/* ---- Core SIFT_HOST_TRY execution wrapper ---- */

/// Executes a closure (capturing ONLY `Copy` pointers/scalars — ZERO `Drop` locals!)
/// inside C `sift_pwt_try_call` (`SIFT_HOST_TRY`/`SIFT_HOST_CATCH`), turning any PG
/// `ereport(ERROR)` into `Err(SiftError)` with zero `longjmp` across live Rust `Drop` frames.
#[inline]
pub(crate) unsafe fn c_try<T, F: FnOnce() -> T>(f: F) -> Result<T, SiftError> {
    struct Ctx<T, F> {
        f: *mut Option<F>,
        out: *mut MaybeUninit<T>,
    }
    unsafe extern "C" fn tramp<T, F: FnOnce() -> T>(p: *mut c_void) {
        // SAFETY: `p` points to live stack `Ctx`; `func` has zero Drop glue across the C call.
        unsafe {
            let ctx = &mut *p.cast::<Ctx<T, F>>();
            if let Some(func) = (*ctx.f).take() {
                (*ctx.out).write(func());
            }
        }
    }
    let mut slot = Some(f);
    let mut out = MaybeUninit::<T>::uninit();
    let mut ctx = Ctx {
        f: &raw mut slot,
        out: &raw mut out,
    };
    host_try(|eb| {
        // SAFETY: `sift_pwt_try_call` wraps `tramp` in `SIFT_HOST_TRY`/`SIFT_HOST_CATCH`.
        unsafe { sift_pwt_try_call(tramp::<T, F>, (&raw mut ctx).cast(), eb) }
    })?;
    // SAFETY: `tramp` ran to completion and wrote `out`.
    Ok(unsafe { out.assume_init() })
}

#[inline]
pub(crate) fn pg_op(op: u32, args: &[u64]) -> Result<[u64; 8], SiftError> {
    let mut a = [0u64; 8];
    let n = args.len().min(8);
    a[..n].copy_from_slice(&args[..n]);
    let mut r = [0u64; 8];
    if op == 13 && a[0] >= 1 {
        r[0] = u64::from(unsafe {
            if a[0] == 1 {
                sift_collate_is_c(a[1] as u32)
            } else {
                sift_collation_deterministic(a[1] as u32)
            }
        });
        return Ok(r);
    }
    host_try(|eb| {
        // SAFETY: `sift_pwt_pg_op` reads `a[..8]` and writes `r[..8]` under `SIFT_HOST_TRY`.
        unsafe { sift_pwt_pg_op(op, a.as_ptr(), r.as_mut_ptr(), eb) }
    })?;
    Ok(r)
}

#[inline]
pub(crate) fn plan_op(op: u32, args: &[u64]) -> Result<[u64; 8], SiftError> {
    let mut a = [0u64; 8];
    let n = args.len().min(8);
    a[..n].copy_from_slice(&args[..n]);
    let mut r = [0u64; 8];
    host_try(|eb| {
        // SAFETY: `sift_pwt_plan_op` reads `a[..8]` and writes `r[..8]` under `SIFT_HOST_TRY`.
        unsafe { sift_pwt_plan_op(op, a.as_ptr(), r.as_mut_ptr(), eb) }
    })?;
    Ok(r)
}

#[inline]
pub(crate) fn fast(op: u32, a0: u64, a1: u64, a2: u64) -> u64 {
    // SAFETY: `sift_pwt_fast` only performs infallible PG reads/macros.
    unsafe { sift_pwt_fast(op, a0, a1, a2) }
}

/* ---- High-level safe-ish PG leaf helpers ---- */

#[inline]
pub(crate) fn p_u64<T>(p: *const T) -> u64 {
    p as usize as u64
}

#[inline]
pub(crate) fn u64_p<T>(v: u64) -> *mut T {
    v as usize as *mut T
}

/// Loads a typed C function pointer `F` from a raw non-null `*const c_void`.
#[inline]
pub(crate) unsafe fn fn_ptr<F: Copy>(p: *const c_void) -> F {
    debug_assert_eq!(
        core::mem::size_of::<F>(),
        core::mem::size_of::<*const c_void>()
    );
    // SAFETY: caller guarantees `p` is a valid non-null C function pointer matching `F`.
    unsafe { ptr::read((&raw const p).cast::<F>()) }
}

#[inline]
pub(crate) fn mcxt_cur() -> *mut HostMemCtx {
    // SAFETY: reads PG `CurrentMemoryContext`.
    unsafe { CurrentMemoryContext.cast() }
}

#[inline]
pub(crate) fn mcxt_switch(cx: *mut HostMemCtx) -> *mut HostMemCtx {
    // SAFETY: updates PG `CurrentMemoryContext`.
    unsafe {
        let old = CurrentMemoryContext;
        CurrentMemoryContext = cx.cast();
        old.cast()
    }
}

#[inline]
pub(crate) fn mcxt_parent(cx: *mut HostMemCtx) -> *mut HostMemCtx {
    u64_p(fast(1, p_u64(cx), 0, 0))
}

#[inline]
pub(crate) fn mcxt_chunk_cx(p: *const c_void) -> *mut HostMemCtx {
    u64_p(fast(2, p_u64(p), 0, 0))
}

#[inline]
pub(crate) fn is_parallel_worker() -> bool {
    // SAFETY: reads PG `ParallelWorkerNumber`.
    unsafe { ParallelWorkerNumber >= 0 }
}

#[inline]
pub(crate) fn par_worker_num() -> i32 {
    // SAFETY: reads PG `ParallelWorkerNumber`.
    unsafe { ParallelWorkerNumber }
}

#[inline]
pub(crate) fn my_proc_pid() -> i32 {
    // SAFETY: reads PG `MyProcPid`.
    unsafe { MyProcPid }
}

#[inline]
pub(crate) fn phase_visit(idx: u64) {
    fast(5, idx, 0, 0);
}

#[inline]
pub(crate) fn check_interrupts() -> Result<(), SiftError> {
    host_try(|eb| {
        // SAFETY: `sift_host_check_interrupts` wraps `CHECK_FOR_INTERRUPTS` in `SIFT_HOST_TRY`.
        unsafe { crate::c_host::sift_host_check_interrupts(eb) }
    })
}

#[inline]
pub(crate) fn palloc(sz: usize) -> Result<*mut c_void, SiftError> {
    let cx = mcxt_cur();
    // SAFETY: `MemoryContextAlloc` runs under `c_try`.
    unsafe { c_try(|| MemoryContextAlloc(cx, sz)) }
}

#[inline]
pub(crate) fn palloc0(sz: usize) -> Result<*mut c_void, SiftError> {
    let cx = mcxt_cur();
    // SAFETY: `MemoryContextAllocZero` runs under `c_try`.
    unsafe { c_try(|| MemoryContextAllocZero(cx, sz)) }
}

#[inline]
pub(crate) fn mcxt_alloc(cx: *mut HostMemCtx, sz: usize) -> Result<*mut c_void, SiftError> {
    // SAFETY: `MemoryContextAlloc` runs under `c_try`.
    unsafe { c_try(|| MemoryContextAlloc(cx, sz)) }
}

#[inline]
pub(crate) fn mcxt_alloc0(cx: *mut HostMemCtx, sz: usize) -> Result<*mut c_void, SiftError> {
    // SAFETY: `MemoryContextAllocZero` runs under `c_try`.
    unsafe { c_try(|| MemoryContextAllocZero(cx, sz)) }
}

#[inline]
pub(crate) fn mcxt_alloc_aligned(
    cx: *mut HostMemCtx,
    sz: usize,
    al: usize,
    zero: bool,
) -> Result<*mut c_void, SiftError> {
    let fl = if zero { 4 } else { 0 };
    // SAFETY: `MemoryContextAllocAligned` runs under `c_try`.
    unsafe { c_try(|| MemoryContextAllocAligned(cx, sz, al, fl)) }
}

#[inline]
pub(crate) fn mcxt_alloc_huge(
    cx: *mut HostMemCtx,
    sz: usize,
    zero: bool,
) -> Result<*mut c_void, SiftError> {
    let fl = 1 | if zero { 4 } else { 0 };
    // SAFETY: `MemoryContextAllocExtended` runs under `c_try`.
    unsafe { c_try(|| MemoryContextAllocExtended(cx.cast(), sz, fl)) }
}

#[inline]
pub(crate) fn mcxt_create_small(
    parent: *mut HostMemCtx,
    name: &CStr,
) -> Result<*mut HostMemCtx, SiftError> {
    // SAFETY: `AllocSetContextCreateInternal` with PG `ALLOCSET_SMALL_SIZES` (0, 1024, 8192).
    unsafe { c_try(|| AllocSetContextCreateInternal(parent, name.as_ptr(), 0, 1024, 8192)) }
}

#[inline]
pub(crate) fn elog_str(level: i32, msg: &str) -> Result<(), SiftError> {
    let c = std::ffi::CString::new(msg).unwrap_or_default();
    let _ = pg_op(0, &[level as u64, p_u64(c.as_ptr())])?;
    Ok(())
}

#[inline]
pub(crate) fn ereport_err(
    ec_kind: u64,
    msg: &str,
    detail: Option<&str>,
    hint: Option<&str>,
) -> SiftError {
    let cm = std::ffi::CString::new(msg).unwrap_or_default();
    let cd = detail.and_then(|s| std::ffi::CString::new(s).ok());
    let ch = hint.and_then(|s| std::ffi::CString::new(s).ok());
    match pg_op(
        1,
        &[
            ec_kind,
            p_u64(cm.as_ptr()),
            cd.as_ref().map_or(0, |s| p_u64(s.as_ptr())),
            ch.as_ref().map_or(0, |s| p_u64(s.as_ptr())),
        ],
    ) {
        Err(e) => e,
        Ok(_) => SiftError::Invariant {
            msg: msg.to_owned(),
        },
    }
}

#[inline]
pub(crate) fn invariant_check(cond: bool, msg: &str) -> Result<(), SiftError> {
    if cond {
        return Ok(());
    }
    let cm = std::ffi::CString::new(msg).unwrap_or_default();
    let _ = pg_op(2, &[p_u64(cm.as_ptr())])?;
    Err(SiftError::Invariant {
        msg: msg.to_owned(),
    })
}

#[inline]
pub(crate) fn list_len(l: *const c_void) -> i32 {
    fast(7, p_u64(l), 0, 0) as i32
}

#[inline]
pub(crate) fn list_nth_ptr(l: *const c_void, i: i32) -> *mut c_void {
    u64_p(fast(8, p_u64(l), i as u64, 0))
}

#[inline]
pub(crate) fn list_nth_i32(l: *const c_void, i: i32) -> i32 {
    fast(9, p_u64(l), i as u64, 0) as i32
}

#[inline]
pub(crate) fn node_tag(n: *const c_void) -> u64 {
    fast(10, p_u64(n), 0, 0)
}

#[inline]
pub(crate) fn node_fields(kind: u32, p: *const c_void) -> Result<[u64; 8], SiftError> {
    plan_op(0, &[u64::from(kind), p_u64(p)])
}

#[inline]
pub(crate) fn cstr_from_ptr<'a>(p: *const c_char) -> &'a str {
    if p.is_null() {
        ""
    } else {
        // SAFETY: `p` is a valid NUL-terminated C string from PG.
        unsafe { CStr::from_ptr(p).to_str().unwrap_or("") }
    }
}

#[inline]
pub(crate) fn test_phase_gate() -> i32 {
    #[cfg(feature = "testing")]
    {
        // SAFETY: reads PG GUC `sift_test_phase_gate`.
        unsafe { sift_test_phase_gate }
    }
    #[cfg(not(feature = "testing"))]
    {
        0
    }
}

#[inline]
pub(crate) unsafe fn mcxt_alloc_zeroed<T>(cx: *mut HostMemCtx) -> Result<*mut T, SiftError> {
    Ok(mcxt_alloc_aligned(
        cx,
        core::mem::size_of::<T>(),
        core::mem::align_of::<T>(),
        true,
    )?
    .cast::<T>())
}

#[inline]
pub(crate) fn methods_ptr(kind: u64) -> *const c_void {
    u64_p(fast(15, kind, 0, 0))
}

#[inline]
pub(crate) fn pg_type_len_byval(typid: u32) -> Result<(i16, bool), SiftError> {
    let mut tl: i16 = 0;
    let mut bv = false;
    // SAFETY: `get_typlenbyval` runs under `c_try`.
    unsafe { c_try(|| get_typlenbyval(typid, &raw mut tl, &raw mut bv)) }?;
    Ok((tl, bv))
}

#[inline]
pub(crate) fn alloc_null_safe_cstr(s: &str) -> Result<*mut c_char, SiftError> {
    let cs = std::ffi::CString::new(s).unwrap_or_default();
    // SAFETY: `pstrdup` runs under `c_try`.
    unsafe { c_try(|| pstrdup(cs.as_ptr())) }
}

/// Runs a `Result<T, SiftError>` body inside `pg_rs_call` + `run_ffi`, guaranteeing
/// zero live `Drop` locals across `sift_pg_raise_status`.
#[inline]
pub(crate) unsafe fn pwt_pg_entry<T: Default>(f: impl FnOnce() -> Result<T, SiftError>) -> T {
    let mut out = T::default();
    // SAFETY: `pg_rs_call` + `run_ffi` drop all Rust locals before raising PG ERROR.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call(ptr::null_mut(), |eb| {
            crate::guard::run_ffi(eb, || {
                out = f()?;
                Ok(())
            })
        });
    }
    out
}

/// Dummy signature anchor for `sift_agg_arm_refused_by` string-name variant used by window_node.
pub(crate) fn _keep_imports() -> usize {
    core::mem::size_of::<CSiftAggParNode>()
        + core::mem::size_of::<CSiftAggParDsmHdr>()
        + core::mem::size_of::<CSiftAggScanSrc>()
        + core::mem::size_of::<CSiftF2Bound>()
        + core::mem::size_of::<CSiftMorsel>()
        + core::mem::size_of::<CSiftParPartHdr>()
        + core::mem::size_of::<CSiftParPlan>()
        + core::mem::size_of::<CSiftSpoolArena>()
        + core::mem::size_of::<CSiftAggTopNSource>()
}
