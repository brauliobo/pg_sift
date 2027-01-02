use crate::hooks::{sift_agg_pipe_cells, sift_agg_pipe_new, sift_agg_pipe_run, sift_agg_pipe_semi};
use crate::plan::bridge::shells::sift_star_probe;
use crate::plan::fields::set_fields;
use crate::plan::group::node::sift_agg_group_update;
use crate::plan::host::invoke::{caught, raw};
use crate::plan::host::pg;
use crate::plan::s1::exports::{
    sift_agg_pgexpr_derive, sift_agg_pgexpr_eval, sift_agg_pgexpr_item, sift_agg_pgexpr_of, sift_agg_pgexpr_open,
    sift_agg_pgexpr_renumber, sift_agg_pgexpr_vars,
};
use crate::plan::star::run_exports::{sift_agg_star_attach, star_dim};
use core::ffi::c_void;
use sift_abi::PgNode;
use sift_host::SiftError;
use sift_pg_base::pg::borrow::{PgListRef, PgRef};
use sift_pg_base::pg::pg_try_call;
unsafe extern "C" {
    pub(crate) fn sift_agg_pipe_gated(
        p: *mut c_void,
        gt: *const c_void,
        cb: sift_pg_base::callback::HostCallback,
        arg: *mut c_void,
    );
    fn ExecPrepareQual(qs: *mut c_void, es: *mut c_void) -> *mut c_void;
    pub(crate) fn ExecStoreVirtualTuple(sl: *mut sift_abi::HostSlot) -> *mut c_void;
}
use crate::plan::unnest::host::requests;
pub(crate) fn vector_expr(a: &mut requests::VectorExpr) -> Result<(), SiftError> {
    let k = a.i32s[0];
    a.u64s[0] = u64::from(a.u32s[0]);
    let [p0, p1, p2, p3, p4] = [a.arg0, a.arg1, a.arg2, a.arg3, a.arg4].map(|p| p);
    match k {
        0 => a.u64s[0] = u64::from(raw!(crate::plan::expr::compile::pgexpr_vec_type(&*p0.cast(), &*p1.cast()))?),
        1 => {
            crate::plan::host::invoke::caught!(sift_agg_pgexpr_item, p0.cast(), p1.cast(), p2.cast())?;
        }
        2 => {
            a.arg0 =
                (caught!(sift_agg_pgexpr_of, p0.cast(), p1.cast(), p2.cast(), p3.cast(), p4.cast())?).cast::<PgNode>()
        }
        3 => {
            let n = a.i32s[1];
            a.arg0 =
                crate::plan::host::invoke::caught!(sift_agg_pgexpr_open, p0.cast(), p1.cast(), p2.cast(), n, p3.cast())
                    .map(|p| p.cast())?;
        }
        4 => {
            crate::plan::host::invoke::caught!(sift_agg_pgexpr_eval, p0.cast(), p1.cast(), p2.cast())?;
        }
        5 => {
            crate::plan::host::invoke::caught!(sift_agg_pgexpr_derive, p0.cast(), p1.cast(), p2.cast(), p3.cast())?;
        }
        6 => {
            a.u64s[0] = u64::from(crate::plan::expr::compile::pgexpr_plan_ok(
                crate::plan::host::invoke::opt_ref!(p0),
                crate::plan::host::invoke::opt_ref!(p1),
            )?)
        }
        7 => {
            a.u64s[0] = u64::from(crate::plan::expr::compile::pgexpr_exec_ptr(crate::plan::host::invoke::opt_ref!(p0))?)
        }
        8 => {
            a.u64s[0] =
                u64::from(caught!(sift_agg_pgexpr_vars, p0.cast(), a.u64s[0] as u32, a.i32s[1] as u32, p1.cast())?)
        }
        9 => {
            a.arg0 = (caught!(sift_agg_pgexpr_renumber, p0.cast(), a.u64s[0] as u32, a.i32s[1] as u32, p1.cast())?)
                .cast::<PgNode>()
        }
        _ => {
            let expr = crate::plan::host::invoke::need_mut!(
                a.arg0.cast::<sift_pg_agg_exec::shared::sys::crt_expr_eval::CSiftAggPgExpr>(),
                "missing CSiftAggPgExpr"
            )?;
            if !a.arg2.is_null() {
                let ec = expr.econtext.cast();
                set_fields!(ec, ExprContext, ecxt_param_list_info = p2 as _);
            }
            if a.u64s[0] != 0 {
                expr.restype = a.u64s[0] as u32;
            }
            let nl = expr.isnull.as_mut_ptr().cast();
            let vl = expr.vals.as_mut_ptr().cast();
            let nin = expr.nin;
            *a = requests::VectorExpr::default();
            [a.arg0, a.arg1] = [nl, vl];
            a.i32s[0] = nin as i32;
        }
    }
    Ok(())
}
pub(crate) fn pipe_exec(a: &mut requests::PipeExec) -> Result<(), SiftError> {
    let k = a.i32s[0];
    let [p0, p1, p2, p3, p4] = [a.arg0, a.arg1, a.arg2, a.arg3, a.arg4].map(|p| p);
    unsafe {
        match k {
            0 => {
                let n = a.i32s[1];
                a.arg0 =
                    pg_try_call(|| sift_agg_pipe_new(p0.cast(), p1.cast(), p2.cast(), p3.cast(), n, p4.cast()).cast())?;
            }
            1 => sift_agg_pipe_semi(&mut *p0.cast(), a.i32s[1] as i32)?,
            2 => pg_try_call(|| sift_agg_star_attach(p0.cast(), p1.cast()))?,
            3 => pg_try_call(|| sift_agg_pipe_run(p0.cast(), p1.cast(), p2.cast()))?,
            4 => pg_try_call(|| sift_agg_pipe_cells(p0.cast(), p1.cast(), p2.cast(), p3.cast()))?,
            7 => pg_try_call(|| sift_agg_group_update(p0.cast(), p1.cast(), p2.cast(), p3.cast()))?,
            9 => {
                a.arg0 = star_dim(p0.cast::<crate::plan::star::run::CSiftAggStarRun>().as_ref(), a.i32s[1])?
                    .map_or(core::ptr::null_mut(), |d| core::ptr::from_ref(d).cast_mut().cast())
            }
            10 => pg_try_call(|| {
                sift_star_probe(p0.cast(), p1.cast(), p2.cast());
            })?,
            11 => {
                a.arg0 = pg::sift_ap_raise_reader();
            }
            12 => pg::raise_error(PgRef::from_raw(a.arg0))?,
            14 => {
                pg::drop_owned(a.arg0)?;
            }
            _ => {}
        }
    }
    Ok(())
}
pub fn prepare_qual<'pg>(
    expr: PgListRef<'pg, sift_pg_sys::Node>,
    estate: PgRef<'pg, sift_pg_sys::pg::EState>,
) -> Result<Option<PgRef<'pg, sift_pg_sys::pg::ExprState>>, SiftError> {
    caught!(ExecPrepareQual, expr.as_ptr().cast(), estate.as_ptr().cast())
        .map(|p| crate::plan::host::invoke::opt_ref!(p))
}
