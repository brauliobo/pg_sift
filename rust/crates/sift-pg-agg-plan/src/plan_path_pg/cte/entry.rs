//! Planner callback bridges and SQL-callable entry points ported from `postgres/plan/path/cte.c`.

use super::check_rs;
use crate::plan::abi::star::CSiftStarPush;
use crate::plan::ir::emit::CCteWalk;
use crate::plan::pb::callbacks::{
    sift_rs_ap_agg_explain_why, sift_rs_ap_agg_price, sift_rs_ap_agg_refusal_slugs, sift_rs_ap_plan_cte_alternative,
    sift_rs_ap_plan_dimension_alternative, sift_rs_ap_plan_lateral_share_alternative, sift_rs_ap_plan_plain_in,
    sift_rs_ap_plan_query, sift_rs_ap_plan_union_buckets_alternative, sift_rs_ap_star_fit,
};
use core::ffi::{c_char, c_int, c_void};
use core::mem::MaybeUninit;
use core::ptr;
use sift_abi::{HostMemCtx, SiftErrBuf};
use sift_cost::abi_inputs::CSiftAggAggPrice;
use sift_pg_agg_abi::{agg::CSiftAggXDim, plan_star::CSiftStarDim};
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_sys::pg as sys;

#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn sift_agg_agg_price(
    r: *mut sys::PlannerInfo,
    l: *mut sys::RelOptInfo,
    ix: *const sys::IndexOptInfo,
    s: *const c_void,
) -> CSiftAggAggPrice {
    unsafe {
        let mut out = CSiftAggAggPrice::default();
        let mut eb = SiftErrBuf::uninit_header();
        let st = sift_rs_ap_agg_price(
            PgRef::from_raw(r.cast()),
            PgRef::from_raw(l.cast()),
            PgRef::from_raw(ix.cast_mut().cast()),
            PgRef::from_raw(s.cast_mut().cast()),
            Some(&mut out),
            PgRef::from_raw(eb.as_mut_ptr()),
        );
        check_rs(st, &eb, out)
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn sift_agg_star_fit_raw_push(
    x: *const c_void,
    d: *const c_void,
    k: c_int,
    ps: CSiftStarPush,
    o: *mut CSiftStarPush,
) -> bool {
    unsafe {
        let mut result = false;
        let mut eb = SiftErrBuf::uninit_header();
        let st = sift_rs_ap_star_fit(
            x.cast::<CSiftAggXDim>().as_ref(),
            d.cast::<CSiftStarDim>().as_ref(),
            k,
            Some(&ps),
            o.cast::<MaybeUninit<CSiftStarPush>>().as_mut(),
            Some(&mut result),
            PgRef::from_raw(eb.as_mut_ptr()),
        );
        check_rs(st, &eb, result)
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn cte_plan_query(
    parse: *mut sys::Query,
    query_string: *const c_char,
    cursor_options: c_int,
    bound_params: sys::ParamListInfo,
) -> *mut sys::PlannedStmt {
    unsafe {
        let mut result: Option<PgRef<'static, sys::PlannedStmt>> = None;
        let mut eb = SiftErrBuf::uninit_header();
        let st = sift_rs_ap_plan_query(
            PgRef::from_raw(parse.cast()),
            PgRef::from_raw(query_string.cast_mut()),
            cursor_options,
            PgRef::from_raw(bound_params.cast()),
            Some(&mut result),
            PgRef::from_raw(eb.as_mut_ptr()),
        );
        check_rs(st, &eb, result.map_or(0, |p| p.as_ptr() as usize)) as *mut sys::PlannedStmt
    }
}

#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C-unwind" fn cte_plan_plain_in(
    parse: *mut sys::Query,
    query_string: *const c_char,
    cursor_options: c_int,
    bound_params: sys::ParamListInfo,
    ca: *mut c_void,
    pcx: *mut c_void,
    w: *mut c_void,
    pg_q: *mut c_void,
    si: bool,
    iso: bool,
) -> *mut sys::PlannedStmt {
    unsafe {
        let mut result: Option<PgRef<'static, sys::PlannedStmt>> = None;
        let mut eb = SiftErrBuf::uninit_header();
        let st = sift_rs_ap_plan_plain_in(
            PgRef::from_raw(parse.cast()),
            PgRef::from_raw(query_string.cast_mut()),
            cursor_options,
            PgRef::from_raw(bound_params.cast()),
            PgRef::from_raw(ca.cast()),
            pcx.cast::<Option<PgRef<'_, HostMemCtx>>>().as_mut(),
            w.cast::<CCteWalk>().as_mut(),
            PgRef::from_raw(pg_q.cast()),
            si,
            iso,
            Some(&mut result),
            PgRef::from_raw(eb.as_mut_ptr()),
        );
        check_rs(st, &eb, result.map_or(0, |p| p.as_ptr() as usize)) as *mut sys::PlannedStmt
    }
}

#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C-unwind" fn cte_plan_cte_alternative(
    parse: *mut sys::Query,
    query_string: *const c_char,
    cursor_options: c_int,
    bound_params: sys::ParamListInfo,
    ao: *mut c_void,
    w: *mut c_void,
    ca: *mut c_void,
    cx: *mut c_void,
    po: *mut c_void,
    pcx: *mut c_void,
    bcx: *mut c_void,
    pg_q: *mut c_void,
) -> *mut sys::PlannedStmt {
    unsafe {
        let mut result: Option<PgRef<'static, sys::PlannedStmt>> = None;
        let mut eb = SiftErrBuf::uninit_header();
        let st = sift_rs_ap_plan_cte_alternative(
            PgRef::from_raw(parse.cast()),
            PgRef::from_raw(query_string.cast_mut()),
            cursor_options,
            PgRef::from_raw(bound_params.cast()),
            PgRef::from_raw(ao.cast()),
            w.cast::<CCteWalk>().as_mut(),
            PgRef::from_raw(ca.cast()),
            PgRef::from_raw(cx.cast()),
            po.cast::<crate::pg::NodeOpt<'_>>().as_mut(),
            pcx.cast::<Option<PgRef<'_, HostMemCtx>>>().as_mut(),
            bcx.cast::<Option<PgRef<'_, HostMemCtx>>>().as_mut(),
            PgRef::from_raw(pg_q.cast()),
            Some(&mut result),
            PgRef::from_raw(eb.as_mut_ptr()),
        );
        check_rs(st, &eb, result.map_or(0, |p| p.as_ptr() as usize)) as *mut sys::PlannedStmt
    }
}

#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C-unwind" fn cte_plan_dimension_alternative(
    parse: *mut sys::Query,
    query_string: *const c_char,
    cursor_options: c_int,
    bound_params: sys::ParamListInfo,
    op: *const c_void,
    w: *mut c_void,
    md: bool,
    cx: *mut c_void,
    pl: *mut c_void,
    po: *mut c_void,
    pcx: *mut c_void,
) -> *mut sys::PlannedStmt {
    unsafe {
        let mut result: Option<PgRef<'static, sys::PlannedStmt>> = None;
        let mut eb = SiftErrBuf::uninit_header();
        let st = sift_rs_ap_plan_dimension_alternative(
            PgRef::from_raw(parse.cast()),
            PgRef::from_raw(query_string.cast_mut()),
            cursor_options,
            PgRef::from_raw(bound_params.cast()),
            PgRef::from_raw(op.cast_mut().cast()),
            w.cast::<CCteWalk>().as_mut(),
            md,
            PgRef::from_raw(cx.cast()),
            PgRef::from_raw(pl.cast()),
            po.cast::<crate::pg::NodeOpt<'_>>().as_mut(),
            pcx.cast::<Option<PgRef<'_, HostMemCtx>>>().as_mut(),
            Some(&mut result),
            PgRef::from_raw(eb.as_mut_ptr()),
        );
        check_rs(st, &eb, result.map_or(0, |p| p.as_ptr() as usize)) as *mut sys::PlannedStmt
    }
}

#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C-unwind" fn cte_plan_lateral_share_alternative(
    parse: *mut sys::Query,
    query_string: *const c_char,
    cursor_options: c_int,
    bound_params: sys::ParamListInfo,
    lt: *mut c_void,
    lcx: *mut c_void,
    mm: *mut c_void,
    jo: *const c_void,
    ca: *mut c_void,
    bt: *mut c_void,
    bcx: *mut c_void,
    pl: *const c_void,
) -> *mut sys::PlannedStmt {
    unsafe {
        let mut result: Option<PgRef<'static, sys::PlannedStmt>> = None;
        let mut eb = SiftErrBuf::uninit_header();
        let st = sift_rs_ap_plan_lateral_share_alternative(
            PgRef::from_raw(parse.cast()),
            PgRef::from_raw(query_string.cast_mut()),
            cursor_options,
            PgRef::from_raw(bound_params.cast()),
            PgRef::from_raw(lt.cast()),
            PgRef::from_raw(lcx.cast()),
            PgRef::from_raw(mm.cast()),
            PgRef::from_raw(jo.cast_mut().cast()),
            PgRef::from_raw(ca.cast()),
            PgRef::from_raw(bt.cast()),
            PgRef::from_raw(bcx.cast()),
            PgRef::from_raw(pl.cast_mut().cast()),
            Some(&mut result),
            PgRef::from_raw(eb.as_mut_ptr()),
        );
        check_rs(st, &eb, result.map_or(0, |p| p.as_ptr() as usize)) as *mut sys::PlannedStmt
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn cte_plan_union_buckets_alternative(
    parse: *mut sys::Query,
    query_string: *const c_char,
    cursor_options: c_int,
    bound_params: sys::ParamListInfo,
    ca: *mut c_void,
) -> *mut sys::PlannedStmt {
    unsafe {
        let mut result: Option<PgRef<'static, sys::PlannedStmt>> = None;
        let mut eb = SiftErrBuf::uninit_header();
        let st = sift_rs_ap_plan_union_buckets_alternative(
            PgRef::from_raw(parse.cast()),
            PgRef::from_raw(query_string.cast_mut()),
            cursor_options,
            PgRef::from_raw(bound_params.cast()),
            PgRef::from_raw(ca.cast()),
            Some(&mut result),
            PgRef::from_raw(eb.as_mut_ptr()),
        );
        check_rs(st, &eb, result.map_or(0, |p| p.as_ptr() as usize)) as *mut sys::PlannedStmt
    }
}

#[repr(C)]
pub struct PgFinfoRecord {
    pub api_version: c_int,
}
static FINFO_V1: PgFinfoRecord = PgFinfoRecord { api_version: 1 };

macro_rules! sql_finfo_v1 {
    ($name:ident, $finfo:ident) => {
        const _: () = {
            #[unsafe(export_name = concat!("sift.export.", stringify!($finfo)))]
            static MARK_FINFO: u8 = 0;
            #[unsafe(export_name = concat!("sift.export.", stringify!($name)))]
            static MARK_FN: u8 = 0;
        };
        #[unsafe(no_mangle)]
        pub extern "C" fn $finfo() -> *const PgFinfoRecord {
            &FINFO_V1
        }
    };
}

sql_finfo_v1!(sift_agg_explain_why, pg_finfo_sift_agg_explain_why);
#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn sift_agg_explain_why(fcinfo: *mut sys::FunctionCallInfoBaseData) -> sys::Datum {
    let mut eb = SiftErrBuf::uninit_header();
    let st = unsafe {
        sift_rs_ap_agg_explain_why(fcinfo.cast::<sift_abi::HostCallInfo>().as_ref(), PgRef::from_raw(eb.as_mut_ptr()))
    };
    check_rs(st, &eb, 0)
}

sql_finfo_v1!(sift_agg_refusal_slugs, pg_finfo_sift_agg_refusal_slugs);
#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn sift_agg_refusal_slugs(fcinfo: *mut sys::FunctionCallInfoBaseData) -> sys::Datum {
    let mut eb = SiftErrBuf::uninit_header();
    let st = unsafe {
        sift_rs_ap_agg_refusal_slugs(fcinfo.cast::<sift_abi::HostCallInfo>().as_ref(), PgRef::from_raw(eb.as_mut_ptr()))
    };
    check_rs(st, &eb, 0)
}

#[cfg(feature = "testing")]
mod testing_sql {
    use super::*;
    use crate::plan::cte::exports::sift_rs_cte_test_unmapped;

    unsafe extern "C" {
        fn clock() -> i64;
    }

    sql_finfo_v1!(sift_test_cte_cpu_ms, pg_finfo_sift_test_cte_cpu_ms);
    #[unsafe(no_mangle)]
    pub unsafe extern "C-unwind" fn sift_test_cte_cpu_ms(_fcinfo: *mut sys::FunctionCallInfoBaseData) -> sys::Datum {
        let ms: f64 = (unsafe { clock() } as f64) * (1000.0 / 1_000_000.0);
        ms.to_bits() as sys::Datum
    }

    sql_finfo_v1!(sift_test_unmapped_cte_scan, pg_finfo_sift_test_unmapped_cte_scan);
    #[unsafe(no_mangle)]
    pub unsafe extern "C-unwind" fn sift_test_unmapped_cte_scan(
        _fcinfo: *mut sys::FunctionCallInfoBaseData,
    ) -> sys::Datum {
        unsafe {
            let sc = sys::palloc0(size_of::<sys::CteScan>()).cast::<sys::CteScan>();
            (*sc).scan.plan.type_ = sys::NodeTag::T_CteScan;
            (*sc).scan.scanrelid = 1;
            (*sc).ctePlanId = 1;
            let st = sys::palloc0(size_of::<sys::PlannedStmt>()).cast::<sys::PlannedStmt>();
            (*st).type_ = sys::NodeTag::T_PlannedStmt;
            let rte = sys::palloc0(size_of::<sys::RangeTblEntry>()).cast::<sys::RangeTblEntry>();
            (*rte).type_ = sys::NodeTag::T_RangeTblEntry;
            let res_node = sys::palloc0(size_of::<sys::Result>()).cast::<sys::Result>();
            (*res_node).plan.type_ = sys::NodeTag::T_Result;
            (*st).rtable = sys::lappend(ptr::null_mut(), rte.cast());
            (*st).subplans = sys::lappend(ptr::null_mut(), res_node.cast());
            let mut result = false;
            let mut eb = SiftErrBuf::uninit_header();
            let status = sift_rs_cte_test_unmapped(
                PgRef::from_raw(ptr::addr_of_mut!((*sc).scan.plan).cast()),
                PgRef::from_raw(st.cast()),
                &mut result,
                Some(&mut eb),
            );
            sys::Datum::from(check_rs(status, &eb, result))
        }
    }

    sql_finfo_v1!(sift_test_cte_full_join_order, pg_finfo_sift_test_cte_full_join_order);
    #[unsafe(no_mangle)]
    pub unsafe extern "C-unwind" fn sift_test_cte_full_join_order(
        fcinfo: *mut sys::FunctionCallInfoBaseData,
    ) -> sys::Datum {
        unsafe {
            let arg0 = (*(*fcinfo).args.as_ptr()).value;
            let sql = sys::text_to_cstring(sys::pg_detoast_datum_packed(arg0 as *mut sys::varlena));
            let parsed = sys::pg_parse_query(sql);
            let raw = (*(*parsed).elements.add(0)).ptr_value.cast::<sys::RawStmt>();
            let rewritten = sys::pg_analyze_and_rewrite_fixedparams(raw, sql, ptr::null(), 0, ptr::null_mut());
            let q = (*(*rewritten).elements.add(0)).ptr_value.cast::<sys::Query>();
            let base = (*(*(*q).cteList).elements.add(0)).ptr_value.cast::<sys::CommonTableExpr>();
            let mut needs = false;
            let ok = crate::plan::cte::exports::sift_cte_readers_raise_alike(
                PgRef::from_raw(q.cast()),
                PgRef::from_raw(q.cast()),
                PgRef::from_raw(base.cast()),
                PgRef::from_raw(crate::plan::cte::exports::sift_cte_folded_cache()),
                1,
                0,
                None,
                None,
                false,
                None,
                Some(&mut needs),
                None,
                None,
                None,
            );
            sys::Datum::from(ok && needs)
        }
    }
}
