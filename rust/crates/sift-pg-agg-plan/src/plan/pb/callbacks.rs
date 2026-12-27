use super::*;
pub unsafe extern "C" fn sift_rs_ap_forget_cx(
    arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            refuse::on_forget_cx(arg);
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
            rules::on_normal_rels_reset(arg);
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
    unsafe { crate::guard::run_ffi(err, || cte::mark_cte_cb(q, c, r, w)) }
}
pub unsafe extern "C" fn sift_rs_ap_scope_rw(
    op: u32,
    a: u64,
    b: u64,
    c: i32,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crate::guard::run_ffi(err, || range_win::scope_rw_ext_cb_rs(op, a, b, c, out)) }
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
    spec: *const c_void,
    out: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let _f = || {
        let price = price_bytes::agg_price_rs(root, rel, ix.cast_mut(), spec.cast_mut())?;
        // SAFETY: out points to the C caller’s aggregate price.
        unsafe { *out.cast::<price_bytes::CSiftAggAggPrice>() = price };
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
    let _f = || {
        let value = fuse::may_union_rs(a, b)?;
        // SAFETY: PostgreSQL supplied the writable result slot.
        unsafe { *out = value };
        Ok(())
    };
    unsafe { crate::guard::run_ffi(err, _f) }
}
pub unsafe extern "C" fn sift_rs_ap_star_fit(
    x: *const c_void,
    d: *const c_void,
    k: i32,
    ps: *const c_void,
    result: *mut c_void,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let _f = || {
        let value = join_star::star_fit_push_rs(x, d, k, ps, result)?;
        // SAFETY: PostgreSQL supplied the writable result slot.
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
    let _f = || {
        let value = {
            let pp = planner_params(parse, query_string, cursor_options, bound_params);
            cte::cte_plan_query_rs(pp)
        }?;
        // SAFETY: PostgreSQL supplied the writable result slot.
        unsafe { *out = value };
        Ok(())
    };
    unsafe { crate::guard::run_ffi(err, _f) }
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
    let _f = || {
        let value = {
            let pp = planner_params(parse, query_string, cursor_options, bound_params);
            cte::cte_plan_plain_in_rs(pp, ca.cast(), pcx.cast(), w, pg, si, iso)
        }?;
        // SAFETY: PostgreSQL supplied the writable result slot.
        unsafe { *out = value };
        Ok(())
    };
    unsafe { crate::guard::run_ffi(err, _f) }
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
    let _f = || {
        let value = {
            let pp = planner_params(parse, query_string, cursor_options, bound_params);
            cte_alt::plan_cte_alt_rs(
                pp,
                ao,
                w,
                ca.cast(),
                cx,
                po.cast(),
                pcx.cast(),
                bcx.cast(),
                pg,
            )
        }?;
        // SAFETY: PostgreSQL supplied the writable result slot.
        unsafe { *out = value };
        Ok(())
    };
    unsafe { crate::guard::run_ffi(err, _f) }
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
    let _f = || {
        let value = {
            let pp = planner_params(parse, query_string, cursor_options, bound_params);
            cte_alt::plan_dim_alt_rs(pp, op, w, md, cx, pl, po.cast(), pcx.cast())
        }?;
        // SAFETY: PostgreSQL supplied the writable result slot.
        unsafe { *out = value };
        Ok(())
    };
    unsafe { crate::guard::run_ffi(err, _f) }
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
    bcx: *mut c_void,
    pl: *const c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let _f = || {
        let value = {
            let pp = planner_params(parse, query_string, cursor_options, bound_params);
            cte_alt::plan_lateral_share_alt_rs(pp, lt, lcx, mm, jo, ca.cast(), bt, bcx.cast(), pl)
        }?;
        // SAFETY: PostgreSQL supplied the writable result slot.
        unsafe { *out = value };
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
    let _f = || {
        let value = {
            let pp = planner_params(parse, query_string, cursor_options, bound_params);
            cte_alt::plan_union_buckets_alt_rs(pp, ca.cast())
        }?;
        // SAFETY: PostgreSQL supplied the writable result slot.
        unsafe { *out = value };
        Ok(())
    };
    unsafe { crate::guard::run_ffi(err, _f) }
}

fn planner_params(
    parse: *mut c_void,
    query_string: *const c_char,
    cursor_options: i32,
    bound_params: *mut c_void,
) -> cte::PlannerParams {
    cte::PlannerParams {
        parse,
        query_string: query_string.cast(),
        cursor_options,
        bound_params,
        explain_state: ptr::null_mut(),
    }
}

#[repr(C)]
#[derive(Debug)]
pub struct SiftFnTbl0C([*const ::core::ffi::c_void; 18]);
unsafe impl Sync for SiftFnTbl0C {}

#[unsafe(no_mangle)]
pub static sift_fn_tbl_0_callbacks: SiftFnTbl0C = SiftFnTbl0C([
    sift_rs_ap_forget_cx as *const ::core::ffi::c_void,
    sift_rs_ap_forget_arms as *const ::core::ffi::c_void,
    sift_rs_ap_assign_notice as *const ::core::ffi::c_void,
    sift_rs_ap_assign_count as *const ::core::ffi::c_void,
    sift_rs_ap_normal_reset as *const ::core::ffi::c_void,
    sift_rs_ap_mark_cte as *const ::core::ffi::c_void,
    sift_rs_ap_scope_rw as *const ::core::ffi::c_void,
    sift_rs_ap_agg_explain_why as *const ::core::ffi::c_void,
    sift_rs_ap_agg_refusal_slugs as *const ::core::ffi::c_void,
    sift_rs_ap_agg_price as *const ::core::ffi::c_void,
    sift_rs_ap_may_union as *const ::core::ffi::c_void,
    sift_rs_ap_star_fit as *const ::core::ffi::c_void,
    sift_rs_ap_plan_query as *const ::core::ffi::c_void,
    sift_rs_ap_plan_plain_in as *const ::core::ffi::c_void,
    sift_rs_ap_plan_cte_alternative as *const ::core::ffi::c_void,
    sift_rs_ap_plan_dimension_alternative as *const ::core::ffi::c_void,
    sift_rs_ap_plan_lateral_share_alternative as *const ::core::ffi::c_void,
    sift_rs_ap_plan_union_buckets_alternative as *const ::core::ffi::c_void,
]);
