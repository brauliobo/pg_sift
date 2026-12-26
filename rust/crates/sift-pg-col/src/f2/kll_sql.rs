//! Live C-ABI cutover for `src/col/f2/kll/sql.c` (`sift_approx_percentile`,
//! `sift_approx_quantiles`).
//!
//! All fraction validation, target-resolution orchestration, sketch vs exact
//! routing, exact SQL query construction (`value_expr`), and sketch quantile
//! extraction live in Rust; PG catalog/ACL/SPI/manifest-walk/visibility hooks
//! live in `src/col/f2/kll/r3_kll_pg.c`.

use crate::guard::host_try;
use core::ffi::{CStr, c_char, c_int};
use core::{ptr, slice};
use sift_abi::pg::{DATEOID, INVALID_OID, TIMESTAMPOID, TIMESTAMPTZOID};

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::c_host::sift_host_free;
use crate::ffi_guard;
use crate::{f2::kll::SIFT_KLL_K_DEFAULT, f2::kll::sift_f2_kll_type_ok};
use sift_pg_core::kll_wire::sift_kll_quantiles;
use sift_pg_core::{kll::SiftKll, kll::sift_kll_free, kll::sift_kll_init};

/// Extracted target metadata for `sift.approx_percentile` / `sift.approx_quantiles`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CR3KllTarget {
    pub heap: u32,
    pub index: u32,
    pub colname: *const c_char,
    pub heap_att: i16,
    pub leaf: c_int,
    pub typid: u32,
}

#[inline]
unsafe fn sift_r3_kll_sql_current_cx() -> *mut HostMemCtx {
    // SAFETY: delegates to canonical `sift_f2d_current_mcxt`.
    unsafe { crate::host::f2_store::sift_f2d_current_mcxt() }
}

use crate::{
    host::f2_store::sift_r3_kll_sql_can_sketch, host::f2_store::sift_r3_kll_sql_exec_exact,
    host::f2_store::sift_r3_kll_sql_heap_qualname, host::f2_store::sift_r3_kll_sql_index_sketch,
    host::f2_store::sift_r3_kll_sql_out_of_range, host::f2_store::sift_r3_kll_sql_quote_ident,
    host::f2_store::sift_r3_kll_sql_resolve_target, host::f2_store::sift_r3_kll_sql_type_mismatch,
};

fn value_expr(typid: u32, col: &str) -> (String, String) {
    match typid {
        DATEOID => (
            format!("({col} - DATE '2000-01-01')::float8"),
            format!(" AND pg_catalog.isfinite({col})"),
        ),
        TIMESTAMPOID => (
            format!("(extract(epoch FROM ({col} - TIMESTAMP '2000-01-01')) * 1000000)::float8"),
            format!(" AND pg_catalog.isfinite({col})"),
        ),
        TIMESTAMPTZOID => (
            format!(
                "(extract(epoch FROM ({col} - TIMESTAMPTZ '2000-01-01 00:00:00+00')) * 1000000)::float8"
            ),
            format!(" AND pg_catalog.isfinite({col})"),
        ),
        _ => (format!("({col})::float8"), String::new()),
    }
}

/// Core implementation for `sift.approx_percentile` and `sift.approx_quantiles`.
///
/// Output tags (`mode_out`):
/// - `0`: return SQL NULL
/// - `1`: return sketch results written into `out_vals[0..np]`
/// - `2`: return exact Datum written into `*exact_out`
///
/// # Safety
/// `col` and optional `where_sql` are NUL-terminated C strings; `ps` holds `np`
/// doubles; `out_vals` holds `np` writable doubles; output pointers are writable.
pub unsafe fn sift_rs_approx_quantile(
    relid: u32,
    col: *const c_char,
    ps: *const f64,
    np: u32,
    where_sql: *const c_char,
    scalar: bool,
    ps_datum: usize,
    out_vals: *mut f64,
    exact_out: *mut usize,
    mode_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut eb = SiftErrBuf::zeroed();
        let ps_slice = if np == 0 {
            &[][..]
        } else {
            // SAFETY: caller guarantees `ps` holds `np` readable f64s.
            unsafe { slice::from_raw_parts(ps, np as usize) }
        };
        for &p in ps_slice {
            if !(0.0..=1.0).contains(&p) {
                // SAFETY: raises ERRCODE_NUMERIC_VALUE_OUT_OF_RANGE via PG hook.
                let st = unsafe { sift_r3_kll_sql_out_of_range(p, &mut eb) };
                return Err(SiftError::from_err_buf(st, &eb));
            }
        }
        let mut target = CR3KllTarget {
            heap: INVALID_OID,
            index: INVALID_OID,
            colname: col,
            heap_att: 0,
            leaf: -1,
            typid: INVALID_OID,
        };
        // SAFETY: resolves relation, ACLs, attribute, and candidate F2/preagg index.
        host_try(|eb| unsafe { sift_r3_kll_sql_resolve_target(relid, col, &mut target, eb) })?;
        if !sift_f2_kll_type_ok(target.typid) {
            // SAFETY: raises ERRCODE_DATATYPE_MISMATCH via PG hook.
            let st = unsafe { sift_r3_kll_sql_type_mismatch(col, &mut eb) };
            return Err(SiftError::from_err_buf(st, &eb));
        }
        if np == 0 {
            // SAFETY: `mode_out` is writable (empty array handled by caller).
            unsafe { *mode_out = 1 };
            return Ok(());
        }

        if where_sql.is_null() && target.index != INVALID_OID {
            let mut can = false;
            // SAFETY: checks IsolationIsSerializable and RLS.
            host_try(|eb| unsafe { sift_r3_kll_sql_can_sketch(target.heap, &mut can, eb) })?;
            if can {
                let mut sk = core::mem::MaybeUninit::<SiftKll>::zeroed();
                // SAFETY: initializes KLL sketch in `CurrentMemoryContext`.
                let cxt = unsafe { sift_r3_kll_sql_current_cx() };
                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                if !unsafe { sift_kll_init(sk.as_mut_ptr(), SIFT_KLL_K_DEFAULT, cxt) } {
                    return Err(SiftError::Invariant {
                        msg: "sift: the default sketch parameter k is out of range".to_owned(),
                    });
                }
                // SAFETY: C-ABI POD struct is valid when zero-initialized or initialized by FFI call.
                let mut sk = unsafe { sk.assume_init() };
                let mut ok = false;
                // SAFETY: collects/merges sketches across parts or preagg index.
                let st =
                    unsafe { sift_r3_kll_sql_index_sketch(&target, &mut sk, &mut ok, &mut eb) };
                if !st.is_ok() {
                    // SAFETY: frees sketch allocations before returning error.
                    unsafe { sift_kll_free(&mut sk) };
                    return Err(SiftError::from_err_buf(st, &eb));
                }
                let empty = ok && sk.n == 0;
                let answered =
                    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                    ok && (empty || unsafe { sift_kll_quantiles(&sk, ps, np, out_vals) });
                // SAFETY: always frees sketch allocations.
                unsafe { sift_kll_free(&mut sk) };
                if answered {
                    // SAFETY: `mode_out` is writable.
                    unsafe { *mode_out = if empty { 0 } else { 1 } };
                    return Ok(());
                }
            }
        }

        // Exact fallback via SPI `percentile_disc`
        let mut qcol: *const c_char = ptr::null();
        // SAFETY: quotes column identifier via PG `quote_identifier`.
        host_try(|eb| unsafe { sift_r3_kll_sql_quote_ident(target.colname, &mut qcol, eb) })?;
        // SAFETY: `qcol` is a NUL-terminated C string.
        let qcol_s = unsafe { CStr::from_ptr(qcol) }.to_string_lossy();

        let mut qrel: *mut c_char = ptr::null_mut();
        // SAFETY: checks heap existence and builds qualified table name.
        host_try(|eb| unsafe { sift_r3_kll_sql_heap_qualname(target.heap, &mut qrel, eb) })?;
        // SAFETY: `qrel` is a palloc'd NUL-terminated C string.
        let qrel_s = unsafe { CStr::from_ptr(qrel).to_string_lossy().into_owned() };
        // SAFETY: frees `qrel`.
        unsafe { sift_host_free(qrel.cast()) };

        let where_s = if where_sql.is_null() {
            "true".to_owned()
        } else {
            // SAFETY: `where_sql` is a NUL-terminated C string.
            unsafe { CStr::from_ptr(where_sql).to_string_lossy().into_owned() }
        };
        let (expr, finite) = value_expr(target.typid, &qcol_s);
        let query = format!(
            "SELECT pg_catalog.percentile_disc($1) WITHIN GROUP (ORDER BY v) FROM (SELECT {expr} AS v FROM {qrel_s} WHERE ({where_s}){finite}) s WHERE v < 'Infinity'::float8 AND v > '-Infinity'::float8\0"
        );
        let mut found = false;
        // SAFETY: executes read-only SPI query and transfers result Datum.
        host_try(|eb| unsafe {
            sift_r3_kll_sql_exec_exact(
                query.as_ptr().cast(),
                scalar,
                ps_datum,
                exact_out,
                &mut found,
                eb,
            )
        })?;
        // SAFETY: `mode_out` is writable.
        unsafe { *mode_out = if found { 2 } else { 0 } };
        Ok(())
    })
}
