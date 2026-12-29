use super::*;
use sift_abi::PgNode;
pub unsafe extern "C" fn sift_rs_ap_forget_cx(
    arg: *mut sift_abi::PgNode,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            refuse::on_forget_cx(arg.cast());
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_rs_ap_forget_arms(err: *mut SiftErrBuf) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            refuse::forget_arms();
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_rs_ap_assign_notice(v: bool, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            refuse::on_assign_notice(v);
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_rs_ap_assign_count(v: bool, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            refuse::on_assign_count(v);
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_rs_ap_normal_reset(
    arg: *mut sift_abi::PgNode,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            rules::on_normal_rels_reset(arg.cast());
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_rs_ap_mark_cte(
    q: *mut sift_abi::PgNode,
    c: *mut sift_abi::PgNode,
    r: *mut sift_abi::PgNode,
    w: *mut sift_abi::PgNode,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            cte::mark_cte_cb(q.cast(), c.cast(), r.cast(), w.cast())
        })
    }
}
pub unsafe extern "C" fn sift_rs_ap_agg_explain_why(
    fcinfo: *mut sift_abi::HostCallInfo,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crate::guard::run_ffi(err, || refuse_why::explain_why_rs(fcinfo)) }
}
pub unsafe extern "C" fn sift_rs_ap_agg_refusal_slugs(
    fcinfo: *mut sift_abi::HostCallInfo,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crate::guard::run_ffi(err, || refuse_why::refusal_slugs_rs(fcinfo)) }
}
pub unsafe extern "C" fn sift_rs_ap_agg_price(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::HostRelOptInfo,
    ix: *const sift_abi::HostIndexOptInfo,
    spec: *const sift_abi::handles::SiftAggSpec,
    out: *mut price_bytes::CSiftAggAggPrice,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let _f = || {
        let price = price_bytes::agg_price_rs(root, rel, ix.cast_mut(), spec.cast_mut().cast())?;
        unsafe { *out = price };
        Ok(())
    };
    unsafe { crate::guard::run_ffi(err, _f) }
}
pub unsafe extern "C" fn sift_rs_ap_may_union(
    a: *const sift_abi::PgNode,
    b: *const sift_abi::PgNode,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _f = || {
            let value = fuse::may_union_rs(a.cast(), b.cast())?;
            *out = value;
            Ok(())
        };
        crate::guard::run_ffi(err, _f)
    }
}
pub unsafe extern "C" fn sift_rs_ap_star_fit(
    x: *const sift_abi::PgNode,
    d: *const sift_abi::PgNode,
    k: i32,
    ps: *const sift_abi::handles::PlanState,
    result: *mut sift_abi::PgNode,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let _f = || {
        let value = join_star::star_fit_push_rs(x.cast(), d.cast(), k, ps.cast(), result.cast())?;
        unsafe { *out = value };
        Ok(())
    };
    unsafe { crate::guard::run_ffi(err, _f) }
}
pub unsafe extern "C" fn sift_rs_ap_plan_query(
    parse: *mut sift_abi::PgNode,
    query_string: *const c_char,
    cursor_options: i32,
    bound_params: *mut sift_abi::PgNode,
    out: *mut *mut sift_abi::PgNode,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _f = || {
            let value = {
                let pp = planner_params(
                    parse.cast(),
                    query_string,
                    cursor_options,
                    bound_params.cast(),
                );
                cte::cte_plan_query_rs(pp)
            }?;
            *out = value.cast();
            Ok(())
        };
        crate::guard::run_ffi(err, _f)
    }
}
pub unsafe extern "C" fn sift_rs_ap_plan_plain_in(
    parse: *mut sift_abi::PgNode,
    query_string: *const c_char,
    cursor_options: i32,
    bound_params: *mut sift_abi::PgNode,
    ca: *mut sift_abi::PgNode,
    pcx: *mut sift_abi::PgNode,
    w: *mut sift_abi::PgNode,
    pg: *mut sift_abi::PgNode,
    si: bool,
    iso: bool,
    out: *mut *mut sift_abi::PgNode,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _f = || {
            let value = {
                let pp = planner_params(
                    parse.cast(),
                    query_string,
                    cursor_options,
                    bound_params.cast(),
                );
                cte::cte_plan_plain_in_rs(pp, ca.cast(), pcx.cast(), w.cast(), pg.cast(), si, iso)
            }?;
            *out = value.cast();
            Ok(())
        };
        crate::guard::run_ffi(err, _f)
    }
}
pub unsafe extern "C" fn sift_rs_ap_plan_cte_alternative(
    parse: *mut sift_abi::PgNode,
    query_string: *const c_char,
    cursor_options: i32,
    bound_params: *mut sift_abi::PgNode,
    ao: *mut sift_abi::PgNode,
    w: *mut sift_abi::PgNode,
    ca: *mut sift_abi::PgNode,
    cx: *mut sift_abi::HostMemCtx,
    po: *mut sift_abi::PgNode,
    pcx: *mut sift_abi::PgNode,
    bcx: *mut sift_abi::PgNode,
    pg: *mut sift_abi::PgNode,
    out: *mut *mut sift_abi::PgNode,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        plan_alt_entry(
            parse,
            query_string,
            cursor_options,
            bound_params,
            out,
            err,
            |pp| {
                cte_alt::plan_cte_alt_rs(
                    pp,
                    ao.cast(),
                    w.cast(),
                    ca.cast(),
                    cx,
                    po.cast(),
                    pcx.cast(),
                    bcx.cast(),
                    pg.cast(),
                )
            },
        )
    }
}
unsafe fn plan_alt_entry(
    parse: *mut PgNode,
    query_string: *const c_char,
    cursor_options: i32,
    bound_params: *mut PgNode,
    out: *mut *mut PgNode,
    err: *mut SiftErrBuf,
    f: impl FnOnce(super::cte::PlannerParams) -> Result<*mut sift_abi::PgNode, SiftError>,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            let pp = planner_params(
                parse.cast(),
                query_string,
                cursor_options,
                bound_params.cast(),
            );
            *out = f(pp)?.cast();
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_rs_ap_plan_dimension_alternative(
    parse: *mut sift_abi::PgNode,
    query_string: *const c_char,
    cursor_options: i32,
    bound_params: *mut sift_abi::PgNode,
    op: *const sift_abi::PgNode,
    w: *mut sift_abi::PgNode,
    md: bool,
    cx: *mut sift_abi::HostMemCtx,
    pl: *mut sift_abi::PgNode,
    po: *mut sift_abi::PgNode,
    pcx: *mut sift_abi::PgNode,
    out: *mut *mut sift_abi::PgNode,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        plan_alt_entry(
            parse,
            query_string,
            cursor_options,
            bound_params,
            out,
            err,
            |pp| {
                cte_alt::plan_dim_alt_rs(
                    pp,
                    op.cast(),
                    w.cast(),
                    md,
                    cx,
                    pl.cast(),
                    po.cast(),
                    pcx.cast(),
                )
            },
        )
    }
}
pub unsafe extern "C" fn sift_rs_ap_plan_lateral_share_alternative(
    parse: *mut sift_abi::PgNode,
    query_string: *const c_char,
    cursor_options: i32,
    bound_params: *mut sift_abi::PgNode,
    lt: *mut sift_abi::PgNode,
    lcx: *mut sift_abi::HostMemCtx,
    mm: *mut sift_abi::PgNode,
    jo: *const sift_abi::PgNode,
    ca: *mut sift_abi::PgNode,
    bt: *mut sift_abi::PgNode,
    bcx: *mut sift_abi::HostMemCtx,
    pl: *const sift_abi::PgNode,
    out: *mut *mut sift_abi::PgNode,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let _f = || {
        let value = {
            let pp = planner_params(
                parse.cast(),
                query_string,
                cursor_options,
                bound_params.cast(),
            );
            cte_alt::plan_lateral_share_alt_rs(
                pp,
                lt.cast(),
                lcx,
                mm.cast(),
                jo.cast(),
                ca.cast(),
                bt.cast(),
                bcx.cast(),
                pl.cast(),
            )
        }?;
        unsafe { *out = value.cast() };
        Ok(())
    };
    unsafe { crate::guard::run_ffi(err, _f) }
}
pub unsafe extern "C" fn sift_rs_ap_plan_union_buckets_alternative(
    parse: *mut sift_abi::PgNode,
    query_string: *const c_char,
    cursor_options: i32,
    bound_params: *mut sift_abi::PgNode,
    ca: *mut sift_abi::PgNode,
    out: *mut *mut sift_abi::PgNode,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _f = || {
            let value = {
                let pp = planner_params(
                    parse.cast(),
                    query_string,
                    cursor_options,
                    bound_params.cast(),
                );
                cte_alt::plan_union_buckets_alt_rs(pp, ca.cast())
            }?;
            *out = value.cast();
            Ok(())
        };
        crate::guard::run_ffi(err, _f)
    }
}
fn planner_params(
    parse: *mut PgNode,
    query_string: *const c_char,
    cursor_options: i32,
    bound_params: *mut PgNode,
) -> cte::PlannerParams {
    cte::PlannerParams {
        parse,
        query_string: query_string.cast(),
        cursor_options,
        bound_params,
        explain_state: ptr::null_mut(),
    }
}
#[unsafe(no_mangle)]
pub static sift_fn_tbl_0_callbacks: sift_pg_base::FnTable<17> = sift_pg_base::FnTable([
    sift_rs_ap_forget_cx as *const (),
    sift_rs_ap_forget_arms as *const (),
    sift_rs_ap_assign_notice as *const (),
    sift_rs_ap_assign_count as *const (),
    sift_rs_ap_normal_reset as *const (),
    sift_rs_ap_mark_cte as *const (),
    sift_rs_ap_agg_explain_why as *const (),
    sift_rs_ap_agg_refusal_slugs as *const (),
    sift_rs_ap_agg_price as *const (),
    sift_rs_ap_may_union as *const (),
    sift_rs_ap_star_fit as *const (),
    sift_rs_ap_plan_query as *const (),
    sift_rs_ap_plan_plain_in as *const (),
    sift_rs_ap_plan_cte_alternative as *const (),
    sift_rs_ap_plan_dimension_alternative as *const (),
    sift_rs_ap_plan_lateral_share_alternative as *const (),
    sift_rs_ap_plan_union_buckets_alternative as *const (),
]);
