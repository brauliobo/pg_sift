use crate::abi::consts::ARRAY_SUBLINK;
use crate::pg::opt_abi;
use crate::plan::fields::write_fields;
use crate::plan::host::client::list_replace;
use crate::plan::host::pg;
use sift_host::SiftError;
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgRefOpt};
use sift_pg_sys::pg as sys;
pub fn make_any_sublink<'pg>(
    lhs: Option<PgRef<'_, sys::Expr>>,
    subselect: Option<PgRef<'_, sys::Query>>,
    opno: u32,
    inputcollid: u32,
    location: i32,
) -> Result<Option<PgRef<'pg, sys::ScalarArrayOpExpr>>, SiftError> {
    let sl = pg::make_node::<sys::SubLink>(19)?;
    crate::plan::fields::write_fields!(
        sl,
        subLinkType = sys::SubLinkType(ARRAY_SUBLINK as _),
        subselect = subselect.as_ptr().cast(),
        location = location
    );
    let sa = pg::make_node::<sys::ScalarArrayOpExpr>(18)?;
    let opfunc = pg::operator_info(u64::from(opno))?.function;
    let lhs = pg::ast_copy(lhs.as_ptr().cast::<sift_abi::PgNode>())?;
    let args = pg::list2(lhs, sl.as_ptr().cast())?;
    crate::plan::fields::write_fields!(
        sa,
        opno = opno as _,
        opfuncid = opfunc as _,
        useOr = true,
        inputcollid = inputcollid as _,
        args = args.cast(),
        location = location
    );
    Ok(Some(sa))
}
pub fn make_null_test<'pg>(
    arg: Option<PgRef<'_, sys::Expr>>,
    test_type: i32,
) -> Result<Option<PgRef<'pg, sys::NullTest>>, SiftError> {
    let test = pg::make_node::<sys::NullTest>(9)?;
    crate::plan::fields::write_fields!(
        test,
        arg = arg.as_ptr().cast(),
        nulltesttype = sys::NullTestType(test_type as _),
        location = -1
    );
    Ok(Some(test))
}
pub fn make_case<'pg>(
    condition: Option<PgRef<'_, sys::Expr>>,
    result: Option<PgRef<'_, sys::Expr>>,
    otherwise: Option<PgRef<'_, sys::Expr>>,
    result_type: u32,
) -> Result<Option<PgRef<'pg, sys::CaseExpr>>, SiftError> {
    let w = pg::make_node::<sys::CaseWhen>(12)?;
    crate::plan::fields::write_fields!(w, expr = condition.as_ptr().cast(), result = result.as_ptr().cast());
    let c = pg::make_node::<sys::CaseExpr>(11)?;
    let wl = pg::list1(w.as_ptr().cast())?;
    crate::plan::fields::write_fields!(
        c,
        casetype = result_type as _,
        args = wl.cast(),
        defresult = otherwise.as_ptr().cast()
    );
    Ok(Some(c))
}
pub fn make_range_table_ref<'pg>(rtindex: u32) -> Result<Option<PgRef<'pg, sys::RangeTblRef>>, SiftError> {
    let rtr = pg::make_node::<sys::RangeTblRef>(3)?;
    crate::plan::fields::write_fields!(rtr, rtindex = rtindex as _);
    Ok(Some(rtr))
}
pub fn make_lateral_rte<'pg>(
    alias: Option<PgRef<'_, sys::Alias>>,
    eref: Option<PgRef<'_, sys::Alias>>,
    subquery: Option<PgRef<'_, sys::Query>>,
) -> Result<Option<PgRef<'pg, sys::RangeTblEntry>>, SiftError> {
    let rte = pg::make_node::<sys::RangeTblEntry>(2)?;
    crate::plan::fields::write_fields!(
        rte,
        rtekind = sys::RTEKind(1),
        alias = alias.as_ptr().cast(),
        eref = eref.as_ptr().cast(),
        lateral = true,
        inFromCl = true,
        subquery = subquery.as_ptr().cast()
    );
    Ok(Some(rte))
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
pub fn set_placeholder_expr(placeholder: PgRef<'_, sys::PlaceHolderVar>, expr: Option<PgRef<'_, sys::Expr>>) {
    if expr.is_some() {
        write_fields!(placeholder, phexpr = expr.as_ptr().cast());
    }
}
pub fn set_operator(op: PgRef<'_, sys::OpExpr>, opno: u32, opfuncid: u32, args: PgListRef<'_, sift_pg_sys::Node>) {
    if opno != 0 {
        write_fields!(op, opno = opno as _);
    }
    if opfuncid != 0 {
        write_fields!(op, opfuncid = opfuncid as _);
    }
    if !args.as_ptr().is_null() {
        write_fields!(op, args = args.as_ptr().cast());
    }
}
pub fn set_op_lhs(op: PgRef<'_, sys::OpExpr>, lhs: Option<PgRef<'_, sys::Expr>>) -> Result<(), SiftError> {
    list_replace(op.args(), 0, crate::pg::tagged(opt_abi(lhs)))
}
pub fn set_saop_lhs(op: PgRef<'_, sys::ScalarArrayOpExpr>, lhs: Option<PgRef<'_, sys::Expr>>) -> Result<(), SiftError> {
    list_replace(op.args(), 0, crate::pg::tagged(opt_abi(lhs)))
}
pub fn set_bool_args(expr: PgRef<'_, sys::BoolExpr>, args: PgListRef<'_, sift_pg_sys::Node>) {
    write_fields!(expr, args = args.as_ptr().cast());
}
pub fn set_null_test_arg(test: PgRef<'_, sys::NullTest>, arg: Option<PgRef<'_, sys::Expr>>) {
    write_fields!(test, arg = arg.as_ptr().cast());
}
pub fn set_aggregate_filter(
    aggref: PgRef<'_, sys::Aggref>,
    filter: Option<PgRef<'_, sys::Expr>>,
    argument: Option<PgRef<'_, sys::Expr>>,
) {
    write_fields!(aggref, aggfilter = filter.as_ptr().cast());
    if argument.is_some() {
        if let Some(entry) = aggref.args().get(0).and_then(|entry| entry.cast::<sys::TargetEntry>()) {
            write_fields!(entry, expr = argument.as_ptr().cast());
        }
    }
}
pub fn set_query_jointree(query: PgRef<'_, sys::Query>, jointree: Option<PgRef<'_, sys::FromExpr>>) {
    write_fields!(query, jointree = jointree.as_ptr().cast());
}
pub fn set_query_has_sublinks(query: PgRef<'_, sys::Query>, has_sublinks: bool) {
    write_fields!(query, hasSubLinks = has_sublinks);
}
pub fn set_query_targets(query: PgRef<'_, sys::Query>, targets: PgListRef<'_, sift_pg_sys::Node>) {
    write_fields!(query, targetList = targets.as_ptr().cast());
}
pub fn set_query_limit(query: PgRef<'_, sys::Query>, limit: Option<PgRef<'_, sys::Expr>>) {
    write_fields!(query, limitCount = limit.as_ptr().cast());
}
pub fn set_query_where(query: PgRef<'_, sys::Query>, quals: crate::pg::NodeOpt<'_>) {
    if let Some(jointree) = query.jointree() {
        write_fields!(jointree, quals = quals.as_ptr().cast());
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
pub fn set_join_quals(join: PgRef<'_, sys::JoinExpr>, quals: crate::pg::NodeOpt<'_>) {
    write_fields!(join, quals = quals.as_ptr().cast());
}
