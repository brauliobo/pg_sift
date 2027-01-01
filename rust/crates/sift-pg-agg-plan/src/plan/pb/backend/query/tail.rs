use super::*;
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
    let Some(node) = p0 else { return OpFuncInfo::default() };
    let (args, ty, func, coll, use_or) = if let Some((_, op)) = node.operator() {
        (op.args(), op.opno(), op.opfuncid(), op.inputcollid(), false)
    } else if let Some(f) = node.cast::<sys::FuncExpr>() {
        (f.args(), f.funcresulttype(), f.funcid(), 0, false)
    } else if let Some(a) = node.cast::<sys::ScalarArrayOpExpr>() {
        (a.args(), a.opno(), a.opfuncid(), a.inputcollid(), a.use_or())
    } else {
        return OpFuncInfo::default();
    };
    OpFuncInfo {
        args: args.as_ptr().cast(),
        op_or_result_type: ty.into(),
        function: func.into(),
        collation: coll.into(),
        use_or: use_or.into(),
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
    let Some(n) = p0 else { return AggrefInfo::default() };
    AggrefInfo {
        args: n.args().as_ptr().cast(),
        order: n.aggorder().as_ptr().cast(),
        distinct: n.aggdistinct().as_ptr().cast(),
        filter: n.aggfilter().as_ptr().cast(),
        arg_types: n.aggargtypes().as_ptr().cast(),
        direct_args: read::agg_directargs(Some(n)).cast(),
        function: n.aggfnoid().into(),
        kind: n.aggkind() as u8 as u64,
        levelsup: n.agglevelsup().into(),
        typid: n.aggtype().into(),
        flags: u64::from(n.aggstar()) | (u64::from(n.aggvariadic()) << 1) | (u64::from(n.aggpresorted()) << 2),
        location: n.location().into(),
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
    let Some(n) = p0 else { return TleInfo::default() };
    TleInfo {
        expr: n.expr().as_ptr().cast(),
        sort_ref: n.ressortgroupref().into(),
        junk: n.resjunk().into(),
        resno: n.resno().into(),
    }
}
#[derive(Clone, Copy, Debug, Default)]
pub struct SgcInfo {
    pub sort_ref: u64,
    pub eq_op: u64,
    pub sort_op: u64,
}
pub fn sgc_info(p0: PgRef<'_, sys::SortGroupClause>) -> SgcInfo {
    let n = p0;
    SgcInfo { sort_ref: n.tle_sort_group_ref().into(), eq_op: n.eqop().into(), sort_op: n.sortop().into() }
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
    let Some(n) = p0 else { return PathInfo::default() };
    PathInfo {
        parent: n.parent().as_ptr().cast(),
        params: n.param_info().as_ptr().cast(),
        tag: mapped_tag(n.pathtype().0 as i32),
        parallel: n.parallel_aware().into(),
        workers: n.parallel_workers().into(),
        rows: n.rows(),
        startup: n.startup_cost(),
        total: n.total_cost(),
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
    let Some(n) = p0 else { return PlanInfo::default() };
    PlanInfo {
        left: n.lefttree().as_ptr().cast(),
        right: n.righttree().as_ptr().cast(),
        targets: n.targetlist().as_ptr().cast(),
        qual: n.qual().as_ptr().cast(),
        init_plan: n.init_plan().as_ptr().cast(),
        ext_param: n.ext_param().as_ptr().cast(),
        parallel: n.parallel_aware().into(),
        rows: n.plan_rows(),
        total: n.total_cost(),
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
    let Some(n) = p0 else { return PstmtInfo::default() };
    PstmtInfo {
        plan: n.plan_tree().as_ptr().cast(),
        subplans: n.subplans().as_ptr().cast(),
        rtable: n.rtable().as_ptr().cast(),
        command: n.command_type().0.into(),
    }
}
