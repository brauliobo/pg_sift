//! Shared test-only helpers and `col/f2/test_int.h` C-ABI exports.

use core::ffi::{c_int, c_void};
use core::{ptr, slice};

use sift_abi::format::SIFT_BOUND_BYTES;

use crate::f2::storage::abi::base::pg_alloc;
use crate::f2::storage::abi::structs::{
    CSiftPart, CSiftPartDesc, CSiftPartSpec, CSiftPartitionEntry,
};
use crate::f2::storage::common::{pg_rs_call, pg_rs_call_out};
use crate::f2::storage::test_sql::host::{
    REL_OPEN_COL_INDEX, REL_OPEN_INDEX, RelGuard, arg_array_copy, arg_oid, arg_raw, err_msg,
    err_null,
};

pub use crate::f2::storage::abi::consts::{F2_NCOLS, F2T_PART_COMPACT, F2T_SPLIT_LOCK_BLKNO};

use super::common::*;

/* ---- C-ABI exports declared in src/col/f2/journal.h ---- */

/// # Safety
/// C-ABI export of `f2t_spec` (`src/col/f2/journal.h`).
pub unsafe extern "C" fn f2t_spec(preagg: bool) -> CSiftPartSpec {
    make_test_spec(preagg)
}

/// # Safety
/// `out` must point to at least `SIFT_BOUND_BYTES` writable bytes.
pub unsafe extern "C" fn f2t_key(v: i64, out: *mut u8) {
    let k = encode_key(v);
    // SAFETY: caller guarantees `out` has `SIFT_BOUND_BYTES` writable bytes.
    unsafe { ptr::copy_nonoverlapping(k.as_ptr(), out, SIFT_BOUND_BYTES) };
}

/// # Safety
/// C-ABI export of `f2t_tid`.
pub unsafe extern "C" fn f2t_tid(base: i64, i: c_int) -> u64 {
    make_tid(base, i)
}

unsafe fn open_rel_capi(
    fcinfo: *mut sift_abi::HostCallInfo,
    lockmode: c_int,
    open_kind: i64,
) -> *mut c_void {
    // SAFETY: `pg_rs_call_out` raises PG error only after dropping Rust locals.
    unsafe {
        pg_rs_call_out(ptr::null_mut(), ptr::null_mut(), |out, eb| {
            crate::guard::run_ffi(eb, || {
                let g = RelGuard::open(arg_oid(fcinfo, 0)?, i64::from(lockmode), open_kind, 0, 0)?;
                *out = g.into_raw().cast();
                Ok(())
            })
        })
    }
}

/// # Safety
/// C-ABI export of `f2t_open_index`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn f2t_open_index(
    fcinfo: *mut sift_abi::HostCallInfo,
    lockmode: c_int,
) -> *mut sift_abi::HostRel {
    // SAFETY: delegates to `open_rel_capi`.
    unsafe { open_rel_capi(fcinfo, lockmode, REL_OPEN_INDEX).cast() }
}

/// # Safety
/// C-ABI export of `f2t_open_col_index`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn f2t_open_col_index(
    fcinfo: *mut sift_abi::HostCallInfo,
    lockmode: c_int,
) -> *mut c_void {
    // SAFETY: delegates to `open_rel_capi`.
    unsafe { open_rel_capi(fcinfo, lockmode, REL_OPEN_COL_INDEX) }
}

/// # Safety
/// `fcinfo` and `buf` (`SIFT_BOUND_BYTES`) must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn f2t_arg_bound(
    fcinfo: *mut sift_abi::HostCallInfo,
    n: c_int,
    buf: *mut u8,
) -> *const u8 {
    // SAFETY: `pg_rs_call_out` raises PG error only after dropping Rust locals.
    unsafe {
        pg_rs_call_out(ptr::null_mut(), buf.cast_const(), |out, eb| {
            crate::guard::run_ffi(eb, || {
                let k = arg_bound_rs(fcinfo, n)?;
                // SAFETY: caller guarantees `buf` holds `SIFT_BOUND_BYTES`.
                ptr::copy_nonoverlapping(k.as_ptr(), buf, SIFT_BOUND_BYTES);
                *out = buf.cast_const();
                Ok(())
            })
        })
    }
}

/// # Safety
/// `fcinfo` and `ng` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn f2t_arg_gens(
    fcinfo: *mut sift_abi::HostCallInfo,
    argno: c_int,
    ng: *mut c_int,
) -> *mut u64 {
    // SAFETY: `pg_rs_call_out` raises PG error only after dropping Rust locals.
    unsafe {
        pg_rs_call_out(ptr::null_mut(), ptr::null_mut(), |out, eb| {
            crate::guard::run_ffi(eb, || {
                let (_, isnull, _) = arg_raw(fcinfo, argno)?;
                if isnull {
                    return Err(err_null("sift: generations array must not be null"));
                }
                let (vals, has_nulls) = arg_array_copy::<u64>(fcinfo, argno)?;
                if has_nulls {
                    return Err(err_null("sift: generations array must not contain nulls"));
                }
                let n = vals.len();
                let mem = pg_alloc(
                    ptr::null_mut(),
                    n.max(1) * core::mem::size_of::<u64>(),
                    false,
                )
                .cast::<u64>();
                if n > 0 {
                    ptr::copy_nonoverlapping(vals.as_ptr(), mem, n);
                }
                *ng = n as c_int;
                *out = mem;
                Ok(())
            })
        })
    }
}

/// # Safety
/// `rel`, `fcinfo`, `n`, and `entry` must be valid.
pub unsafe extern "C" fn f2t_find_parts(
    rel: *mut sift_abi::HostRel,
    fcinfo: *mut sift_abi::HostCallInfo,
    idarg: c_int,
    loarg: c_int,
    n: *mut c_int,
    entry: *mut CSiftPartitionEntry,
) -> *mut CSiftPartDesc {
    // SAFETY: `pg_rs_call_out` raises PG error only after dropping Rust locals.
    unsafe {
        pg_rs_call_out(rel, ptr::null_mut(), |out, eb| {
            crate::guard::run_ffi(eb, || {
                let (e, parts) = find_parts_rs(rel, fcinfo, idarg, loarg)?;
                *entry = e;
                let cnt = parts.len();
                *n = cnt as c_int;
                if cnt == 0 {
                    *out = ptr::null_mut();
                } else {
                    let mem = pg_alloc(
                        ptr::null_mut(),
                        cnt * core::mem::size_of::<CSiftPartDesc>(),
                        false,
                    )
                    .cast::<CSiftPartDesc>();
                    ptr::copy_nonoverlapping(parts.as_ptr(), mem, cnt);
                    *out = mem;
                }
                Ok(())
            })
        })
    }
}

/// # Safety
/// `parts` must point to `n` valid `CSiftPartDesc` entries.
pub unsafe extern "C" fn f2t_find_gen(
    parts: *mut CSiftPartDesc,
    n: c_int,
    pgen: u64,
) -> *mut CSiftPartDesc {
    // SAFETY: `pg_rs_call_out` raises PG error only after dropping Rust locals.
    unsafe {
        pg_rs_call_out(ptr::null_mut(), ptr::null_mut(), |out, eb| {
            crate::guard::run_ffi(eb, || {
                if n > 0 && !parts.is_null() {
                    let s = slice::from_raw_parts(parts, n as usize);
                    for (idx, p) in s.iter().enumerate() {
                        if p.part_gen == pgen {
                            *out = parts.add(idx);
                            return Ok(());
                        }
                    }
                }
                Err(err_msg(format!("no part of generation {pgen}")))
            })
        })
    }
}

/// # Safety
/// `rel` and `p` must be valid.
pub unsafe fn f2t_dir_rows(rel: *mut sift_abi::HostRel, p: *const CSiftPart) -> *mut u16 {
    // SAFETY: `pg_rs_call_out` raises PG error only after dropping Rust locals.
    unsafe {
        pg_rs_call_out(rel, ptr::null_mut(), |out, eb| {
            crate::guard::run_ffi(eb, || {
                let rows = dir_rows_vec(rel, p)?;
                let mem = pg_alloc(
                    ptr::null_mut(),
                    rows.len().max(1) * core::mem::size_of::<u16>(),
                    false,
                )
                .cast::<u16>();
                sift_pg_base::guard::write_slice(mem, rows.as_ref());
                *out = mem;
                Ok(())
            })
        })
    }
}

/// # Safety
/// `rel` must be a valid open relation.
pub unsafe extern "C" fn f2t_check_compact_locks(rel: *mut sift_abi::HostRel, part_id: u64) {
    // SAFETY: `pg_rs_call` raises PG error only after dropping Rust locals.
    unsafe {
        pg_rs_call(rel, |eb| {
            crate::guard::run_ffi(eb, || check_compact_locks_rs(rel, part_id))
        });
    }
}

#[repr(C)]
#[derive(Debug)]
pub struct SiftFnTbl13C([*const core::ffi::c_void; 6]);
unsafe impl Sync for SiftFnTbl13C {}

#[unsafe(no_mangle)]
pub static sift_fn_tbl_13_common_capi: SiftFnTbl13C = SiftFnTbl13C([
    f2t_spec as *const core::ffi::c_void,
    f2t_key as *const core::ffi::c_void,
    f2t_tid as *const core::ffi::c_void,
    f2t_find_parts as *const core::ffi::c_void,
    f2t_find_gen as *const core::ffi::c_void,
    f2t_check_compact_locks as *const core::ffi::c_void,
]);
