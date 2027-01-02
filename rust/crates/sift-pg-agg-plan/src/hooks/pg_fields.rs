use crate::pg::NodeOpt;
use crate::plan::host::client::node_tags;
use sift_pg_base::pg::borrow::{PgListRef, PgRef};
use sift_pg_sys::pg as sys;
#[inline]
pub fn tag(node: Option<PgRef<'_, sys::Node>>) -> u64 {
    node.map_or(0, |n| sift_pg_sys::pg_tag_code(n.tag().0 as usize))
}
#[inline]
pub fn var_type(node: Option<PgRef<'_, sys::Var>>) -> u64 {
    node.map_or(0, |n| u64::from(n.vartype()))
}
#[inline]
pub fn var_collation(node: Option<PgRef<'_, sys::Var>>) -> u64 {
    node.map_or(0, |n| u64::from(n.varcollid()))
}
#[inline]
pub fn const_info(node: Option<PgRef<'_, sys::Const>>) -> u64 {
    node.map_or(0, |n| u64::from(n.consttype()) | (u64::from(n.constisnull()) << 32))
}
#[inline]
pub fn op_args(node: Option<PgRef<'_, sys::OpExpr>>) -> PgListRef<'_, sys::Node> {
    node.map_or(PgListRef::NIL, |n| n.args())
}
#[inline]
pub fn op_collation(node: Option<PgRef<'_, sys::OpExpr>>) -> u64 {
    node.map_or(0, |n| u64::from(n.inputcollid()))
}
#[inline]
pub fn func_args(node: Option<PgRef<'_, sys::FuncExpr>>) -> NodeOpt<'_> {
    crate::plan::fields::list_node(node?.args())
}
#[inline]
pub fn func_collation(node: Option<PgRef<'_, sys::FuncExpr>>) -> u64 {
    node.map_or(0, |n| u64::from(n.inputcollid()))
}
#[inline]
pub fn result_type(node: Option<PgRef<'_, sys::FuncExpr>>) -> u64 {
    node.map_or(0, |n| u64::from(n.funcresulttype()))
}
#[inline]
pub fn agg_args(node: Option<PgRef<'_, sys::Aggref>>) -> NodeOpt<'_> {
    crate::plan::fields::list_node(node?.args())
}
#[inline]
pub fn agg_filter(node: Option<PgRef<'_, sys::Aggref>>) -> NodeOpt<'_> {
    crate::pg::opt_abi(node?.aggfilter())
}
#[inline]
pub fn target_expr(node: Option<PgRef<'_, sys::TargetEntry>>) -> NodeOpt<'_> {
    crate::pg::opt_abi(node?.expr())
}
#[inline]
pub fn rtable(node: Option<PgRef<'_, sys::Query>>) -> PgListRef<'_, sys::Node> {
    node.map_or(PgListRef::NIL, |n| n.rtable())
}
#[inline]
pub fn targets(node: Option<PgRef<'_, sys::Query>>) -> NodeOpt<'_> {
    crate::plan::fields::list_node(node?.target_list())
}
#[inline]
pub fn windows(node: Option<PgRef<'_, sys::Query>>) -> PgListRef<'_, sys::Node> {
    node.map_or(PgListRef::NIL, |n| n.window_clause())
}
#[inline]
pub fn distinct(node: Option<PgRef<'_, sys::Query>>) -> NodeOpt<'_> {
    crate::plan::fields::list_node(node?.distinct_clause())
}
#[inline]
pub fn sort(node: Option<PgRef<'_, sys::Query>>) -> PgListRef<'_, sys::Node> {
    node.map_or(PgListRef::NIL, |n| n.sort_clause())
}
#[inline]
pub fn groups(node: Option<PgRef<'_, sys::Query>>) -> PgListRef<'_, sys::Node> {
    node.map_or(PgListRef::NIL, |n| n.group_clause())
}
#[inline]
pub fn limit(node: Option<PgRef<'_, sys::Query>>) -> NodeOpt<'_> {
    crate::pg::opt_abi(node?.limit_count())
}
#[inline]
pub fn rte(node: Option<PgRef<'_, sys::Query>>, other: u32) -> NodeOpt<'_> {
    crate::pg::opt_abi(rtable(node).get(other.wrapping_sub(1) as usize))
}
#[inline]
pub fn relid(node: Option<PgRef<'_, sys::RangeTblEntry>>) -> u64 {
    node.map_or(0, |n| u64::from(n.relid()))
}
#[inline]
pub fn subquery(node: Option<PgRef<'_, sys::RangeTblEntry>>) -> NodeOpt<'_> {
    crate::pg::opt_abi(node?.subquery())
}
#[inline]
pub fn var_info(node: Option<PgRef<'_, sys::Var>>) -> u64 {
    node.map_or(1 << 48, |n| {
        u64::from(n.varno() as u16)
            | (u64::from(n.varattno() as u16) << 16)
            | (u64::from(n.varlevelsup() as u16) << 32)
            | (u64::from(n.varnullingrels().as_ptr().is_null()) << 48)
    })
}
#[inline]
pub fn target_info(node: Option<PgRef<'_, sys::TargetEntry>>) -> u64 {
    node.map_or(0, |n| {
        u64::from(n.resjunk()) | (u64::from(n.ressortgroupref()) << 1) | (u64::from(n.resno() as u16) << 33)
    })
}
#[inline]
pub fn const_int(node: Option<PgRef<'_, sys::Const>>) -> u64 {
    let Some(node) = node else { return 0 };
    let layout = sift_pg_sys::pg_layout();
    let (v, ty) = (node.constvalue() as u64, node.consttype());
    match ty {
        t if t == layout.int2oid => v as i16 as u64,
        t if t == layout.int4oid => v as i32 as u64,
        _ => v,
    }
}
#[inline]
pub fn operator(node: Option<PgRef<'_, sys::OpExpr>>) -> u64 {
    node.map_or(0, |n| u64::from(n.opno()) | (u64::from(n.opfuncid()) << 32))
}
#[inline]
pub fn function(node: Option<PgRef<'_, sys::FuncExpr>>) -> u64 {
    node.map_or(0, |n| u64::from(n.funcid()) | (u64::from(n.funcretset()) << 32))
}
#[inline]
pub fn agg_info(node: Option<PgRef<'_, sys::Aggref>>) -> u64 {
    node.map_or(0, |n| u64::from(n.aggfnoid()) | (u64::from(n.aggtype()) << 32))
}
#[inline]
pub fn strip(node: Option<PgRef<'_, sys::Node>>) -> NodeOpt<'_> {
    unsafe { PgRef::from_raw(node_tags(node?.as_ptr().cast(), true).4) }
}
