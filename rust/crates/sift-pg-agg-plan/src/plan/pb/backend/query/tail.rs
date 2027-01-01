use super::*;
use crate::plan::host::client::{fd_batch, fd_get, fd_ptr};
use sift_abi::{PgList, PgNode};
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::borrow::PgRefOpt;
use sift_pg_sys::pg as sys;
#[derive(Clone, Copy, Debug, Default)]
pub struct OpFuncInfo {
    pub args: *mut PgNode,
    pub op_or_result_type: u64,
    pub function: u64,
    pub collation: u64,
    pub use_or: u64,
}
pub fn op_func_info(p0: Option<PgRef<'_, sys::Node>>) -> OpFuncInfo {
    let p0 = p0.as_ptr().cast::<PgNode>().cast_const();
    let t = node_tags(p0, false).1;
    if t == 9 {
        let args = fd_ptr(p0, FD_OPEXPR_ARGS);
        let [on, fnid, coll] = fd_batch(p0, [FD_OPEXPR_OPNO, FD_OPEXPR_OPFUNCID, FD_OPEXPR_INPUTCOLLID]);
        OpFuncInfo { args: args, op_or_result_type: on, function: fnid, collation: coll, ..Default::default() }
    } else if t == 10 {
        let args = fd_ptr(p0, FD_FUNCEXPR_ARGS);
        let rt = fd_get(p0, FD_FUNCEXPR_FUNCRESULTTYPE);
        let fid = fd_get(p0, FD_FUNCEXPR_FUNCID);
        OpFuncInfo { args: args, op_or_result_type: rt, function: fid, ..Default::default() }
    } else {
        let args = fd_ptr(p0, FD_SCALARARRAYOPEXPR_ARGS);
        let on = fd_get(p0, FD_SCALARARRAYOPEXPR_OPNO);
        let fnid = fd_get(p0, FD_SCALARARRAYOPEXPR_OPFUNCID);
        let coll = fd_get(p0, FD_SCALARARRAYOPEXPR_INPUTCOLLID);
        let uo = fd_get(p0, FD_SCALARARRAYOPEXPR_USEOR);
        OpFuncInfo { args: args, op_or_result_type: on, function: fnid, collation: coll, use_or: uo }
    }
}
#[derive(Clone, Copy, Debug, Default)]
pub struct AggrefInfo {
    pub args: *mut PgNode,
    pub order: *mut PgNode,
    pub distinct: *mut PgNode,
    pub filter: *mut PgNode,
    pub arg_types: *mut PgNode,
    pub direct_args: *mut PgNode,
    pub function: u64,
    pub kind: u64,
    pub levelsup: u64,
    pub typid: u64,
    pub flags: u64,
    pub location: i64,
}
pub fn aggref_info(p0: Option<PgRef<'_, sys::Aggref>>) -> AggrefInfo {
    let borrowed = p0;
    let p0 = p0.as_ptr().cast::<PgNode>().cast_const();
    let p0 = p0.cast_mut();
    let args = read::agg_args(borrowed).cast();
    let ao = read::agg_order(borrowed).cast();
    let ad = read::agg_distinct(borrowed).cast();
    let af = read::agg_filter(borrowed).cast();
    let aat = fd_ptr(p0, FD_AGGREF_AGGARGTYPES);
    let ada = read::agg_directargs(borrowed).cast();
    let fnid = read::agg_fnoid(borrowed);
    let ak = read::agg_kind(borrowed);
    let al = read::agg_levelsup(borrowed);
    let at = read::agg_type(borrowed);
    let ast = read::agg_star(borrowed);
    let av = read::agg_variadic(borrowed);
    let ap_ = fd_get(p0, FD_AGGREF_AGGPRESORTED);
    let loc = read::agg_location(borrowed);
    AggrefInfo {
        args,
        order: ao,
        distinct: ad,
        filter: af,
        arg_types: aat,
        direct_args: ada,
        function: fnid,
        kind: ak & 0xFF,
        levelsup: al,
        typid: at,
        flags: ast | (av << 1) | (ap_ << 2),
        location: loc as i64,
    }
}
#[derive(Clone, Copy, Debug, Default)]
pub struct TleInfo {
    pub expr: *mut PgNode,
    pub sort_ref: u64,
    pub junk: u64,
    pub resno: i64,
}
pub fn tle_info(p0: Option<PgRef<'_, sys::TargetEntry>>) -> TleInfo {
    let p0 = p0.as_ptr().cast::<PgNode>();
    let ex = fd_ptr(p0, FD_TARGETENTRY_EXPR);
    let sgr = fd_get(p0, FD_TARGETENTRY_RESSORTGROUPREF);
    let rj = fd_get(p0, FD_TARGETENTRY_RESJUNK);
    let rno = fd_get(p0, FD_TARGETENTRY_RESNO);
    TleInfo { expr: ex, sort_ref: sgr, junk: rj, resno: rno as i64 }
}
#[derive(Clone, Copy, Debug, Default)]
pub struct SgcInfo {
    pub sort_ref: u64,
    pub eq_op: u64,
    pub sort_op: u64,
}
pub fn sgc_info(p0: *mut PgNode) -> SgcInfo {
    let sgr = fd_get(p0, FD_SORTGROUPCLAUSE_TLESORTGROUPREF);
    let eo = fd_get(p0, FD_SORTGROUPCLAUSE_EQOP);
    let so = fd_get(p0, FD_SORTGROUPCLAUSE_SORTOP);
    SgcInfo { sort_ref: sgr, eq_op: eo, sort_op: so }
}
#[derive(Clone, Copy, Debug, Default)]
pub struct PathInfo {
    pub parent: *mut sift_abi::HostRelOptInfo,
    pub params: *mut PgNode,
    pub tag: u64,
    pub parallel: u64,
    pub workers: i64,
    pub rows: f64,
    pub startup: f64,
    pub total: f64,
}
pub fn path_info(p0: Option<PgRef<'_, sys::Path>>) -> PathInfo {
    let p0 = p0.as_ptr().cast::<PgNode>().cast_const();
    let par = fd_ptr(p0, FD_PATH_PARENT);
    let pi = fd_ptr(p0, FD_PATH_PARAM_INFO);
    let pt = fd_get(p0, FD_PATH_PATHTYPE);
    let pa = fd_get(p0, FD_PATH_PARALLEL_AWARE);
    let pw = fd_get(p0, FD_PATH_PARALLEL_WORKERS);
    let rw = fd_get(p0, FD_PATH_ROWS);
    let sc = fd_get(p0, FD_PATH_STARTUP_COST);
    let tc = fd_get(p0, FD_PATH_TOTAL_COST);
    let fake_tag: u32 = pt as u32;
    let mapped = map_pb_tag((&raw const fake_tag).cast());
    PathInfo {
        parent: par.cast(),
        params: pi,
        tag: mapped,
        parallel: pa,
        workers: pw as i64,
        rows: f64::from_bits(rw),
        startup: f64::from_bits(sc),
        total: f64::from_bits(tc),
    }
}
#[derive(Clone, Copy, Debug, Default)]
pub struct PathExtra {
    pub outer: *mut PgNode,
    pub inner: *mut PgNode,
}
#[derive(Clone, Copy, Debug, Default)]
pub struct PlanInfo {
    pub left: *mut PgNode,
    pub right: *mut PgNode,
    pub targets: *mut PgList,
    pub qual: *mut PgNode,
    pub init_plan: *mut PgNode,
    pub ext_param: *mut PgNode,
    pub parallel: u64,
    pub rows: f64,
    pub total: f64,
}
pub fn plan_info(p0: Option<PgRef<'_, sys::Plan>>) -> PlanInfo {
    let p0 = p0.as_ptr().cast::<PgNode>().cast_const();
    let lt = fd_ptr(p0, FD_PLAN_LEFTTREE);
    let rt = fd_ptr(p0, FD_PLAN_RIGHTTREE);
    let tl = fd_ptr(p0, FD_PLAN_TARGETLIST);
    let q = fd_ptr(p0, FD_PLAN_QUAL);
    let ip = fd_ptr(p0, FD_PLAN_INITPLAN);
    let ep = fd_ptr(p0, FD_PLAN_EXTPARAM);
    let pa = fd_get(p0, FD_PLAN_PARALLEL_AWARE);
    let pr = fd_get(p0, FD_PLAN_PLAN_ROWS);
    let tc = fd_get(p0, FD_PLAN_TOTAL_COST);
    PlanInfo {
        left: lt,
        right: rt,
        targets: tl.cast(),
        qual: q,
        init_plan: ip,
        ext_param: ep,
        parallel: pa,
        rows: f64::from_bits(pr),
        total: f64::from_bits(tc),
    }
}
#[derive(Clone, Copy, Debug, Default)]
pub struct PstmtInfo {
    pub plan: *mut PgNode,
    pub subplans: *mut PgList,
    pub rtable: *mut PgList,
    pub command: u64,
}
pub fn pstmt_info(p0: Option<PgRef<'_, sys::PlannedStmt>>) -> PstmtInfo {
    let p0 = p0.as_ptr().cast::<PgNode>().cast_const();
    let pt = fd_ptr(p0, FD_PLANNEDSTMT_PLANTREE);
    let sp = fd_ptr(p0, FD_PLANNEDSTMT_SUBPLANS);
    let rt = fd_ptr(p0, FD_PLANNEDSTMT_RTABLE);
    let ct = fd_get(p0, FD_PLANNEDSTMT_COMMANDTYPE);
    PstmtInfo { plan: pt, subplans: sp.cast(), rtable: rt.cast(), command: ct }
}
