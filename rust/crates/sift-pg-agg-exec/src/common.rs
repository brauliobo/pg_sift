//! Helpers shared by every aggregate execution domain.

use crate::pg::externs::sift_rs_owned_drop;
use crate::shared::plan_bridge_ast::AstBridgeOp;
use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::agg::{
    SAGG_BOOL_AND, SAGG_C_DATUM, SAGG_C_NONE, SAGG_COUNT_ROWS, SAGG_GEN_PG, SAGG_OSA,
    SAGG_STDDEV_POP, SAGG_STRING_AGG,
};
use sift_abi::pg::{JSONBOID, NUMERICOID};
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_agg_vexpr::ast_host::PgAstHost;
use sift_agg_vexpr::lateral_keys_ops::LateralKeysHost;
use sift_host::SiftError;

use crate::abi::agg::CAggAcc;

use crate::abi::spec::CSiftAggCall;
use crate::abi::spec::CSiftAggSpec;
use crate::abi::vec::{SVEC_BOOL, SVEC_I32};
use crate::c_host::{sift_host_alloc, sift_host_free};
use crate::consts::*;
use crate::shared::exec::CSiftAggBudget;
use crate::shared::exec_abi_vec::CSiftVec;
use crate::shared::plan_bridge_ast::PgAstBridge;
use sift_pg_base::pg::frame::pg_rs_call_out;
use sift_pg_core::sys::simd::agg_kern::SiftAggKernels;

pub use crate::host::sift_cache_delete_context;
pub use crate::host::sift_cache_free;
pub use crate::shared::externs::{
    sift_cpg_mcxt_current as sift_r3_mcxt_current, sift_cpg_mcxt_switch as sift_r3_mcxt_switch,
};

/// Encodes a 5-character PostgreSQL SQLSTATE (`MAKE_SQLSTATE`).
#[inline]
pub const fn pg_sqlstate(a: u8, b: u8, c: u8, d: u8, e: u8) -> u32 {
    (((a - b'0') & 0x3F) as u32)
        | ((((b - b'0') & 0x3F) as u32) << 6)
        | ((((c - b'0') & 0x3F) as u32) << 12)
        | ((((d - b'0') & 0x3F) as u32) << 18)
        | ((((e - b'0') & 0x3F) as u32) << 24)
}

pub const ERRCODE_DIV_ZERO: u32 = pg_sqlstate(b'2', b'2', b'0', b'1', b'2');
pub const ERRCODE_DATETIME_RANGE: u32 = pg_sqlstate(b'2', b'2', b'0', b'0', b'8');
pub const ERRCODE_SUBSTRING: u32 = pg_sqlstate(b'2', b'2', b'0', b'1', b'1');
pub const ERRCODE_INSUFFICIENT_PRIV: u32 = pg_sqlstate(b'4', b'2', b'5', b'0', b'1');
pub const ERRCODE_INSUFFICIENT_RES: u32 = pg_sqlstate(b'5', b'3', b'0', b'0', b'0');
pub const ERRCODE_UNDEFINED_FUNC: u32 = pg_sqlstate(b'4', b'2', b'8', b'8', b'3');

/// Generic PG `MemoryContext`-owned wrapper around a Rust heap handle.
#[repr(C)]
#[derive(Debug)]
pub struct CSiftOwnedHandle<T> {
    pub own: *mut c_void,
    pub rs: *mut T,
}

/// Executes a fallible Rust closure under `pg_rs_call` + `run_ffi`, ensuring zero
/// live `Drop` values cross `sift_pg_raise_status` and zero nested `unsafe` warnings.
#[inline]
pub fn pg_run<T: Copy, F: FnOnce() -> Result<T, SiftError>>(default: T, f: F) -> T {
    // SAFETY: run_ffi consumes and drops the closure before PostgreSQL may raise.
    unsafe {
        pg_rs_call_out(ptr::null_mut(), default, |out, eb| {
            crate::guard::run_ffi(eb, || {
                *out = f()?;
                Ok(())
            })
        })
    }
}

/// Executes a void fallible Rust closure under `pg_rs_call`.
#[inline]
pub fn pg_run_void<F: FnOnce() -> Result<(), SiftError>>(f: F) {
    pg_run((), f);
}

/// Allocates `count.max(1)` elements of `T` in PG `MemoryContext` `cx` (or current when null).
///
/// # Safety
/// `cx` must be null or a valid PG `MemoryContext`.
#[inline]
pub unsafe fn pg_alloc_in<T>(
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

/// Allocates a PG `MemoryContext`-owned wrapper struct `W` (`own`, `rs`, ...)
/// and registers `drop_fn(rs)` as a `SiftRsOwned` reset callback.
///
/// # Safety
/// `cx` must be a valid PG `MemoryContext`; `W` must start with `(own: *mut c_void, rs: *mut T)`.
pub unsafe fn alloc_owned_wrapper<W, T>(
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
        let w = crate::abi::pg_leaves::mcxt_alloc0(cx.cast(), core::mem::size_of::<W>())?
            .cast::<OwnedHead>();
        // SAFETY: `w` is freshly zeroed and `W` starts with `(own, rs)`.
        unsafe {
            (*w).rs = rs.cast();
            (*w).own = crate::abi::pg_leaves::c_try(|| {
                crate::abi::externs::sift_rs_own(cx.cast(), rs.cast(), drop_fn)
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

/// Drops a `CSiftOwnedHandle<T>` and frees its PG wrapper block.
///
/// # Safety
/// `h` must be null or a valid pointer allocated by [`alloc_owned_wrapper`].
#[inline]
pub unsafe fn free_owned_handle<T>(h: *mut CSiftOwnedHandle<T>) {
    if h.is_null() {
        return;
    }
    // SAFETY: `h` was allocated by `alloc_owned_wrapper` in a PG MemoryContext.
    unsafe {
        sift_rs_owned_drop((*h).own);
        sift_host_free(h);
    }
}

/// Returns the `SIFT_TESTING` distinct stats pointer (or null in release builds).
#[inline]
pub fn du_stats_ptr() -> *mut c_void {
    unsafe extern "C" {
        fn sift_du_counters() -> *mut c_void;
    }
    unsafe { sift_du_counters() }
}

/// Queries a `sift_limit(...)` override with fallback `def`.
#[inline]
pub fn host_limit(name: &core::ffi::CStr, def: i64) -> i64 {
    // SAFETY: `name` is a valid NUL-terminated static C string.
    unsafe { crate::c_host::sift_host_limit_get(name.as_ptr(), def) }
}

// ---- Shared PgAstBridge convenience wrappers ----

#[inline]
pub fn pg_list_len(list: *const sift_abi::PgList) -> Result<usize, SiftError> {
    if list.is_null() {
        return Ok(0);
    }
    PgAstBridge.list_len(list as usize as u64)
}

#[inline]
pub fn pg_list_nth(list: *const sift_abi::PgList, idx: usize) -> Result<*mut c_void, SiftError> {
    Ok(PgAstBridge.list_nth(list as usize as u64, idx)? as usize as *mut c_void)
}

#[inline]
pub fn pg_list_free(list: *mut sift_abi::PgList) -> Result<(), SiftError> {
    if list.is_null() {
        return Ok(());
    }
    PgAstBridge.list_free(list as usize as u64)
}

#[inline]
pub fn pg_base_type(typid: u32) -> Result<u32, SiftError> {
    PgAstBridge.base_type(typid)
}

#[inline]
pub fn pg_coll_det(collid: u32) -> Result<bool, SiftError> {
    PgAstBridge.coll_det(collid)
}

#[inline]
pub fn pg_bms_add(
    bms: *mut sift_abi::PgBitmapset,
    member: c_int,
) -> Result<*mut sift_abi::PgBitmapset, SiftError> {
    Ok(
        PgAstBridge.bms_add_member(bms as usize as u64, member as u32)? as usize
            as *mut sift_abi::PgBitmapset,
    )
}

#[inline]
pub fn pg_bms_count(bms: *const sift_abi::PgBitmapset) -> Result<c_int, SiftError> {
    if bms.is_null() {
        return Ok(0);
    }
    Ok(PgAstBridge.bms_num_members(bms as usize as u64)? as c_int)
}

#[inline]
pub fn pg_bms_next(bms: *const sift_abi::PgBitmapset, prev: c_int) -> Result<c_int, SiftError> {
    if bms.is_null() {
        return Ok(-1);
    }
    Ok(PgAstBridge.call1(
        AstBridgeOp::BmsNext as u32,
        bms as usize as u64,
        prev as i64 as u64,
        0,
    )? as i64 as c_int)
}

unsafe extern "C" {
    pub fn sift_r3_mcxt_reset(cx: *mut HostMemCtx);
    pub fn sift_r3_mcxt_delete(cx: *mut HostMemCtx);
}
#[cfg(feature = "host-pg")]
pub use sift_pg_table::types::sift_host_mcxt_register_cb;

#[inline]
pub unsafe fn sift_dir_free(snap: *mut c_void) {
    // SAFETY: caller passes a valid `SiftDirSnapshot *` from `sift_dir_read`.
    unsafe { crate::host::sift_dir_free(snap) };
}

#[inline]
pub unsafe fn aggk() -> &'static SiftAggKernels {
    // SAFETY: `sift_aggk` is initialized at library load to a valid `SiftAggKernels` table.
    unsafe { &*crate::vexpr::agg_kern::sift_aggk.load(core::sync::atomic::Ordering::Acquire) }
}

/// Converts a nullable C pointer + count into a slice (empty when null or zero-length).
///
/// # Safety
/// When `ptr` is non-null and `len > 0`, `ptr` must point to `len` initialized `T` elements.
#[inline]
pub unsafe fn opt_slice<'a, T>(ptr: *const T, len: usize) -> &'a [T] {
    if len == 0 || ptr.is_null() {
        &[]
    } else {
        // SAFETY: caller guarantees `ptr` covers `len` readable elements.
        unsafe { core::slice::from_raw_parts(ptr, len) }
    }
}

/// Builds a `CSiftStrView` pointing into `bytes` (inline for `<= 12` bytes, borrowed pointer otherwise).
#[inline]
pub fn make_strview(bytes: &[u8]) -> crate::abi::vec::CSiftStrView {
    let mut sv = crate::abi::vec::CSiftStrView::empty();
    sv.len = bytes.len() as u32;
    if bytes.len() <= 12 {
        let p = bytes.len().min(4);
        sv.prefix[..p].copy_from_slice(&bytes[..p]);
        if bytes.len() > 4 {
            let mut tail = [0u8; 8];
            tail[..bytes.len() - 4].copy_from_slice(&bytes[4..]);
            sv.u = crate::abi::vec::CSiftStrViewTail {
                offset: u64::from_ne_bytes(tail),
            };
        }
    } else {
        sv.prefix.copy_from_slice(&bytes[..4]);
        sv.u = crate::abi::vec::CSiftStrViewTail {
            ptr: bytes.as_ptr().cast(),
        };
    }
    sv
}

#[inline]
pub const fn agg_class_of_oid(typid: u32) -> u32 {
    match typid {
        INT2OID | INT4OID | DATEOID => SAGG_C_I32,
        INT8OID | TIMESTAMPOID | TIMESTAMPTZOID | NUMERICOID => SAGG_C_I64,
        FLOAT4OID | FLOAT8OID => SAGG_C_F64,
        BOOLOID => SAGG_C_BOOL,
        TEXTOID | VARCHAROID => SAGG_C_TEXT,
        _ => SAGG_C_NONE,
    }
}

#[inline]
pub const fn agg_col_class(typid: u32, scale: i32) -> u32 {
    if scale == SIFT_AGG_SCALE_DATUM || typid == JSONBOID {
        SAGG_C_DATUM
    } else {
        agg_class_of_oid(typid)
    }
}

#[inline]
pub const fn agg_kind_distinct(kind: u32) -> bool {
    kind == SAGG_COUNT_DISTINCT || kind == SAGG_SUM_DISTINCT || kind == SAGG_AVG_DISTINCT
}

#[inline]
pub const fn agg_is_gen(kind: u32) -> bool {
    kind == SAGG_GEN_PG || kind == SAGG_OSA
}

#[inline]
pub const fn agg_is_text_mm(kind: u32, typid: u32) -> bool {
    (kind == SAGG_MIN || kind == SAGG_MAX) && agg_class_of_oid(typid) == SAGG_C_TEXT
}

#[inline]
pub const fn agg_is_ext(kind: u32, typid: u32) -> bool {
    (kind >= SAGG_STDDEV_POP && kind <= SAGG_BOOL_AND)
        || kind == SAGG_COUNT_ROWS
        || kind == SAGG_STRING_AGG
        || agg_is_text_mm(kind, typid)
}

/// What a `count` reports: its rows or distinct values, plus the numeric NaNs `aux` tallies apart.
#[inline]
pub(crate) const fn acc_count(a: &CSiftAggCall, acc: &CAggAcc) -> i64 {
    if a.kind == SAGG_COUNT_DISTINCT {
        acc.v0 as i64 + (acc.aux != 0) as i64
    } else {
        acc.n + acc.aux
    }
}

#[inline]
pub const fn int_width_of_oid(typid: u32) -> u8 {
    match typid {
        BOOLOID => 1,
        INT2OID => 2,
        INT4OID | DATEOID => 4,
        INT8OID | TIMESTAMPOID | TIMESTAMPTZOID => 8,
        _ => 0,
    }
}

/// Mirrors `sift_f8_cmp` / `sift_f8_takes` (`src/core/cachebudget.h`).
#[inline]
pub fn f8_takes(x: f64, cur: f64, is_min: bool) -> bool {
    let an = x.is_nan();
    let bn = cur.is_nan();
    let c = if an || bn {
        i32::from(an) - i32::from(bn)
    } else {
        i32::from(x > cur) - i32::from(x < cur)
    };
    if is_min { c <= 0 } else { c >= 0 }
}

/// Reads row `r` from an integer `CSiftVec` (`sift_vec_int`).
///
/// # Safety
/// `v` and `v.data` must be valid for index `r`.
#[inline]
pub unsafe fn vec_int_at(v: &CSiftVec, r: usize) -> i64 {
    match v.r#type {
        SVEC_I32 => {
            // SAFETY: `v.data` holds `i32` elements covering `r`.
            i64::from(unsafe { *v.data.cast::<i32>().add(r) })
        }
        SVEC_BOOL => {
            // SAFETY: `v.data` holds `u8` elements covering `r`.
            i64::from(unsafe { *v.data.cast::<u8>().add(r) })
        }
        _ => {
            // SAFETY: `v.data` holds `i64` elements covering `r`.
            unsafe { *v.data.cast::<i64>().add(r) }
        }
    }
}

/// Tests whether row `r` of `v` is non-NULL (`is_valid`).
///
/// # Safety
/// `v.valid` must be valid for word `r >> 6` when `!v.all_valid`.
#[inline]
pub unsafe fn vec_is_valid(v: &CSiftVec, r: usize) -> bool {
    if v.all_valid {
        true
    } else {
        // SAFETY: `v.valid` covers word `r >> 6`.
        ((unsafe { *v.valid.add(r >> 6) } >> (r & 63)) & 1) != 0
    }
}

/// Computes `sift_agg_spec_fvec(spec)`.
///
/// # Safety
/// `spec` must point to a valid `SiftAggSpec`.
#[inline]
pub unsafe fn spec_fvec(spec: *const u8) -> i32 {
    // SAFETY: caller guarantees `spec` points to a valid `SiftAggSpec`.
    let sp = unsafe { &*spec.cast::<CSiftAggSpec>() };
    let naggs = sp.naggs;
    let mut at = 2 * naggs;
    for i in 0..(naggs as usize) {
        // SAFETY: `sp.agg` covers `sp.naggs` entries.
        at += unsafe { (*sp.agg.add(i)).nxcols };
    }
    at
}

/// Computes `sift_agg_spec_nvec(spec)`.
///
/// # Safety
/// `spec` must point to a valid `SiftAggSpec`.
#[inline]
pub unsafe fn spec_nvec(spec: *const u8) -> i32 {
    // SAFETY: `spec` points to a valid `SiftAggSpec`.
    unsafe { spec_fvec(spec) + (*spec.cast::<CSiftAggSpec>()).nfcols }
}

/// Updates a `SiftAggBudget` component (`sift_agg_budget_update`).
///
/// # Safety
/// `budget` (if non-null) and `tracked` must be valid pointers.
#[inline]
pub unsafe fn budget_update(budget: *mut CSiftAggBudget, comp: usize, tracked: &mut u64, cur: u64) {
    let prev = *tracked;
    if budget.is_null() {
        *tracked = cur;
        return;
    }
    // SAFETY: `budget` is valid.
    let b = unsafe { &mut *budget };
    if cur >= prev {
        let add = cur - prev;
        b.comp_cur[comp] = b.comp_cur[comp].wrapping_add(add);
        b.reserved = b.reserved.wrapping_add(add);
        if b.comp_cur[comp] > b.comp_peak[comp] {
            b.comp_peak[comp] = b.comp_cur[comp];
        }
        if b.reserved > b.peak_total {
            b.peak_total = b.reserved;
        }
    } else {
        let sub = prev - cur;
        b.comp_cur[comp] = b.comp_cur[comp].saturating_sub(sub);
        b.reserved = b.reserved.saturating_sub(sub);
    }
    *tracked = cur;
}

/// Allocates `bytes` via `sift_host_alloc_huge` (zero `siglongjmp`).
///
/// # Safety
/// `cx` must be null or valid `HostMemCtx`; `err` must be valid or null.
#[inline]
pub unsafe fn alloc_pg_bytes(
    cx: *mut HostMemCtx,
    bytes: usize,
    align: usize,
    zero: bool,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    // SAFETY: `sift_host_alloc_huge` wraps PG allocation in `SIFT_HOST_TRY`.
    unsafe { crate::abi::vec::sift_host_alloc_huge(cx, bytes.max(1), align, zero, err) }
}

/// Reallocates `ptr` via `sift_host_realloc_huge` (zero `siglongjmp`).
///
/// # Safety
/// `ptr` must be a live PG allocation; `err` must be valid or null.
#[inline]
pub unsafe fn realloc_pg_bytes(
    ptr: *mut c_void,
    new_bytes: usize,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    // SAFETY: `sift_host_realloc_huge` wraps `repalloc_huge` in `SIFT_HOST_TRY`.
    unsafe { crate::abi::vec::sift_host_realloc_huge(ptr, new_bytes.max(1), err) }
}

/// Mirrors inline `sift_ht_bytes` (`src/agg/planning.h`).
#[inline]
pub const fn ht_bytes(ht: &crate::abi::vec::CSiftSaltedHT) -> u64 {
    (ht.capacity as u64) * (core::mem::size_of::<crate::abi::vec::CSiftAggSlot64>() as u64 + 1)
        + (ht.ext_cap as u64) * (ht.ext_stride as u64)
        + ht.arena_cap
}

/// Writes an error status and message into `err` when non-null.
#[inline]
pub fn set_err(err: *mut SiftErrBuf, status: sift_abi::SiftStatus, msg: &str) {
    crate::abi::vec::write_err_buf(err, status, msg, None, None);
}

pub(crate) fn copy_prefix<T: Copy>(target: &mut [T], values: &[T]) {
    target[..values.len()].copy_from_slice(values);
}

pub(crate) unsafe fn status(result: Result<(), SiftError>, err: *mut SiftErrBuf) -> SiftStatus {
    result.map_or_else(
        |e| unsafe { crate::guard::write_error(err, &e) },
        |()| SiftStatus::Ok,
    )
}

#[inline]
pub(crate) fn ht_next_occupied(ht: &crate::abi::vec::CSiftSaltedHT, mut pos: u32) -> u32 {
    while pos < ht.capacity {
        // SAFETY: The control array has a mirrored group after the final slot.
        let word = unsafe { ht.ctrl.add(pos as usize).cast::<u64>().read_unaligned() };
        let occupied = u64::from_le(word) & 0x8080_8080_8080_8080;
        if occupied != 0 {
            return (pos + occupied.trailing_zeros() / 8).min(ht.capacity);
        }
        pos += 8;
    }
    ht.capacity
}
