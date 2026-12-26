//! Shared test-only helpers and `col/f2/test_int.h` C-ABI exports.

use core::ffi::{c_char, c_int, c_void};
use core::mem::zeroed;
use core::ptr;
use core::slice;

use sift_abi::format::SIFT_BOUND_BYTES;

use crate::f2_fsm_manifest_ffi::CSiftFsmStats;
use crate::f2d_storage_ffi::abi::pg_alloc;
use crate::f2d_storage_ffi::abi_structs::{
    CSiftPart, CSiftPartDesc, CSiftPartSpec, CSiftPartitionEntry,
};
use crate::f2d_storage_ffi::test_sql::host::{
    REL_OPEN_COL_INDEX, REL_OPEN_INDEX, RelGuard, arg_array_copy, arg_oid, arg_raw, err_msg,
    err_null,
};
use crate::r3_f2_pc_ffi::{pg_rs_call, pg_rs_call_out};

pub use crate::f2::storage::abi::consts::F2_NCOLS;
pub use crate::f2::storage::abi::consts::F2T_PART_COMPACT;
pub use crate::f2::storage::abi::consts::F2T_SPLIT_LOCK_BLKNO;

use super::common::*;

/* ---- C-ABI exports declared in src/col/f2/test_int.h ---- */

/// # Safety
/// C-ABI export of `f2t_spec` (`src/col/f2/test_int.h`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn f2t_spec(preagg: bool) -> CSiftPartSpec {
    make_test_spec(preagg)
}

/// # Safety
/// `out` must point to at least `SIFT_BOUND_BYTES` writable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn f2t_key(v: i64, out: *mut u8) {
    let k = encode_key(v);
    // SAFETY: caller guarantees `out` has `SIFT_BOUND_BYTES` writable bytes.
    unsafe { ptr::copy_nonoverlapping(k.as_ptr(), out, SIFT_BOUND_BYTES) };
}

/// # Safety
/// C-ABI export of `f2t_tid`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn f2t_tid(base: i64, i: c_int) -> u64 {
    make_tid(base, i)
}

/// # Safety
/// All output pointers must be valid; `s` must have at least 32 writable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn f2t_gen_row(
    mode: c_int,
    k: i64,
    m: *mut i64,
    mnull: *mut bool,
    d: *mut i64,
    dnull: *mut bool,
    s: *mut c_char,
    snull: *mut bool,
) {
    let (mv, mn, dv, dn, sv, sn) = gen_row(mode, k);
    let sb = sv.as_bytes();
    let n = sb.len().min(31);
    // SAFETY: caller upholds all output pointer validity contracts.
    unsafe {
        *m = mv;
        *mnull = mn;
        *d = dv;
        *dnull = dn;
        *snull = sn;
        ptr::copy_nonoverlapping(sb.as_ptr(), s.cast::<u8>(), n);
        *s.add(n) = 0;
    }
}

/// # Safety
/// C-ABI export of `f2t_xmin_of`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn f2t_xmin_of(arg: i64) -> u32 {
    // SAFETY: `pg_rs_call_out` raises PG error only after dropping Rust locals.
    unsafe {
        pg_rs_call_out(ptr::null_mut(), 0u32, |out, eb| {
            crate::guard::run_ffi(eb, || {
                *out = xmin_of_rs(arg)?;
                Ok(())
            })
        })
    }
}

unsafe fn open_rel_capi(fcinfo: *mut c_void, lockmode: c_int, open_kind: i64) -> *mut c_void {
    // SAFETY: `pg_rs_call_out` raises PG error only after dropping Rust locals.
    unsafe {
        pg_rs_call_out(ptr::null_mut(), ptr::null_mut(), |out, eb| {
            crate::guard::run_ffi(eb, || {
                let g = RelGuard::open(arg_oid(fcinfo, 0)?, i64::from(lockmode), open_kind, 0, 0)?;
                *out = g.into_raw();
                Ok(())
            })
        })
    }
}

/// # Safety
/// C-ABI export of `f2t_open_index`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn f2t_open_index(fcinfo: *mut c_void, lockmode: c_int) -> *mut c_void {
    // SAFETY: delegates to `open_rel_capi`.
    unsafe { open_rel_capi(fcinfo, lockmode, REL_OPEN_INDEX) }
}

/// # Safety
/// C-ABI export of `f2t_open_col_index`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn f2t_open_col_index(fcinfo: *mut c_void, lockmode: c_int) -> *mut c_void {
    // SAFETY: delegates to `open_rel_capi`.
    unsafe { open_rel_capi(fcinfo, lockmode, REL_OPEN_COL_INDEX) }
}

/// # Safety
/// `fcinfo` and `buf` (`SIFT_BOUND_BYTES`) must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn f2t_arg_bound(fcinfo: *mut c_void, n: c_int, buf: *mut u8) -> *const u8 {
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
    fcinfo: *mut c_void,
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
#[unsafe(no_mangle)]
pub unsafe extern "C" fn f2t_find_parts(
    rel: *mut c_void,
    fcinfo: *mut c_void,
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
#[unsafe(no_mangle)]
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
#[unsafe(no_mangle)]
pub unsafe extern "C" fn f2t_dir_rows(rel: *mut c_void, p: *const CSiftPart) -> *mut u16 {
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
                ptr::copy_nonoverlapping(rows.as_ptr(), mem, rows.len());
                *out = mem;
                Ok(())
            })
        })
    }
}

/// # Safety
/// `rel` must be a valid open relation.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn f2t_fsm_check(rel: *mut c_void) -> CSiftFsmStats {
    // SAFETY: `CSiftFsmStats` is POD; `pg_rs_call_out` raises only after dropping Rust locals.
    unsafe {
        pg_rs_call_out(rel, zeroed(), |out, eb| {
            crate::guard::run_ffi(eb, || {
                *out = fsm_check_rs(rel)?;
                Ok(())
            })
        })
    }
}

/// # Safety
/// `rel` must be a valid open relation.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn f2t_check_compact_locks(rel: *mut c_void, part_id: u64) {
    // SAFETY: `pg_rs_call` raises PG error only after dropping Rust locals.
    unsafe {
        pg_rs_call(rel, |eb| {
            crate::guard::run_ffi(eb, || check_compact_locks_rs(rel, part_id))
        });
    }
}
