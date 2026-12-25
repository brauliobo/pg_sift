//! Live Rust FFI implementations replacing:
//! - `src/col/f2/scope/pack.c`
//! - `src/col/f2/scope/chunk_tree_open.c`

use core::ffi::c_void;
use core::ptr;
use core::slice;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::c_host::{sift_host_buffile_read_exact, sift_host_buffile_seek};
use crate::ffi_guard;

const SIFT_SCOPEREF_ACTIVE: u8 = 1;

pub use sift_abi::ffi::CSiftManifestScopeRef;

use super::cow_rt::sift_f2b_hook_ctree_open_run;
use super::cow_rt::sift_f2b_hook_scope_open_part_run;
use super::cow_rt::sift_f2b_hook_scope_open_ref_run;
use super::cow_rt::sift_f2b_hook_scope_pack_flat;
use super::pg_leaf::sift_pg_plan_scopes as sift_f2b_hook_plan_scopes;

/// Replaces `sift_f2_scope_ref` (`src/col/f2/scope/pack.c`).
///
/// # Safety
/// `plan` must be a valid `const SiftPlanSnapshot *`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_scope_ref(
    plan: *const c_void,
    ord: i32,
) -> *const CSiftManifestScopeRef {
    if plan.is_null() {
        return ptr::null();
    }
    let mut scopes_ptr: *const CSiftManifestScopeRef = ptr::null();
    let mut nscopes = 0i32;
    // SAFETY: reads `plan->scopes` and `plan->nscopes`.
    unsafe { sift_f2b_hook_plan_scopes(plan, &mut scopes_ptr, &mut nscopes) };
    if scopes_ptr.is_null() || nscopes <= 0 {
        return ptr::null();
    }
    // SAFETY: `scopes_ptr` holds `nscopes` valid `SiftManifestScopeRef` entries.
    let scopes = unsafe { slice::from_raw_parts(scopes_ptr, nscopes as usize) };
    for (i, s) in scopes.iter().enumerate() {
        if i32::from(s.scope_ord) == ord && (s.flags & SIFT_SCOPEREF_ACTIVE) != 0 {
            // SAFETY: `i < nscopes`.
            return unsafe { scopes_ptr.add(i) };
        }
    }
    ptr::null()
}

/// Replaces `sift_f2_scope_file_seek` (`src/col/f2/scope/pack.c`).
///
/// # Safety
/// `file` and `err` must be valid pointers.
pub(crate) unsafe fn sift_rs_f2b_scope_file_seek(
    file: *mut c_void,
    off: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let fileno = (off / (1u64 << 30)) as i32;
        let offset = (off % (1u64 << 30)) as i64;
        crate::guard::host_try(|eb| {
            // SAFETY: `sift_host_buffile_seek` wraps `BufFileSeek` inside `SIFT_HOST_TRY`.
            unsafe { sift_host_buffile_seek(file.cast(), fileno, offset, 0, eb) }
        })
    })
}

/// Replaces `sift_f2_scope_file_read` (`src/col/f2/scope/pack.c`).
///
/// # Safety
/// `file`, `out` (`len` bytes), and `err` must be valid pointers.
pub(crate) unsafe fn sift_rs_f2b_scope_file_read(
    file: *mut c_void,
    off: u64,
    len: u64,
    out: *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let fileno = (off / (1u64 << 30)) as i32;
        let offset = (off % (1u64 << 30)) as i64;
        crate::guard::host_try(|eb| {
            // SAFETY: guarded seek.
            unsafe { sift_host_buffile_seek(file.cast(), fileno, offset, 0, eb) }
        })?;
        if len > 0 {
            crate::guard::host_try(|eb| {
                // SAFETY: guarded read into `out` (`len` bytes).
                unsafe { sift_host_buffile_read_exact(file.cast(), out, len as usize, eb) }
            })?;
        }
        Ok(())
    })
}

/// Replaces `sift_f2_scope_pack` (`src/col/f2/scope/pack.c`).
///
/// # Safety
/// `obj`, `out`, and `err` must be valid pointers.
pub(crate) unsafe fn sift_rs_f2b_scope_pack(
    obj: *const c_void,
    out: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: guarded pack inside `SIFT_HOST_TRY`.
            unsafe { sift_f2b_hook_scope_pack_flat(obj, out, eb) }
        })
    })
}

/// Replaces `sift_f2_scope_open_part` (`src/col/f2/scope/pack.c`).
///
/// # Safety
/// `rel`, `part`, `m`, `ok_out`, and `err` must be valid pointers.
pub(crate) unsafe fn sift_rs_f2b_scope_open_part(
    rel: *mut c_void,
    part: *const c_void,
    m: *mut c_void,
    flags: u32,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut ok = false;
        crate::guard::host_try(|eb| {
            // SAFETY: guarded open inside `SIFT_HOST_TRY`.
            unsafe { sift_f2b_hook_scope_open_part_run(rel, part, m, flags, &mut ok, eb) }
        })?;
        // SAFETY: `ok_out` is writable.
        unsafe { *ok_out = ok };
        Ok(())
    })
}

/// Replaces `sift_f2_scope_open_ref` (`src/col/f2/scope/pack.c`).
///
/// # Safety
/// `rel`, `sref`, `m`, and `err` must be valid pointers.
pub(crate) unsafe fn sift_rs_f2b_scope_open_ref(
    rel: *mut c_void,
    sref: *const CSiftManifestScopeRef,
    m: *mut c_void,
    flags: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: guarded open_ref inside `SIFT_HOST_TRY`.
            unsafe { sift_f2b_hook_scope_open_ref_run(rel, sref, m, flags, eb) }
        })
    })
}

/// Replaces `sift_scope_ctree_open` (`src/col/f2/scope/chunk_tree_open.c`).
///
/// # Safety
/// `rel`, `part`, `m`, `ok_out`, and `err` must be valid pointers.
pub(crate) unsafe fn sift_rs_f2b_ctree_open(
    rel: *mut c_void,
    part: *const c_void,
    m: *mut c_void,
    flags: u32,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut ok = false;
        crate::guard::host_try(|eb| {
            // SAFETY: guarded ctree open inside `SIFT_HOST_TRY`.
            unsafe { sift_f2b_hook_ctree_open_run(rel, part, m, flags, &mut ok, eb) }
        })?;
        // SAFETY: `ok_out` is writable.
        unsafe { *ok_out = ok };
        Ok(())
    })
}
