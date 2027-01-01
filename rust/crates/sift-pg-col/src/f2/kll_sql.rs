use crate::c::sift_host_free;
use crate::{f2::kll::SIFT_KLL_K_DEFAULT, f2::kll::sift_f2_kll_type_ok};
use core::ffi::{CStr, c_int};
use core::ptr;
use sift_abi::SiftErrBuf;
use sift_abi::pg::{DATEOID, INVALID_OID, TIMESTAMPOID, TIMESTAMPTZOID};
use sift_host::SiftError;
use sift_pg_base::zero::FromZeros;
use sift_pg_core::kll_wire::sift_kll_quantiles;
use sift_pg_core::{kll::SiftKll, kll::sift_kll_free, kll::sift_kll_init};
#[derive(Copy, Clone, Debug)]
pub struct CR3KllTarget {
    pub heap: u32,
    pub index: u32,
    pub heap_att: i16,
    pub leaf: c_int,
    pub typid: u32,
}
use crate::{
    host::f2_store::sift_r3_kll_sql_can_sketch, host::f2_store::sift_r3_kll_sql_exec_exact,
    host::f2_store::sift_r3_kll_sql_heap_qualname, host::f2_store::sift_r3_kll_sql_index_sketch,
    host::f2_store::sift_r3_kll_sql_out_of_range, host::f2_store::sift_r3_kll_sql_quote_ident,
    host::f2_store::sift_r3_kll_sql_resolve_target, host::f2_store::sift_r3_kll_sql_type_mismatch,
};
fn value_expr(typid: u32, col: &str) -> (String, String) {
    match typid {
        DATEOID => (format!("({col} - DATE '2000-01-01')::float8"), format!(" AND pg_catalog.isfinite({col})")),
        TIMESTAMPOID => (
            format!("(extract(epoch FROM ({col} - TIMESTAMP '2000-01-01')) * 1000000)::float8"),
            format!(" AND pg_catalog.isfinite({col})"),
        ),
        TIMESTAMPTZOID => (
            format!("(extract(epoch FROM ({col} - TIMESTAMPTZ '2000-01-01 00:00:00+00')) * 1000000)::float8"),
            format!(" AND pg_catalog.isfinite({col})"),
        ),
        _ => (format!("({col})::float8"), String::new()),
    }
}
#[derive(Debug)]
pub enum QuantileResult {
    Null,
    Values(Vec<f64>),
    Exact(usize),
}
/// The original probability datum must match the SQL call and remain live for the exact fallback.
pub unsafe fn sift_rs_approx_quantile(
    relid: u32,
    col: &CStr,
    ps: &[f64],
    where_sql: Option<&CStr>,
    scalar: bool,
    ps_datum: usize,
) -> Result<QuantileResult, SiftError> {
    unsafe {
        let mut eb = SiftErrBuf::default();
        for &p in ps {
            if !(0.0..=1.0).contains(&p) {
                let st = sift_r3_kll_sql_out_of_range(p, &mut eb);
                return Err(sift_pg_base::guard::err_from_buf(st, &eb));
            }
        }
        let mut target =
            CR3KllTarget { heap: INVALID_OID, index: INVALID_OID, heap_att: 0, leaf: -1, typid: INVALID_OID };
        sift_r3_kll_sql_resolve_target(relid, col.as_ptr(), &mut target)?;
        if !sift_f2_kll_type_ok(target.typid) {
            let st = sift_r3_kll_sql_type_mismatch(col.as_ptr(), &mut eb);
            return Err(sift_pg_base::guard::err_from_buf(st, &eb));
        }
        if ps.is_empty() {
            return Ok(QuantileResult::Values(Vec::new()));
        }
        if where_sql.is_none() && target.index != INVALID_OID {
            let mut can = false;
            sift_r3_kll_sql_can_sketch(target.heap, &mut can)?;
            if can {
                let mut sk: SiftKll = FromZeros::new_zeroed();
                let cxt = crate::host::f2_store::sift_f2d_current_mcxt();
                if !sift_kll_init(&raw mut sk, SIFT_KLL_K_DEFAULT, cxt) {
                    return Err(SiftError::invariant("sift: the default sketch parameter k is out of range"));
                }
                let mut ok = false;
                let st = sift_r3_kll_sql_index_sketch(&target, &mut sk, &mut ok, &mut eb);
                if !st.is_ok() {
                    sift_kll_free(&mut sk);
                    return Err(sift_pg_base::guard::err_from_buf(st, &eb));
                }
                if ok && sk.n == 0 {
                    sift_kll_free(&mut sk);
                    return Ok(QuantileResult::Null);
                }
                let mut values = vec![0.0; ps.len()];
                let answered = ok && sift_kll_quantiles(&sk, ps.as_ptr(), ps.len() as u32, values.as_mut_ptr());
                sift_kll_free(&mut sk);
                if answered {
                    return Ok(QuantileResult::Values(values));
                }
            }
        }
        let mut qcol = ptr::null();
        sift_r3_kll_sql_quote_ident(col.as_ptr(), &mut qcol)?;
        let qcol_s = sift_pg_base::cstr::cstr_lossy(qcol);
        let mut qrel = ptr::null_mut();
        sift_r3_kll_sql_heap_qualname(target.heap, &mut qrel)?;
        let qrel_s = sift_pg_base::cstr::cstr_lossy(qrel).into_owned();
        sift_host_free(qrel);
        let where_s = where_sql.unwrap_or(c"true").to_string_lossy();
        let (expr, finite) = value_expr(target.typid, &qcol_s);
        let query = format!(
            "SELECT pg_catalog.percentile_disc($1) WITHIN GROUP (ORDER BY v) FROM (SELECT {expr} AS v FROM {qrel_s} WHERE ({where_s}){finite}) s WHERE v < 'Infinity'::float8 AND v > '-Infinity'::float8\0"
        );
        let mut exact = 0;
        let mut found = false;
        sift_r3_kll_sql_exec_exact(query.as_ptr().cast(), scalar, ps_datum, &mut exact, &mut found)?;
        Ok(if found { QuantileResult::Exact(exact) } else { QuantileResult::Null })
    }
}
