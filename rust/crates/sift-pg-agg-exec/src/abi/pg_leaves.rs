//! Typed `SIFT_HOST_TRY` Rust wrappers over PG leaf primitives.

pub use crate::abi::externs::*;
pub use crate::abi::inline::*;

pub use crate::abi::pg_sys::*;

use crate::guard::host_try;
use crate::pg::externs::CurrentMemoryContext;
use crate::pg::externs::MyProcPid;
use crate::pg::externs::ParallelWorkerNumber;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::MaybeUninit;
use core::ptr;
use sift_abi::HostMemCtx;
use sift_host::SiftError;
use sift_pg_base::sys as pg;

pub use sift_abi::pg::{BLCKSZ, PG_MAX_ALLOC_SIZE};

/* ---- Core SIFT_HOST_TRY execution wrapper ---- */

/// Executes a closure (capturing ONLY `Copy` pointers/scalars — ZERO `Drop` locals!)
/// inside C `sift_pwt_try_call` (`SIFT_HOST_TRY`/`SIFT_HOST_CATCH`), turning any PG
/// `ereport(ERROR)` into `Err(SiftError)` with zero `longjmp` across live Rust `Drop` frames.
#[inline]
pub unsafe fn c_try<T, F: FnOnce() -> T>(f: F) -> Result<T, SiftError> {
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
pub fn pg_op(op: u32, args: &[u64]) -> Result<[u64; 8], SiftError> {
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
    let p = |i: usize| a[i] as *mut c_void;
    unsafe {
        match (op, a[0]) {
            (0, _) => c_try(|| sift_pwt_log(a[0] as c_int, p(1).cast()))?,
            (1, _) => {
                c_try(|| sift_pwt_error(a[0] as c_int, p(1).cast(), p(2).cast(), p(3).cast()))?
            }
            (2, _) => c_try(|| sift_pwt_invariant(p(0).cast()))?,
            (3, 0) => c_try(|| sift_pwt_chunk(p(1), a[2] as usize))?,
            (3, 1) => c_try(|| sift_pwt_keys(p(1), a[2] as c_int))?,
            (3, 2) => r[0] = sift_pwt_usage_size() as u64,
            (3, 3) => sift_pwt_end(p(1)),
            (3, 4) => sift_pwt_accum(p(1), a[2] as usize),
            (4, _) => c_try(|| {
                sift_pwt_type(
                    a[0] as u32,
                    a[1] as c_int,
                    p(2),
                    p(3),
                    a[4] != 0,
                    r.as_mut_ptr(),
                )
            })?,
            (5, 0) => r[0] = c_try(|| sift_pwt_bytes(p(1), a[2] as usize))?,
            (5, 1) => c_try(|| sift_pwt_unpack(a[1], r.as_mut_ptr()))?,
            (6, 0) => c_try(|| sift_pwt_copy(p(1), p(2)))?,
            (6, 1) => r[0] = c_try(|| sift_pwt_minimal(p(1)))? as u64,
            (6, 2) => c_try(|| sift_pwt_attribute(p(1), a[2] as c_int, r.as_mut_ptr()))?,
            (6, 3) => c_try(|| sift_pwt_deform(p(1)))?,
            (7, _) if a[6] == 0 => {
                r[0] = c_try(|| sift_pwt_fetch(p(0), p(1).cast(), a[2], p(3).cast()))? as u64
            }
            (7, _) if a[6] == 2 => {
                r[0] = c_try(|| sift_pwt_index_fetch(p(0), p(1).cast(), a[2], p(3).cast()))? as u64
            }
            (7, _) if a[6] == 3 => c_try(|| sift_pwt_release(p(1), p(4)))?,
            (7, _) => {
                r[0] = c_try(|| {
                    sift_pwt_buffer_fetch(p(0), p(1).cast(), a[2], p(3).cast(), p(4), p(5))
                })? as u64
            }
            (8, 0) => c_try(|| sift_pwt_statistic(a[1] as u32, a[2] as c_int, r.as_mut_ptr()))?,
            (8, 1) => r[0] = c_try(|| sift_pwt_index_att(a[1] as u32, a[2] as c_int))? as u64,
            (8, 2) => r[0] = c_try(|| sift_pwt_combinable(p(1)))? as u64,
            (9, _) => sift_pwt_search(p(0), a[1] as c_int, p(2)),
            (10, _) if a[2] == 0 => {
                c_try(|| sift_pwt_key_read(p(0), a[1] as c_int, r.as_mut_ptr()))?
            }
            (10, _) => sift_pwt_key_set(p(0), a[1] as c_int, a[3], a[4] != 0),
            (11, _) => c_try(|| sift_pwt_rescan(p(0)))?,
            (12, _) => c_try(|| sift_pwt_progress(p(0), a[1]))?,
            (13, 0) => c_try(|| sift_pwt_finalize(p(1)))?,
            _ => {
                return Err(SiftError::Invariant {
                    msg: format!("unknown executor operation {op}"),
                });
            }
        }
    }
    Ok(r)
}

#[inline]
pub fn plan_op(op: u32, args: &[u64]) -> Result<[u64; 8], SiftError> {
    let mut a = [0u64; 8];
    let n = args.len().min(8);
    a[..n].copy_from_slice(&args[..n]);
    let mut r = [0u64; 8];
    let p = |i: usize| a[i] as *mut c_void;
    let d = |i: usize| f64::from_bits(a[i]);
    unsafe {
        match (op, a[0]) {
            (0, kind) => return node_fields(kind as u32, p(1)),
            (1, _) => c_try(|| sift_plan_param(p(0), a[1] as c_int, r.as_mut_ptr()))?,
            (2, _) => c_try(|| {
                sift_plan_rte(
                    p(0).cast(),
                    p(1).cast(),
                    a[2] as u32,
                    a[3] as c_int,
                    r.as_mut_ptr(),
                )
            })?,
            (3, _) => c_try(|| sift_plan_distinct(p(0).cast(), p(1), r.as_mut_ptr()))?,
            (4, _) => r[0] = c_try(|| sift_plan_qual_cost(p(0), p(1).cast()))?.to_bits(),
            (5, 0) => sift_plan_price(p(1), d(2), d(3)),
            (5, 1) => r[0] = p_u64(c_try(|| sift_plan_copy(p(1)))?),
            (5, 2) => sift_plan_parallel(p(1), a[2] as c_int, d(3), d(4), p(5), p(6)),
            (5, 3) => sift_plan_keys(p(1), p(2)),
            (5, 4) => c_try(|| sift_plan_limit(p(1), p(2), p(3), p(4)))?,
            (6, _) => {
                r[0] = i64::from(sift_plan_width(
                    p(0).cast(),
                    a[1] as u32,
                    a[2] as i16,
                    a[3] as i32,
                )) as u64
            }
            (7, _) => r[0] = c_try(|| sift_plan_index_cost(p(0).cast(), p(1)))?.to_bits(),
            (8, _) => r[0] = p_u64(c_try(|| sift_plan_init(p(0), p(1).cast()))?),
            (9, 0) => r[0] = p_u64(c_try(|| sift_plan_nulltest(p(1), p(2)))?),
            (9, 1) => r[0] = p_u64(c_try(|| sift_plan_operator(p(1), p(2), a[3] as u32, p(4)))?),
            (9, 2) => r[0] = p_u64(c_try(|| sift_plan_array(p(1), p(2), p(4)))?),
            (10, _) => c_try(|| sift_plan_eval(p(0), p(1), r.as_mut_ptr()))?,
            (11, 0) => c_try(|| sift_plan_reset(p(1)))?,
            (11, 1) => sift_plan_slot(p(1), p(2).cast()),
            (11, _) => r[0] = p_u64(c_try(|| sift_plan_row(p(1), p(2), p(3)))?),
            (12, 0) => {
                c_try(|| sift_plan_source_cost(p(1).cast(), p(2), p(3), p(4), r.as_mut_ptr()))?
            }
            (12, _) => c_try(|| {
                sift_plan_sort_cost(
                    p(1).cast(),
                    d(2),
                    d(3),
                    a[4] as c_int,
                    a[5] as c_int,
                    d(6),
                    r.as_mut_ptr(),
                )
            })?,
            _ => {
                return Err(SiftError::Invariant {
                    msg: format!("unknown planner operation {op}"),
                });
            }
        }
    }
    Ok(r)
}

#[inline]
pub fn fast(op: u32, a0: u64, a1: u64, a2: u64) -> u64 {
    // SAFETY: Each caller supplies the live PG objects for its operation.
    let (p0, p1, p2) = (a0 as *mut c_void, a1 as *mut c_void, a2 as *mut c_void);
    unsafe {
        match op {
            1 => sift_fast_parent(p0),
            2 => sift_fast_owner(p0),
            3 if a0 == 0 => sift_fast_lock_init(p1),
            3 if a0 == 1 => sift_fast_lock_acquire(p1),
            3 => sift_fast_lock_release(p1),
            4 => sift_fast_barrier(),
            5 => sift_fast_phase(a0),
            6 if a1 == 0 => sift_fast_clear(p0),
            6 => sift_fast_store(p0.cast()),
            7 => sift_fast_length(p0),
            8 => sift_fast_item(p0, a1),
            9 => sift_fast_integer(p0, a1),
            10 if a1 == 1 => sift_fast_window_tag(a0),
            10 => sift_fast_tag(p0),
            11 if a1 == 0 => sift_fast_mvcc(p0.cast()),
            11 => sift_fast_disabled(p0),
            12 => sift_fast_size(p0),
            13 => sift_fast_string(p0),
            14 => sift_fast_natts(p0),
            15 if a0 == 0 => sift_fast_window_path(),
            15 if a0 == 1 => sift_fast_window_plan(),
            15 if a0 == 2 => sift_fast_topn_path(),
            15 if a0 == 3 => sift_fast_topn_plan(),
            15 => sift_fast_plan_state(p1),
            16 if a1 == 0 => sift_fast_state(p0),
            16 => sift_fast_set_state(p0, p2),
            17 => sift_fast_tuple(p0, p1),
            18 => sift_fast_scan(p0, p1),
            19 => sift_fast_flags(p0),
            21 => sift_fast_relation(p0, p1),
            22 => sift_fast_workers(p0, p1),
            23 => sift_fast_worker(p0, a1),
            24 => sift_fast_estate(p0, p1),
            20 if a1 == 1 => sift_fast_budget_join(p0, a2),
            20 if a1 == 2 => sift_fast_budget_leave(p0, a2),
            20 if a1 == 3 => sift_fast_budget_close(p0, a2),
            20 => sift_fast_grant(p0),
            _ => unreachable!(),
        }
    }
}

/* ---- High-level safe-ish PG leaf helpers ---- */

#[inline]
pub fn p_u64<T>(p: *const T) -> u64 {
    p as usize as u64
}

#[inline]
pub fn u64_p<T>(v: u64) -> *mut T {
    v as usize as *mut T
}

/// Loads a typed C function pointer `F` from a raw non-null `*const c_void`.
#[inline]
pub unsafe fn fn_ptr<F: Copy>(p: *const c_void) -> F {
    debug_assert_eq!(
        core::mem::size_of::<F>(),
        core::mem::size_of::<*const c_void>()
    );
    // SAFETY: caller guarantees `p` is a valid non-null C function pointer matching `F`.
    unsafe { ptr::read((&raw const p).cast::<F>()) }
}

#[inline]
pub fn mcxt_cur() -> *mut HostMemCtx {
    // SAFETY: reads PG `CurrentMemoryContext`.
    unsafe { CurrentMemoryContext }
}

#[inline]
pub fn mcxt_switch(cx: *mut HostMemCtx) -> *mut HostMemCtx {
    // SAFETY: updates PG `CurrentMemoryContext`.
    unsafe {
        let old = CurrentMemoryContext;
        CurrentMemoryContext = cx;
        old
    }
}

#[inline]
pub fn mcxt_parent(cx: *mut HostMemCtx) -> *mut HostMemCtx {
    u64_p(fast(1, p_u64(cx), 0, 0))
}

#[inline]
pub fn mcxt_chunk_cx(p: *const c_void) -> *mut HostMemCtx {
    u64_p(fast(2, p_u64(p), 0, 0))
}

#[inline]
pub fn is_parallel_worker() -> bool {
    // SAFETY: reads PG `ParallelWorkerNumber`.
    unsafe { ParallelWorkerNumber >= 0 }
}

#[inline]
pub fn par_worker_num() -> i32 {
    // SAFETY: reads PG `ParallelWorkerNumber`.
    unsafe { ParallelWorkerNumber }
}

#[inline]
pub fn my_proc_pid() -> i32 {
    // SAFETY: reads PG `MyProcPid`.
    unsafe { MyProcPid }
}

#[inline]
pub fn phase_visit(idx: u64) {
    fast(5, idx, 0, 0);
}

#[inline]
pub fn check_interrupts() -> Result<(), SiftError> {
    sift_pg_base::pg::check_interrupts()
}

#[inline]
pub fn palloc(sz: usize) -> Result<*mut c_void, SiftError> {
    let cx = mcxt_cur();
    // SAFETY: `MemoryContextAlloc` runs under `c_try`.
    unsafe { c_try(|| MemoryContextAlloc(cx, sz)) }
}

#[inline]
pub fn palloc0(sz: usize) -> Result<*mut c_void, SiftError> {
    let cx = mcxt_cur();
    // SAFETY: `MemoryContextAllocZero` runs under `c_try`.
    unsafe { c_try(|| MemoryContextAllocZero(cx, sz)) }
}

#[inline]
pub fn mcxt_alloc(cx: *mut HostMemCtx, sz: usize) -> Result<*mut c_void, SiftError> {
    // SAFETY: `MemoryContextAlloc` runs under `c_try`.
    unsafe { c_try(|| MemoryContextAlloc(cx, sz)) }
}

#[inline]
pub fn mcxt_alloc0(cx: *mut HostMemCtx, sz: usize) -> Result<*mut c_void, SiftError> {
    // SAFETY: `MemoryContextAllocZero` runs under `c_try`.
    unsafe { c_try(|| MemoryContextAllocZero(cx, sz)) }
}

#[inline]
pub fn mcxt_alloc_aligned(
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
pub fn mcxt_alloc_huge(
    cx: *mut HostMemCtx,
    sz: usize,
    zero: bool,
) -> Result<*mut c_void, SiftError> {
    let fl = 1 | if zero { 4 } else { 0 };
    // SAFETY: `MemoryContextAllocExtended` runs under `c_try`.
    unsafe { c_try(|| MemoryContextAllocExtended(cx, sz, fl)) }
}

#[inline]
pub fn mcxt_create_small(
    parent: *mut HostMemCtx,
    name: &CStr,
) -> Result<*mut HostMemCtx, SiftError> {
    // SAFETY: `AllocSetContextCreateInternal` with PG `ALLOCSET_SMALL_SIZES` (0, 1024, 8192).
    unsafe { c_try(|| AllocSetContextCreateInternal(parent, name.as_ptr(), 0, 1024, 8192)) }
}

#[inline]
pub fn elog_str(level: i32, msg: &str) -> Result<(), SiftError> {
    let c = std::ffi::CString::new(msg).unwrap_or_default();
    let _ = pg_op(0, &[level as u64, p_u64(c.as_ptr())])?;
    Ok(())
}

#[inline]
pub fn ereport_err(ec_kind: u64, msg: &str, detail: Option<&str>, hint: Option<&str>) -> SiftError {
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
pub fn invariant_check(cond: bool, msg: &str) -> Result<(), SiftError> {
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
pub fn list_len(l: *const sift_abi::PgList) -> i32 {
    unsafe { pg::pg_list_len(l.cast()) as i32 }
}

#[inline]
pub fn list_nth_ptr(l: *const sift_abi::PgList, i: i32) -> *mut c_void {
    unsafe { pg::pg_list_nth_ptr(l.cast(), i as usize).expect("valid list index") }
}

#[inline]
pub fn list_nth_i32(l: *const sift_abi::PgList, i: i32) -> i32 {
    unsafe { pg::pg_cell_int(list_cell(l, i)) }
}

#[inline]
pub(crate) fn list_nth_oid(l: *const sift_abi::PgList, i: i32) -> u32 {
    unsafe { pg::pg_cell_oid(list_cell(l, i)) }
}

#[inline]
fn list_cell(l: *const sift_abi::PgList, i: i32) -> *mut pg::ListCell {
    unsafe { pg::pg_list_nth_cell(l.cast(), i as usize).expect("valid list index") }
}

#[inline]
pub fn node_tag(n: *const sift_abi::PgNode) -> u64 {
    fast(10, p_u64(n), 0, 0)
}

#[inline]
pub fn node_fields(kind: u32, p: *const c_void) -> Result<[u64; 8], SiftError> {
    let mut r = [0; 8];
    unsafe {
        match kind {
            0 => sift_plan_read_var(p, r.as_mut_ptr()),
            1 => sift_plan_read_constant(p, r.as_mut_ptr()),
            2 => sift_plan_read_param(p, r.as_mut_ptr()),
            3 => sift_plan_read_operator(p, r.as_mut_ptr()),
            4 => sift_plan_read_function(p, r.as_mut_ptr()),
            5 => sift_plan_read_nulltest(p, r.as_mut_ptr()),
            6 => sift_plan_read_scalar_array(p, r.as_mut_ptr()),
            7 => sift_plan_read_case(p, r.as_mut_ptr()),
            8 => sift_plan_read_target(p, r.as_mut_ptr()),
            9 => sift_plan_read_window(p, r.as_mut_ptr()),
            10 => sift_plan_read_condition(p, r.as_mut_ptr()),
            11 => sift_plan_read_clause(p, r.as_mut_ptr()),
            12 => sift_plan_read_sort(p, r.as_mut_ptr()),
            13 => sift_plan_read_restrict(p, r.as_mut_ptr()),
            14 => sift_plan_read_aggregate(p, r.as_mut_ptr()),
            15 => sift_plan_read_path(p, r.as_mut_ptr()),
            16 => sift_plan_read_path_data(p, r.as_mut_ptr()),
            17 => sift_plan_read_relation(p, r.as_mut_ptr()),
            18 => sift_plan_read_rel_target(p, r.as_mut_ptr()),
            19 => sift_plan_read_root(p, r.as_mut_ptr()),
            20 => sift_plan_query_properties(p, r.as_mut_ptr()),
            21 => sift_plan_read_grouping(p, r.as_mut_ptr()),
            22 => sift_plan_read_unwrap(p, r.as_mut_ptr()),
            _ => {
                return Err(SiftError::Invariant {
                    msg: format!("unknown planner node {kind}"),
                });
            }
        }
    }
    Ok(r)
}

#[inline]
pub fn cstr_from_ptr<'a>(p: *const c_char) -> &'a str {
    if p.is_null() {
        ""
    } else {
        // SAFETY: `p` is a valid NUL-terminated C string from PG.
        unsafe { CStr::from_ptr(p).to_str().unwrap_or("") }
    }
}

#[inline]
pub fn test_phase_gate() -> i32 {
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
pub unsafe fn mcxt_alloc_zeroed<T>(cx: *mut HostMemCtx) -> Result<*mut T, SiftError> {
    Ok(mcxt_alloc_aligned(
        cx,
        core::mem::size_of::<T>(),
        core::mem::align_of::<T>(),
        true,
    )?
    .cast::<T>())
}

#[inline]
pub fn methods_ptr(kind: u64) -> *const c_void {
    u64_p(fast(15, kind, 0, 0))
}

#[inline]
pub fn pg_type_len_byval(typid: u32) -> Result<(i16, bool), SiftError> {
    let mut tl: i16 = 0;
    let mut bv = false;
    // SAFETY: `get_typlenbyval` runs under `c_try`.
    unsafe { c_try(|| get_typlenbyval(typid, &raw mut tl, &raw mut bv)) }?;
    Ok((tl, bv))
}

#[inline]
pub fn alloc_null_safe_cstr(s: &str) -> Result<*mut c_char, SiftError> {
    let cs = std::ffi::CString::new(s).unwrap_or_default();
    // SAFETY: `pstrdup` runs under `c_try`.
    unsafe { c_try(|| pstrdup(cs.as_ptr())) }
}

/// Runs a `Result<T, SiftError>` body inside `pg_rs_call` + `run_ffi`, guaranteeing
/// zero live `Drop` locals across `sift_pg_raise_status`.
#[inline]
pub unsafe fn pwt_pg_entry<T: Default + Copy>(f: impl FnOnce() -> Result<T, SiftError>) -> T {
    crate::common::pg_run(T::default(), f)
}
