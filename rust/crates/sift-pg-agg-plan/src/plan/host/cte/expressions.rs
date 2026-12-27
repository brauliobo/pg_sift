use super::*;
use crate::plan::bridge::pg_ast::from_ptr;
use sift_plan_ir::pg_ast::PgPtr;
pub(crate) fn has_subplans(node: PgPtr) -> Result<u64, SiftError> {
    pg::ast_subplans(node.raw.cast())
}

pub(crate) fn has_agg(node: PgPtr) -> Result<u64, SiftError> {
    pg::ast_agg(node.raw.cast())
}

pub(crate) fn aggs_at_level(node: PgPtr, other: u64) -> Result<u64, SiftError> {
    pg::ast_aggs_at_level(node.raw.cast(), other as i64)
}

pub(crate) fn has_window(node: PgPtr) -> Result<u64, SiftError> {
    pg::ast_window(node.raw.cast())
}

pub(crate) fn returns_set(node: PgPtr) -> Result<u64, SiftError> {
    pg::ast_returns_set(node.raw.cast())
}

pub(crate) fn leader_only(node: PgPtr) -> Result<u64, SiftError> {
    pg::ast_leader_only(node.raw.cast())
}

pub(crate) fn refuted(node: PgPtr, other: PgPtr) -> Result<u64, SiftError> {
    let l1 = pg::list1(node.raw.cast())?;
    pg::ast_refuted(l1, other.raw.cast(), 0)
}

pub(crate) fn sort_expression(node: PgPtr, other: PgPtr) -> Result<PgPtr, SiftError> {
    let ap = pg::sort_expression(node.raw.cast(), other.raw.cast())?;
    Ok(from_ptr(ap))
}

pub(crate) fn group_sets(node: PgPtr, other: u64) -> Result<PgPtr, SiftError> {
    let [gs, gd] = ap_host::fd_batch(
        node.raw.cast(),
        [
            crate::plan::host::fields::FD_QUERY_GROUPINGSETS,
            crate::plan::host::fields::FD_QUERY_GROUPDISTINCT,
        ],
    );
    let ap = pg::group_sets(u2p(gs), gd, other as i64)?;
    Ok(from_ptr(ap))
}

pub(crate) fn const_list(node: PgPtr) -> Result<u64, SiftError> {
    Ok(pg::ast_const_list(node.raw.cast()))
}

pub(crate) fn explicit_ands(node: PgPtr) -> Result<PgPtr, SiftError> {
    Ok(from_ptr(pg::ast_ands_explicit(node.raw.cast())?))
}

pub(crate) fn jointree_relids(node: PgPtr, other: u64) -> Result<PgPtr, SiftError> {
    Ok(from_ptr(pg::ast_jointree_relids(
        node.raw.cast(),
        u64::from(other != 0),
        u64::from(other != 0),
    )?))
}

pub(crate) fn add_nulling(node: PgPtr, other: PgPtr, third: PgPtr) -> Result<PgPtr, SiftError> {
    Ok(from_ptr(pg::ast_add_nulling(
        node.raw.cast(),
        other.raw.cast(),
        third.raw.cast(),
    )?))
}

pub(crate) fn arms_noted() -> Result<u64, SiftError> {
    Ok(u64::from(crate::plan::pb::refuse::arms_noted()))
}

pub(crate) fn ext_piped(node: u64) -> Result<u64, SiftError> {
    let mut ap = SiftApArgs::default();
    ap.p[0] = u2p(node);
    operations::ext_piped(&mut ap)?;
    Ok(ap.u[0])
}

pub(crate) fn planner_enabled() -> Result<u64, SiftError> {
    let settings = crate::plan::host::snapshot::planner_settings();
    Ok((settings.flags >> 7) & 1)
}

pub(crate) fn scan_flags(node: u64) -> Result<u64, SiftError> {
    Ok(inspect::scan_flags(u2p(node)) & 3)
}

pub(crate) fn operator_function(node: u64) -> Result<u64, SiftError> {
    Ok(pg::operator_info(node)?.function)
}

pub(crate) fn copy_node(node: PgPtr) -> Result<PgPtr, SiftError> {
    Ok(from_ptr(pg::ast_copy(node.raw.cast())?))
}

pub(crate) fn alloc_zero(node: u64) -> Result<u64, SiftError> {
    Ok(pg::alloc_zero(node)? as usize as u64)
}

pub(crate) fn copy_string(node: u64) -> Result<u64, SiftError> {
    Ok(super::copy_string(u2p(node))? as usize as u64)
}

pub(crate) fn current_context() -> Result<u64, SiftError> {
    let settings = crate::plan::host::snapshot::planner_settings();
    Ok(settings.current_context as usize as u64)
}

pub(crate) fn switch_context(node: u64) -> Result<u64, SiftError> {
    Ok(pg::switch(u2p(node)) as usize as u64)
}

pub(crate) fn proof_context(node: u64) -> Result<u64, SiftError> {
    Ok(
        pg::create_context(u2p(node), c"sift cte proof".as_ptr().cast_mut().cast())? as usize
            as u64,
    )
}

pub(crate) fn expression_info(node: PgPtr) -> Result<[u64; 3], SiftError> {
    let info = pg::expression_info(node.raw.cast())?;
    Ok([info.ty, info.typmod as u64, info.collation])
}

pub(crate) fn append(node: PgPtr, other: PgPtr) -> Result<PgPtr, SiftError> {
    Ok(from_ptr(pg::append(node.raw.cast(), other.raw.cast())?))
}

pub(crate) fn append_unique(node: PgPtr, other: PgPtr) -> Result<PgPtr, SiftError> {
    Ok(from_ptr(pg::unique_ptr(node.raw.cast(), other.raw.cast())?))
}

pub(crate) fn copy_list(node: PgPtr) -> Result<PgPtr, SiftError> {
    Ok(from_ptr(pg::copy_list(node.raw.cast())?))
}

pub(crate) fn copy_tail(node: PgPtr, other: u64) -> Result<PgPtr, SiftError> {
    Ok(from_ptr(pg::copy_tail(node.raw.cast(), other as i64)?))
}

pub(crate) fn prepend(node: PgPtr, other: PgPtr) -> Result<PgPtr, SiftError> {
    Ok(from_ptr(pg::prepend(other.raw.cast(), node.raw.cast())?))
}

pub(crate) fn append_int(node: PgPtr, other: u64) -> Result<PgPtr, SiftError> {
    Ok(from_ptr(pg::append_int(node.raw.cast(), other as i64)?))
}

pub(crate) fn append_oid(node: PgPtr, other: u64) -> Result<PgPtr, SiftError> {
    Ok(from_ptr(pg::append_oid(node.raw.cast(), other)?))
}

pub(crate) fn insert(node: PgPtr, other: u64, third: PgPtr) -> Result<PgPtr, SiftError> {
    Ok(from_ptr(pg::insert(
        node.raw.cast(),
        other as i64,
        third.raw.cast(),
    )?))
}

pub(crate) fn concat(node: PgPtr, other: PgPtr) -> Result<PgPtr, SiftError> {
    Ok(from_ptr(pg::concat(node.raw.cast(), other.raw.cast())?))
}

pub(crate) fn bitmap_next(set: PgPtr, member: i32) -> i32 {
    ap_host::bitmap(set.raw.cast()).next(member)
}

pub(crate) fn bitmap_add(node: PgPtr, other: u64) -> Result<PgPtr, SiftError> {
    Ok(from_ptr(pg::bms_add_member(node.raw.cast(), other as i64)?))
}

pub(crate) fn bitmap_overlap(node: PgPtr, other: PgPtr) -> Result<u64, SiftError> {
    Ok(u64::from(
        crate::plan::host::client::bitmap(node.raw.cast())
            .overlaps(crate::plan::host::client::bitmap(other.raw.cast())),
    ))
}

pub(crate) fn bitmap_subset(node: PgPtr, other: PgPtr) -> Result<u64, SiftError> {
    Ok(u64::from(
        crate::plan::host::client::bitmap(node.raw.cast())
            .subset(crate::plan::host::client::bitmap(other.raw.cast())),
    ))
}

pub(crate) fn bitmap_count(node: PgPtr) -> Result<u64, SiftError> {
    Ok(crate::plan::host::client::bitmap(node.raw.cast()).count())
}

pub(crate) fn bitmap_copy(node: PgPtr) -> Result<PgPtr, SiftError> {
    Ok(from_ptr(pg::bms_copy(node.raw.cast())?))
}

pub(crate) fn bitmap_delete(node: PgPtr, other: u64) -> Result<PgPtr, SiftError> {
    Ok(from_ptr(pg::bms_del_member(node.raw.cast(), other as i64)?))
}

pub(crate) fn bitmap_remove(node: PgPtr, other: PgPtr) -> Result<PgPtr, SiftError> {
    Ok(from_ptr(pg::bms_del_members(
        node.raw.cast(),
        other.raw.cast(),
    )?))
}

pub(crate) fn bitmap_union(node: PgPtr, other: PgPtr) -> Result<PgPtr, SiftError> {
    Ok(from_ptr(pg::bms_union(node.raw.cast(), other.raw.cast())?))
}

pub(crate) fn bitmap_extend(node: PgPtr, other: PgPtr) -> Result<PgPtr, SiftError> {
    Ok(from_ptr(pg::bms_add_members(
        node.raw.cast(),
        other.raw.cast(),
    )?))
}

pub(crate) fn bitmap_singleton(node: u64) -> Result<PgPtr, SiftError> {
    Ok(from_ptr(pg::bms_singleton(node as i64)?))
}

pub(crate) fn equal(node: PgPtr, other: PgPtr) -> Result<u64, SiftError> {
    pg::ast_equal(node.raw.cast(), other.raw.cast())
}

pub(crate) fn implicit_ands(node: PgPtr) -> Result<PgPtr, SiftError> {
    Ok(from_ptr(pg::ast_ands_implicit(node.raw.cast())?))
}

pub(crate) fn pull_vars(node: PgPtr) -> Result<PgPtr, SiftError> {
    let flags = PVC_RECURSE_AGGREGATES | PVC_RECURSE_WINDOWFUNCS | PVC_RECURSE_PLACEHOLDERS;
    Ok(from_ptr(ap_host::pull_vars(node.raw.cast(), flags)?))
}

pub(crate) fn varnos(node: PgPtr) -> Result<PgPtr, SiftError> {
    Ok(from_ptr(pg::ast_varnos(node.raw.cast(), ptr::null_mut())?))
}

pub(crate) fn target_by_resno(node: PgPtr, other: u64) -> Result<PgPtr, SiftError> {
    Ok(from_ptr(pg::ast_tle_by_resno(
        node.raw.cast(),
        other as i64,
    )))
}

pub(crate) fn volatile(node: PgPtr) -> Result<u64, SiftError> {
    pg::ast_volatile(node.raw.cast())
}

pub(crate) fn has_vars(node: PgPtr) -> Result<u64, SiftError> {
    pg::ast_has_vars(node.raw.cast())
}

pub(crate) fn vars_at_level(node: PgPtr, other: u64) -> Result<u64, SiftError> {
    pg::ast_vars_at_level(node.raw.cast(), other as i64)
}

pub(crate) fn has_sublink(node: PgPtr) -> Result<u64, SiftError> {
    pg::ast_sublink(node.raw.cast())
}

pub(crate) fn vars_of_level(node: PgPtr, other: u64) -> Result<PgPtr, SiftError> {
    Ok(from_ptr(pg::ast_vars_of_level(
        node.raw.cast(),
        other as i64,
    )?))
}

pub(crate) fn is_not(node: PgPtr) -> Result<u64, SiftError> {
    Ok(pg::ast_is_not(node.raw.cast()))
}

pub(crate) fn not_arg(node: PgPtr) -> Result<PgPtr, SiftError> {
    Ok(from_ptr(pg::ast_not_arg(node.raw.cast())))
}

pub(crate) fn strip_below_join(node: u64) -> Result<u64, SiftError> {
    Ok(crate::plan::tail::rows_out::below_join_strip_mut(node)?)
}

pub(crate) fn list_slot(node: PgPtr, other: u64) -> Result<u64, SiftError> {
    Ok(crate::plan::host::client::list_slot(
        node.raw.cast(),
        other as i64,
    ))
}

pub(crate) fn new_query() -> Result<PgPtr, SiftError> {
    Ok(from_ptr(pg::make_or_copy(1, ptr::null_mut())?))
}

pub(crate) fn new_rte() -> Result<PgPtr, SiftError> {
    Ok(from_ptr(pg::make_or_copy(2, ptr::null_mut())?))
}

pub(crate) fn new_cte() -> Result<PgPtr, SiftError> {
    Ok(from_ptr(pg::make_or_copy(6, ptr::null_mut())?))
}

pub(crate) fn new_sublink() -> Result<PgPtr, SiftError> {
    Ok(from_ptr(pg::make_or_copy(19, ptr::null_mut())?))
}

pub(crate) fn new_set_operation() -> Result<PgPtr, SiftError> {
    Ok(from_ptr(pg::make_or_copy(32, ptr::null_mut())?))
}

pub(crate) fn new_null_test() -> Result<PgPtr, SiftError> {
    Ok(from_ptr(pg::make_or_copy(9, ptr::null_mut())?))
}

pub(crate) fn new_case_test() -> Result<PgPtr, SiftError> {
    Ok(from_ptr(pg::make_or_copy(33, ptr::null_mut())?))
}

pub(crate) fn make_const(node: u64, other: u64, third: u64) -> Result<PgPtr, SiftError> {
    Ok(from_ptr(pg::make_const(
        node,
        -1,
        0,
        if other == 1 { 4 } else { 8 },
        if other == 1 {
            third as u32 as u64
        } else {
            third
        },
        0,
        1,
    )?))
}

pub(crate) fn null_const(node: u64, other: u64, third: u64) -> Result<PgPtr, SiftError> {
    Ok(from_ptr(pg::null_const(
        node,
        i64::from(other as i32),
        third,
    )?))
}

pub(crate) fn bool_const(node: u64) -> Result<PgPtr, SiftError> {
    Ok(from_ptr(pg::bool_const(u64::from(node != 0), 0)?))
}

pub(crate) fn target_entry(
    node: PgPtr,
    other: u64,
    third: PgPtr,
    fourth: u64,
) -> Result<PgPtr, SiftError> {
    Ok(from_ptr(pg::target_entry(
        node.raw.cast(),
        other as i64,
        third.raw.cast(),
        u64::from(!third.is_null()),
        i64::from(fourth != 0),
    )?))
}

pub(crate) fn from_expr(node: PgPtr, other: PgPtr) -> Result<PgPtr, SiftError> {
    Ok(from_ptr(pg::from_expr(node.raw.cast(), other.raw.cast())?))
}

pub(crate) fn bool_expr(node: u64, other: PgPtr) -> Result<PgPtr, SiftError> {
    Ok(from_ptr(pg::bool_expr(node as i64, other.raw.cast(), -1)?))
}

pub(crate) fn make_alias(node: PgPtr, other: PgPtr) -> Result<PgPtr, SiftError> {
    Ok(from_ptr(pg::make_alias(
        node.raw.cast(),
        1,
        other.raw.cast(),
    )?))
}

pub(crate) fn make_string(node: PgPtr) -> Result<PgPtr, SiftError> {
    Ok(from_ptr(pg::make_string(node.raw.cast(), 1)?))
}

pub(crate) fn make_integer(node: u64) -> Result<PgPtr, SiftError> {
    Ok(from_ptr(pg::make_integer(node as i64)?))
}

pub(crate) fn grouping_set(node: u64, other: PgPtr) -> Result<PgPtr, SiftError> {
    Ok(from_ptr(pg::grouping_set(
        node as i64,
        other.raw.cast(),
        -1,
    )?))
}

pub(crate) fn table_open(node: u64, other: u64) -> Result<u64, SiftError> {
    let ap = pg::table_open(node, other as i64)?;
    Ok(ap as usize as u64)
}

pub(crate) fn relation_indexes(node: u64) -> Result<u64, SiftError> {
    let ap = pg::relation_indexes(u2p(node))?;
    Ok(ap as usize as u64)
}

pub(crate) fn index_open(node: u64) -> Result<u64, SiftError> {
    let ap = pg::index_open(node, 1)?;
    Ok(ap as usize as u64)
}

pub(crate) fn attrmap(node: u64) -> Result<u64, SiftError> {
    Ok(pg::ast_attrmap(node as i64)? as usize as u64)
}

pub(crate) fn column_default(node: u64, other: u64) -> Result<u64, SiftError> {
    let ap = pg::column_default(u2p(node), other as i64)?;
    Ok(ap as usize as u64)
}

pub(crate) fn index_relation(node: u64) -> Result<u64, SiftError> {
    let mut ap = SiftApArgs::default();
    ap.p[0] = u2p(node);
    operations::index_relation(&mut ap)?;
    Ok(ap.u[0])
}

pub(crate) fn relation_oid(node: u64) -> Result<u64, SiftError> {
    let relation_info = inspect::relation_info(u2p(node));
    Ok(relation_info.oid)
}

pub(crate) fn copy_bytes(node: u64, other: u64, third: u64) -> Result<u64, SiftError> {
    unsafe {
        ptr::copy_nonoverlapping(
            u2p(other).cast::<u8>(),
            u2p(node).cast::<u8>(),
            third as usize,
        )
    };
    Ok(node)
}

pub(crate) fn plan_sizes() -> Result<u64, SiftError> {
    let settings = crate::plan::host::snapshot::planner_constants();
    Ok(settings.plan_sizes)
}

pub(crate) fn store_sizes() -> Result<u64, SiftError> {
    let settings = crate::plan::host::snapshot::planner_constants();
    Ok(settings.store_sizes)
}

pub(crate) fn runs_agg(node: u64, other: u64) -> Result<u64, SiftError> {
    let mut ap = SiftApArgs::default();
    ap.p[0] = u2p(node);
    ap.p[1] = u2p(other);
    operations::runs_agg(&mut ap)?;
    Ok(ap.u[0])
}

pub(crate) fn relation_stats(
    node: u64,
    other: u64,
    third: u64,
    fourth: u64,
    fifth: u64,
) -> Result<u64, SiftError> {
    let mut ap = SiftApArgs::default();
    ap.p[0] = u2p(node);
    ap.p[1] = u2p(other);
    ap.p[2] = u2p(third);
    ap.p[3] = u2p(fifth);
    ap.i[0] = fourth as i64;
    operations::relation_stats(&mut ap)?;
    Ok(ap.u[0])
}

pub(crate) fn json_features(node: u64) -> Result<u64, SiftError> {
    let ops = ap_host::fd_get(u2p(node), crate::plan::host::fields::FD_AGGPLAN_OPS);
    let features = inspect::features(u2p(ops));
    let j = features.json;
    Ok(((j >> 5) & 1)
        | ((j & 1) << 1)
        | (((j >> 6) & 1) << 2)
        | (((j >> 7) & 1) << 3)
        | (((j >> 8) & 1) << 4)
        | (((j >> 9) & 1) << 5))
}

pub(crate) fn column_scale(node: u64, other: u64) -> Result<u64, SiftError> {
    let mut ap = SiftApArgs::default();
    ap.p[0] = u2p(node);
    ap.i[0] = other as i64;
    operations::column_scale(&mut ap)?;
    Ok(ap.u[0])
}
