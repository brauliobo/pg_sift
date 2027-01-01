use super::*;
use crate::pg::NodeOpt;
use sift_abi::PgNode;
use sift_pg_base::pg::borrow::PgRef;
pub unsafe extern "C" fn sift_rs_ap_forget_cx(arg: *mut PgNode, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            refuse::on_forget_cx(PgRef::from_raw(arg.cast()));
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
pub unsafe extern "C" fn sift_rs_ap_normal_reset(arg: *mut PgNode, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            rules::on_normal_rels_reset(PgRef::from_raw(arg.cast()));
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_rs_ap_mark_cte(
    q: *mut PgNode,
    c: *mut PgNode,
    r: *mut PgNode,
    w: *mut PgNode,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            cte::mark_cte_cb(
                PgRef::from_raw(q.cast()),
                PgRef::from_raw(c.cast()),
                PgRef::from_raw(r.cast()),
                PgRef::from_raw(w.cast()),
            )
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
        let Some(spec) = (unsafe { super::core::AggSpecRef::from_raw(spec.cast()) }) else {
            return Ok(());
        };
        let price = price_bytes::agg_price_rs(
            unsafe { PgRef::from_raw(root) },
            unsafe { PgRef::from_raw(rel) },
            unsafe { PgRef::from_raw(ix.cast_mut()) },
            spec,
        )?;
        unsafe { *out = price };
        Ok(())
    };
    unsafe { crate::guard::run_ffi(err, _f) }
}
pub unsafe extern "C" fn sift_rs_ap_may_union(
    a: *const PgNode,
    b: *const PgNode,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _f = || {
            let value = fuse::may_union_rs(PgRef::from_raw(a.cast()), PgRef::from_raw(b.cast()))?;
            *out = value;
            Ok(())
        };
        crate::guard::run_ffi(err, _f)
    }
}
pub unsafe extern "C" fn sift_rs_ap_star_fit(
    x: *const PgNode,
    d: *const PgNode,
    k: i32,
    ps: *const sift_pg_sys::pg::PlanState,
    result: *mut PgNode,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let _f = || unsafe {
        let (Some(xd), Some(dim), Some(res)) = (
            x.cast::<sift_pg_agg_abi::agg::CSiftAggXDim>().as_ref(),
            d.cast::<sift_pg_agg_abi::plan_star::CSiftStarDim>().as_ref(),
            result.cast::<crate::plan::abi::star::CSiftStarPush>().as_mut(),
        ) else {
            *out = false;
            return Ok(());
        };
        *out =
            join_star::write_star_push(xd, dim, k, ps.cast::<crate::plan::abi::star::CSiftStarPush>().as_ref(), res)?;
        Ok(())
    };
    unsafe { crate::guard::run_ffi(err, _f) }
}
pub unsafe extern "C" fn sift_rs_ap_plan_query(
    parse: *mut PgNode,
    query_string: *const c_char,
    cursor_options: i32,
    bound_params: *mut PgNode,
    out: *mut *mut PgNode,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _f = || {
            let value = {
                let pp = planner_params(
                    PgRef::from_raw(parse.cast()),
                    query_string,
                    cursor_options,
                    PgRef::from_raw(bound_params.cast()),
                );
                cte::cte_plan_query_rs(pp)?
            };
            *out = value.map_or(ptr::null_mut(), PgRef::as_ptr).cast();
            Ok(())
        };
        crate::guard::run_ffi(err, _f)
    }
}
pub unsafe extern "C" fn sift_rs_ap_plan_plain_in(
    parse: *mut PgNode,
    query_string: *const c_char,
    cursor_options: i32,
    bound_params: *mut PgNode,
    ca: *mut PgNode,
    pcx: *mut PgNode,
    w: *mut PgNode,
    pg: *mut PgNode,
    si: bool,
    iso: bool,
    out: *mut *mut PgNode,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _f = || {
            let value = {
                let pp = planner_params(
                    PgRef::from_raw(parse.cast()),
                    query_string,
                    cursor_options,
                    PgRef::from_raw(bound_params.cast()),
                );
                let mut pcx_ref = PgRef::from_raw(*pcx.cast::<*mut sift_abi::HostMemCtx>());
                let res = cte::cte_plan_plain_in_rs(
                    pp,
                    PgRef::from_raw(ca.cast()),
                    &mut pcx_ref,
                    PgRef::from_raw(w.cast()),
                    PgRef::from_raw(pg.cast()),
                    si,
                    iso,
                )?;
                *pcx.cast::<*mut sift_abi::HostMemCtx>() = pcx_ref.map_or(ptr::null_mut(), PgRef::as_ptr);
                res
            };
            *out = value.map_or(ptr::null_mut(), PgRef::as_ptr).cast();
            Ok(())
        };
        crate::guard::run_ffi(err, _f)
    }
}
pub unsafe extern "C" fn sift_rs_ap_plan_cte_alternative(
    parse: *mut PgNode,
    query_string: *const c_char,
    cursor_options: i32,
    bound_params: *mut PgNode,
    ao: *mut PgNode,
    w: *mut PgNode,
    ca: *mut PgNode,
    cx: *mut sift_abi::HostMemCtx,
    po: *mut PgNode,
    pcx: *mut PgNode,
    bcx: *mut PgNode,
    pg: *mut PgNode,
    out: *mut *mut PgNode,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        plan_alt_entry(
            PgRef::from_raw(parse),
            query_string,
            cursor_options,
            PgRef::from_raw(bound_params),
            out,
            err,
            |pp| {
                let mut po_ref = PgRef::from_raw(*po.cast::<*mut PgNode>());
                let mut pcx_ref = PgRef::from_raw(*pcx.cast::<*mut sift_abi::HostMemCtx>());
                let mut bcx_ref = PgRef::from_raw(*bcx.cast::<*mut sift_abi::HostMemCtx>());
                let res = cte_alt::plan_cte_alt_rs(
                    pp,
                    PgRef::from_raw(ao.cast()),
                    PgRef::from_raw(w.cast()),
                    PgRef::from_raw(ca.cast()),
                    PgRef::from_raw(cx),
                    &mut po_ref,
                    &mut pcx_ref,
                    &mut bcx_ref,
                    PgRef::from_raw(pg.cast()),
                )?;
                *po.cast::<*mut PgNode>() = po_ref.map_or(ptr::null_mut(), PgRef::as_ptr);
                *pcx.cast::<*mut sift_abi::HostMemCtx>() = pcx_ref.map_or(ptr::null_mut(), PgRef::as_ptr);
                *bcx.cast::<*mut sift_abi::HostMemCtx>() = bcx_ref.map_or(ptr::null_mut(), PgRef::as_ptr);
                Ok(res)
            },
        )
    }
}
unsafe fn plan_alt_entry<'a>(
    parse: NodeOpt<'a>,
    query_string: *const c_char,
    cursor_options: i32,
    bound_params: NodeOpt<'a>,
    out: *mut *mut PgNode,
    err: *mut SiftErrBuf,
    f: impl FnOnce(super::cte::PlannerParams<'a>) -> Result<NodeOpt<'a>, SiftError>,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            let pp = planner_params(parse, query_string, cursor_options, bound_params);
            *out = f(pp)?.map_or(ptr::null_mut(), PgRef::as_ptr).cast();
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_rs_ap_plan_dimension_alternative(
    parse: *mut PgNode,
    query_string: *const c_char,
    cursor_options: i32,
    bound_params: *mut PgNode,
    op: *const PgNode,
    w: *mut PgNode,
    md: bool,
    cx: *mut sift_abi::HostMemCtx,
    pl: *mut PgNode,
    po: *mut PgNode,
    pcx: *mut PgNode,
    out: *mut *mut PgNode,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        plan_alt_entry(
            PgRef::from_raw(parse),
            query_string,
            cursor_options,
            PgRef::from_raw(bound_params),
            out,
            err,
            |pp| {
                let mut po_slot = po.cast::<*mut PgNode>().as_ref().map(|&p| PgRef::from_raw(p));
                let mut pcx_slot = pcx.cast::<*mut sift_abi::HostMemCtx>().as_ref().map(|&p| PgRef::from_raw(p));
                let res = cte_alt::plan_dim_alt_rs(
                    pp,
                    PgRef::from_raw(op.cast()),
                    PgRef::from_raw(w.cast()),
                    md,
                    PgRef::from_raw(cx),
                    PgRef::from_raw(pl.cast()),
                    po_slot.as_mut(),
                    pcx_slot.as_mut(),
                )?;
                if let (Some(dst), Some(val)) = (po.cast::<*mut PgNode>().as_mut(), po_slot) {
                    *dst = val.map_or(ptr::null_mut(), PgRef::as_ptr);
                }
                if let (Some(dst), Some(val)) = (pcx.cast::<*mut sift_abi::HostMemCtx>().as_mut(), pcx_slot) {
                    *dst = val.map_or(ptr::null_mut(), PgRef::as_ptr);
                }
                Ok(res)
            },
        )
    }
}
pub unsafe extern "C" fn sift_rs_ap_plan_lateral_share_alternative(
    parse: *mut PgNode,
    query_string: *const c_char,
    cursor_options: i32,
    bound_params: *mut PgNode,
    lt: *mut PgNode,
    lcx: *mut sift_abi::HostMemCtx,
    mm: *mut PgNode,
    jo: *const PgNode,
    ca: *mut PgNode,
    bt: *mut PgNode,
    bcx: *mut sift_abi::HostMemCtx,
    pl: *const PgNode,
    out: *mut *mut PgNode,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        plan_alt_entry(
            PgRef::from_raw(parse),
            query_string,
            cursor_options,
            PgRef::from_raw(bound_params),
            out,
            err,
            |pp| {
                cte_alt::plan_lateral_share_alt_rs(
                    pp,
                    PgRef::from_raw(lt.cast()),
                    PgRef::from_raw(lcx),
                    PgRef::from_raw(mm.cast()),
                    PgRef::from_raw(jo.cast()),
                    PgRef::from_raw(ca.cast()),
                    PgRef::from_raw(bt.cast()),
                    PgRef::from_raw(bcx.cast()),
                    PgRef::from_raw(pl.cast()),
                )
            },
        )
    }
}
pub unsafe extern "C" fn sift_rs_ap_plan_union_buckets_alternative(
    parse: *mut PgNode,
    query_string: *const c_char,
    cursor_options: i32,
    bound_params: *mut PgNode,
    ca: *mut PgNode,
    out: *mut *mut PgNode,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        plan_alt_entry(
            PgRef::from_raw(parse),
            query_string,
            cursor_options,
            PgRef::from_raw(bound_params),
            out,
            err,
            |pp| cte_alt::plan_union_buckets_alt_rs(pp, PgRef::from_raw(ca.cast())),
        )
    }
}
unsafe fn planner_params<'a>(
    parse: NodeOpt<'a>,
    query_string: *const c_char,
    cursor_options: i32,
    bound_params: NodeOpt<'a>,
) -> cte::PlannerParams<'a> {
    unsafe {
        cte::PlannerParams {
            parse,
            query_string: (!query_string.is_null()).then(|| ::core::ffi::CStr::from_ptr(query_string)),
            cursor_options,
            bound_params,
            explain_state: None,
        }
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
