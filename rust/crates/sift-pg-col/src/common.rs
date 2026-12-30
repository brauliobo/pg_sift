//! Shared C-ABI structs, constants, `extern "C"` declarations, and PG helpers for `crate::col`.

#[cfg(feature = "host-pg")]
use crate::leaves::access;
#[cfg(feature = "host-pg")]
use core::ffi::{c_char, c_int, c_void};
#[cfg(feature = "host-pg")]
use core::ptr;

#[cfg(feature = "host-pg")]
use sift_host::SiftError;
#[cfg(feature = "host-pg")]
use sift_pg_base::guard::host_out;
#[cfg(feature = "host-pg")]
use sift_pg_base::host_result;

#[cfg(all(feature = "host-pg", feature = "testing"))]
use crate::pg_prim::sift_cpg_arg_i32;
#[cfg(feature = "host-pg")]
use crate::{
    pg_prim::sift_cpg_arg_cstr, pg_prim::sift_cpg_arg_isnull, pg_prim::sift_cpg_mcxt_current,
    pg_prim::sift_cpg_palloc, pg_prim::sift_cpg_strinfo_init,
};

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

/// Initializes a PostgreSQL `StringInfoData` buffer via `sift_cpg_strinfo_init`.
///
/// # Safety
/// Must be called on a PostgreSQL backend thread.
#[cfg(feature = "host-pg")]
#[inline]
pub unsafe fn init_strinfo() -> Result<sift_pg_core::abi::CStringInfoData, SiftError> {
    let mut s = sift_pg_core::abi::CStringInfoData {
        data: ptr::null_mut(),
        len: 0,
        maxlen: 0,
        cursor: 0,
        pad: 0,
    };
    // SAFETY: `s` is valid writable storage for `StringInfoData`.
    unsafe { host_result!(sift_cpg_strinfo_init((&raw mut s).cast()))? };
    Ok(s)
}

/// Allocates an array of `count` `T` values in `CurrentMemoryContext`.
///
/// # Safety
/// Must be called on a PostgreSQL backend thread.
#[cfg(feature = "host-pg")]
#[inline]
pub unsafe fn palloc_array<T>(count: usize, zero: bool) -> Result<*mut T, SiftError> {
    let bytes = count
        .checked_mul(core::mem::size_of::<T>())
        .ok_or_else(|| SiftError::oom("allocation size overflow", ""))?;
    // SAFETY: `sift_cpg_palloc` allocates in the active PostgreSQL memory context.
    let arr = host_out(ptr::null_mut(), |out, eb| unsafe {
        sift_cpg_palloc(sift_cpg_mcxt_current(), bytes, zero, out, eb)
    })?;
    Ok(arr.cast::<T>())
}

///
/// # Safety
/// Must be called on a PostgreSQL backend thread.
#[cfg(feature = "host-pg")]
#[inline]
pub unsafe fn try_open_rel_op(relid: u32, lockmode: c_int) -> Result<*mut c_void, SiftError> {
    host_out(ptr::null_mut(), |out, eb| unsafe {
        access::sift_cm_try_open(u64::from(relid), i64::from(lockmode), out, eb)
    })
}

///
/// # Safety
/// Must be called on a PostgreSQL backend thread; pointers must be valid C strings or null.
#[cfg(feature = "host-pg")]
#[inline]
pub unsafe fn resolve_scope_rel(
    hoid: u32,
    schema: *const c_char,
    name: *const c_char,
    lockmode: c_int,
    missing_ok: bool,
) -> Result<u32, SiftError> {
    let oid = host_out(0u64, |out, eb| unsafe {
        access::sift_cm_relation_oid(
            u64::from(hoid),
            schema.cast_mut().cast(),
            name.cast_mut().cast(),
            i64::from(lockmode),
            missing_ok,
            out,
            eb,
        )
    })?;
    Ok(oid as u32)
}

///
/// # Safety
/// `rel` must be a valid open PostgreSQL `Relation`.
#[cfg(feature = "host-pg")]
#[inline]
pub unsafe fn rel_index_oids(rel: *mut sift_abi::HostRel) -> Result<(*mut u32, usize), SiftError> {
    let (mut lc_i1, mut lc_p1) = (0i64, ptr::null_mut());
    unsafe {
        host_result!(access::sift_cm_index_oids(
            rel.cast(),
            &mut lc_p1,
            &mut lc_i1
        ))?
    };
    Ok((lc_p1.cast::<u32>(), lc_i1 as usize))
}

///
/// # Safety
/// `index` must be a valid open PostgreSQL index `Relation`.
#[cfg(feature = "host-pg")]
#[inline]
pub unsafe fn col_ops_for_index(index: *mut sift_abi::HostRel) -> Result<*const c_void, SiftError> {
    let major = host_out(0u64, |out, eb| unsafe {
        access::sift_cm_major(index.cast(), out, eb)
    })?;
    // SAFETY: resolves static ops table for format major.
    host_out(ptr::null(), |out, eb| unsafe {
        crate::host::table::sift_rs_col_ops_of_major(major as u16, out, eb)
    })
}

/// Reads an optional C-string PG function argument (`NULL` -> null pointer).
///
/// # Safety
/// `fcinfo` must be a valid PostgreSQL call pointer.
#[cfg(feature = "host-pg")]
#[inline]
pub unsafe fn arg_cstr_opt(
    fcinfo: *mut sift_abi::HostCallInfo,
    argno: c_int,
) -> Result<*mut c_char, SiftError> {
    // SAFETY: checks nullness of `argno` in `fcinfo`.
    if unsafe { sift_cpg_arg_isnull(fcinfo, argno) } {
        return Ok(ptr::null_mut());
    }
    // SAFETY: extracts non-null text arg as C string.
    host_out(ptr::null_mut(), |out, eb| unsafe {
        sift_cpg_arg_cstr(fcinfo, argno, out, eb)
    })
}

/// Reads an optional `i32` PG function argument (`NULL` -> `0`).
///
/// # Safety
/// `fcinfo` must be a valid PostgreSQL `FunctionCallInfo`.
#[cfg(all(feature = "host-pg", feature = "testing"))]
#[inline]
pub unsafe fn arg_i32_or_zero(fcinfo: *mut sift_abi::HostCallInfo, argno: c_int) -> i64 {
    // SAFETY: reads null flag and i32 arg from `fcinfo`.
    if unsafe { sift_cpg_arg_isnull(fcinfo, argno) } {
        0
    } else {
        i64::from(unsafe { sift_cpg_arg_i32(fcinfo, argno) })
    }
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
    let c_msg = std::ffi::CString::new(msg)
        .unwrap_or_else(|_| std::ffi::CString::new("sift error").unwrap_or_default());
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

/// Converts a nullable C string pointer into a lossy `Cow<'static, str>`.
///
/// # Safety
/// If non-null, `p` must point to a valid NUL-terminated C string valid for `'static`.
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) unsafe fn cstr_lossy(p: *const c_char) -> std::borrow::Cow<'static, str> {
    if p.is_null() {
        std::borrow::Cow::Borrowed("")
    } else {
        unsafe { core::ffi::CStr::from_ptr(p) }.to_string_lossy()
    }
}

/// Copies a static table of C function pointers into an output slot array.
///
/// # Safety
/// `dst` must be writable for `src.len()` pointers.
#[cfg(feature = "host-pg")]
#[inline]
pub unsafe fn write_fn_table(dst: *mut *mut c_void, src: &[*const c_void]) {
    // SAFETY: caller guarantees `dst` has capacity for `src.len()` pointers.
    unsafe { sift_pg_base::guard::copy_opt(src.as_ptr().cast::<*mut c_void>(), dst, src.len()) };
}
