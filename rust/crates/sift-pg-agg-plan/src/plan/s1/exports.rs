use crate::pg::{NodeOpt, PlanRootOpt};
use crate::plan::expr::{compile as s1_expr, eval};
use crate::plan::qual::clause as s1_filter;
use crate::plan::s1::host::{s1_pg_call, s1_pg_ptr};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::{PgList, PgNode};
use sift_host::SiftError;
use sift_pg_agg_abi::core_expr_str::CSiftAggDerive;
use sift_pg_agg_abi::crt_expr_eval::MAX_COLS;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgRefOpt};
use sift_pg_base::pg::{McxtOps, McxtRef};
pub fn clause_make(
    cx: *mut PgNode,
    q: *const PgNode,
    s: *mut PgNode,
    o: *mut PgNode,
    c: NodeOpt<'_>,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        s1_filter::bind_clause(
            s1_filter::ParamSource::None { canon: PgRef::from_raw(c.as_ptr().cast()) },
            McxtRef::from_raw(cx.cast()),
            PgListRef::from_raw(q.cast()),
            &mut *s.cast(),
            &mut *o.cast(),
        )
    }
}
unsafe fn bind_clause_c(
    source: s1_filter::ParamSource<'_>,
    cx: *mut sift_abi::HostMemCtx,
    q: NodeOpt<'_>,
    s: NodeOpt<'_>,
    o: NodeOpt<'_>,
) -> bool {
    // SAFETY: caller passes live PG context, qual list, spec and clause.
    unsafe {
        s1_pg_call(false, || {
            s1_filter::bind_clause(
                source,
                McxtRef::from_raw(cx),
                PgListRef::from_raw(q.as_ptr().cast()),
                &mut *s.as_ptr().cast(),
                &mut *o.as_ptr().cast(),
            )
        })
    }
}
pub unsafe fn sift_agg_clause_make(
    cx: NodeOpt<'_>,
    q: NodeOpt<'_>,
    s: NodeOpt<'_>,
    o: NodeOpt<'_>,
    c: NodeOpt<'_>,
) -> bool {
    // SAFETY: forwarded to `bind_clause_c`.
    unsafe {
        let source = s1_filter::ParamSource::None { canon: PgRef::from_raw(c.as_ptr().cast()) };
        bind_clause_c(source, cx.as_ptr().cast(), q, s, o)
    }
}
pub unsafe extern "C" fn sift_agg_clause_make_params(
    cx: *mut PgNode,
    q: *const PgNode,
    s: *mut PgNode,
    o: *mut PgNode,
    c: *mut PgNode,
) -> bool {
    // SAFETY: forwarded to `bind_clause_c`.
    unsafe {
        bind_clause_c(
            s1_filter::ParamSource::Planner { canon: PgRef::from_raw(c.cast()) },
            cx.cast(),
            PgRef::from_raw(q),
            PgRef::from_raw(s),
            PgRef::from_raw(o),
        )
    }
}
pub unsafe extern "C" fn sift_agg_clause_bind(
    cx: *mut c_void,
    q: *const c_void,
    s: *const c_void,
    o: *mut c_void,
) -> bool {
    unsafe {
        s1_pg_call(false, || {
            let Some(clause) =
                s1_filter::bind_existing(McxtRef::from_raw(cx.cast()), PgListRef::from_raw(q.cast()), &*s.cast())?
            else {
                return Ok(false);
            };
            o.cast::<sift_pg_agg_abi::core_filter_eval::CSiftClause>().write(clause);
            Ok(true)
        })
    }
}
pub unsafe extern "C" fn sift_agg_pgexpr_exec(e: *const c_void) -> bool {
    unsafe { s1_pg_call(false, || s1_expr::pgexpr_exec_ptr(e.cast())) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_pgexpr_vars(
    e: *const c_void,
    relid: u32,
    elem_relid: u32,
    vars: *mut *mut PgList,
) -> bool {
    unsafe {
        s1_pg_call(false, || {
            let (ok, v) = s1_expr::pgexpr_vars(e.cast(), relid, elem_relid)?;
            if !vars.is_null() {
                *vars = v;
            }
            Ok(ok)
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_pgexpr_renumber(
    e: *const c_void,
    relid: u32,
    elem_relid: u32,
    vars: *const PgList,
) -> *mut c_void {
    unsafe {
        s1_pg_ptr(|| {
            s1_expr::pgexpr_renumber(e as *mut PgNode, u64::from(relid), u64::from(elem_relid), vars as *mut PgNode)
                .map(|node| crate::pg::node_ptr(node))
        })
        .cast()
    }
}
pub unsafe extern "C" fn sift_agg_pgexpr_item_at(s: *const PgNode, at: c_int, out: *mut PgNode) {
    unsafe { s1_pg_call((), || s1_expr::pgexpr_item_at(&*s.cast(), at, &mut *out.cast())) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_pgexpr_item(s: *const c_void, d: *const CSiftAggDerive, out: *mut c_void) {
    unsafe {
        s1_pg_call((), || s1_expr::pgexpr_item_at(&*s.cast(), (*d).aux as c_int, &mut *out.cast()));
    }
}
pub unsafe fn sift_agg_pgexpr_vec_type(s: &sift_pg_agg_abi::agg::CSiftAggSpec, d: &CSiftAggDerive) -> u32 {
    unsafe { s1_pg_call(0, || s1_expr::pgexpr_vec_type(s, d)) }
}
pub unsafe extern "C" fn sift_agg_pgexpr_sourceless(s: *const c_void, d: *const c_void) -> bool {
    unsafe { s1_pg_call(false, || s1_expr::pgexpr_sourceless(&*s.cast(), &*d.cast())) }
}
pub unsafe extern "C" fn sift_agg_derive_vec_type(s: *const c_void, d: *const c_void) -> u32 {
    unsafe { s1_pg_call(0, || s1_expr::derive_vec_type(&*s.cast(), &*d.cast())) }
}
pub fn sift_agg_spec_pg_inputs(s: &sift_pg_agg_abi::agg::CSiftAggSpec) -> c_int {
    // SAFETY: `s` is a live `CSiftAggSpec` reference.
    unsafe { s1_pg_call(0, || s1_expr::spec_pg_inputs(s)) }
}
pub unsafe extern "C" fn sift_agg_spec_serial_why(
    root: *mut sift_abi::HostPlannerInfo,
    s: *const c_void,
) -> *const c_char {
    unsafe { s1_pg_call(ptr::null(), || s1_expr::spec_serial_why(root, &*s.cast())) }
}
pub unsafe fn sift_agg_spec_expr_serial_why(root: PlanRootOpt<'_>, s: NodeOpt<'_>) -> *const c_char {
    unsafe {
        s1_pg_call(ptr::null(), || {
            s1_expr::spec_expr_serial_why(PgRef::from_raw(root.as_ptr().cast()), &*s.as_ptr().cast())
        })
    }
}
pub unsafe extern "C" fn sift_agg_pgexpr_reset_cache(x: *mut c_void) {
    unsafe {
        s1_pg_call((), || {
            s1_expr::pgexpr_reset_cache(x.cast::<sift_pg_agg_abi::crt_expr_eval::CSiftAggPgExpr>().as_mut())
        })
    };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_pgexpr_open(
    cx: *mut c_void,
    ps: *mut c_void,
    e: *mut c_void,
    nin: c_int,
    inp: *const c_void,
) -> *mut c_void {
    unsafe {
        s1_pg_ptr(|| {
            let cx_r = PgRef::from_raw(cx.cast()).ok_or_else(|| SiftError::invalid("sift: null pgexpr context"))?;
            let pin_p: *const sift_pg_agg_abi::f2_agg_two_core::CSiftAggPgIn = inp.cast();
            let pin = opt_slice(pin_p, (nin.max(0) as usize).min(MAX_COLS));
            s1_expr::pgexpr_open(cx_r, PgRef::from_raw(ps.cast()), e.cast(), pin).map(|p| p.cast())
        })
        .cast()
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_pgexpr_eval_one(x: *mut PgNode, inp: *const *const PgNode, r: u16) {
    unsafe { s1_pg_call((), || eval::eval_one(&mut *x.cast(), inp.cast(), r)) };
}
pub unsafe extern "C" fn sift_agg_pgexpr_eval(x: *mut c_void, inp: *const *const c_void, bs: *const c_void) {
    unsafe { s1_pg_call((), || eval::evaluate(&mut *x.cast(), inp.cast(), &*bs.cast())) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_pgexpr_derive(
    x: *mut c_void,
    inp: *const *const c_void,
    bs: *const c_void,
    out: *mut c_void,
) {
    unsafe {
        s1_pg_call((), || eval::derive(&mut *x.cast(), inp.cast(), &*bs.cast(), &mut *out.cast()));
    }
}
pub unsafe fn sift_agg_pgexpr_derive_end(x: NodeOpt<'_>, bs: NodeOpt<'_>, all_valid: bool, out: NodeOpt<'_>) {
    unsafe {
        s1_pg_call((), || {
            s1_expr::pgexpr_derive_end(&*x.as_ptr().cast(), &*bs.as_ptr().cast(), all_valid, &mut *out.as_ptr().cast())
        });
    }
}
pub unsafe fn sift_agg_pgexpr_derive_begin(x: NodeOpt<'_>, out: NodeOpt<'_>) {
    unsafe { s1_pg_call((), || s1_expr::pgexpr_derive_begin(&mut *x.as_ptr().cast(), &mut *out.as_ptr().cast())) };
}
pub unsafe extern "C" fn sift_agg_pgexpr_bind(
    cx: *mut PgNode,
    s: *const PgNode,
    d: *const PgNode,
    col: sift_pg_agg_exec::shared::plan::abi_unnest::SiftAggBqCol,
    arg: *mut PgNode,
    inp: *mut *const PgNode,
) -> *mut PgNode {
    unsafe {
        s1_pg_ptr(|| {
            let cx_r = PgRef::from_raw(cx).ok_or_else(|| SiftError::invalid("sift: null pgexpr context"))?;
            let out_p: *mut *const sift_pg_agg_abi::vector::CSiftVec = inp.cast();
            let in_out = opt_slice_mut(out_p, MAX_COLS);
            s1_expr::pgexpr_bind(cx_r, &*s.cast(), &*d.cast(), col, PgRef::from_raw(arg), in_out).map(|p| p.cast())
        })
    }
}
pub unsafe extern "C" fn sift_agg_pgexpr_of(
    cx: *mut PgNode,
    s: *const PgNode,
    d: *const PgNode,
    it: *const PgNode,
    pin: *const PgNode,
) -> *mut PgNode {
    unsafe {
        s1_pg_ptr(|| {
            let cx_r = PgRef::from_raw(cx).ok_or_else(|| SiftError::invalid("sift: null pgexpr context"))?;
            let item = &*it.cast::<s1_expr::CSiftAggPgItem>();
            let pin_p: *const sift_pg_agg_abi::f2_agg_two_core::CSiftAggPgIn = pin.cast();
            let pin_s = opt_slice(pin_p, (item.nin.max(0) as usize).min(MAX_COLS));
            s1_expr::pgexpr_of(cx_r, &*s.cast(), &*d.cast(), item, pin_s).map(|p| p.cast())
        })
    }
}
pub unsafe extern "C" fn sift_agg_has_float_sum_avg(spec: *const c_void) -> bool {
    unsafe { s1_pg_call(false, || s1_expr::has_float_sum_avg(&*spec.cast())) }
}
pub unsafe fn sift_vn_derive(
    d: NodeOpt<'_>,
    cond: *const *mut PgNode,
    prefix: NodeOpt<'_>,
    nprefix: c_int,
    bs: NodeOpt<'_>,
    o: NodeOpt<'_>,
) {
    unsafe {
        s1_pg_call((), || {
            crate::plan::expr::numeric::sift_rs_vn_derive(
                d.as_ptr().cast(),
                cond.cast(),
                prefix.as_ptr().cast(),
                nprefix,
                bs.as_ptr().cast(),
                o.as_ptr().cast(),
            )
        });
    }
}
pub unsafe extern "C" fn sift_vn_rewrite_aggs_opts(expr: *mut PgNode, rewrite: bool) -> *mut PgNode {
    unsafe { s1_pg_ptr(|| s1_expr::vn_rewrite_aggs_opts_impl(expr, rewrite)) }
}
