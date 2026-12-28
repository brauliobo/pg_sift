use super::*;
use sift_abi::PgNode;
pub unsafe extern "C" fn sift_rs_ap_forget_cx(
    arg: *mut c_void,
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
    arg: *mut c_void,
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
    q: *mut c_void,
    c: *mut c_void,
    r: *mut c_void,
    w: *mut c_void,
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
    a: *const c_void,
    b: *const c_void,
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
    x: *const c_void,
    d: *const c_void,
    k: i32,
    ps: *const sift_abi::handles::PlanState,
    result: *mut c_void,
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
    parse: *mut c_void,
    query_string: *const c_char,
    cursor_options: i32,
    bound_params: *mut c_void,
    out: *mut *mut c_void,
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
    parse: *mut c_void,
    query_string: *const c_char,
    cursor_options: i32,
    bound_params: *mut c_void,
    ca: *mut c_void,
    pcx: *mut c_void,
    w: *mut c_void,
    pg: *mut c_void,
    si: bool,
    iso: bool,
    out: *mut *mut c_void,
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
    parse: *mut c_void,
    query_string: *const c_char,
    cursor_options: i32,
    bound_params: *mut c_void,
    ao: *mut c_void,
    w: *mut c_void,
    ca: *mut c_void,
    cx: *mut sift_abi::HostMemCtx,
    po: *mut c_void,
    pcx: *mut c_void,
    bcx: *mut c_void,
    pg: *mut c_void,
    out: *mut *mut c_void,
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
                cte_alt::plan_cte_alt_rs(cte_alt::PlanCteAltRsArgs {
                    pp,
                    alt_orig: ao.cast(),
                    w: w.cast(),
                    caller: ca.cast(),
                    cx,
                    plain_out: po.cast(),
                    plain_cx: pcx.cast(),
                    best_cx: bcx.cast(),
                    postgres: pg.cast(),
                })
            },
        )
    }
}
unsafe fn plan_alt_entry(
    parse: *mut c_void,
    query_string: *const c_char,
    cursor_options: i32,
    bound_params: *mut c_void,
    out: *mut *mut c_void,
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
    parse: *mut c_void,
    query_string: *const c_char,
    cursor_options: i32,
    bound_params: *mut c_void,
    op: *const c_void,
    w: *mut c_void,
    md: bool,
    cx: *mut sift_abi::HostMemCtx,
    pl: *mut c_void,
    po: *mut c_void,
    pcx: *mut c_void,
    out: *mut *mut c_void,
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
                cte_alt::plan_dim_alt_rs(cte_alt::PlanDimAltRsArgs {
                    pp,
                    orig_parse: op.cast(),
                    w: w.cast(),
                    mark_dimensions: md,
                    cx,
                    plain: pl.cast(),
                    plain_out: po.cast(),
                    plain_cx: pcx.cast(),
                })
            },
        )
    }
}
pub unsafe extern "C" fn sift_rs_ap_plan_lateral_share_alternative(
    parse: *mut c_void,
    query_string: *const c_char,
    cursor_options: i32,
    bound_params: *mut c_void,
    lt: *mut c_void,
    lcx: *mut sift_abi::HostMemCtx,
    mm: *mut c_void,
    jo: *const c_void,
    ca: *mut c_void,
    bt: *mut c_void,
    bcx: *mut sift_abi::HostMemCtx,
    pl: *const c_void,
    out: *mut *mut c_void,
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
            cte_alt::plan_lateral_share_alt_rs(cte_alt::PlanLateralShareAltRsArgs {
                pp,
                lat: lt.cast(),
                lcx,
                memo: mm.cast(),
                join_origins: jo.cast(),
                caller: ca.cast(),
                best: bt.cast(),
                best_cx: bcx.cast(),
                plain: pl.cast(),
            })
        }?;
        unsafe { *out = value.cast() };
        Ok(())
    };
    unsafe { crate::guard::run_ffi(err, _f) }
}
pub unsafe extern "C" fn sift_rs_ap_plan_union_buckets_alternative(
    parse: *mut c_void,
    query_string: *const c_char,
    cursor_options: i32,
    bound_params: *mut c_void,
    ca: *mut c_void,
    out: *mut *mut c_void,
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
