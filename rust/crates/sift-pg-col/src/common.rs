//! Shared C-ABI structs, constants, `extern "C"` declarations, and PG helpers for `crate::col`.

#[cfg(feature = "host-pg")]
use crate::leaves::access;
#[cfg(feature = "host-pg")]
use core::ffi::{c_int, c_void};
#[cfg(feature = "host-pg")]
use core::ptr;
#[cfg(feature = "host-pg")]
use sift_pg_base::pg::CallArgs;
#[cfg(feature = "host-pg")]
use sift_pg_base::pg::{externs::initStringInfo, guard};

#[cfg(feature = "host-pg")]
use sift_host::SiftError;
#[cfg(feature = "host-pg")]
use sift_pg_base::guard::host_out;
#[cfg(feature = "host-pg")]
use sift_pg_base::host_result;

#[cfg(feature = "host-pg")]
pub use crate::abi::consts::SIFT_CHINT_NUM64;
#[cfg(feature = "host-pg")]
pub use crate::abi::consts::SIFT_ENC_FRAMED;
#[cfg(feature = "host-pg")]
pub use crate::abi::consts::SIFT_ENC_MASK;
#[cfg(feature = "host-pg")]
pub const SIFT_SCOPE_JOURNALS: usize = 3;
#[cfg(feature = "host-pg")]
pub const SRC_JSONCAST: u8 = 1;
#[cfg(feature = "host-pg")]
pub const SRC_TEXTIO: u8 = 2;
#[cfg(feature = "host-pg")]
pub const WJB_ELEM: c_int = 3;
#[cfg(feature = "host-pg")]
pub const WJB_KEY: c_int = 1;

/// Runs a fallible relation-scoped entrypoint body, returning `default` if `rel` is `None`.
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) fn rel_entry_out<'a, T>(
    rel: Option<&'a sift_abi::HostRel>,
    default: T,
    f: impl FnOnce(&'a sift_abi::HostRel) -> Result<T, SiftError>,
) -> T {
    rel_entry_write(rel, default, |rel, out| {
        *out = f(rel)?;
        Ok(())
    })
}

/// Runs a fallible relation-scoped entrypoint writing into `out`, returning `default` if `rel` is `None`.
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) fn rel_entry_write<'a, T>(
    rel: Option<&'a sift_abi::HostRel>,
    default: T,
    f: impl FnOnce(&'a sift_abi::HostRel, &mut T) -> Result<(), SiftError>,
) -> T {
    let Some(rel) = rel else { return default };
    // SAFETY: caller enters from a PostgreSQL backend with a live relation handle.
    unsafe { sift_pg_base::pg::frame::pg_result_out(rel.as_ptr(), default, |out| f(rel, out)) }
}

/// Runs a fallible relation-scoped entrypoint returning `()`, no-op if `rel` is `None`.
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) fn rel_entry(rel: Option<&sift_abi::HostRel>, f: impl FnOnce(&sift_abi::HostRel) -> Result<(), SiftError>) {
    let Some(rel) = rel else { return };
    // SAFETY: caller enters from a PostgreSQL backend with a live relation handle.
    unsafe { sift_pg_base::pg::frame::pg_result(rel.as_ptr(), || f(rel)) };
}

/// Runs a fallible relation-independent entrypoint returning `()`.
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) fn global_entry(f: impl FnOnce() -> Result<(), SiftError>) {
    // SAFETY: caller enters from a PostgreSQL backend with no live `Drop` frames across `ereport`.
    unsafe { sift_pg_base::pg::frame::global::result(f) };
}

/// Runs a fallible relation-independent entrypoint writing into `out`.
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) fn global_entry_write<T>(default: T, f: impl FnOnce(&mut T) -> Result<(), SiftError>) -> T {
    // SAFETY: caller enters from a PostgreSQL backend with no live `Drop` frames across `ereport`.
    unsafe { sift_pg_base::pg::frame::global::result_out(default, f) }
}

/// Runs a fallible relation-independent entrypoint returning `T`.
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) fn global_entry_out<T>(default: T, f: impl FnOnce() -> Result<T, SiftError>) -> T {
    global_entry_write(default, |out| {
        *out = f()?;
        Ok(())
    })
}

/// Initializes a PostgreSQL `StringInfoData` buffer.
///
/// # Safety
/// Must be called on a PostgreSQL backend thread.
#[cfg(feature = "host-pg")]
#[inline]
pub fn init_strinfo() -> Result<sift_pg_core::abi::CStringInfoData, SiftError> {
    let mut s = sift_pg_core::abi::CStringInfoData { data: ptr::null_mut(), len: 0, maxlen: 0, cursor: 0, pad: 0 };
    // SAFETY: `s` is valid writable storage for `StringInfoData`.
    unsafe { guard(|| initStringInfo((&raw mut s).cast()))? };
    Ok(s)
}

/// Allocates an array of `count` `T` values in `CurrentMemoryContext`.
///
/// # Safety
/// Must be called on a PostgreSQL backend thread.
#[cfg(feature = "host-pg")]
#[inline]
pub fn palloc_array<T>(count: usize, zero: bool) -> Result<*mut T, SiftError> {
    let bytes =
        count.checked_mul(core::mem::size_of::<T>()).ok_or_else(|| SiftError::oom("allocation size overflow", ""))?;
    Ok(crate::pg_prim::sift_cpg_palloc(None, bytes, zero)?.cast::<T>())
}

///
/// # Safety
/// Must be called on a PostgreSQL backend thread; pointers must be valid C strings or null.
#[cfg(feature = "host-pg")]
#[inline]
pub fn resolve_scope_rel(
    hoid: u32,
    schema: Option<&core::ffi::CStr>,
    name: &core::ffi::CStr,
    lockmode: c_int,
    missing_ok: bool,
) -> Result<u32, SiftError> {
    let oid = host_out(0u64, |out, eb| unsafe {
        access::sift_cm_relation_oid(
            u64::from(hoid),
            schema.map_or(ptr::null(), |s| s.as_ptr()),
            name.as_ptr().cast(),
            i64::from(lockmode),
            missing_ok,
            out,
            eb,
        )
    })?;
    Ok(oid as u32)
}

#[cfg(feature = "host-pg")]
pub fn rel_index_oids(rel: &sift_abi::HostRel) -> Result<Vec<u32>, SiftError> {
    let (mut count, mut data) = (0i64, ptr::null_mut());
    unsafe {
        host_result!(access::sift_cm_index_oids(rel.as_ptr().cast(), &mut data, &mut count))?;
        let ids = sift_pg_base::pg::PgSlice::from_raw(ptr::slice_from_raw_parts_mut(
            data.cast::<u32>(),
            count.max(0) as usize,
        ));
        Ok(ids.as_deref().unwrap_or_default().to_vec())
    }
}
///
/// # Safety
/// `index` must be a valid open PostgreSQL index `Relation`.
#[cfg(feature = "host-pg")]
#[inline]
pub fn col_ops_for_index(index: &sift_abi::HostRel) -> Result<*const c_void, SiftError> {
    // SAFETY: `index` is a valid open index relation; resolves static ops table for format major.
    unsafe {
        let major = host_out(0u64, |out, eb| access::sift_cm_major(index.as_ptr().cast(), out, eb))?;
        host_out(ptr::null(), |out, eb| crate::host::table::sift_rs_col_ops_of_major(major as u16, out, eb))
    }
}

/// Reads an optional C-string PG function argument (`NULL` -> `None`).
///
/// # Safety
/// Argument `argno` is a `text` value.
#[cfg(feature = "host-pg")]
#[inline]
pub fn arg_cstr_opt(fcinfo: &sift_abi::HostCallInfo, argno: usize) -> Result<Option<std::ffi::CString>, SiftError> {
    if fcinfo.args().is_null(argno) {
        return Ok(None);
    }
    // SAFETY: the caller upholds the contract.
    crate::pg_prim::sift_cpg_arg_cstr(fcinfo, argno).map(Some)
}

/// Reads an optional `i32` PG function argument (`NULL` -> `0`).
#[cfg(all(feature = "host-pg", feature = "testing"))]
#[inline]
pub fn arg_i32_or_zero(fcinfo: &sift_abi::HostCallInfo, argno: c_int) -> i64 {
    if fcinfo.args().is_null(argno as usize) { 0 } else { i64::from(fcinfo.args().value::<i32>(argno as usize)) }
}

/// Raises a PostgreSQL error with SQLSTATE `code`, `msg`, and `hint`.
#[cfg(feature = "host-pg")]
pub fn raise_err_with_hint(code: c_int, msg: &str, hint: &str) -> Result<(), SiftError> {
    let msg = sift_pg_base::cstr::cstring_lossy(msg);
    let hint = sift_pg_base::cstr::cstring_lossy(hint);
    // SAFETY: `sift_r3_raise_err_try` runs inside `SIFT_HOST_TRY`.
    unsafe {
        sift_pg_base::host_result!(crate::host::table::sift_r3_raise_err_try(
            code,
            msg.as_ptr(),
            ptr::null(),
            hint.as_ptr(),
        ))
    }
}

/// Raises a PostgreSQL error with SQLSTATE `tag` and `msg` via `sift_r3_raise_err_try`.
#[cfg(all(feature = "host-pg", feature = "testing"))]
pub fn raise_col_err(tag: c_int, msg: &str) -> Result<(), SiftError> {
    let c_msg =
        std::ffi::CString::new(msg).unwrap_or_else(|_| std::ffi::CString::new("sift error").unwrap_or_default());
    // SAFETY: `sift_r3_raise_err_try` runs inside `SIFT_HOST_TRY`.
    unsafe {
        sift_pg_base::host_result!(crate::host::table::sift_r3_raise_err_try(
            tag,
            c_msg.as_ptr(),
            ptr::null(),
            ptr::null()
        ))
    }
}

#[cfg(feature = "host-pg")]
pub(crate) use sift_pg_base::cstr::cstr_lossy;

/// Runs `f` inside `catch_unwind`, writing any error into `err`.
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) fn run_err(
    err: &mut sift_abi::SiftErrBuf,
    f: impl FnOnce() -> Result<(), SiftError>,
) -> sift_abi::SiftStatus {
    // SAFETY: `err` is a valid, aligned, exclusively borrowed `SiftErrBuf`.
    unsafe { crate::guard::run_ffi(err, f) }
}
