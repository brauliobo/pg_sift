//! Direct C-ABI Rust orchestration & execution modules replacing the 8 C files of
//! Wave-32 Agg-Exec Slice 5B (`agg_exec_{pg,pipe,prune,scan_col,shells,shells_ext,sql,stream}.c`).
//!
//! All PostgreSQL-throwing leaf operations route through flat `SIFT_HOST_TRY`-guarded
//! dispatchers in `src/host_pg/agg_exec_pg_core_b.c` plus the shared `PgAstBridge`,
//! guaranteeing zero `siglongjmp` unwinds across Rust stack frames.

pub mod col_scan;
mod direct;
pub mod pg_exec;
pub mod pg_tourn;
mod pipe_direct;
pub mod pipe_exec;
pub mod prune_exec;
#[cfg(feature = "host-pg")]
mod scan_direct;
pub mod scan_exec;
pub mod shells;
pub mod shells_ext;
pub mod shells_vexpr;
pub mod sql_exec;
#[cfg(feature = "host-pg")]
pub(crate) mod state_abi;
pub mod stream_exec;
pub mod stream_plan;
pub mod two_cohorts;

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_agg_vexpr::ast_host::PgAstHost;
use sift_host::SiftError;

use crate::c_host::{sift_host_alloc, sift_host_free};
use crate::guard::host_try;
use crate::r3_apv_ffi::ast_bridge::{OP_BMS_NEXT, PgAstBridge};
use crate::r3_f2_pc_ffi::pg_rs_call;
use sift_agg_vexpr::lateral_keys_ops::LateralKeysHost;

/// Encodes a 5-character PostgreSQL SQLSTATE (`MAKE_SQLSTATE`).
#[inline]
pub(crate) const fn pg_sqlstate(a: u8, b: u8, c: u8, d: u8, e: u8) -> u32 {
    (((a - b'0') & 0x3F) as u32)
        | ((((b - b'0') & 0x3F) as u32) << 6)
        | ((((c - b'0') & 0x3F) as u32) << 12)
        | ((((d - b'0') & 0x3F) as u32) << 18)
        | ((((e - b'0') & 0x3F) as u32) << 24)
}

pub(crate) const ERRCODE_DIV_ZERO: u32 = pg_sqlstate(b'2', b'2', b'0', b'1', b'2');
pub(crate) const ERRCODE_DATETIME_RANGE: u32 = pg_sqlstate(b'2', b'2', b'0', b'0', b'8');
pub(crate) const ERRCODE_SUBSTRING: u32 = pg_sqlstate(b'2', b'2', b'0', b'1', b'1');
pub(crate) const ERRCODE_INSUFFICIENT_PRIV: u32 = pg_sqlstate(b'4', b'2', b'5', b'0', b'1');
pub(crate) const ERRCODE_INSUFFICIENT_RES: u32 = pg_sqlstate(b'5', b'3', b'0', b'0', b'0');
pub(crate) const ERRCODE_UNDEFINED_FUNC: u32 = pg_sqlstate(b'4', b'2', b'8', b'8', b'3');

/// Uniform C-ABI argument/result block exchanged with `SIFT_HOST_TRY` PG leaf
/// dispatchers in `src/host_pg/agg_exec_pg_core_b.c`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub(crate) struct SiftCoreBArgs {
    pub p0: *mut c_void,
    pub p1: *mut c_void,
    pub p2: *mut c_void,
    pub p3: *mut c_void,
    pub p4: *mut c_void,
    pub i0: i64,
    pub i1: i64,
    pub u0: u64,
    pub u1: u64,
    pub u2: u64,
    pub d0: f64,
    pub d1: f64,
    pub b0: bool,
    pub b1: bool,
}

impl Default for SiftCoreBArgs {
    #[inline]
    fn default() -> Self {
        Self {
            p0: ptr::null_mut(),
            p1: ptr::null_mut(),
            p2: ptr::null_mut(),
            p3: ptr::null_mut(),
            p4: ptr::null_mut(),
            i0: 0,
            i1: 0,
            u0: 0,
            u1: 0,
            u2: 0,
            d0: 0.0,
            d1: 0.0,
            b0: false,
            b1: false,
        }
    }
}

/// Generic PG `MemoryContext`-owned wrapper around a Rust heap handle.
#[repr(C)]
#[derive(Debug)]
pub struct CSiftOwnedHandle<T> {
    pub own: *mut c_void,
    pub rs: *mut T,
}

unsafe extern "C" {
    pub(crate) fn sift_rs_owned_drop(slot: *mut c_void);
    pub(crate) fn sift_host_pg_mcxt_reset(cx: *mut HostMemCtx, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_host_pg_mcxt_delete(cx: *mut HostMemCtx, err: *mut SiftErrBuf)
    -> SiftStatus;
    pub(crate) fn sift_cb_core_op(
        op: u32,
        a: *mut SiftCoreBArgs,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_cb_two_op(
        op: u32,
        a: *mut SiftCoreBArgs,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_cb_explain_op(
        op: u32,
        a: *mut SiftCoreBArgs,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_cb_prune_op(
        op: u32,
        a: *mut SiftCoreBArgs,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_cb_scan_op(
        op: u32,
        a: *mut SiftCoreBArgs,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_cb_sql_stream_op(
        op: u32,
        a: *mut SiftCoreBArgs,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}

/// Core leaf opcodes implemented in `sift_cb_core_op`.
pub(crate) const CB_OWN_ALLOC: u32 = 1;
pub(crate) const CB_DU_STATS_PTR: u32 = 2;
pub(crate) const CB_INVOKE_U64: u32 = 3;
pub(crate) const CB_INVOKE_U32_U64: u32 = 4;
pub(crate) const CB_INVOKE_DICTSEEN_EMIT: u32 = 5;
pub(crate) const CB_TOURN_OPS_CALL: u32 = 6;
pub(crate) const CB_TOURN_PROGRESS: u32 = 7;
pub(crate) const CB_COLL_INFO: u32 = 8;
pub(crate) const CB_GSPILL_PUT: u32 = 9;
pub(crate) const CB_REC_CB: u32 = 10;
pub(crate) const CB_DETOAST_VARLENA: u32 = 11;
pub(crate) const CB_NUMERIC_OP: u32 = 12;
pub(crate) const CB_VEXPR_RAISE_SPECIAL: u32 = 13;
pub(crate) const CB_VEXPR_EXT_OP: u32 = 14;
pub(crate) const CB_OSA_AGG_INFO: u32 = 15;
pub(crate) const CB_MISC_LEAF: u32 = 16;

/// Executes a fallible Rust closure under `pg_rs_call` + `run_ffi`, ensuring zero
/// live `Drop` values cross `sift_pg_raise_status` and zero nested `unsafe` warnings.
#[inline]
pub(crate) fn pg_run<T: Copy, F: FnOnce() -> Result<T, SiftError>>(default: T, f: F) -> T {
    let mut out = default;
    let mut slot = Some(f);
    // SAFETY: `run_ffi` drops the closure inside `take()` before `pg_rs_call` can diverge.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::guard::run_ffi(eb, || {
                if let Some(func) = slot.take() {
                    out = func()?;
                }
                Ok(())
            })
        });
    }
    out
}

/// Executes a void fallible Rust closure under `pg_rs_call`.
#[inline]
pub(crate) fn pg_run_void<F: FnOnce() -> Result<(), SiftError>>(f: F) {
    pg_run((), f);
}

/// Allocates `count.max(1)` elements of `T` in PG `MemoryContext` `cx` (or current when null).
///
/// # Safety
/// `cx` must be null or a valid PG `MemoryContext`.
#[inline]
pub(crate) unsafe fn pg_alloc_in<T>(
    cx: *mut c_void,
    count: usize,
    align: usize,
    zero: bool,
) -> Result<*mut T, SiftError> {
    let mut eb = SiftErrBuf::zeroed();
    let bytes = count.max(1) * core::mem::size_of::<T>();
    // SAFETY: `sift_host_alloc` runs under `SIFT_HOST_TRY`.
    let p = unsafe { sift_host_alloc(cx.cast(), ptr::null_mut(), bytes, align, zero, &mut eb) };
    if p.is_null() {
        return Err(SiftError::from_err_buf(SiftStatus::ErrOom, &eb));
    }
    Ok(p.cast::<T>())
}

/// Invokes a `SIFT_HOST_TRY`-guarded C leaf dispatcher returning `Result<(), SiftError>`.
#[inline]
pub(crate) fn cb_call(
    f: unsafe extern "C" fn(u32, *mut SiftCoreBArgs, *mut SiftErrBuf) -> SiftStatus,
    op: u32,
    a: &mut SiftCoreBArgs,
) -> Result<(), SiftError> {
    host_try(|eb| {
        // SAFETY: `f` wraps PG operations in `SIFT_HOST_TRY` and reads/writes `a`.
        unsafe { f(op, a, eb) }
    })
}

#[inline]
pub(crate) fn cb_core(op: u32, a: &mut SiftCoreBArgs) -> Result<(), SiftError> {
    if let Some(res) = direct::try_cb_core(op, a) {
        return res;
    }
    cb_call(sift_cb_core_op, op, a)
}

#[inline]
pub(crate) fn cb_two(op: u32, a: &mut SiftCoreBArgs) -> Result<(), SiftError> {
    if let Some(res) = direct::try_cb_two(op, a) {
        return res;
    }
    cb_call(sift_cb_two_op, op, a)
}

#[inline]
pub(crate) fn cb_explain(op: u32, a: &mut SiftCoreBArgs) -> Result<(), SiftError> {
    if let Some(res) = direct::try_cb_explain(op, a) {
        return res;
    }
    cb_call(sift_cb_explain_op, op, a)
}

#[inline]
pub(crate) fn cb_pipe(op: u32, a: &mut SiftCoreBArgs) -> Result<(), SiftError> {
    if let Some(res) = pipe_direct::try_cb_pipe(op, a) {
        return res;
    }
    Err(SiftError::Invariant {
        msg: format!("unknown cb_pipe op {op}"),
    })
}

#[inline]
pub(crate) fn cb_prune(op: u32, a: &mut SiftCoreBArgs) -> Result<(), SiftError> {
    if let Some(res) = direct::try_cb_prune(op, a) {
        return res;
    }
    #[cfg(feature = "host-pg")]
    if let Some(res) = scan_direct::try_cb_prune_extra(op, a) {
        return res;
    }
    cb_call(sift_cb_prune_op, op, a)
}

#[inline]
pub(crate) fn cb_scan(op: u32, a: &mut SiftCoreBArgs) -> Result<(), SiftError> {
    if let Some(res) = direct::try_cb_scan(op, a) {
        return res;
    }
    #[cfg(feature = "host-pg")]
    if let Some(res) = scan_direct::try_cb_scan_state(op, a) {
        return res;
    }
    cb_call(sift_cb_scan_op, op, a)
}

#[inline]
pub(crate) fn cb_sql_stream(op: u32, a: &mut SiftCoreBArgs) -> Result<(), SiftError> {
    if let Some(res) = direct::try_cb_sql_stream(op, a) {
        return res;
    }
    cb_call(sift_cb_sql_stream_op, op, a)
}

/// Allocates a PG `MemoryContext`-owned wrapper struct `W` (`own`, `rs`, ...)
/// and registers `drop_fn(rs)` as a `SiftRsOwned` reset callback.
///
/// # Safety
/// `cx` must be a valid PG `MemoryContext`; `W` must start with `(own: *mut c_void, rs: *mut T)`.
pub(crate) unsafe fn alloc_owned_wrapper<W, T>(
    cx: *mut c_void,
    rs: *mut T,
    drop_fn: unsafe extern "C" fn(*mut c_void),
) -> Result<*mut W, SiftError> {
    #[repr(C)]
    struct OwnedHead {
        own: *mut c_void,
        rs: *mut c_void,
    }
    let res = (|| -> Result<*mut W, SiftError> {
        let w = crate::agg_pwt_ffi::pg_leaves::mcxt_alloc0(cx.cast(), core::mem::size_of::<W>())?
            .cast::<OwnedHead>();
        // SAFETY: `w` is freshly zeroed and `W` starts with `(own, rs)`.
        unsafe {
            (*w).rs = rs.cast();
            (*w).own = crate::agg_pwt_ffi::pg_leaves::c_try(|| {
                crate::agg_pwt_ffi::sift_externs::sift_rs_own(cx.cast(), rs.cast(), drop_fn)
            })?;
        }
        Ok(w.cast::<W>())
    })();
    if res.is_err() {
        // SAFETY: `rs` was never registered with `sift_rs_own`; drop it now.
        unsafe { drop_fn(rs.cast()) };
    }
    res
}

/// Creates a PG `MemoryContext`-owned `CSiftOwnedHandle<T>` under `pg_run`.
///
/// # Safety
/// `cx` must be a valid PG `MemoryContext`.
#[inline]
pub(crate) unsafe fn create_owned_handle<T>(
    cx: *mut c_void,
    rs: *mut T,
    drop_fn: unsafe extern "C" fn(*mut c_void),
) -> *mut CSiftOwnedHandle<T> {
    pg_run(ptr::null_mut(), || {
        // SAFETY: `cx` is a valid PG MemoryContext.
        unsafe { alloc_owned_wrapper::<CSiftOwnedHandle<T>, T>(cx, rs, drop_fn) }
    })
}

/// Drops a `CSiftOwnedHandle<T>` and frees its PG wrapper block.
///
/// # Safety
/// `h` must be null or a valid pointer allocated by [`alloc_owned_wrapper`].
#[inline]
pub(crate) unsafe fn free_owned_handle<T>(h: *mut CSiftOwnedHandle<T>) {
    if h.is_null() {
        return;
    }
    // SAFETY: `h` was allocated by `alloc_owned_wrapper` in a PG MemoryContext.
    unsafe {
        sift_rs_owned_drop((*h).own);
        sift_host_free(h.cast::<c_void>());
    }
}

/// Returns the `SIFT_TESTING` distinct stats pointer (or null in release builds).
#[inline]
pub(crate) fn du_stats_ptr() -> *mut c_void {
    let mut a = SiftCoreBArgs::default();
    let _ = cb_core(CB_DU_STATS_PTR, &mut a);
    a.p0
}

/// Queries a `sift_limit(...)` override with fallback `def`.
#[inline]
pub(crate) fn host_limit(name: &core::ffi::CStr, def: i64) -> i64 {
    // SAFETY: `name` is a valid NUL-terminated static C string.
    unsafe { crate::c_host::sift_host_limit_get(name.as_ptr(), def) }
}

// ---- Shared PgAstBridge convenience wrappers ----

#[inline]
pub(crate) fn pg_list_len(list: *const c_void) -> Result<usize, SiftError> {
    if list.is_null() {
        return Ok(0);
    }
    PgAstBridge.list_len(list as usize as u64)
}

#[inline]
pub(crate) fn pg_list_nth(list: *const c_void, idx: usize) -> Result<*mut c_void, SiftError> {
    Ok(PgAstBridge.list_nth(list as usize as u64, idx)? as usize as *mut c_void)
}

#[inline]
pub(crate) fn pg_list_free(list: *mut c_void) -> Result<(), SiftError> {
    if list.is_null() {
        return Ok(());
    }
    PgAstBridge.list_free(list as usize as u64)
}

#[inline]
pub(crate) fn pg_base_type(typid: u32) -> Result<u32, SiftError> {
    PgAstBridge.base_type(typid)
}

#[inline]
pub(crate) fn pg_coll_det(collid: u32) -> Result<bool, SiftError> {
    PgAstBridge.coll_det(collid)
}

#[inline]
pub(crate) fn pg_bms_add(bms: *mut c_void, member: c_int) -> Result<*mut c_void, SiftError> {
    Ok(PgAstBridge.bms_add_member(bms as usize as u64, member as u32)? as usize as *mut c_void)
}

#[inline]
pub(crate) fn pg_bms_is_member(bms: *const c_void, member: c_int) -> Result<bool, SiftError> {
    if bms.is_null() {
        return Ok(false);
    }
    PgAstBridge.bms_is_member(member as u32, bms as usize as u64)
}

#[inline]
pub(crate) fn pg_bms_count(bms: *const c_void) -> Result<c_int, SiftError> {
    if bms.is_null() {
        return Ok(0);
    }
    Ok(PgAstBridge.bms_num_members(bms as usize as u64)? as c_int)
}

#[inline]
pub(crate) fn pg_bms_next(bms: *const c_void, prev: c_int) -> Result<c_int, SiftError> {
    if bms.is_null() {
        return Ok(-1);
    }
    Ok(PgAstBridge.call1(OP_BMS_NEXT, bms as usize as u64, prev as i64 as u64, 0)? as i64 as c_int)
}
