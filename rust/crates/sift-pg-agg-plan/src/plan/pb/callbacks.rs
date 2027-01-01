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
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_sys::pg as sys;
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
pub unsafe extern "C" fn sift_rs_ap_mark_cte(
    q: Option<PgRef<'_, sys::Query>>,
    c: Option<PgRef<'_, sys::CommonTableExpr>>,
    r: &mut CteRead,
    w: &mut CCteWalk,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crate::guard::run_ffi(err, || cte::mark_cte_cb(opt_abi(q), opt_abi(c), r, w)) }
}
pub unsafe extern "C" fn sift_rs_ap_agg_explain_why(
    fcinfo: *mut sift_abi::HostCallInfo,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crate::guard::run_ffi(err, || refuse_why::explain_why_rs(&*fcinfo)) }
}
pub unsafe extern "C" fn sift_rs_ap_agg_refusal_slugs(
    fcinfo: *mut sift_abi::HostCallInfo,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crate::guard::run_ffi(err, || refuse_why::refusal_slugs_rs(&*fcinfo)) }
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
        let price = unsafe {
            price_bytes::agg_price_rs(PgRef::from_raw(root), PgRef::from_raw(rel), PgRef::from_raw(ix.cast_mut()), spec)
        }?;
        unsafe { *out = price };
        Ok(())
    };
    unsafe { crate::guard::run_ffi(err, _f) }
}
pub unsafe extern "C" fn sift_rs_ap_may_union(
    a: &CSiftAggFuseArm,
    b: &CSiftAggFuseArm,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _f = || {
            let value = fuse::may_union_rs(a, b)?;
            *out = value;
            Ok(())
        };
        crate::guard::run_ffi(err, _f)
    }
}
pub unsafe extern "C" fn sift_rs_ap_star_fit(
    x: Option<&CSiftAggXDim>,
    d: Option<&CSiftStarDim>,
    k: i32,
    ps: Option<&CSiftStarPush>,
    result: Option<&mut ::core::mem::MaybeUninit<CSiftStarPush>>,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let _f = || unsafe {
        let (Some(xd), Some(dim), Some(res)) = (x, d, result) else {
            *out = false;
            return Ok(());
        };
        *out = join_star::write_star_push(xd, dim, k, ps)?.is_some_and(|(push, ok)| {
            res.write(push);
            ok
        });
        Ok(())
    };
    unsafe { crate::guard::run_ffi(err, _f) }
}
macro_rules! planner_params {
    ($parse:expr,$sql:expr,$opts:expr,$bound:expr) => {
        cte::PlannerParams {
            parse: opt_abi($parse),
            query_string: (!$sql.is_null()).then(|| ::core::ffi::CStr::from_ptr($sql)),
            cursor_options: $opts,
            bound_params: opt_abi($bound),
            explain_state: None,
        }
    };
}
pub unsafe extern "C" fn sift_rs_ap_plan_query(
    parse: Option<PgRef<'_, sys::Query>>,
    query_string: *const c_char,
    cursor_options: i32,
    bound_params: Option<PgRef<'_, sys::ParamListInfoData>>,
    out: *mut *mut sys::PlannedStmt,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _f = || {
            let value = {
                let pp = planner_params!(parse, query_string, cursor_options, bound_params);
                cte::cte_plan_query_rs(pp)?
            };
            *out = value.map_or(ptr::null_mut(), PgRef::as_ptr).cast();
            Ok(())
        };
        crate::guard::run_ffi(err, _f)
    }
}
pub unsafe extern "C" fn sift_rs_ap_plan_plain_in(
    parse: Option<PgRef<'_, sys::Query>>,
    query_string: *const c_char,
    cursor_options: i32,
    bound_params: Option<PgRef<'_, sys::ParamListInfoData>>,
    ca: Option<PgRef<'_, HostMemCtx>>,
    pcx: *mut *mut HostMemCtx,
    w: &mut CCteWalk,
    pg: Option<PgRef<'_, sys::Query>>,
    si: bool,
    iso: bool,
    out: *mut *mut sys::PlannedStmt,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _f = || {
            let value = {
                let pp = planner_params!(parse, query_string, cursor_options, bound_params);
                let mut pcx_ref = PgRef::from_raw(*pcx);
                let res = cte::cte_plan_plain_in_rs(pp, ca, &mut pcx_ref, w, opt_abi(pg), si, iso)?;
                *pcx = pcx_ref.map_or(ptr::null_mut(), PgRef::as_ptr);
                res
            };
            *out = value.map_or(ptr::null_mut(), PgRef::as_ptr).cast();
            Ok(())
        };
        crate::guard::run_ffi(err, _f)
    }
}
pub unsafe extern "C" fn sift_rs_ap_plan_cte_alternative(
    parse: Option<PgRef<'_, sys::Query>>,
    query_string: *const c_char,
    cursor_options: i32,
    bound_params: Option<PgRef<'_, sys::ParamListInfoData>>,
    ao: Option<PgRef<'_, sys::Query>>,
    w: &mut CCteWalk,
    ca: Option<PgRef<'_, HostMemCtx>>,
    cx: *mut sift_abi::HostMemCtx,
    po: *mut *mut sys::PlannedStmt,
    pcx: *mut *mut HostMemCtx,
    bcx: *mut *mut HostMemCtx,
    pg: Option<PgRef<'_, sys::Query>>,
    out: *mut *mut sys::PlannedStmt,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        plan_alternative(
            err.as_mut(),
            |plan| *out = plan.map_or(ptr::null_mut(), PgRef::as_ptr).cast(),
            planner_params!(parse, query_string, cursor_options, bound_params),
            |pp| {
                let mut po_ref = PgRef::from_raw((*po).cast());
                let mut pcx_ref = PgRef::from_raw(*pcx);
                let mut bcx_ref = PgRef::from_raw(*bcx);
                let res = cte_alt::plan_cte_alt_rs(
                    pp,
                    opt_abi(ao),
                    w,
                    ca,
                    PgRef::from_raw(cx),
                    &mut po_ref,
                    &mut pcx_ref,
                    &mut bcx_ref,
                    opt_abi(pg),
                )?;
                *po = po_ref.map_or(ptr::null_mut(), PgRef::as_ptr).cast();
                *pcx = pcx_ref.map_or(ptr::null_mut(), PgRef::as_ptr);
                *bcx = bcx_ref.map_or(ptr::null_mut(), PgRef::as_ptr);
                Ok(res)
            },
        )
    }
}
pub unsafe extern "C" fn sift_rs_ap_plan_dimension_alternative(
    parse: Option<PgRef<'_, sys::Query>>,
    query_string: *const c_char,
    cursor_options: i32,
    bound_params: Option<PgRef<'_, sys::ParamListInfoData>>,
    op: Option<PgRef<'_, sys::Query>>,
    w: &mut CCteWalk,
    md: bool,
    cx: *mut sift_abi::HostMemCtx,
    pl: Option<PgRef<'_, sys::PlannedStmt>>,
    po: *mut *mut sys::PlannedStmt,
    pcx: *mut *mut HostMemCtx,
    out: *mut *mut sys::PlannedStmt,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            let mut po_slot = po.as_ref().map(|&p| PgRef::from_raw(p.cast()));
            let mut pcx_slot = pcx.as_ref().map(|&p| PgRef::from_raw(p));
            let plan = cte_alt::plan_dim_alt_rs(
                planner_params!(parse, query_string, cursor_options, bound_params),
                opt_abi(op),
                w,
                md,
                PgRef::from_raw(cx),
                opt_abi(pl),
                po_slot.as_mut(),
                pcx_slot.as_mut(),
            )?;
            if let (Some(dst), Some(val)) = (po.as_mut(), po_slot) {
                *dst = val.map_or(ptr::null_mut(), PgRef::as_ptr).cast();
            }
            if let (Some(dst), Some(val)) = (pcx.as_mut(), pcx_slot) {
                *dst = val.map_or(ptr::null_mut(), PgRef::as_ptr).cast();
            }
            *out = plan.map_or(ptr::null_mut(), PgRef::as_ptr).cast();
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_rs_ap_plan_lateral_share_alternative(
    parse: Option<PgRef<'_, sys::Query>>,
    query_string: *const c_char,
    cursor_options: i32,
    bound_params: Option<PgRef<'_, sys::ParamListInfoData>>,
    lt: Option<PgRef<'_, sys::Query>>,
    lcx: *mut sift_abi::HostMemCtx,
    mm: Option<PgRef<'_, CScanMemo>>,
    jo: *const PgNode,
    ca: Option<PgRef<'_, HostMemCtx>>,
    bt: Option<PgRef<'_, sys::PlannedStmt>>,
    bcx: *mut sift_abi::HostMemCtx,
    pl: Option<PgRef<'_, sys::PlannedStmt>>,
    out: *mut *mut sys::PlannedStmt,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            let plan = cte_alt::plan_lateral_share_alt_rs(
                planner_params!(parse, query_string, cursor_options, bound_params),
                opt_abi(lt),
                PgRef::from_raw(lcx),
                opt_abi(mm),
                PgRef::from_raw(jo.cast()),
                ca,
                opt_abi(bt),
                PgRef::from_raw(bcx.cast()),
                opt_abi(pl),
            )?;
            *out = plan.map_or(ptr::null_mut(), PgRef::as_ptr).cast();
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_rs_ap_plan_union_buckets_alternative(
    parse: Option<PgRef<'_, sys::Query>>,
    query_string: *const c_char,
    cursor_options: i32,
    bound_params: Option<PgRef<'_, sys::ParamListInfoData>>,
    ca: Option<PgRef<'_, HostMemCtx>>,
    out: *mut *mut sys::PlannedStmt,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            let plan = cte_alt::plan_union_buckets_alt_rs(
                planner_params!(parse, query_string, cursor_options, bound_params),
                ca,
            )?;
            *out = plan.map_or(ptr::null_mut(), PgRef::as_ptr).cast();
            Ok(())
        })
    }
}
fn plan_alternative<'a>(
    err: Option<&mut SiftErrBuf>,
    save: impl FnOnce(NodeOpt<'a>),
    params: cte::PlannerParams<'a>,
    plan: impl FnOnce(cte::PlannerParams<'a>) -> Result<NodeOpt<'a>, SiftError>,
) -> SiftStatus {
    unsafe { crate::guard::run_ffi(err.map_or(ptr::null_mut(), ptr::from_mut), || plan(params).map(save)) }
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
