use crate::pg::{NodeOpt, planner_node, required_node};
use crate::plan::fields::child;
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgRefOpt};

use super::*;
use sift_pg_sys::pg as pg_type;

use crate::plan::host::operations::ApCtePredicate;
use crate::plan::host::{fields, snapshot};
use crate::plan::pb::refuse;
use crate::plan::tail::rows_out;

pub(crate) fn implicit_ands(node: NodeOpt<'_>) -> Result<PgListRef<'_, sift_abi::PgNode>, SiftError> {
    Ok(crate::plan::cte::leaf::node_list(implicit_and_list(node)?))
}

pub(crate) fn refuted(node: NodeOpt<'_>, other: NodeOpt<'_>) -> Result<u64, SiftError> {
    let l1 = pg::list1(node.as_ptr().cast())?;
    pg::ast_refuted(l1, other.as_ptr().cast(), 0)
}
pub(crate) fn sort_expression<'pg>(node: NodeOpt<'pg>, other: NodeOpt<'pg>) -> Result<NodeOpt<'pg>, SiftError> {
    let ap = pg::sort_expression(node.as_ptr().cast(), other.as_ptr().cast())?;
    Ok(unsafe { PgRef::from_raw(ap) })
}
pub(crate) fn group_sets<'pg>(node: NodeOpt<'pg>, other: u64) -> Result<NodeOpt<'pg>, SiftError> {
    let gs = child!(&node.as_ptr().cast(), Query, grouping_sets).as_ptr();
    let gd = u64::from(planner_node::<pg_type::Query>(&node.as_ptr().cast()).is_some_and(|v| v.group_distinct()));
    let ap = pg::group_sets(gs, gd, other as i64)?;
    Ok(unsafe { PgRef::from_raw(ap) })
}
pub(crate) fn planner_enabled() -> Result<u64, SiftError> {
    let settings = snapshot::planner_settings();
    Ok((settings.flags >> 7) & 1)
}
pub(crate) fn current_context() -> Result<*mut sift_abi::PgNode, SiftError> {
    let settings = snapshot::planner_settings();
    Ok(settings.current_context.cast())
}
pub(crate) fn expression_info(node: NodeOpt<'_>) -> Result<[u64; 3], SiftError> {
    let info = pg::expression_info(node.as_ptr().cast())?;
    Ok([info.ty, info.typmod as u64, info.collation])
}
pub(crate) fn pull_vars<'pg>(node: NodeOpt<'pg>) -> Result<NodeOpt<'pg>, SiftError> {
    let flags = PVC_RECURSE_AGGREGATES | PVC_RECURSE_WINDOWFUNCS | PVC_RECURSE_PLACEHOLDERS;
    Ok(unsafe { PgRef::from_raw(crate::plan::host::pg::ast_var_clause(node.as_ptr().cast(), i64::from(flags))?) })
}
pub(crate) fn make_const<'pg>(node: u64, other: u64, third: u64) -> Result<NodeOpt<'pg>, SiftError> {
    Ok(unsafe {
        PgRef::from_raw(pg::make_const(
            node,
            -1,
            0,
            if other == 1 { 4 } else { 8 },
            if other == 1 { third as u32 as u64 } else { third },
            0,
            1,
        )?)
    })
}
pub(crate) fn index_relation(node: *mut sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    let ap = ApCtePredicate { node: node.cast(), ..Default::default() };
    predicate(ap, operations::index_relation).map(crate::pg::node_ptr)
}
pub(crate) fn relation_oid(node: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    let relation_info = inspect::relation_info(node);
    Ok(relation_info.oid)
}
pub(crate) fn shallow_query(query: NodeOpt<'_>) -> Result<PgRef<'_, sift_abi::PgNode>, SiftError> {
    if crate::plan::bridge::pg_ast::node_kind(query) != crate::plan::cte::leaf::NK_QUERY {
        return Err(SiftError::invalid("expected query to copy"));
    }
    let size = (plan_sizes()? >> 32) & 0xffff;
    let copy = alloc_zero(size)?;
    copy_bytes(copy, query.as_ptr(), size)?;
    unsafe { PgRef::from_raw(copy) }.ok_or_else(|| SiftError::invalid("missing query copy"))
}

pub(crate) fn copy_bytes(
    node: *mut sift_abi::PgNode,
    other: *mut sift_abi::PgNode,
    third: u64,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    unsafe { sift_pg_base::guard::copy_opt(other.cast::<u8>(), node.cast::<u8>(), third as usize) };
    Ok(node)
}
pub(crate) fn plan_sizes() -> Result<u64, SiftError> {
    let settings = snapshot::planner_constants();
    Ok(settings.plan_sizes)
}
pub(crate) fn store_sizes() -> Result<u64, SiftError> {
    let settings = snapshot::planner_constants();
    Ok(settings.store_sizes)
}
/// Runs an operation of the record and returns its answer.
fn predicate(mut ap: ApCtePredicate, run: fn(&mut ApCtePredicate) -> Result<(), SiftError>) -> Result<u64, SiftError> {
    run(&mut ap)?;
    Ok(ap.predicate)
}
pub(crate) fn runs_agg(node: *mut sift_abi::PgNode, other: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    let ap = ApCtePredicate { node: node.cast(), context: other.cast(), ..Default::default() };
    predicate(ap, operations::runs_agg)
}
pub(crate) fn json_features(node: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    let ops = ap_host::fd_ptr(node, fields::FD_AGGPLAN_OPS);
    let features = inspect::features(ops);
    let j = features.json;
    Ok(((j >> 5) & 1)
        | ((j & 1) << 1)
        | (((j >> 6) & 1) << 2)
        | (((j >> 7) & 1) << 3)
        | (((j >> 8) & 1) << 4)
        | (((j >> 9) & 1) << 5))
}
pub(crate) fn column_scale(node: *mut sift_abi::PgNode, other: u64) -> Result<u64, SiftError> {
    let ap = ApCtePredicate { node: node.cast(), attribute: other as i64, ..Default::default() };
    predicate(ap, operations::column_scale)
}

macro_rules! cte_expr_ops {
    ($($name:ident($($arg:ident: $ty:ty),*) -> $ret:ty => $body:expr;)*) => {$(
        pub(crate) fn $name<'pg>($($arg: $ty),*) -> $ret { $body }
    )*};
}
cte_expr_ops! {
    has_subplans(node: NodeOpt<'pg>) -> Result<u64, SiftError> => pg::ast_subplans(node.as_ptr().cast());
    has_agg(node: NodeOpt<'pg>) -> Result<u64, SiftError> => pg::ast_agg(node.as_ptr().cast());
    aggs_at_level(node: NodeOpt<'pg>, other: u64) -> Result<u64, SiftError> => pg::ast_aggs_at_level(node.as_ptr().cast(), other as i64);
    has_window(node: NodeOpt<'pg>) -> Result<u64, SiftError> => pg::ast_window(node.as_ptr().cast());
    returns_set(node: NodeOpt<'pg>) -> Result<u64, SiftError> => pg::ast_returns_set(node.as_ptr().cast());
    leader_only(node: NodeOpt<'pg>) -> Result<u64, SiftError> => pg::ast_leader_only(node.as_ptr().cast());
    const_list(node: NodeOpt<'pg>) -> Result<u64, SiftError> => Ok(pg::ast_const_list(node.as_ptr().cast()));
    arms_noted() -> Result<u64, SiftError> => Ok(u64::from(refuse::arms_noted()));
    scan_flags(node: *mut sift_abi::PgNode) -> Result<u64, SiftError> => Ok(inspect::scan_flags(node) & 3);
    operator_function(node: u64) -> Result<u64, SiftError> => Ok(pg::operator_info(node)?.function);
    alloc_zero(node: u64) -> Result<*mut sift_abi::PgNode, SiftError> => pg::alloc_zero(node);
    copy_string(node: *mut sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> => Ok(super::copy_string(node)?);
    proof_context(node: *mut sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> => Ok(pg::create_context( node, c"sift cte proof".as_ptr().cast(), )?);
    bitmap_next(set: NodeOpt<'pg>, member: i32) -> i32 => ap_host::bitmap(set.as_ptr().cast()).next(member);
    bitmap_overlap(node: NodeOpt<'pg>, other: NodeOpt<'pg>) -> Result<u64, SiftError> => Ok(u64::from( crate::plan::host::client::bitmap(node.as_ptr().cast()) .overlaps(crate::plan::host::client::bitmap(other.as_ptr().cast())), ));
    bitmap_subset(node: NodeOpt<'pg>, other: NodeOpt<'pg>) -> Result<u64, SiftError> => Ok(u64::from( crate::plan::host::client::bitmap(node.as_ptr().cast()) .subset(crate::plan::host::client::bitmap(other.as_ptr().cast())), ));
    bitmap_count(node: NodeOpt<'pg>) -> Result<u64, SiftError> => Ok(crate::plan::host::client::bitmap(node.as_ptr().cast()).count());
    equal(node: NodeOpt<'pg>, other: NodeOpt<'pg>) -> Result<u64, SiftError> => pg::ast_equal(node.as_ptr().cast(), other.as_ptr().cast());
    volatile(node: NodeOpt<'pg>) -> Result<u64, SiftError> => pg::ast_volatile(node.as_ptr().cast());
    has_vars(node: NodeOpt<'pg>) -> Result<u64, SiftError> => pg::ast_has_vars(node.as_ptr().cast());
    vars_at_level(node: NodeOpt<'pg>, other: u64) -> Result<u64, SiftError> => pg::ast_vars_at_level(node.as_ptr().cast(), other as i64);
    has_sublink(node: NodeOpt<'pg>) -> Result<u64, SiftError> => pg::ast_sublink(node.as_ptr().cast());
    is_not(node: NodeOpt<'pg>) -> Result<u64, SiftError> => Ok(pg::ast_is_not(node.as_ptr().cast()));
    strip_below_join(node: *mut sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> => Ok(sift_pg_base::pg::borrow::PgRefOpt::as_ptr(rows_out::below_join_strip_mut(unsafe {crate::pg::borrow_node(node)})?));
    list_slot(node: NodeOpt<'pg>, other: u64) -> Result<*mut sift_abi::PgNode, SiftError> => Ok(crate::plan::host::client::list_slot( node.as_ptr().cast(), other as i64, ));
    table_open(node: u64, lock: sift_pg_base::pg::LockMode) -> Result<*mut sift_abi::PgNode, SiftError> => pg::table_open(node, lock);
    relation_indexes(node: *mut sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> => pg::relation_indexes(node);
    index_open(node: u64) -> Result<*mut sift_abi::PgNode, SiftError> => pg::index_open(node, sift_pg_base::pg::LockMode::ACCESS_SHARE);
    attrmap(node: u64) -> Result<*mut sift_abi::PgNode, SiftError> => pg::ast_attrmap(node as i64);
    column_default(node: *mut sift_abi::PgNode, other: u64) -> Result<*mut sift_abi::PgNode, SiftError> => pg::column_default(node, other as i64);
}

macro_rules! cte_node_ops {
    ($($name:ident($($arg:ident: $ty:ty),*) => $body:expr;)*) => {$(
        pub(crate) fn $name<'pg>($($arg: $ty),*) -> Result<NodeOpt<'pg>, SiftError> {
            let result = $body;
            // SAFETY: PostgreSQL returns NIL or an object owned by the active planner context.
            Ok(unsafe { PgRef::from_raw(result) })
        }
    )*};
}
cte_node_ops! {
    implicit_and_list(node: NodeOpt<'pg>) => pg::ast_ands_implicit(node.as_ptr())?;
    explicit_ands(node: NodeOpt<'pg>) => pg::ast_ands_explicit(node.as_ptr().cast())?;
    jointree_relids(node: NodeOpt<'pg>, other: u64) => pg::ast_jointree_relids( node.as_ptr().cast(), u64::from(other != 0), u64::from(other != 0), )?;
    add_nulling(node: NodeOpt<'pg>, other: NodeOpt<'pg>, third: NodeOpt<'pg>) => pg::ast_add_nulling( node.as_ptr().cast(), other.as_ptr().cast(), third.as_ptr().cast(), )?;
    copy_node(node: NodeOpt<'pg>) => pg::ast_copy(node.as_ptr().cast())?;
    append(node: NodeOpt<'pg>, other: NodeOpt<'pg>) => pg::append(node.as_ptr().cast(), other.as_ptr().cast())?;
    append_unique(node: NodeOpt<'pg>, other: NodeOpt<'pg>) => pg::unique_ptr(node.as_ptr().cast(), other.as_ptr().cast())?;
    copy_list(node: NodeOpt<'pg>) => pg::copy_list(node.as_ptr().cast())?;
    copy_tail(node: NodeOpt<'pg>, other: u64) => pg::copy_tail(node.as_ptr().cast(), other as i64)?;
    prepend(node: NodeOpt<'pg>, other: NodeOpt<'pg>) => pg::prepend(other.as_ptr().cast(), node.as_ptr().cast())?;
    append_int(node: NodeOpt<'pg>, other: u64) => pg::append_int(node.as_ptr().cast(), other as i64)?;
    append_oid(node: NodeOpt<'pg>, other: u64) => pg::append_oid(node.as_ptr().cast(), other)?;
    insert(node: NodeOpt<'pg>, other: u64, third: NodeOpt<'pg>) => pg::insert( node.as_ptr().cast(), other as i64, third.as_ptr().cast(), )?;
    concat(node: NodeOpt<'pg>, other: NodeOpt<'pg>) => pg::concat(node.as_ptr().cast(), other.as_ptr().cast())?;
    bitmap_add(node: NodeOpt<'pg>, other: u64) => pg::bms_add_member(node.as_ptr().cast(), other as i64)?;
    bitmap_copy(node: NodeOpt<'pg>) => pg::bms_copy(node.as_ptr().cast())?;
    bitmap_delete(node: NodeOpt<'pg>, other: u64) => pg::bms_del_member(node.as_ptr().cast(), other as i64)?;
    bitmap_remove(node: NodeOpt<'pg>, other: NodeOpt<'pg>) => pg::bms_del_members( node.as_ptr().cast(), other.as_ptr().cast(), )?;
    bitmap_union(node: NodeOpt<'pg>, other: NodeOpt<'pg>) => pg::bms_union(node.as_ptr().cast(), other.as_ptr().cast())?;
    bitmap_extend(node: NodeOpt<'pg>, other: NodeOpt<'pg>) => pg::bms_add_members( node.as_ptr().cast(), other.as_ptr().cast(), )?;
    bitmap_singleton(node: u64) => pg::bms_singleton(node as i64)?;
    varnos(node: NodeOpt<'pg>) => pg::ast_varnos(node.as_ptr().cast(), ptr::null_mut())?;
    target_by_resno(node: NodeOpt<'pg>, other: u64) => pg::ast_tle_by_resno( node.as_ptr().cast(), other as i64, );
    vars_of_level(node: NodeOpt<'pg>, other: u64) => pg::ast_vars_of_level( node.as_ptr().cast(), other as i64, )?;
    not_arg(node: NodeOpt<'pg>) => pg::ast_not_arg(node.as_ptr().cast());
    new_query() => pg::make_or_copy(1, ptr::null_mut())?;
    new_rte() => pg::make_or_copy(2, ptr::null_mut())?;
    new_cte() => pg::make_or_copy(6, ptr::null_mut())?;
    new_sublink() => pg::make_or_copy(19, ptr::null_mut())?;
    new_set_operation() => pg::make_or_copy(32, ptr::null_mut())?;
    new_null_test() => pg::make_or_copy(9, ptr::null_mut())?;
    new_case_test() => pg::make_or_copy(33, ptr::null_mut())?;
    null_const(node: u64, other: u64, third: u64) => pg::null_const( node, i64::from(other as i32), third, )?;
    bool_const(node: u64) => pg::bool_const(u64::from(node != 0), 0)?;
    target_entry(expr: NodeOpt<'pg>, resno: i16, name: Option<&core::ffi::CStr>, junk: bool) => pg::target_entry(expr.as_ptr().cast(), i64::from(resno), name.map_or(ptr::null_mut(), |s| s.as_ptr().cast_mut().cast()), u64::from(name.is_some()), i64::from(junk))?;
    make_var(varno: u32, attno: i16, typ: u32, typmod: i32, coll: u32, lvl: u32) => pg::make_var(u64::from(varno), i64::from(attno), u64::from(typ), i64::from(typmod), u64::from(coll), u64::from(lvl))?;
    range_ref(rti: u32) => {
        let node = pg::make_or_copy(3, ptr::null_mut())?;
        crate::plan::host::rewrite::set::range_index(required_node(&node)?, u64::from(rti));
        node
    };
    from_expr(node: NodeOpt<'pg>, other: NodeOpt<'pg>) => pg::from_expr(node.as_ptr().cast(), other.as_ptr().cast())?;
    bool_expr(node: u64, other: NodeOpt<'pg>) => pg::bool_expr(node as i64, other.as_ptr().cast(), -1)?;
    make_alias(name: &core::ffi::CStr, columns: NodeOpt<'pg>) => pg::make_alias(name.as_ptr().cast_mut().cast(), 1, columns.as_ptr().cast())?;
    make_string(text: &core::ffi::CStr) => pg::make_string(text.as_ptr().cast_mut().cast(), 1)?;
    make_integer(node: u64) => pg::make_integer(node as i64)?;
    grouping_set(node: u64, other: NodeOpt<'pg>) => pg::grouping_set( node as i64, other.as_ptr().cast(), -1, )?;
}
