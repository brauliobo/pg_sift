use crate::abi::consts::ARRAY_SUBLINK;
use crate::plan::fields::{set_fields, write_fields};
use crate::plan::host::client::list_replace;
use crate::plan::host::pg;
use core::ptr;
use sift_abi::PgNode;
use sift_host::SiftError;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_sys::pg as sys;
pub fn make_any_sublink(
    lhs: *mut PgNode,
    subselect: *mut PgNode,
    opno: u32,
    inputcollid: u32,
    location: i32,
) -> Result<*mut PgNode, SiftError> {
    let sl = pg::make_or_copy(19, ptr::null_mut())?;
    set_fields!(
        sl,
        SubLink,
        subLinkType = sys::SubLinkType(ARRAY_SUBLINK as _),
        subselect = subselect.cast(),
        location = location
    );
    let sa = pg::make_or_copy(18, ptr::null_mut())?;
    let opfunc = pg::operator_info(u64::from(opno))?.function;
    let lhs = pg::ast_copy(lhs)?;
    let args = pg::list2(lhs, sl)?;
    set_fields!(
        sa,
        ScalarArrayOpExpr,
        opno = opno as _,
        opfuncid = opfunc as _,
        useOr = true,
        inputcollid = inputcollid as _,
        args = args.cast(),
        location = location
    );
    Ok(sa)
}
pub fn make_null_test(arg: *mut PgNode, test_type: i32) -> Result<*mut PgNode, SiftError> {
    let test = pg::make_or_copy(9, ptr::null_mut())?;
    set_fields!(test, NullTest, arg = arg.cast(), nulltesttype = sys::NullTestType(test_type as _), location = -1);
    Ok(test)
}
pub fn make_case(
    condition: *mut PgNode,
    result: *mut PgNode,
    otherwise: *mut PgNode,
    result_type: u32,
) -> Result<*mut PgNode, SiftError> {
    let w = pg::make_or_copy(12, ptr::null_mut())?;
    set_fields!(w, CaseWhen, expr = condition.cast(), result = result.cast());
    let c = pg::make_or_copy(11, ptr::null_mut())?;
    let wl = pg::list1(w)?;
    set_fields!(c, CaseExpr, casetype = result_type as _, args = wl.cast(), defresult = otherwise.cast());
    Ok(c)
}
pub fn make_range_table_ref(rtindex: u32) -> Result<*mut PgNode, SiftError> {
    let rtr = pg::make_or_copy(3, ptr::null_mut())?;
    set_fields!(rtr, RangeTblRef, rtindex = rtindex as _);
    Ok(rtr)
}
pub fn make_lateral_rte(
    alias: *mut PgNode,
    eref: *mut PgNode,
    subquery: *mut PgNode,
) -> Result<*mut PgNode, SiftError> {
    let rte = pg::make_or_copy(2, ptr::null_mut())?;
    set_fields!(
        rte,
        RangeTblEntry,
        rtekind = sys::RTEKind(1),
        alias = alias.cast(),
        eref = eref.cast(),
        lateral = true,
        inFromCl = true,
        subquery = subquery.cast()
    );
    Ok(rte)
}
pub fn set_var_no(var: PgRef<'_, sys::Var>, varno: i32) {
    write_fields!(var, varno = varno as _);
}
pub fn set_var_no_syn(var: PgRef<'_, sys::Var>, varno: i32) {
    write_fields!(var, varnosyn = varno as _);
}
pub fn raise_var_level(var: PgRef<'_, sys::Var>, levels: u32) {
    write_fields!(var, varlevelsup = var.varlevelsup().wrapping_add(levels));
}
pub fn clear_var_nulling(var: PgRef<'_, sys::Var>) {
    write_fields!(var, varnullingrels = core::ptr::null_mut());
}
pub fn drop_var_nulling(var: PgRef<'_, sys::Var>, rti: u32) -> Result<(), SiftError> {
    let kept = pg::bms_del_member(var.varnullingrels().as_ptr().cast(), i64::from(rti))?;
    write_fields!(var, varnullingrels = kept.cast());
    Ok(())
}
pub fn drop_placeholder_nulling(placeholder: PgRef<'_, sys::PlaceHolderVar>, rti: u32) -> Result<(), SiftError> {
    let kept = pg::bms_del_member(placeholder.phnullingrels().as_ptr().cast(), i64::from(rti))?;
    write_fields!(placeholder, phnullingrels = kept.cast());
    Ok(())
}
pub fn set_placeholder_expr(placeholder: PgRef<'_, sys::PlaceHolderVar>, expr: *mut PgNode) {
    if !expr.is_null() {
        write_fields!(placeholder, phexpr = expr.cast());
    }
}
pub fn set_operator(op: PgRef<'_, sys::OpExpr>, opno: u32, opfuncid: u32, args: *mut PgNode) {
    if opno != 0 {
        write_fields!(op, opno = opno as _);
    }
    if opfuncid != 0 {
        write_fields!(op, opfuncid = opfuncid as _);
    }
    if !args.is_null() {
        write_fields!(op, args = args.cast());
    }
}
pub fn set_op_lhs(op: PgRef<'_, sys::OpExpr>, lhs: *mut PgNode) {
    list_replace(op.args().as_ptr().cast(), 0, lhs);
}
pub fn set_saop_lhs(op: PgRef<'_, sys::ScalarArrayOpExpr>, lhs: *mut PgNode) {
    list_replace(op.args().as_ptr().cast(), 0, lhs);
}
pub fn set_bool_args(expr: PgRef<'_, sys::BoolExpr>, args: *mut PgNode) {
    write_fields!(expr, args = args.cast());
}
pub fn set_null_test_arg(test: PgRef<'_, sys::NullTest>, arg: *mut PgNode) {
    write_fields!(test, arg = arg.cast());
}
pub fn set_aggregate_filter(aggref: PgRef<'_, sys::Aggref>, filter: *mut PgNode, argument: *mut PgNode) {
    write_fields!(aggref, aggfilter = filter.cast());
    if !argument.is_null() {
        if let Some(entry) = aggref.args().get(0).and_then(|entry| entry.cast::<sys::TargetEntry>()) {
            write_fields!(entry, expr = argument.cast());
        }
    }
}
pub fn set_query_jointree(query: PgRef<'_, sys::Query>, jointree: *mut PgNode) {
    write_fields!(query, jointree = jointree.cast());
}
pub fn set_query_has_sublinks(query: PgRef<'_, sys::Query>, has_sublinks: bool) {
    write_fields!(query, hasSubLinks = has_sublinks);
}
pub fn set_query_targets(query: PgRef<'_, sys::Query>, targets: *mut PgNode) {
    write_fields!(query, targetList = targets.cast());
}
pub fn set_query_limit(query: PgRef<'_, sys::Query>, limit: *mut PgNode) {
    write_fields!(query, limitCount = limit.cast());
}
pub fn set_query_where(query: PgRef<'_, sys::Query>, quals: *mut PgNode) {
    if let Some(jointree) = query.jointree() {
        write_fields!(jointree, quals = quals.cast());
    }
}
pub fn set_rte_in_from(rte: PgRef<'_, sys::RangeTblEntry>, in_from: bool) {
    write_fields!(rte, inFromCl = in_from);
}
pub fn set_rte_perminfo(rte: PgRef<'_, sys::RangeTblEntry>, index: u32) {
    write_fields!(rte, perminfoindex = index as _);
}
pub fn set_rte_join_type(rte: PgRef<'_, sys::RangeTblEntry>, join_type: i32) {
    write_fields!(rte, jointype = sys::JoinType(join_type as _));
}
pub fn set_join_quals(join: PgRef<'_, sys::JoinExpr>, quals: *mut PgNode) {
    write_fields!(join, quals = quals.cast());
}
