//! Direct PostgreSQL 17/18/19-portable catalog lookup helpers.
//!
//! Callers invoking functions that may `ereport(ERROR)` (e.g., syscache misses or
//! allocations) should wrap the enclosing operation in [`super::pg_try_call`].

use core::ffi::{CStr, c_char};

use sift_pg_sys::List;

use super::externs;
use super::server;

/// Copies a `palloc`'d PostgreSQL C string into an owned `String` and `pfree`s it.
///
/// # Safety
/// `ptr` must be null or a `palloc`'d NUL-terminated C string.
#[inline]
unsafe fn take_palloc_string(ptr: *mut c_char) -> Option<String> {
    if ptr.is_null() {
        return None;
    }
    // SAFETY: `ptr` is non-null and NUL-terminated per caller contract.
    let s = unsafe { CStr::from_ptr(ptr) }
        .to_string_lossy()
        .into_owned();
    // SAFETY: `ptr` was allocated with `palloc` by PostgreSQL.
    unsafe { externs::pfree(ptr.cast::<u8>()) };
    Some(s)
}

/// Returns the commutator operator OID for `opno`, or `InvalidOid` (0).
///
/// # Safety
/// Must be called on a PostgreSQL backend thread with valid syscache state.
#[inline(always)]
pub unsafe fn op_commutator(opno: u32) -> u32 {
    // SAFETY: Caller guarantees valid backend syscache state.
    unsafe { server::get_commutator(opno) }
}

/// Returns `true` if operator `opno` is strict.
///
/// # Safety
/// Must be called on a PostgreSQL backend thread with valid syscache state.
#[inline(always)]
pub unsafe fn op_strict(opno: u32) -> bool {
    // SAFETY: Caller guarantees valid backend syscache state.
    unsafe { externs::op_strict(opno) }
}

/// Returns the volatility category (`'i'`, `'s'`, `'v'`) of operator `opno`.
///
/// # Safety
/// Must be called on a PostgreSQL backend thread with valid syscache state.
#[inline(always)]
pub unsafe fn op_volatile(opno: u32) -> u8 {
    // SAFETY: Caller guarantees valid backend syscache state.
    unsafe { externs::op_volatile(opno) as u8 }
}

/// Returns the function name for `funcid`, or `None` if not found.
///
/// # Safety
/// Must be called on a PostgreSQL backend thread with valid syscache state.
#[inline]
pub unsafe fn func_name(funcid: u32) -> Option<String> {
    // SAFETY: `get_func_name` returns null or a `palloc`'d C string.
    unsafe { take_palloc_string(externs::get_func_name(funcid)) }
}

/// Returns the namespace OID of function `funcid`.
///
/// # Safety
/// Must be called on a PostgreSQL backend thread with valid syscache state.
#[inline(always)]
pub unsafe fn func_namespace(funcid: u32) -> u32 {
    // SAFETY: Caller guarantees valid backend syscache state.
    unsafe { server::get_func_namespace(funcid) }
}

/// Returns `true` if function `funcid` returns a set.
///
/// # Safety
/// Must be called on a PostgreSQL backend thread with valid syscache state.
#[inline(always)]
pub unsafe fn func_retset(funcid: u32) -> bool {
    // SAFETY: Caller guarantees valid backend syscache state.
    unsafe { externs::get_func_retset(funcid) }
}

/// Returns `true` if function `funcid` is strict.
///
/// # Safety
/// Must be called on a PostgreSQL backend thread with valid syscache state.
#[inline(always)]
pub unsafe fn func_strict(funcid: u32) -> bool {
    // SAFETY: Caller guarantees valid backend syscache state.
    unsafe { externs::func_strict(funcid) }
}

/// Returns the element type OID of an array type, or `InvalidOid` (0).
///
/// # Safety
/// Must be called on a PostgreSQL backend thread with valid syscache state.
#[inline(always)]
pub unsafe fn element_type(typid: u32) -> u32 {
    // SAFETY: Caller guarantees valid backend syscache state.
    unsafe { externs::get_element_type(typid) }
}

/// Returns the element type OID of an array type (unwrapping domains), or `InvalidOid` (0).
///
/// # Safety
/// Must be called on a PostgreSQL backend thread with valid syscache state.
#[inline(always)]
pub unsafe fn base_element_type(typid: u32) -> u32 {
    // SAFETY: Caller guarantees valid backend syscache state.
    unsafe { externs::get_base_element_type(typid) }
}

/// Unwraps domains to return `(base_typid, typmod)`.
///
/// # Safety
/// Must be called on a PostgreSQL backend thread with valid syscache state.
#[inline(always)]
pub unsafe fn base_type_and_typmod(typid: u32, mut typmod: i32) -> (u32, i32) {
    // SAFETY: `typmod` is a valid stack out-parameter.
    let base = unsafe { externs::getBaseTypeAndTypmod(typid, &raw mut typmod) };
    (base, typmod)
}

/// Looks up a support procedure in an opfamily by `(lefttype, righttype, procnum)`.
///
/// # Safety
/// Must be called on a PostgreSQL backend thread with valid syscache state.
#[inline(always)]
pub unsafe fn opfamily_proc(opfamily: u32, lefttype: u32, righttype: u32, procnum: i16) -> u32 {
    // SAFETY: Caller guarantees valid backend syscache state.
    unsafe { server::get_opfamily_proc(opfamily, lefttype, righttype, procnum) }
}

/// Returns `true` if operator `opno` belongs to `opfamily`.
///
/// # Safety
/// Must be called on a PostgreSQL backend thread with valid syscache state.
#[inline(always)]
pub unsafe fn op_in_opfamily(opno: u32, opfamily: u32) -> bool {
    // SAFETY: Caller guarantees valid backend syscache state.
    unsafe { externs::op_in_opfamily(opno, opfamily) }
}

/// Returns the `OidList` of mergejoinable btree opfamilies containing `opno`.
///
/// # Safety
/// Must be called on a PostgreSQL backend thread with valid syscache state.
#[inline(always)]
pub unsafe fn mergejoin_opfamilies(opno: u32) -> *mut List {
    // SAFETY: Caller guarantees valid backend syscache state.
    unsafe { externs::get_mergejoin_opfamilies(opno) }
}

/// Returns the tablespace OID for relation `relid`.
///
/// # Safety
/// Must be called on a PostgreSQL backend thread with valid syscache state.
#[inline(always)]
pub unsafe fn rel_tablespace(relid: u32) -> u32 {
    // SAFETY: Caller guarantees valid backend syscache state.
    unsafe { externs::get_rel_tablespace(relid) }
}

/// Returns the `relpersistence` byte (`b'p'`, `b'u'`, `b't'`) for relation `relid`.
///
/// # Safety
/// Must be called on a PostgreSQL backend thread with valid syscache state.
#[inline(always)]
pub unsafe fn rel_persistence(relid: u32) -> u8 {
    // SAFETY: Caller guarantees valid backend syscache state.
    unsafe { externs::get_rel_persistence(relid) as u8 }
}

/// Returns the type OID of attribute `(relid, attnum)`, or `InvalidOid` (0).
///
/// # Safety
/// Must be called on a PostgreSQL backend thread with valid syscache state.
#[inline(always)]
pub unsafe fn att_type(relid: u32, attnum: i16) -> u32 {
    // SAFETY: Caller guarantees valid backend syscache state.
    unsafe { externs::get_atttype(relid, attnum) }
}
