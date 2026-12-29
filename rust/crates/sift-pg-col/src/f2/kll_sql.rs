use crate::c::sift_host_free;
use crate::{f2::kll::SIFT_KLL_K_DEFAULT, f2::kll::sift_f2_kll_type_ok};
use core::ffi::{CStr, c_char, c_int};
use core::ptr;
use sift_abi::pg::{DATEOID, INVALID_OID, TIMESTAMPOID, TIMESTAMPTZOID};
use sift_abi::{HostMemCtx, SiftErrBuf};
use sift_host::SiftError;
use sift_pg_base::zero::FromZeros;
use sift_pg_core::kll_wire::sift_kll_quantiles;
use sift_pg_core::{kll::SiftKll, kll::sift_kll_free, kll::sift_kll_init};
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
fn sift_r3_kll_sql_current_cx() -> *mut HostMemCtx {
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
#[derive(Debug)]
pub struct SiftRsApproxQuantileArgs<'a0, 'a1> {
    pub relid: u32,
    pub col: *const c_char,
    pub ps: *const f64,
    pub np: u32,
    pub where_sql: *const c_char,
    pub scalar: bool,
    pub ps_datum: usize,
    pub out_vals: *mut f64,
    pub exact_out: &'a0 mut usize,
    pub mode_out: &'a1 mut c_int,
}
pub unsafe fn sift_rs_approx_quantile(
    SiftRsApproxQuantileArgs {
        relid,
        col,
        ps,
        np,
        where_sql,
        scalar,
        ps_datum,
        out_vals,
        exact_out,
        mode_out,
    }: SiftRsApproxQuantileArgs<'_, '_>,
) -> Result<(), SiftError> {
    unsafe {
        let mut eb = SiftErrBuf::default();
        let ps_slice = if np == 0 {
            &[][..]
        } else {
            sift_pg_base::guard::opt_slice(ps, np as usize)
        };
        for &p in ps_slice {
            if !(0.0..=1.0).contains(&p) {
                let st = sift_r3_kll_sql_out_of_range(p, &mut eb);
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
        sift_r3_kll_sql_resolve_target(relid, col, &mut target)?;
        if !sift_f2_kll_type_ok(target.typid) {
            let st = sift_r3_kll_sql_type_mismatch(col, &mut eb);
            return Err(SiftError::from_err_buf(st, &eb));
        }
        if np == 0 {
            *mode_out = 1;
            return Ok(());
        }
        if where_sql.is_null() && target.index != INVALID_OID {
            let mut can = false;
            sift_r3_kll_sql_can_sketch(target.heap, &mut can)?;
            if can {
                let mut sk: SiftKll = FromZeros::new_zeroed();
                let cxt = sift_r3_kll_sql_current_cx();
                if !sift_kll_init(&raw mut sk, SIFT_KLL_K_DEFAULT, cxt) {
                    return Err(SiftError::invariant(
                        "sift: the default sketch parameter k is out of range",
                    ));
                }
                let mut ok = false;
                let st = sift_r3_kll_sql_index_sketch(&target, &mut sk, &mut ok, &mut eb);
                if !st.is_ok() {
                    sift_kll_free(&mut sk);
                    return Err(SiftError::from_err_buf(st, &eb));
                }
                let empty = ok && sk.n == 0;
                let answered = ok && (empty || sift_kll_quantiles(&sk, ps, np, out_vals));
                sift_kll_free(&mut sk);
                if answered {
                    *mode_out = if empty { 0 } else { 1 };
                    return Ok(());
                }
            }
        }
        let mut qcol = ptr::null();
        sift_r3_kll_sql_quote_ident(target.colname, &mut qcol)?;
        let qcol_s = CStr::from_ptr(qcol).to_string_lossy();
        let mut qrel = ptr::null_mut();
        sift_r3_kll_sql_heap_qualname(target.heap, &mut qrel)?;
        let qrel_s = CStr::from_ptr(qrel).to_string_lossy().into_owned();
        sift_host_free(qrel);
        let where_s = if where_sql.is_null() {
            "true".to_owned()
        } else {
            CStr::from_ptr(where_sql).to_string_lossy().into_owned()
        };
        let (expr, finite) = value_expr(target.typid, &qcol_s);
        let query = format!(
            "SELECT pg_catalog.percentile_disc($1) WITHIN GROUP (ORDER BY v) FROM (SELECT {expr} AS v FROM {qrel_s} WHERE ({where_s}){finite}) s WHERE v < 'Infinity'::float8 AND v > '-Infinity'::float8\0"
        );
        let mut found = false;
        sift_r3_kll_sql_exec_exact(
            query.as_ptr().cast(),
            scalar,
            ps_datum,
            exact_out,
            &mut found,
        )?;
        *mode_out = if found { 2 } else { 0 };
        Ok(())
    }
}
