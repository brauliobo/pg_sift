use super::*;
use crate::pg::NodeOpt;
use crate::pg::opt_abi;
use crate::plan::abi::star::CSiftStarPush;
use crate::plan::cte::fields::CteRead;
use crate::plan::ir::emit::{CCteWalk, CScanMemo};
use sift_abi::HostMemCtx;
use sift_abi::PgNode;
use sift_pg_agg_abi::{agg::CSiftAggXDim, plan_star::CSiftStarDim};
use sift_pg_agg_exec::shared::plan::fuse_scope::CSiftAggFuseArm;
use sift_pg_base::pg::borrow::{PgRef, PgRefOpt};
use sift_pg_sys::pg as sys;
fn set_plan(out: Option<&mut Option<PgRef<'static, sys::PlannedStmt>>>, plan: NodeOpt<'_>) {
    if let Some(o) = out {
        *o = unsafe { PgRef::from_raw(plan.as_ptr().cast()) };
    }
}
fn ffi_ok(err: Option<PgRef<'_, SiftErrBuf>>, f: impl FnOnce() -> Result<(), SiftError>) -> SiftStatus {
    unsafe { crate::guard::run_ffi(err.as_ptr(), f) }
}
pub extern "C" fn sift_rs_ap_forget_arms(err: Option<PgRef<'_, SiftErrBuf>>) -> SiftStatus {
    ffi_ok(err, || Ok(refuse::forget_arms()))
}
pub extern "C" fn sift_rs_ap_assign_notice(v: bool, err: Option<PgRef<'_, SiftErrBuf>>) -> SiftStatus {
    ffi_ok(err, || Ok(refuse::on_assign_notice(v)))
}
pub extern "C" fn sift_rs_ap_assign_count(v: bool, err: Option<PgRef<'_, SiftErrBuf>>) -> SiftStatus {
    ffi_ok(err, || Ok(refuse::on_assign_count(v)))
}
pub extern "C" fn sift_rs_ap_mark_cte(
    q: Option<PgRef<'_, sys::Query>>,
    c: Option<PgRef<'_, sys::CommonTableExpr>>,
    r: Option<&mut CteRead>,
    w: Option<&mut CCteWalk>,
    err: Option<PgRef<'_, SiftErrBuf>>,
) -> SiftStatus {
    let (Some(r), Some(w)) = (r, w) else { return SiftStatus::Ok };
    ffi_ok(err, || cte::mark_cte_cb(opt_abi(q), opt_abi(c), r, w))
}
pub extern "C" fn sift_rs_ap_agg_explain_why(
    fcinfo: Option<PgRef<'_, sift_abi::HostCallInfo>>,
    err: Option<PgRef<'_, SiftErrBuf>>,
) -> SiftStatus {
    let Some(fcinfo) = fcinfo else { return SiftStatus::Ok };
    ffi_ok(err, || unsafe { refuse_why::explain_why_rs(&*fcinfo.as_ptr()) })
}
pub extern "C" fn sift_rs_ap_agg_refusal_slugs(
    fcinfo: Option<PgRef<'_, sift_abi::HostCallInfo>>,
    err: Option<PgRef<'_, SiftErrBuf>>,
) -> SiftStatus {
    let Some(fcinfo) = fcinfo else { return SiftStatus::Ok };
    ffi_ok(err, || unsafe { refuse_why::refusal_slugs_rs(&*fcinfo.as_ptr()) })
}
pub extern "C" fn sift_rs_ap_agg_price(
    root: Option<PgRef<'_, sift_abi::HostPlannerInfo>>,
    rel: Option<PgRef<'_, sift_abi::HostRelOptInfo>>,
    ix: Option<PgRef<'_, sift_abi::HostIndexOptInfo>>,
    spec: Option<PgRef<'_, sift_abi::handles::SiftAggSpec>>,
    out: Option<&mut price_bytes::CSiftAggAggPrice>,
    err: Option<PgRef<'_, SiftErrBuf>>,
) -> SiftStatus {
    ffi_ok(err, || {
        let Some(spec) = (unsafe { super::core::AggSpecRef::from_raw(spec.as_ptr().cast()) }) else { return Ok(()) };
        let price = price_bytes::agg_price_rs(root, rel, ix, spec)?;
        out.map(|o| *o = price);
        Ok(())
    })
}
pub extern "C" fn sift_rs_ap_may_union(
    a: Option<&CSiftAggFuseArm>,
    b: Option<&CSiftAggFuseArm>,
    out: Option<&mut bool>,
    err: Option<PgRef<'_, SiftErrBuf>>,
) -> SiftStatus {
    let (Some(a), Some(b), Some(out)) = (a, b, out) else { return SiftStatus::Ok };
    ffi_ok(err, || fuse::may_union_rs(a, b).map(|v| *out = v))
}
pub extern "C" fn sift_rs_ap_star_fit(
    x: Option<&CSiftAggXDim>,
    d: Option<&CSiftStarDim>,
    k: i32,
    ps: Option<&CSiftStarPush>,
    result: Option<&mut ::core::mem::MaybeUninit<CSiftStarPush>>,
    out: Option<&mut bool>,
    err: Option<PgRef<'_, SiftErrBuf>>,
) -> SiftStatus {
    ffi_ok(err, || {
        let Some(out) = out else { return Ok(()) };
        *out = match (x, d, result) {
            (Some(xd), Some(dim), Some(res)) => {
                join_star::write_star_push(xd, dim, k, ps)?.is_some_and(|(push, ok)| {
                    res.write(push);
                    ok
                })
            }
            _ => false,
        };
        Ok(())
    })
}
fn planner_params<'a>(
    parse: Option<PgRef<'a, sys::Query>>,
    sql: Option<PgRef<'a, c_char>>,
    cursor_options: i32,
    bound_params: Option<PgRef<'a, sys::ParamListInfoData>>,
) -> cte::PlannerParams<'a> {
    cte::PlannerParams {
        parse: opt_abi(parse),
        query_string: sql.map(|s| unsafe { ::core::ffi::CStr::from_ptr(s.as_ptr()) }),
        cursor_options,
        bound_params: opt_abi(bound_params),
        explain_state: None,
    }
}
pub extern "C" fn sift_rs_ap_plan_query(
    parse: Option<PgRef<'_, sys::Query>>,
    query_string: Option<PgRef<'_, c_char>>,
    cursor_options: i32,
    bound_params: Option<PgRef<'_, sys::ParamListInfoData>>,
    out: Option<&mut Option<PgRef<'static, sys::PlannedStmt>>>,
    err: Option<PgRef<'_, SiftErrBuf>>,
) -> SiftStatus {
    ffi_ok(err, || {
        set_plan(out, cte::cte_plan_query_rs(planner_params(parse, query_string, cursor_options, bound_params))?);
        Ok(())
    })
}
pub extern "C" fn sift_rs_ap_plan_plain_in(
    parse: Option<PgRef<'_, sys::Query>>,
    query_string: Option<PgRef<'_, c_char>>,
    cursor_options: i32,
    bound_params: Option<PgRef<'_, sys::ParamListInfoData>>,
    ca: Option<PgRef<'_, HostMemCtx>>,
    pcx: Option<&mut *mut HostMemCtx>,
    w: Option<&mut CCteWalk>,
    pg: Option<PgRef<'_, sys::Query>>,
    si: bool,
    iso: bool,
    out: Option<&mut Option<PgRef<'static, sys::PlannedStmt>>>,
    err: Option<PgRef<'_, SiftErrBuf>>,
) -> SiftStatus {
    ffi_ok(err, || unsafe {
        let (Some(pcx), Some(w)) = (pcx, w) else { return Ok(()) };
        let pp = planner_params(parse, query_string, cursor_options, bound_params);
        let mut pcx_ref = PgRef::from_raw(*pcx);
        set_plan(out, cte::cte_plan_plain_in_rs(pp, ca, &mut pcx_ref, w, opt_abi(pg), si, iso)?);
        *pcx = pcx_ref.as_ptr();
        Ok(())
    })
}
pub extern "C" fn sift_rs_ap_plan_cte_alternative(
    parse: Option<PgRef<'_, sys::Query>>,
    query_string: Option<PgRef<'_, c_char>>,
    cursor_options: i32,
    bound_params: Option<PgRef<'_, sys::ParamListInfoData>>,
    ao: Option<PgRef<'_, sys::Query>>,
    w: Option<&mut CCteWalk>,
    ca: Option<PgRef<'_, HostMemCtx>>,
    cx: Option<PgRef<'_, sift_abi::HostMemCtx>>,
    po: Option<&mut *mut sys::PlannedStmt>,
    pcx: Option<&mut *mut HostMemCtx>,
    bcx: Option<&mut *mut HostMemCtx>,
    pg: Option<PgRef<'_, sys::Query>>,
    out: Option<&mut Option<PgRef<'static, sys::PlannedStmt>>>,
    err: Option<PgRef<'_, SiftErrBuf>>,
) -> SiftStatus {
    let (Some(w), Some(po), Some(pcx), Some(bcx)) = (w, po, pcx, bcx) else { return SiftStatus::Ok };
    ffi_ok(err, || unsafe {
        let (mut po_r, mut pcx_r, mut bcx_r) =
            (PgRef::from_raw((*po).cast()), PgRef::from_raw(*pcx), PgRef::from_raw(*bcx));
        let pp = planner_params(parse, query_string, cursor_options, bound_params);
        set_plan(
            out,
            cte_alt::plan_cte_alt_rs(pp, opt_abi(ao), w, ca, cx, &mut po_r, &mut pcx_r, &mut bcx_r, opt_abi(pg))?,
        );
        (*po, *pcx, *bcx) = (po_r.as_ptr().cast(), pcx_r.as_ptr(), bcx_r.as_ptr());
        Ok(())
    })
}
pub extern "C" fn sift_rs_ap_plan_dimension_alternative(
    parse: Option<PgRef<'_, sys::Query>>,
    query_string: Option<PgRef<'_, c_char>>,
    cursor_options: i32,
    bound_params: Option<PgRef<'_, sys::ParamListInfoData>>,
    op: Option<PgRef<'_, sys::Query>>,
    w: Option<&mut CCteWalk>,
    md: bool,
    cx: Option<PgRef<'_, sift_abi::HostMemCtx>>,
    pl: Option<PgRef<'_, sys::PlannedStmt>>,
    po: Option<&mut *mut sys::PlannedStmt>,
    pcx: Option<&mut *mut HostMemCtx>,
    out: Option<&mut Option<PgRef<'static, sys::PlannedStmt>>>,
    err: Option<PgRef<'_, SiftErrBuf>>,
) -> SiftStatus {
    ffi_ok(err, || unsafe {
        let Some(w) = w else { return Ok(()) };
        let mut po_slot = po.as_ref().map(|p| PgRef::from_raw((**p).cast()));
        let mut pcx_slot = pcx.as_ref().map(|p| PgRef::from_raw(**p));
        let pp = planner_params(parse, query_string, cursor_options, bound_params);
        set_plan(
            out,
            cte_alt::plan_dim_alt_rs(pp, opt_abi(op), w, md, cx, opt_abi(pl), po_slot.as_mut(), pcx_slot.as_mut())?,
        );
        if let (Some(dst), Some(val)) = (po, po_slot) {
            *dst = val.as_ptr().cast();
        }
        if let (Some(dst), Some(val)) = (pcx, pcx_slot) {
            *dst = val.as_ptr();
        }
        Ok(())
    })
}
pub extern "C" fn sift_rs_ap_plan_lateral_share_alternative(
    parse: Option<PgRef<'_, sys::Query>>,
    query_string: Option<PgRef<'_, c_char>>,
    cursor_options: i32,
    bound_params: Option<PgRef<'_, sys::ParamListInfoData>>,
    lt: Option<PgRef<'_, sys::Query>>,
    lcx: Option<PgRef<'_, sift_abi::HostMemCtx>>,
    mm: Option<PgRef<'_, CScanMemo>>,
    jo: NodeOpt<'_>,
    ca: Option<PgRef<'_, HostMemCtx>>,
    bt: Option<PgRef<'_, sys::PlannedStmt>>,
    bcx: Option<PgRef<'_, sift_abi::HostMemCtx>>,
    pl: Option<PgRef<'_, sys::PlannedStmt>>,
    out: Option<&mut Option<PgRef<'static, sys::PlannedStmt>>>,
    err: Option<PgRef<'_, SiftErrBuf>>,
) -> SiftStatus {
    ffi_ok(err, || {
        let pp = planner_params(parse, query_string, cursor_options, bound_params);
        set_plan(
            out,
            cte_alt::plan_lateral_share_alt_rs(
                pp,
                opt_abi(lt),
                lcx,
                opt_abi(mm),
                jo,
                ca,
                opt_abi(bt),
                bcx,
                opt_abi(pl),
            )?,
        );
        Ok(())
    })
}
pub extern "C" fn sift_rs_ap_plan_union_buckets_alternative(
    parse: Option<PgRef<'_, sys::Query>>,
    query_string: Option<PgRef<'_, c_char>>,
    cursor_options: i32,
    bound_params: Option<PgRef<'_, sys::ParamListInfoData>>,
    ca: Option<PgRef<'_, HostMemCtx>>,
    out: Option<&mut Option<PgRef<'static, sys::PlannedStmt>>>,
    err: Option<PgRef<'_, SiftErrBuf>>,
) -> SiftStatus {
    ffi_ok(err, || {
        set_plan(
            out,
            cte_alt::plan_union_buckets_alt_rs(planner_params(parse, query_string, cursor_options, bound_params), ca)?,
        );
        Ok(())
    })
}
#[unsafe(no_mangle)]
pub static sift_fn_tbl_0_callbacks: sift_pg_base::FnTable<15> = sift_pg_base::FnTable([
    sift_rs_ap_forget_arms as *const (),
    sift_rs_ap_assign_notice as *const (),
    sift_rs_ap_assign_count as *const (),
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
