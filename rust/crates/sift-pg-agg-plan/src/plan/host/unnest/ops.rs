use crate::abi::consts::ARRAY_SUBLINK;
use crate::plan::host::client::{fd_get, fd_set, fd_set_batch, fd_set_ptr, field_pointer, list_node, list_replace};
use crate::plan::host::fields::*;
use crate::plan::host::inlines::new_node;
use crate::plan::host::pg;
use core::ptr;
use sift_abi::PgNode;
use sift_host::SiftError;
pub fn make_any_sublink(
    lhs: *mut PgNode,
    subselect: *mut PgNode,
    opno: u32,
    inputcollid: u32,
    location: i32,
) -> Result<*mut PgNode, SiftError> {
    let sl = pg::make_or_copy(19, ptr::null_mut())?;
    fd_set(sl, FD_SUBLINK_SUBLINKTYPE, u64::from(ARRAY_SUBLINK));
    fd_set_ptr(sl, FD_SUBLINK_SUBSELECT, subselect);
    fd_set(sl, FD_SUBLINK_LOCATION, i64::from(location) as u64);
    let sa = pg::make_or_copy(18, ptr::null_mut())?;
    let opfunc = pg::operator_info(u64::from(opno))?.function;
    let lhs = pg::ast_copy(lhs)?;
    let args = pg::list2(lhs, sl)?;
    fd_set(sa, FD_SCALARARRAYOPEXPR_OPNO, u64::from(opno));
    fd_set(sa, FD_SCALARARRAYOPEXPR_OPFUNCID, opfunc);
    fd_set(sa, FD_SCALARARRAYOPEXPR_USEOR, 1);
    fd_set(sa, FD_SCALARARRAYOPEXPR_INPUTCOLLID, u64::from(inputcollid));
    fd_set_ptr(sa, FD_SCALARARRAYOPEXPR_ARGS, args);
    fd_set(sa, FD_SCALARARRAYOPEXPR_LOCATION, i64::from(location) as u64);
    Ok(sa)
}
pub fn make_null_test(arg: *mut PgNode, test_type: i32) -> Result<*mut PgNode, SiftError> {
    new_node(
        9,
        [
            (FD_NULLTEST_ARG, arg as usize as u64),
            (FD_NULLTEST_NULLTESTTYPE, i64::from(test_type) as u64),
            (FD_NULLTEST_LOCATION, (-1i64) as u64),
        ],
    )
}
pub fn make_case(
    condition: *mut PgNode,
    result: *mut PgNode,
    otherwise: *mut PgNode,
    result_type: u32,
) -> Result<*mut PgNode, SiftError> {
    let w =
        new_node(12, [(FD_CASEWHEN_EXPR, condition as usize as u64), (FD_CASEWHEN_RESULT, result as usize as u64)])?;
    let c = pg::make_or_copy(11, ptr::null_mut())?;
    let wl = pg::list1(w)?;
    fd_set(c, FD_CASEEXPR_CASETYPE, u64::from(result_type));
    fd_set_ptr(c, FD_CASEEXPR_ARGS, wl);
    fd_set_ptr(c, FD_CASEEXPR_DEFRESULT, otherwise);
    Ok(c)
}
pub fn make_range_table_ref(rtindex: u32) -> Result<*mut PgNode, SiftError> {
    let rtr = pg::make_or_copy(3, ptr::null_mut())?;
    fd_set(rtr, FD_RANGETBLREF_RTINDEX, u64::from(rtindex));
    Ok(rtr)
}
pub fn make_lateral_rte(
    alias: *mut PgNode,
    eref: *mut PgNode,
    subquery: *mut PgNode,
) -> Result<*mut PgNode, SiftError> {
    let rte = pg::make_or_copy(2, ptr::null_mut())?;
    fd_set_batch(
        rte,
        [
            (FD_RANGETBLENTRY_RTEKIND, 1), // RTE_SUBQUERY
            (FD_RANGETBLENTRY_ALIAS, alias as usize as u64),
            (FD_RANGETBLENTRY_EREF, eref as usize as u64),
            (FD_RANGETBLENTRY_LATERAL, 1),
        ],
    );
    fd_set(rte, FD_RANGETBLENTRY_INFROMCL, 1);
    fd_set_ptr(rte, FD_RANGETBLENTRY_SUBQUERY, subquery);
    Ok(rte)
}
pub fn set_var_no(var: *mut PgNode, varno: i32) {
    fd_set(var, FD_VAR_VARNO, u64::from(varno as u32));
}
pub fn set_var_no_syn(var: *mut PgNode, varno: i32) {
    fd_set(var, FD_VAR_VARNOSYN, u64::from(varno as u32));
}
pub fn raise_var_level(var: *mut PgNode, levels: u32) {
    let current = fd_get(var, FD_VAR_VARLEVELSUP) as u32;
    fd_set(var, FD_VAR_VARLEVELSUP, u64::from(current.wrapping_add(levels)));
}
pub fn clear_var_nulling(var: *mut PgNode) {
    fd_set_ptr(var, FD_VAR_VARNULLINGRELS, ptr::null_mut::<PgNode>());
}
pub fn drop_var_nulling(var: *mut PgNode, rti: u32) -> Result<(), SiftError> {
    drop_member(var, FD_VAR_VARNULLINGRELS, rti)
}
pub fn drop_placeholder_nulling(placeholder: *mut PgNode, rti: u32) -> Result<(), SiftError> {
    drop_member(placeholder, FD_PLACEHOLDERVAR_PHNULLINGRELS, rti)
}
fn drop_member(node: *mut PgNode, field: u16, rti: u32) -> Result<(), SiftError> {
    let kept = pg::bms_del_member(field_pointer(node, field), i64::from(rti as i32))?;
    fd_set_ptr(node, field, kept);
    Ok(())
}
pub fn set_placeholder_expr(placeholder: *mut PgNode, expr: *mut PgNode) {
    if !expr.is_null() {
        fd_set_ptr(placeholder, FD_PLACEHOLDERVAR_PHEXPR, expr);
    }
}
pub fn set_operator(op: *mut PgNode, opno: u32, opfuncid: u32, args: *mut PgNode) {
    if opno != 0 {
        fd_set(op, FD_OPEXPR_OPNO, u64::from(opno));
    }
    if opfuncid != 0 {
        fd_set(op, FD_OPEXPR_OPFUNCID, u64::from(opfuncid));
    }
    if !args.is_null() {
        fd_set_ptr(op, FD_OPEXPR_ARGS, args);
    }
}
pub fn set_op_lhs(op: *mut PgNode, lhs: *mut PgNode) {
    list_replace(field_pointer(op, FD_OPEXPR_ARGS).cast(), 0, lhs);
}
pub fn set_saop_lhs(op: *mut PgNode, lhs: *mut PgNode) {
    list_replace(field_pointer(op, FD_SCALARARRAYOPEXPR_ARGS).cast(), 0, lhs);
}
pub fn set_bool_args(expr: *mut PgNode, args: *mut PgNode) {
    fd_set_ptr(expr, FD_BOOLEXPR_ARGS, args);
}
pub fn set_null_test_arg(test: *mut PgNode, arg: *mut PgNode) {
    fd_set_ptr(test, FD_NULLTEST_ARG, arg);
}
pub fn set_aggregate_filter(aggref: *mut PgNode, filter: *mut PgNode, argument: *mut PgNode) {
    fd_set_ptr(aggref, FD_AGGREF_AGGFILTER, filter);
    if !argument.is_null() {
        let args = field_pointer(aggref, FD_AGGREF_ARGS);
        let entry = list_node(args.cast(), 0).cast();
        fd_set_ptr(entry, FD_TARGETENTRY_EXPR, argument);
    }
}
pub fn set_query_jointree(query: *mut PgNode, jointree: *mut PgNode) {
    fd_set(query, FD_QUERY_JOINTREE, jointree as usize as u64);
}
pub fn set_query_has_sublinks(query: *mut PgNode, has_sublinks: bool) {
    fd_set(query, FD_QUERY_HASSUBLINKS, u64::from(has_sublinks));
}
pub fn set_query_targets(query: *mut PgNode, targets: *mut PgNode) {
    fd_set(query, FD_QUERY_TARGETLIST, targets as usize as u64);
}
pub fn set_query_limit(query: *mut PgNode, limit: *mut PgNode) {
    fd_set(query, FD_QUERY_LIMITCOUNT, limit as usize as u64);
}
pub fn set_query_where(query: *mut PgNode, quals: *mut PgNode) {
    let jointree = field_pointer(query, FD_QUERY_JOINTREE);
    fd_set_ptr(jointree, FD_FROMEXPR_QUALS, quals);
}
pub fn set_rte_in_from(rte: *mut PgNode, in_from: bool) {
    fd_set(rte, FD_RANGETBLENTRY_INFROMCL, u64::from(in_from));
}
pub fn set_rte_perminfo(rte: *mut PgNode, index: u32) {
    fd_set(rte, FD_RANGETBLENTRY_PERMINFOINDEX, u64::from(index));
}
pub fn set_rte_join_type(rte: *mut PgNode, join_type: i32) {
    fd_set(rte, FD_RANGETBLENTRY_JOINTYPE, u64::from(join_type as u32));
}
pub fn set_join_quals(join: *mut PgNode, quals: *mut PgNode) {
    fd_set_ptr(join, FD_JOINEXPR_QUALS, quals);
}
