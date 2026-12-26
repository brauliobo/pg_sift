//! live C-ABI cutovers (`agg::plan::node`) for:
//! `datum`, `dim_cache`, `dim_keyed`, `explain_bounds`, `first_latest`,
//! `fuse_safety`, `group_ht`, `misc`, and `node`.
//!
//! Every throwing PostgreSQL C-API call goes through `sift_ca_op` (`SIFT_HOST_TRY`
//! in `src/host_pg/agg_exec_pg_core_a.c`) or `sift_agg_pg_host_op` / `sift_host_*`.
//! Every C-ABI entrypoint executes inside `pg_rs_call` + `run_ffi` so zero
//! `siglongjmp` unwinds ever cross a live Rust `Drop` frame.

#[cfg(feature = "host-pg")]
pub mod callbacks;
#[cfg(feature = "host-pg")]
pub mod col_scan;
#[cfg(feature = "host-pg")]
pub mod datum;
#[cfg(feature = "host-pg")]
pub(crate) mod direct;
#[cfg(feature = "host-pg")]
pub mod driver;
#[cfg(feature = "host-pg")]
pub mod explain;
#[cfg(feature = "host-pg")]
pub mod explain_parallel;
#[cfg(feature = "host-pg")]
pub mod explain_stats;
#[cfg(feature = "host-pg")]
pub mod gpu;
#[cfg(feature = "host-pg")]
pub mod misc;
#[cfg(feature = "host-pg")]
pub mod pipe;
#[cfg(feature = "host-pg")]
pub mod scan;
#[cfg(feature = "host-pg")]
pub mod stream;

use core::ffi::{CStr, c_char, c_void};
use core::ptr;
use std::ffi::CString;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::c_host::{sift_host_alloc, sift_host_free, sift_host_realloc};
use crate::guard::{host_try, run_ffi};
use crate::r3_aex_ffi::sift_host_mcxt_register_cb;
use crate::r3_core_ffi::host_cb::pg_op;
use crate::r3_f2_pc_ffi::pg_rs_call;

pub(crate) use sift_abi::agg::{
    SAGG_AVG, SAGG_C_TEXT, SAGG_COUNT_ROWS, SAGG_SUM, SCMP_GE, SCMP_GT, SCMP_LE, SCMP_LT,
    SIFT_VEC_LEN, SIFT_VEC_WORDS, SVEC_BOOL, SVEC_DATUM, SVEC_DICT32, SVEC_F64, SVEC_I32, SVEC_I64,
    SVEC_INTERVAL, SVEC_NUM64, SVEC_NUM128, SVEC_NUM256, SVEC_STRVIEW, SVEC_UUID,
};
pub(crate) use sift_abi::ffi::CSiftInterval16;
pub(crate) use sift_abi::hash::SIFT_FIB64;
pub(crate) use sift_abi::pg::{
    BOOLOID, BYTEAOID, DATEOID, FLOAT4OID, FLOAT8OID, INT2OID, INT4OID, INT8OID, NUMERICOID,
    TEXTOID, TIMESTAMPOID, TIMESTAMPTZOID, VARCHAROID,
};

pub(crate) const FIRST_NORMAL_OBJECT_ID: u32 = 16384;
pub(crate) use crate::agg::plan::consts::DEFAULT_COLLATION_OID;
pub(crate) use crate::agg::plan::consts::PG_CATALOG_NAMESPACE;
pub(crate) const CASHOID: u32 = 790;
pub(crate) const BITOID: u32 = 1560;
pub(crate) const VARBITOID: u32 = 1562;
pub(crate) use crate::abi::consts::RECORDOID;
pub(crate) const RECORDARRAYOID: u32 = 2287;

pub(crate) const SIFT_AGG_MAX_KEYS: usize = 32;
pub(crate) const SIFT_AGG_SCALE_DATUM: i16 = -1;
pub(crate) const SVD_EXTRACT: u32 = 3;
pub(crate) use crate::abi::consts::SAGG_SRC_ATTR;
pub(crate) use crate::abi::consts::SIFT_STAR_MAX_DIMS;
pub(crate) use crate::abi::consts::SVD_PG_EXPR;
pub(crate) const SSO_SCAN: i32 = 2;
pub(crate) use crate::abi::consts::SIFT_VEC_ALIGN;
pub(crate) use crate::abi::consts::SIFT_VEC_PAD;

/// C-ABI argument block matching `CoreAArgs` in `src/host_pg/agg_exec_pg_core_a.c`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub(crate) struct CoreAArgs {
    pub p: [*mut c_void; 8],
    pub u: [u64; 6],
    pub i: [i64; 4],
    pub w: [u32; 6],
    pub s: [i32; 4],
    pub f: [f64; 4],
    pub b: [bool; 6],
}

impl Default for CoreAArgs {
    #[inline]
    fn default() -> Self {
        Self {
            p: [ptr::null_mut(); 8],
            u: [0; 6],
            i: [0; 4],
            w: [0; 6],
            s: [0; 4],
            f: [0.0; 4],
            b: [false; 6],
        }
    }
}

unsafe extern "C" {
    fn sift_ca_op(op: u32, a: *mut CoreAArgs, err: *mut SiftErrBuf) -> SiftStatus;
}

/// Calls `try_ca_direct` first, then falls back to C `sift_ca_op`, returning `SiftStatus`.
#[inline]
pub(crate) unsafe fn ca_op_raw(op: u32, a: &mut CoreAArgs, err: *mut SiftErrBuf) -> SiftStatus {
    #[cfg(feature = "host-pg")]
    if let Some(res) = direct::try_ca_direct(op, a) {
        return unsafe { crate::guard::run_ffi(err, || res) };
    }
    unsafe { sift_ca_op(op, a, err) }
}

/// Calls a `SIFT_HOST_TRY`-guarded PG leaf in `src/host_pg/agg_exec_pg_core_a.c`.
#[inline]
pub(crate) fn ca_op(op: u32, a: &mut CoreAArgs) -> Result<(), SiftError> {
    #[cfg(feature = "host-pg")]
    if let Some(res) = direct::try_ca_direct(op, a) {
        return res;
    }
    host_try(|eb| {
        // SAFETY: `sift_ca_op` wraps all throwing PG C-API calls in `SIFT_HOST_TRY`.
        unsafe { sift_ca_op(op, a, eb) }
    })
}

/// Compact one-line `sift_ca_op` helper eliminating repeated `CoreAArgs` boilerplate.
#[inline]
pub(crate) fn ca_call(
    op: u32,
    w0: u32,
    s0: i32,
    p0: *mut c_void,
    p1: *mut c_void,
) -> Result<CoreAArgs, SiftError> {
    let mut a = CoreAArgs::default();
    a.w[0] = w0;
    a.s[0] = s0;
    a.p[0] = p0;
    a.p[1] = p1;
    ca_op(op, &mut a)?;
    Ok(a)
}

/// Compact one-line `sift_ca_op` helper with two boolean flags.
#[inline]
pub(crate) fn ca_call_b(
    op: u32,
    w0: u32,
    s0: i32,
    p0: *mut c_void,
    p1: *mut c_void,
    b0: bool,
    b1: bool,
) -> Result<CoreAArgs, SiftError> {
    let mut a = CoreAArgs::default();
    a.w[0] = w0;
    a.s[0] = s0;
    a.p[0] = p0;
    a.p[1] = p1;
    a.b[0] = b0;
    a.b[1] = b1;
    ca_op(op, &mut a)?;
    Ok(a)
}

/// Compact `sift_ca_op` helper with `(w0, s0, s1, b0, p0, p1, p2)`.
#[inline]
#[allow(clippy::too_many_arguments)]
pub(crate) fn ca_call3_b(
    op: u32,
    w0: u32,
    s0: i32,
    s1: i32,
    b0: bool,
    p0: *mut c_void,
    p1: *mut c_void,
    p2: *mut c_void,
) -> Result<CoreAArgs, SiftError> {
    let mut a = CoreAArgs::default();
    a.w[0] = w0;
    a.s[0] = s0;
    a.s[1] = s1;
    a.b[0] = b0;
    a.p[0] = p0;
    a.p[1] = p1;
    a.p[2] = p2;
    ca_op(op, &mut a)?;
    Ok(a)
}

/// Compact `sift_ca_op` helper with `(w0, s0, s1, p0, p1, p2)`.
#[inline]
pub(crate) fn ca_call3(
    op: u32,
    w0: u32,
    s0: i32,
    s1: i32,
    p0: *mut c_void,
    p1: *mut c_void,
    p2: *mut c_void,
) -> Result<CoreAArgs, SiftError> {
    ca_call3_b(op, w0, s0, s1, false, p0, p1, p2)
}

/// Appends `len` bytes from `src` onto a `SiftHugeBytes` buffer (`op == 34`, `w[0] == 15`, `s[0] == 2`).
#[inline]
pub(crate) fn hbytes_put(buf: *mut c_void, src: *const c_void, len: u32) -> Result<(), SiftError> {
    let mut a = CoreAArgs::default();
    a.w[0] = 15;
    a.s[0] = 2;
    a.p[0] = buf;
    a.p[1] = src.cast_mut();
    a.w[1] = len;
    ca_op(34, &mut a)
}

/// Compact `sift_ca_op` helper with `(w0, s0, w1, p0, p1, p2)`.
#[inline]
pub(crate) fn ca_call_w1(
    op: u32,
    w0: u32,
    s0: i32,
    w1: u32,
    p0: *mut c_void,
    p1: *mut c_void,
    p2: *mut c_void,
) -> Result<CoreAArgs, SiftError> {
    let mut a = CoreAArgs::default();
    a.w[0] = w0;
    a.s[0] = s0;
    a.w[1] = w1;
    a.p[0] = p0;
    a.p[1] = p1;
    a.p[2] = p2;
    ca_op(op, &mut a)?;
    Ok(a)
}

/// Extracts `(paramno, paramval)` from a `NestLoopParam` node (`op == 24`, `w[0] == 5`, `b[1] == true`).
#[inline]
pub(crate) fn nlp_param(nlp: *mut c_void) -> Result<(i32, *mut c_void), SiftError> {
    let mut pa = CoreAArgs::default();
    pa.w[0] = 5;
    pa.b[1] = true;
    pa.p[3] = nlp;
    ca_op(24, &mut pa)?;
    Ok((pa.s[0], pa.p[2]))
}

/// Fetches `(es_query_cxt, tts_tupleDescriptor, ecxt_per_tuple_memory)` via `op == 32`, `w[0] == 8`, `s[0] == 2`.
#[inline]
pub(crate) fn exec_slot_meta(
    node: *mut c_void,
    estate: *mut c_void,
    scan_slot: *mut c_void,
    ec: *mut c_void,
) -> Result<(*mut c_void, *mut c_void, *mut c_void), SiftError> {
    let mut meta = CoreAArgs::default();
    meta.w[0] = 8;
    meta.s[0] = 2;
    meta.p[0] = node;
    meta.p[1] = estate;
    meta.p[2] = scan_slot;
    meta.p[3] = ec;
    ca_op(32, &mut meta)?;
    Ok((meta.p[4], meta.p[5], meta.p[6]))
}

/// Runs a fallible Rust body inside `pg_rs_call` + `run_ffi` (void return).
#[inline]
pub(crate) fn rs_void<F: FnOnce() -> Result<(), SiftError>>(f: F) {
    // SAFETY: `run_ffi` catches panics and drops all Rust locals before returning status;
    // `pg_rs_call` only calls `sift_pg_raise_status` after `f` has returned.
    unsafe { pg_rs_call(ptr::null_mut(), |eb| run_ffi(eb, f)) };
}

/// Runs a fallible Rust body inside `pg_rs_call` + `run_ffi`, returning a `Copy` value.
#[inline]
pub(crate) fn rs_out<T: Copy + Default, F: FnOnce() -> Result<T, SiftError>>(f: F) -> T {
    let mut out = T::default();
    // SAFETY: `out` is `Copy` (no `Drop`), and `f` drops all locals before `pg_rs_call` raises.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            run_ffi(eb, || {
                out = f()?;
                Ok(())
            })
        });
    }
    out
}

/// Allocates memory in `cx` (null => `CurrentMemoryContext`) via `sift_host_alloc`.
#[inline]
pub(crate) fn pg_alloc_cx(
    cx: *mut c_void,
    bytes: usize,
    align: usize,
    zero: bool,
) -> Result<*mut c_void, SiftError> {
    let mut eb = SiftErrBuf::zeroed();
    let sz = bytes.max(1);
    // SAFETY: `sift_host_alloc` is `SIFT_HOST_TRY`-guarded and never longjmps.
    let ptr = unsafe {
        sift_host_alloc(
            cx.cast::<HostMemCtx>(),
            ptr::null_mut(),
            sz,
            align,
            zero,
            &mut eb,
        )
    };
    if ptr.is_null() {
        return Err(SiftError::from_err_buf(SiftStatus::ErrOom, &eb));
    }
    Ok(ptr)
}

/// Reallocates PG-allocated memory via `sift_host_realloc`.
#[inline]
pub(crate) fn pg_realloc(ptr: *mut c_void, new_bytes: usize) -> Result<*mut c_void, SiftError> {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `sift_host_realloc` is `SIFT_HOST_TRY`-guarded and never longjmps.
    let out = unsafe { sift_host_realloc(ptr, ptr::null_mut(), new_bytes.max(1), &mut eb) };
    if out.is_null() {
        return Err(SiftError::from_err_buf(SiftStatus::ErrOom, &eb));
    }
    Ok(out)
}

/// Frees a PG-allocated pointer via `sift_host_free`.
#[inline]
pub(crate) fn pg_free(ptr: *mut c_void) {
    if !ptr.is_null() {
        // SAFETY: `ptr` was allocated in a PostgreSQL `MemoryContext`.
        unsafe { sift_host_free(ptr) };
    }
}

/// Duplicates a Rust `&str` as a NUL-terminated string inside `cx`.
pub(crate) fn pg_strdup_cx(cx: *mut c_void, s: &str) -> Result<*mut c_char, SiftError> {
    let n = s.len();
    let p = pg_alloc_cx(cx, n + 1, 1, false)?.cast::<u8>();
    // SAFETY: `p` has room for `n + 1` bytes.
    unsafe {
        if n > 0 {
            ptr::copy_nonoverlapping(s.as_ptr(), p, n);
        }
        *p.add(n) = 0;
    }
    Ok(p.cast::<c_char>())
}

/// Registers a reset callback on PostgreSQL `MemoryContext` `cx`.
#[inline]
pub(crate) fn pg_mcxt_register(
    cx: *mut c_void,
    cb: unsafe extern "C" fn(*mut c_void),
    arg: *mut c_void,
) -> Result<(), SiftError> {
    host_try(|eb| {
        // SAFETY: `sift_host_mcxt_register_cb` is `SIFT_HOST_TRY`-guarded.
        unsafe { sift_host_mcxt_register_cb(cx.cast::<HostMemCtx>(), cb, arg, eb) }
    })
}

/// Rust-side `MemoryContext`-owned handle slot (replaces throwing C `sift_rs_own`).
#[repr(C)]
pub(crate) struct OwnedSlot {
    pub ptr: *mut c_void,
    pub drop_fn: unsafe extern "C" fn(*mut c_void),
}

unsafe extern "C" fn owned_slot_cb(arg: *mut c_void) {
    if arg.is_null() {
        return;
    }
    // SAFETY: `arg` points to an `OwnedSlot` allocated in the dying `MemoryContext`.
    let slot = unsafe { &mut *arg.cast::<OwnedSlot>() };
    let p = slot.ptr;
    slot.ptr = ptr::null_mut();
    if !p.is_null() {
        // SAFETY: `p` has not been dropped yet and matches `drop_fn`.
        unsafe { (slot.drop_fn)(p) };
    }
}

/// Attaches a Rust heap pointer `ptr` (freed by `drop_fn`) to PostgreSQL `MemoryContext` `cx`.
pub(crate) fn own_in_cx(
    cx: *mut c_void,
    ptr: *mut c_void,
    drop_fn: unsafe extern "C" fn(*mut c_void),
) -> Result<*mut OwnedSlot, SiftError> {
    let slot = pg_alloc_cx(cx, size_of::<OwnedSlot>(), align_of::<OwnedSlot>(), false)?
        .cast::<OwnedSlot>();
    // SAFETY: `slot` is freshly allocated and aligned for `OwnedSlot`.
    unsafe {
        *slot = OwnedSlot { ptr, drop_fn };
    }
    if let Err(e) = pg_mcxt_register(cx, owned_slot_cb, slot.cast()) {
        // SAFETY: callback was not registered, so caller owns `ptr`; drop immediately.
        unsafe { drop_fn(ptr) };
        return Err(e);
    }
    Ok(slot)
}

/// Disarms `slot` (if non-null) and drops its owned pointer once.
pub(crate) unsafe fn owned_drop(slot: *mut OwnedSlot) {
    if slot.is_null() {
        return;
    }
    // SAFETY: caller ensures `slot` is valid.
    let s = unsafe { &mut *slot };
    let p = s.ptr;
    s.ptr = ptr::null_mut();
    if !p.is_null() {
        // SAFETY: `p` is live and matches `s.drop_fn`.
        unsafe { (s.drop_fn)(p) };
    }
}

/// Creates a PG AllocSet context via `op == 6`.
pub(crate) fn pg_mcxt_create(
    kind: u32,
    parent: *mut c_void,
    name: &'static CStr,
) -> Result<*mut c_void, SiftError> {
    let mut a = CoreAArgs::default();
    a.w[0] = kind;
    a.p[0] = parent;
    a.p[2] = name.as_ptr().cast_mut().cast();
    ca_op(6, &mut a)?;
    Ok(a.p[1])
}

/// Resolves domain base type (`sift_base_type`).
#[inline]
pub(crate) fn base_type(typid: u32) -> Result<u32, SiftError> {
    if typid >= FIRST_NORMAL_OBJECT_ID {
        Ok(pg_op(6, u64::from(typid), 0, 3)? as u32)
    } else {
        Ok(typid)
    }
}

/// Checks `sift_text_bytes_equal(collid)`.
#[inline]
pub(crate) fn text_bytes_equal(collid: u32) -> Result<bool, SiftError> {
    Ok(pg_op(25, u64::from(collid), 0, 8)? != 0)
}

/// Pure Rust `sift_agg_class(typid)`.
#[inline]
pub(crate) fn agg_class(typid: u32) -> i32 {
    crate::r3_aex_ffi::group_spill_abi::sift_r3_sp_agg_class(typid)
}

/// Reads PostgreSQL runtime GUCs and scalar budgets via `op == 18`.
#[inline]
pub(crate) fn pg_gucs() -> Result<CoreAArgs, SiftError> {
    let mut a = CoreAArgs::default();
    ca_op(18, &mut a)?;
    Ok(a)
}

/// Shared PG List / Bitmapset leaf helpers via `op == 25`.
#[inline]
pub(crate) fn pg_list_len(list: *const c_void) -> Result<usize, SiftError> {
    if list.is_null() {
        return Ok(0);
    }
    Ok(pg_op(1, list as usize as u64, 0, 0)? as usize)
}

#[inline]
pub(crate) fn pg_list_nth(list: *const c_void, idx: usize) -> Result<*mut c_void, SiftError> {
    Ok(pg_op(2, list as usize as u64, 0, idx as i64)? as usize as *mut c_void)
}

#[inline]
pub(crate) fn pg_list_nth_int(list: *const c_void, idx: usize) -> Result<i32, SiftError> {
    let mut a = CoreAArgs::default();
    a.w[0] = 7;
    a.p[0] = list.cast_mut();
    a.s[0] = idx as i32;
    ca_op(25, &mut a)?;
    Ok(a.u[0] as i32)
}

#[inline]
pub(crate) fn pg_list_nth_oid(list: *const c_void, idx: usize) -> Result<u32, SiftError> {
    let mut a = CoreAArgs::default();
    a.w[0] = 7;
    a.p[0] = list.cast_mut();
    a.s[0] = idx as i32;
    a.b[0] = true;
    ca_op(25, &mut a)?;
    Ok(a.u[0] as u32)
}

#[inline]
pub(crate) fn pg_lappend(list: *mut c_void, elem: *mut c_void) -> Result<*mut c_void, SiftError> {
    let mut a = CoreAArgs::default();
    a.w[0] = 3;
    a.p[0] = list;
    a.p[2] = elem;
    ca_op(25, &mut a)?;
    Ok(a.p[1])
}

#[inline]
pub(crate) fn pg_lappend_int(list: *mut c_void, v: i32) -> Result<*mut c_void, SiftError> {
    let mut a = CoreAArgs::default();
    a.w[0] = 3;
    a.p[0] = list;
    a.s[0] = v;
    a.b[2] = true;
    ca_op(25, &mut a)?;
    Ok(a.p[1])
}

#[inline]
pub(crate) fn pg_lappend_oid(list: *mut c_void, oid: u32) -> Result<*mut c_void, SiftError> {
    let mut a = CoreAArgs::default();
    a.w[0] = 3;
    a.p[0] = list;
    a.w[1] = oid;
    a.b[1] = true;
    ca_op(25, &mut a)?;
    Ok(a.p[1])
}

#[inline]
pub(crate) fn pg_list_make2(x: *mut c_void, y: *mut c_void) -> Result<*mut c_void, SiftError> {
    let mut a = CoreAArgs::default();
    a.w[0] = 3;
    a.s[1] = 1;
    a.p[0] = x;
    a.p[2] = y;
    ca_op(25, &mut a)?;
    Ok(a.p[1])
}

#[inline]
pub(crate) fn pg_list_copy(list: *const c_void) -> Result<*mut c_void, SiftError> {
    let mut a = CoreAArgs::default();
    a.w[0] = 3;
    a.s[1] = 3;
    a.p[0] = list.cast_mut();
    ca_op(25, &mut a)?;
    Ok(a.p[1])
}

#[inline]
pub(crate) fn pg_list_concat(l1: *mut c_void, l2: *mut c_void) -> Result<*mut c_void, SiftError> {
    let mut a = CoreAArgs::default();
    a.w[0] = 3;
    a.s[1] = 4;
    a.p[0] = l1;
    a.p[2] = l2;
    ca_op(25, &mut a)?;
    Ok(a.p[1])
}

#[inline]
pub(crate) fn pg_list_free(list: *mut c_void) -> Result<(), SiftError> {
    if !list.is_null() {
        let mut a = CoreAArgs::default();
        a.w[0] = 3;
        a.s[1] = 5;
        a.p[0] = list;
        ca_op(25, &mut a)?;
    }
    Ok(())
}

#[inline]
pub(crate) fn pg_bms_add(bms: *mut c_void, x: i32) -> Result<*mut c_void, SiftError> {
    let mut a = CoreAArgs::default();
    a.w[0] = 3;
    a.p[0] = bms;
    a.s[0] = x;
    a.b[0] = true;
    ca_op(25, &mut a)?;
    Ok(a.p[1])
}

#[inline]
pub(crate) fn pg_bms_free(bms: *mut c_void) -> Result<(), SiftError> {
    if !bms.is_null() {
        let mut a = CoreAArgs::default();
        a.w[0] = 3;
        a.s[1] = 6;
        a.p[0] = bms;
        ca_op(25, &mut a)?;
    }
    Ok(())
}

#[inline]
pub(crate) fn pg_bms_next(bms: *const c_void, prev: i32) -> Result<i32, SiftError> {
    if bms.is_null() {
        return Ok(-1);
    }
    let mut a = CoreAArgs::default();
    a.w[0] = 6;
    a.p[0] = bms.cast_mut();
    a.s[0] = prev;
    ca_op(25, &mut a)?;
    Ok(a.s[1])
}

#[inline]
pub(crate) fn pg_bms_subset(sub: *const c_void, sup: *const c_void) -> Result<bool, SiftError> {
    let mut a = CoreAArgs::default();
    a.w[0] = 6;
    a.b[0] = true;
    a.p[0] = sub.cast_mut();
    a.p[1] = sup.cast_mut();
    ca_op(25, &mut a)?;
    Ok(a.s[1] != 0)
}

/// Converts a Rust `&str` to a lossy `CString` (replaces interior NUL with space).
#[inline]
pub(crate) fn cstring_lossy(s: &str) -> CString {
    CString::new(s).unwrap_or_else(|_| {
        CString::new(s.replace('\0', " ")).unwrap_or_else(|_| CString::default())
    })
}
