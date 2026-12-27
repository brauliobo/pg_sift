//! live C-ABI cutovers (`agg::plan::node`) for:
//! `datum`, `dim_cache`, `dim_keyed`, `explain_bounds`, `first_latest`,
//! `fuse_safety`, `group_ht`, `misc`, and `node`.
//!
//! Every C-ABI entrypoint executes inside `pg_rs_call` + `run_ffi` so zero
//! `siglongjmp` unwinds ever cross a live Rust `Drop` frame.

#[cfg(feature = "host-pg")]
pub mod callbacks;
#[cfg(feature = "host-pg")]
pub mod col_scan;
#[cfg(feature = "host-pg")]
pub mod datum;
#[cfg(feature = "host-pg")]
pub mod direct;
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

pub(crate) mod snapshot;
use self::ca::Request;
use core::ffi::{CStr, c_char, c_void};
use core::ptr;
use std::ffi::CString;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::c_host::{sift_host_alloc, sift_host_free, sift_host_realloc};
use crate::guard::{host_try, run_ffi};
use crate::hooks::pg_op;
use sift_pg_agg_abi::externs::sift_host_mcxt_register_cb;
use sift_pg_base::pg::frame::pg_rs_call;

pub use sift_abi::agg::{
    SAGG_AVG, SAGG_C_TEXT, SAGG_COUNT_ROWS, SAGG_SUM, SCMP_GE, SCMP_GT, SCMP_LE, SCMP_LT,
    SIFT_VEC_LEN, SIFT_VEC_WORDS, SVEC_BOOL, SVEC_DATUM, SVEC_DICT32, SVEC_F64, SVEC_I32, SVEC_I64,
    SVEC_INTERVAL, SVEC_NUM64, SVEC_NUM128, SVEC_NUM256, SVEC_STRVIEW, SVEC_UUID,
};
pub use sift_abi::ffi::CSiftInterval16;
pub use sift_abi::hash::SIFT_FIB64;
pub use sift_abi::pg::{
    BOOLOID, BYTEAOID, DATEOID, FLOAT4OID, FLOAT8OID, INT2OID, INT4OID, INT8OID, NUMERICOID,
    TEXTOID, TIMESTAMPOID, TIMESTAMPTZOID, VARCHAROID,
};

pub use crate::abi::consts::RECORDOID;
pub use crate::plan::consts::DEFAULT_COLLATION_OID;
pub use crate::plan::consts::FIRST_NORMAL_OBJECT_ID;
pub use crate::plan::consts::PG_CATALOG_NAMESPACE;
pub use sift_abi::pg::BITOID;
pub use sift_abi::pg::MONEY_OID as CASHOID;
pub use sift_abi::pg::RECORDARRAYOID;
pub use sift_abi::pg::VARBITOID;

pub use crate::abi::consts::SAGG_SRC_ATTR;
pub use crate::abi::consts::SIFT_STAR_MAX_DIMS;
pub use crate::abi::consts::SIFT_VEC_ALIGN;
pub use crate::abi::consts::SIFT_VEC_PAD;
pub use crate::abi::consts::SVD_PG_EXPR;
pub use crate::plan::consts::SIFT_AGG_SCALE_DATUM_ATTNO as SIFT_AGG_SCALE_DATUM;
pub use sift_abi::agg::DERIVE_EXTRACT as SVD_EXTRACT;
pub use sift_pg_agg_exec::consts::SIFT_AGG_MAX_KEYS;
pub use sift_pg_agg_exec::consts::SSO_SCAN;

pub(crate) mod ca;

pub fn reset_expr(ctx: *mut c_void) -> Result<(), SiftError> {
    // SAFETY: The expression context belongs to the executing node.
    unsafe {
        sift_pg_agg_abi::pwt_pg_leaves::c_try(|| {
            sift_pg_agg_exec::abi::pg_sys::sift_plan_reset(ctx)
        })
    }
}

pub fn clear_slot(slot: *mut c_void) -> Result<(), SiftError> {
    // SAFETY: The scan owns the tuple slot.
    unsafe {
        sift_pg_agg_abi::pwt_pg_leaves::c_try(|| {
            sift_pg_agg_abi::externs::sift_tgv_clear_slot(slot)
        })
    }
}

/// Appends `len` bytes from `src` onto a `SiftHugeBytes` buffer (`op == 34`, `w[0] == 15`, `s[0] == 2`).
#[inline]
pub fn hbytes_put(buf: *mut c_void, src: *const c_void, len: u32) -> Result<(), SiftError> {
    let mut a = ca::GroupUpdate::default();
    a.oid0 = 15;
    a.index0 = 2;
    a.arg0 = buf;
    a.arg1 = src.cast_mut();
    a.oid1 = len;
    a.execute()
}

/// Extracts `(paramno, paramval)` from a `NestLoopParam` node (`op == 24`, `w[0] == 5`, `b[1] == true`).
#[inline]
pub fn nlp_param(nlp: *mut c_void) -> Result<(i32, *mut c_void), SiftError> {
    let mut pa = ca::Append::default();
    pa.oid0 = 5;
    pa.flag1 = true;
    pa.arg3 = nlp;
    pa.execute()?;
    Ok((pa.index0, pa.arg2))
}

/// Fetches `(es_query_cxt, tts_tupleDescriptor, ecxt_per_tuple_memory)` via `op == 32`, `w[0] == 8`, `s[0] == 2`.
#[inline]
pub fn exec_slot_meta(
    node: *mut c_void,
    estate: *mut c_void,
    scan_slot: *mut c_void,
    ec: *mut c_void,
) -> Result<(*mut c_void, *mut c_void, *mut c_void), SiftError> {
    let mut meta = ca::Slot::default();

    meta.arg0 = node;
    meta.arg1 = estate;
    meta.arg2 = scan_slot;
    meta.arg3 = ec;
    meta.execute()?;
    Ok((meta.arg4, meta.arg5, meta.arg6))
}

/// Runs a fallible Rust body inside `pg_rs_call` + `run_ffi` (void return).
#[inline]
pub fn rs_void<F: FnOnce() -> Result<(), SiftError>>(f: F) {
    // SAFETY: `run_ffi` catches panics and drops all Rust locals before returning status;
    // `pg_rs_call` only calls `sift_pg_raise_status` after `f` has returned.
    unsafe { pg_rs_call(ptr::null_mut(), |eb| run_ffi(eb, f)) };
}

/// Runs a fallible Rust body inside `pg_rs_call` + `run_ffi`, returning a `Copy` value.
#[inline]
pub fn rs_out<T: Copy + Default, F: FnOnce() -> Result<T, SiftError>>(f: F) -> T {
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
pub fn pg_alloc_cx(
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
pub fn pg_realloc(ptr: *mut c_void, new_bytes: usize) -> Result<*mut c_void, SiftError> {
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
pub fn pg_free(ptr: *mut c_void) {
    if !ptr.is_null() {
        // SAFETY: `ptr` was allocated in a PostgreSQL `MemoryContext`.
        unsafe { sift_host_free(ptr) };
    }
}

/// Duplicates a Rust `&str` as a NUL-terminated string inside `cx`.
pub fn pg_strdup_cx(cx: *mut c_void, s: &str) -> Result<*mut c_char, SiftError> {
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
pub fn pg_mcxt_register(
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
#[derive(Debug)]
pub struct OwnedSlot {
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
pub fn own_in_cx(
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
pub unsafe fn owned_drop(slot: *mut OwnedSlot) {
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
pub fn pg_mcxt_create(
    kind: u32,
    parent: *mut c_void,
    name: &'static CStr,
) -> Result<*mut c_void, SiftError> {
    let mut a = ca::Allocate::default();
    a.oid0 = kind;
    a.arg0 = parent;
    a.arg2 = name.as_ptr().cast_mut().cast();
    a.execute()?;
    Ok(a.arg1)
}

/// Resolves domain base type (`sift_base_type`).
#[inline]
pub fn base_type(typid: u32) -> Result<u32, SiftError> {
    if typid >= FIRST_NORMAL_OBJECT_ID {
        Ok(pg_op(6, u64::from(typid), 0, 3)? as u32)
    } else {
        Ok(typid)
    }
}

/// Checks `sift_text_bytes_equal(collid)`.
#[inline]
pub fn text_bytes_equal(collid: u32) -> Result<bool, SiftError> {
    Ok(pg_op(25, u64::from(collid), 0, 8)? != 0)
}

/// Pure Rust `sift_agg_class(typid)`.
#[inline]
pub fn agg_class(typid: u32) -> i32 {
    crate::hooks::sift_r3_sp_agg_class(typid)
}

/// Reads PostgreSQL runtime GUCs and scalar budgets via `op == 18`.
#[inline]
pub(crate) fn pg_gucs() -> Result<ca::Budgets, SiftError> {
    let mut a = ca::Budgets::default();
    a.execute()?;
    Ok(a)
}

/// Shared PG List / Bitmapset leaf helpers via `op == 25`.
#[inline]
pub fn pg_list_len(list: *const c_void) -> Result<usize, SiftError> {
    if list.is_null() {
        return Ok(0);
    }
    Ok(pg_op(1, list as usize as u64, 0, 0)? as usize)
}

#[inline]
pub fn pg_list_nth(list: *const c_void, idx: usize) -> Result<*mut c_void, SiftError> {
    Ok(pg_op(2, list as usize as u64, 0, idx as i64)? as usize as *mut c_void)
}

#[inline]
pub fn pg_list_nth_int(list: *const c_void, idx: usize) -> Result<i32, SiftError> {
    let mut a = ca::ListNumber::default();
    a.arg0 = list.cast_mut();
    a.index0 = idx as i32;
    a.execute()?;
    Ok(a.value0 as i32)
}

#[inline]
pub fn pg_list_nth_oid(list: *const c_void, idx: usize) -> Result<u32, SiftError> {
    let mut a = ca::ListNumber::default();
    a.arg0 = list.cast_mut();
    a.index0 = idx as i32;
    a.flag0 = true;
    a.execute()?;
    Ok(a.value0 as u32)
}

#[inline]
pub fn pg_lappend(list: *mut c_void, elem: *mut c_void) -> Result<*mut c_void, SiftError> {
    let mut a = ca::List::default();
    a.arg0 = list;
    a.arg2 = elem;
    a.execute()?;
    Ok(a.arg1)
}

#[inline]
pub fn pg_lappend_int(list: *mut c_void, v: i32) -> Result<*mut c_void, SiftError> {
    let mut a = ca::List::default();
    a.arg0 = list;
    a.index0 = v;
    a.flag2 = true;
    a.execute()?;
    Ok(a.arg1)
}

#[inline]
pub fn pg_lappend_oid(list: *mut c_void, oid: u32) -> Result<*mut c_void, SiftError> {
    let mut a = ca::List::default();
    a.arg0 = list;
    a.oid1 = oid;
    a.flag1 = true;
    a.execute()?;
    Ok(a.arg1)
}

#[inline]
pub fn pg_list_make2(x: *mut c_void, y: *mut c_void) -> Result<*mut c_void, SiftError> {
    let mut a = ca::List::default();
    a.index1 = 1;
    a.arg0 = x;
    a.arg2 = y;
    a.execute()?;
    Ok(a.arg1)
}

#[inline]
pub fn pg_list_copy(list: *const c_void) -> Result<*mut c_void, SiftError> {
    let mut a = ca::List::default();
    a.index1 = 3;
    a.arg0 = list.cast_mut();
    a.execute()?;
    Ok(a.arg1)
}

#[inline]
pub fn pg_list_concat(l1: *mut c_void, l2: *mut c_void) -> Result<*mut c_void, SiftError> {
    let mut a = ca::List::default();
    a.index1 = 4;
    a.arg0 = l1;
    a.arg2 = l2;
    a.execute()?;
    Ok(a.arg1)
}

#[inline]
pub fn pg_list_free(list: *mut c_void) -> Result<(), SiftError> {
    if !list.is_null() {
        let mut a = ca::List::default();
        a.index1 = 5;
        a.arg0 = list;
        a.execute()?;
    }
    Ok(())
}

#[inline]
pub fn pg_bms_add(bms: *mut c_void, x: i32) -> Result<*mut c_void, SiftError> {
    let mut a = ca::List::default();
    a.arg0 = bms;
    a.index0 = x;
    a.flag0 = true;
    a.execute()?;
    Ok(a.arg1)
}

#[inline]
pub fn pg_bms_free(bms: *mut c_void) -> Result<(), SiftError> {
    if !bms.is_null() {
        let mut a = ca::List::default();
        a.index1 = 6;
        a.arg0 = bms;
        a.execute()?;
    }
    Ok(())
}

#[inline]
pub fn pg_bms_next(bms: *const c_void, prev: i32) -> Result<i32, SiftError> {
    if bms.is_null() {
        return Ok(-1);
    }
    let mut a = ca::Members::default();
    a.arg0 = bms.cast_mut();
    a.index0 = prev;
    a.execute()?;
    Ok(a.index1)
}

#[inline]
pub fn pg_bms_subset(sub: *const c_void, sup: *const c_void) -> Result<bool, SiftError> {
    let mut a = ca::Members::default();
    a.flag0 = true;
    a.arg0 = sub.cast_mut();
    a.arg1 = sup.cast_mut();
    a.execute()?;
    Ok(a.index1 != 0)
}

/// Converts a Rust `&str` to a lossy `CString` (replaces interior NUL with space).
#[inline]
pub fn cstring_lossy(s: &str) -> CString {
    CString::new(s).unwrap_or_else(|_| {
        CString::new(s.replace('\0', " ")).unwrap_or_else(|_| CString::default())
    })
}
use sift_pg_agg_exec::shared::plan_node::CoreAArgs;

pub fn ca_call(
    op: u32,
    kind: u32,
    mode: i32,
    node: *mut c_void,
    other: *mut c_void,
) -> Result<CoreAArgs, SiftError> {
    let mut out = CoreAArgs::default();
    match (op, kind, mode) {
        (23, 0, 0) => {
            let state = snapshot::plan_state(node, false)?;
            out.p[2] = state.outer;
            out.p[4] = state.plan;
        }
        (23, 1, 0) => {
            let scan = snapshot::scan_state(node, ptr::null_mut())?;
            out.w[1] = scan.kind;
            out.p[1] = scan.child_or_index;
        }
        (24, 0, 0) => {
            let plan = snapshot::plan_tree(node, other)?;
            out.b[3] = plan.sort_or_gather;
            out.p[5] = plan.quals;
        }
        (24, 1, 0) => {
            let plan = snapshot::plan_details(node)?;
            out.w[3] = plan.kind;
            out.w[4] = plan.subtype;
            out.b[2] = plan.aggregate;
        }
        (32, 3, 0) => {
            let group = ca::Sortref {
                oid0: kind,
                arg0: node,
                arg1: other,
                ..Default::default()
            }
            .run()?;
            out.w[2] = group.oid2;
        }
        (35, 0, 0) => {
            let scan = snapshot::scan_node(node)?;
            out.p[1] = scan.plan;
            out.p[6] = scan.arg6;
        }
        _ => unreachable!(),
    }
    Ok(out)
}

pub fn ca_op(op: u32, args: &mut CoreAArgs) -> Result<(), SiftError> {
    match (op, args.w[0], args.s[0]) {
        (32, 0, 0) => {
            let paths = ca::Paths {
                arg0: args.p[0],
                arg4: args.p[4],
                ..Default::default()
            }
            .run()?;
            args.p[2] = paths.arg2;
        }
        (32, 8, 2) => {
            let slot = ca::Slot {
                arg1: args.p[1],
                arg2: args.p[2],
                arg3: args.p[3],
                ..Default::default()
            }
            .run()?;
            args.p[6] = slot.arg6;
        }
        _ => unreachable!(),
    }
    Ok(())
}
