//! Shared C-ABI structs, constants, `extern "C"` declarations, and PG helpers for `crate::col`.

#[cfg(feature = "host-pg")]
use core::ffi::{c_char, c_int, c_void};
#[cfg(feature = "host-pg")]
use core::ptr;

#[cfg(feature = "host-pg")]
use sift_abi::{SiftErrBuf, SiftStatus};
#[cfg(all(feature = "host-pg", feature = "testing"))]
use sift_host::SiftError;

#[cfg(feature = "host-pg")]
use crate::col::am::host_a::cm_op;
#[cfg(all(feature = "host-pg", feature = "testing"))]
use crate::col::pg_prim::sift_cpg_arg_i32;
#[cfg(feature = "host-pg")]
use crate::col::pg_prim::{
    CpgCall, sift_cpg_arg_cstr, sift_cpg_arg_isnull, sift_cpg_index_open, sift_cpg_mcxt_current,
    sift_cpg_palloc, sift_cpg_strinfo_init,
};
#[cfg(all(feature = "host-pg", feature = "testing"))]
use crate::guard::host_try;

#[cfg(feature = "host-pg")]
pub(crate) const OP_CATMEMO_BEGIN: i32 = 2;
#[cfg(feature = "host-pg")]
pub(crate) const OP_CATMEMO_VALID: i32 = 3;
#[cfg(feature = "host-pg")]
#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_CHINT_NUM64;
#[cfg(feature = "host-pg")]
#[allow(unused_imports)]
pub(crate) use crate::abi::consts::SIFT_ENC_FRAMED;
#[cfg(feature = "host-pg")]
#[allow(unused_imports)]
pub(crate) use crate::abi::consts::SIFT_ENC_MASK;
#[cfg(feature = "host-pg")]
pub(crate) const SIFT_SCOPE_JOURNALS: usize = 3;
#[cfg(feature = "host-pg")]
pub(crate) const SRC_JSONCAST: u8 = 1;
#[cfg(feature = "host-pg")]
pub(crate) const SRC_TEXTIO: u8 = 2;
#[cfg(feature = "host-pg")]
pub(crate) const WJB_ELEM: c_int = 3;
#[cfg(feature = "host-pg")]
pub(crate) const WJB_KEY: c_int = 1;

/// Initializes a PostgreSQL `StringInfoData` buffer via `sift_cpg_strinfo_init`.
///
/// # Safety
/// Must be called on a PostgreSQL backend thread; `err` must be valid.
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) unsafe fn init_strinfo(
    err: *mut SiftErrBuf,
) -> Result<crate::f2d_storage_ffi::granule_abi::CStringInfoData, SiftStatus> {
    let mut s = crate::f2d_storage_ffi::granule_abi::CStringInfoData {
        data: ptr::null_mut(),
        len: 0,
        maxlen: 0,
        cursor: 0,
        pad: 0,
    };
    // SAFETY: `s` is valid writable storage for `StringInfoData`.
    let st = unsafe { sift_cpg_strinfo_init((&raw mut s).cast(), err) };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    Ok(s)
}

/// Allocates an array of `count` `T` values in `CurrentMemoryContext`.
///
/// # Safety
/// Must be called on a PostgreSQL backend thread; `err` must be valid.
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) unsafe fn palloc_array<T>(
    count: usize,
    zero: bool,
    err: *mut SiftErrBuf,
) -> Result<*mut T, SiftStatus> {
    let mut arr = ptr::null_mut();
    // SAFETY: `sift_cpg_palloc` allocates in the active PostgreSQL memory context.
    let st = unsafe {
        sift_cpg_palloc(
            sift_cpg_mcxt_current(),
            count * core::mem::size_of::<T>(),
            zero,
            &mut arr,
            err,
        )
    };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    Ok(arr.cast::<T>())
}

/// Opens a relation via `cm_op(12, subop=15)` (`try_relation_open`).
///
/// # Safety
/// Must be called on a PostgreSQL backend thread; `err` must be valid.
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) unsafe fn try_open_rel_op(
    relid: u32,
    lockmode: c_int,
    err: *mut SiftErrBuf,
) -> Result<*mut c_void, SiftStatus> {
    let mut c = CpgCall::default()
        .i(0, 15)
        .u(0, u64::from(relid))
        .i(1, i64::from(lockmode));
    // SAFETY: delegates to PG leaf op 12/15.
    let st = unsafe { cm_op(12, &mut c, err) };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    Ok(c.p[1])
}

/// Resolves a schema-qualified relation OID via `cm_op(12, subop=18)`.
///
/// # Safety
/// Must be called on a PostgreSQL backend thread; pointers must be valid C strings or null.
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) unsafe fn resolve_scope_rel(
    hoid: u32,
    schema: *const c_char,
    name: *const c_char,
    lockmode: c_int,
    missing_ok: bool,
    err: *mut SiftErrBuf,
) -> Result<u32, SiftStatus> {
    let mut oc = CpgCall::default()
        .i(0, 18)
        .u(0, u64::from(hoid))
        .p(0, schema.cast_mut().cast())
        .p(1, name.cast_mut().cast())
        .i(1, i64::from(lockmode))
        .b(0, missing_ok);
    // SAFETY: delegates to PG leaf op 12/18.
    let st = unsafe { cm_op(12, &mut oc, err) };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    Ok(oc.u[1] as u32)
}

/// Fetches the index OID array of a heap relation via `cm_op(13, subop=7)`.
///
/// # Safety
/// `rel` must be a valid open PostgreSQL `Relation`.
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) unsafe fn rel_index_oids(
    rel: *mut c_void,
    err: *mut SiftErrBuf,
) -> Result<(*mut u32, usize), SiftStatus> {
    let mut lc = CpgCall::default().i(0, 7).p(0, rel);
    // SAFETY: delegates to PG leaf op 13/7.
    let st = unsafe { cm_op(13, &mut lc, err) };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    Ok((lc.p[1].cast::<u32>(), lc.i[1] as usize))
}

/// Looks up the column AM ops vtable for `index` by querying its format major via `cm_op(17, 1)`.
///
/// # Safety
/// `index` must be a valid open PostgreSQL index `Relation`.
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) unsafe fn col_ops_for_index(
    index: *mut c_void,
    err: *mut SiftErrBuf,
) -> Result<*const c_void, SiftStatus> {
    let mut c = CpgCall::default().i(0, 1).p(0, index);
    // SAFETY: delegates to PG leaf op 17/1.
    let st = unsafe { cm_op(17, &mut c, err) };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    let mut ops = ptr::null();
    // SAFETY: resolves static ops table for format major.
    let st = unsafe {
        crate::table::col_am::router::sift_rs_col_ops_of_major(c.u[0] as u16, &mut ops, err)
    };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    Ok(ops)
}

/// Opens an index by OID from `c.u[0]` with lock mode `c.i[lock_idx]` and stores it in `c.p[0]`.
///
/// # Safety
/// Must be called on a PostgreSQL backend thread; `eb` must be valid.
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) unsafe fn open_index_into(
    c: &mut CpgCall,
    lock_idx: usize,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = ptr::null_mut();
    // SAFETY: delegates to `sift_cpg_index_open`.
    let st = unsafe { sift_cpg_index_open(c.u[0] as u32, c.i[lock_idx] as c_int, &mut r, eb) };
    if st == SiftStatus::Ok {
        c.p[0] = r;
    }
    st
}

/// Reads an optional C-string PG function argument (`NULL` -> null pointer).
///
/// # Safety
/// `fcinfo` and `err` must be valid PostgreSQL call pointers.
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) unsafe fn arg_cstr_opt(
    fcinfo: *mut c_void,
    argno: c_int,
    err: *mut SiftErrBuf,
) -> Result<*mut c_char, SiftStatus> {
    // SAFETY: checks nullness of `argno` in `fcinfo`.
    if unsafe { sift_cpg_arg_isnull(fcinfo, argno) } {
        return Ok(ptr::null_mut());
    }
    let mut s = ptr::null_mut();
    // SAFETY: extracts non-null text arg as C string.
    let st = unsafe { sift_cpg_arg_cstr(fcinfo, argno, &mut s, err) };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    Ok(s)
}

/// Reads an optional `i32` PG function argument (`NULL` -> `0`).
///
/// # Safety
/// `fcinfo` must be a valid PostgreSQL `FunctionCallInfo`.
#[cfg(all(feature = "host-pg", feature = "testing"))]
#[inline]
pub(crate) unsafe fn arg_i32_or_zero(fcinfo: *mut c_void, argno: c_int) -> i64 {
    // SAFETY: reads null flag and i32 arg from `fcinfo`.
    if unsafe { sift_cpg_arg_isnull(fcinfo, argno) } {
        0
    } else {
        i64::from(unsafe { sift_cpg_arg_i32(fcinfo, argno) })
    }
}

/// Raises a PostgreSQL error with SQLSTATE `tag` and `msg` via `sift_r3_raise_err_try`.
#[cfg(all(feature = "host-pg", feature = "testing"))]
pub(crate) fn raise_col_err(tag: c_int, msg: &str) -> Result<(), SiftError> {
    let c_msg = std::ffi::CString::new(msg)
        .unwrap_or_else(|_| std::ffi::CString::new("sift error").unwrap_or_default());
    // SAFETY: `sift_r3_raise_err_try` runs inside `SIFT_HOST_TRY`.
    host_try(|eb| unsafe {
        crate::table::common::sift_r3_raise_err_try(
            tag,
            c_msg.as_ptr(),
            ptr::null(),
            ptr::null(),
            eb,
        )
    })
}

/// Copies a static table of C function pointers into an output slot array.
///
/// # Safety
/// `dst` must be writable for `src.len()` pointers.
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) unsafe fn write_fn_table(dst: *mut *mut c_void, src: &[*const c_void]) {
    // SAFETY: caller guarantees `dst` has capacity for `src.len()` pointers.
    unsafe { ptr::copy_nonoverlapping(src.as_ptr().cast::<*mut c_void>(), dst, src.len()) };
}
