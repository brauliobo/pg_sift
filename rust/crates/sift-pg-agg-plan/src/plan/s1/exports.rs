use crate::plan::expr::compile as s1_expr;
use crate::plan::qual::clause as s1_filter;
use crate::plan::s1::host::{s1_pg_call, s1_pg_ptr};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::PgList;
use sift_pg_agg_abi::core_expr_str::CSiftAggDerive;
pub unsafe extern "C" fn sift_agg_clause_make(
    cx: *mut sift_abi::PgNode,
    q: *const sift_abi::PgNode,
    s: *mut sift_abi::PgNode,
    o: *mut sift_abi::PgNode,
    c: *mut sift_abi::PgNode,
) -> bool {
    unsafe {
        s1_pg_call(false, || {
            s1_filter::bind_clause(
                s1_filter::ParamSource::None,
                cx,
                q,
                s.cast(),
                o.cast(),
                c,
                ptr::null_mut(),
                false,
            )
        })
    }
}
pub unsafe extern "C" fn sift_agg_clause_make_params(
    cx: *mut sift_abi::PgNode,
    q: *const sift_abi::PgNode,
    s: *mut sift_abi::PgNode,
    o: *mut sift_abi::PgNode,
    c: *mut sift_abi::PgNode,
) -> bool {
    unsafe {
        s1_pg_call(false, || {
            s1_filter::bind_clause(
                s1_filter::ParamSource::Planner,
                cx,
                q,
                s.cast(),
                o.cast(),
                c,
                ptr::null_mut(),
                false,
            )
        })
    }
}
pub unsafe extern "C" fn sift_agg_clause_make_exec(
    cx: *mut sift_abi::PgNode,
    q: *const sift_abi::PgNode,
    s: *mut sift_abi::PgNode,
    p: *mut sift_abi::PgNode,
    e: *mut sift_abi::PgNode,
    au: bool,
    o: *mut sift_abi::PgNode,
) -> bool {
    unsafe {
        s1_pg_call(false, || {
            s1_filter::bind_clause(
                s1_filter::ParamSource::Executor,
                cx,
                q,
                s.cast(),
                o.cast(),
                p,
                e,
                au,
            )
        })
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
            s1_filter::bind_clause(
                s1_filter::ParamSource::Detached,
                cx.cast(),
                q.cast(),
                s.cast_mut().cast(),
                o.cast(),
                ptr::null_mut(),
                ptr::null_mut(),
                false,
            )
        })
    }
}
pub unsafe extern "C" fn sift_agg_filter_fold(a: *mut sift_abi::PgNode) -> *mut sift_abi::PgNode {
    unsafe { s1_pg_ptr(|| s1_filter::filter_as_case(a)) }
}
pub unsafe extern "C" fn sift_agg_pgexpr_exec(e: *const c_void) -> bool {
    unsafe { s1_pg_call(false, || s1_expr::pgexpr_exec_ptr(e.cast())) }
}
pub unsafe extern "C" fn sift_agg_case_count_pred(
    e: *const sift_abi::PgNode,
    sum: bool,
    res: *mut *const sift_abi::PgNode,
) -> *const sift_abi::PgNode {
    unsafe {
        s1_pg_call(ptr::null(), || {
            let (pred, r) = s1_expr::case_count_pred(e, sum)?;
            if !pred.is_null() && !res.is_null() {
                *res = r;
            }
            Ok(pred)
        })
    }
}
pub unsafe extern "C" fn sift_agg_strip_zero_interval(
    e: *const sift_abi::PgNode,
) -> *const sift_abi::PgNode {
    unsafe { s1_pg_call(ptr::null(), || s1_expr::strip_zero_interval(e)) }
}
pub unsafe extern "C" fn sift_agg_pgexpr_plan_ok(
    root: *mut sift_abi::HostPlannerInfo,
    e: *const sift_abi::PgNode,
) -> bool {
    unsafe { s1_pg_call(false, || s1_expr::pgexpr_plan_ok(root, e)) }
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
            s1_expr::pgexpr_renumber(
                e.cast_mut().cast(),
                u64::from(relid),
                u64::from(elem_relid),
                vars.cast_mut().cast(),
            )
            .map(|node| node as usize as *mut sift_abi::PgNode)
        })
        .cast()
    }
}
pub unsafe extern "C" fn sift_agg_pgexpr_derive_of(
    root: *mut sift_abi::HostPlannerInfo,
    rs: *const sift_abi::PgNode,
    relid: u32,
    e: *mut sift_abi::PgNode,
    needs_column: bool,
    d: *mut sift_abi::PgNode,
    restype: *mut u32,
    items: *mut *mut sift_abi::PgNode,
) -> bool {
    unsafe {
        s1_pg_call(false, || {
            s1_expr::pgexpr_derive_of(root, rs, relid, e, needs_column, d.cast(), restype, items)
        })
    }
}
pub unsafe extern "C" fn sift_agg_pgexpr_item_at(
    s: *const sift_abi::PgNode,
    at: c_int,
    out: *mut sift_abi::PgNode,
) {
    unsafe { s1_pg_call((), || s1_expr::pgexpr_item_at_pub(s.cast(), at, out.cast())) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_pgexpr_item(
    s: *const c_void,
    d: *const CSiftAggDerive,
    out: *mut c_void,
) {
    unsafe {
        s1_pg_call((), || {
            s1_expr::pgexpr_item_at_pub(s.cast(), (*d).aux as c_int, out.cast())
        });
    }
}
pub unsafe extern "C" fn sift_agg_pgexpr_vec_type(s: *const c_void, d: *const c_void) -> u32 {
    unsafe { s1_pg_call(0, || s1_expr::pgexpr_vec_type_pub(s.cast(), d.cast())) }
}
pub unsafe extern "C" fn sift_agg_pgexpr_sourceless(s: *const c_void, d: *const c_void) -> bool {
    unsafe { s1_pg_call(false, || s1_expr::pgexpr_sourceless_pub(s.cast(), d.cast())) }
}
pub unsafe extern "C" fn sift_agg_derive_vec_type(s: *const c_void, d: *const c_void) -> u32 {
    unsafe { s1_pg_call(0, || s1_expr::derive_vec_type(s.cast(), d.cast())) }
}
pub fn sift_agg_spec_pg_inputs(s: *const sift_abi::PgNode) -> c_int {
    unsafe { s1_pg_call(0, || s1_expr::spec_pg_inputs(s.cast())) }
}
pub unsafe extern "C" fn sift_agg_spec_serial_why(
    root: *mut sift_abi::HostPlannerInfo,
    s: *const c_void,
) -> *const c_char {
    unsafe { s1_pg_call(ptr::null(), || s1_expr::spec_serial_why(root, s.cast())) }
}
pub unsafe fn sift_agg_spec_expr_serial_why(
    root: *mut sift_abi::HostPlannerInfo,
    s: *const sift_abi::PgNode,
) -> *const c_char {
    unsafe {
        s1_pg_call(ptr::null(), || {
            s1_expr::spec_expr_serial_why(root.cast(), &*s.cast())
        })
    }
}
pub unsafe extern "C" fn sift_agg_pgexpr_reset_cache(x: *mut c_void) {
    unsafe { s1_pg_call((), || s1_expr::pgexpr_reset_cache(x.cast())) };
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
            s1_expr::pgexpr_open(cx.cast(), ps.cast(), e.cast(), nin, inp.cast()).map(|p| p.cast())
        })
        .cast()
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_pgexpr_eval_one(
    x: *mut sift_abi::PgNode,
    inp: *const *const sift_abi::PgNode,
    r: u16,
) {
    unsafe { s1_pg_call((), || s1_expr::pgexpr_eval_one(x.cast(), inp.cast(), r)) };
}
pub unsafe extern "C" fn sift_agg_pgexpr_eval(
    x: *mut c_void,
    inp: *const *const c_void,
    bs: *const c_void,
) {
    unsafe {
        s1_pg_call((), || {
            s1_expr::pgexpr_evaluate(x.cast(), inp.cast(), bs.cast())
        })
    };
}
pub unsafe fn sift_agg_pgexpr_derive_row(
    x: *mut sift_abi::PgNode,
    inp: *const *const sift_abi::PgNode,
    r: u16,
    out: *mut sift_abi::PgNode,
    all_valid: *mut bool,
) {
    unsafe {
        s1_pg_call((), || {
            s1_expr::pgexpr_derive_row(x.cast(), inp.cast(), r, out.cast(), all_valid)
        });
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_pgexpr_derive(
    x: *mut c_void,
    inp: *const *const c_void,
    bs: *const c_void,
    out: *mut c_void,
) {
    unsafe {
        s1_pg_call((), || {
            s1_expr::pgexpr_derive(x.cast(), inp.cast(), bs.cast(), out.cast())
        });
    }
}
pub unsafe fn sift_agg_pgexpr_derive_end(
    x: *mut sift_abi::PgNode,
    bs: *const sift_abi::PgNode,
    all_valid: bool,
    out: *mut sift_abi::PgNode,
) {
    unsafe {
        s1_pg_call((), || {
            s1_expr::pgexpr_derive_end(x.cast(), bs.cast(), all_valid, out.cast())
        });
    }
}
pub unsafe fn sift_agg_pgexpr_derive_begin(x: *mut sift_abi::PgNode, out: *mut sift_abi::PgNode) {
    unsafe { s1_pg_call((), || s1_expr::pgexpr_derive_begin(x.cast(), out.cast())) };
}
pub unsafe extern "C" fn sift_agg_pgexpr_bind(
    cx: *mut sift_abi::PgNode,
    s: *const sift_abi::PgNode,
    d: *const sift_abi::PgNode,
    col: *const sift_abi::PgNode,
    arg: *mut sift_abi::PgNode,
    inp: *mut *const sift_abi::PgNode,
) -> *mut sift_abi::PgNode {
    unsafe {
        s1_pg_ptr(|| {
            s1_expr::pgexpr_bind(cx, s.cast(), d.cast(), col, arg, inp.cast()).map(|p| p.cast())
        })
    }
}
pub unsafe extern "C" fn sift_agg_pgexpr_of(
    cx: *mut sift_abi::PgNode,
    s: *const sift_abi::PgNode,
    d: *const sift_abi::PgNode,
    it: *const sift_abi::PgNode,
    pin: *const sift_abi::PgNode,
) -> *mut sift_abi::PgNode {
    unsafe {
        s1_pg_ptr(|| {
            s1_expr::pgexpr_of(cx, &*s.cast(), &*d.cast(), &*it.cast(), pin.cast())
                .map(|p| p.cast())
        })
    }
}
pub unsafe extern "C" fn sift_agg_has_float_sum_avg(spec: *const c_void) -> bool {
    unsafe { s1_pg_call(false, || s1_expr::has_float_sum_avg(spec.cast())) }
}
pub unsafe extern "C" fn sift_vn_derive_of(
    rs: *const c_void,
    e: *const c_void,
    d: *mut c_void,
) -> bool {
    unsafe {
        s1_pg_call(false, || {
            s1_expr::sift_vn_derive_of_rs(rs.cast(), e.cast(), d.cast())
        })
    }
}
pub unsafe fn sift_vn_derive(
    d: *const sift_abi::PgNode,
    cond: *const *mut sift_abi::PgNode,
    prefix: *const sift_abi::PgNode,
    nprefix: c_int,
    bs: *const sift_abi::PgNode,
    o: *mut sift_abi::PgNode,
) {
    unsafe {
        s1_pg_call((), || {
            s1_expr::sift_vn_derive_rs(
                d.cast(),
                cond.cast(),
                prefix.cast(),
                nprefix,
                bs.cast(),
                o.cast(),
            )
        });
    }
}
pub unsafe extern "C" fn sift_vn_filter_to_case(a: *const c_void) -> *mut c_void {
    unsafe { s1_pg_ptr(|| s1_expr::sift_vn_filter_to_case_rs(a.cast())).cast() }
}
pub unsafe extern "C" fn sift_vn_bind_agg(a: *const c_void, nonempty_groups: bool) -> *mut c_void {
    unsafe { s1_pg_ptr(|| s1_expr::sift_vn_bind_agg_rs(a.cast(), nonempty_groups)).cast() }
}
pub unsafe extern "C" fn sift_vn_rewrite_aggs_opts(
    expr: *mut sift_abi::PgNode,
    rewrite: bool,
) -> *mut sift_abi::PgNode {
    unsafe { s1_pg_ptr(|| s1_expr::vn_rewrite_aggs_opts_impl(expr, rewrite)) }
}
pub unsafe extern "C" fn sift_vn_rewrite_tlist_opts(
    tlist: *mut PgList,
    rewrite: bool,
) -> *mut sift_abi::PgNode {
    unsafe { s1_pg_ptr(|| s1_expr::vn_rewrite_tlist_opts_impl(tlist, rewrite)) }
}
pub unsafe extern "C" fn sift_vn_rewrite_target_opts(
    target: *const sift_abi::PgNode,
    rewrite: bool,
) -> *mut sift_abi::PgNode {
    unsafe { s1_pg_ptr(|| s1_expr::vn_rewrite_target_opts_impl(target.cast_mut(), rewrite)) }
}
