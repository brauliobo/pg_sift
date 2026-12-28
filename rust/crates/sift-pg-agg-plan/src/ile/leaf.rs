use super::native;
use core::ptr;
use sift_abi::PgList;
use sift_host::SiftError;
#[inline]
pub(super) fn pull_vars(node: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    native::vars(node)
}
pub(super) use native::current as current_context;
#[inline]
pub(super) fn check_stack() -> Result<u64, SiftError> {
    native::expression(ptr::null_mut(), 4, 0)
}
#[inline]
pub(super) fn list_pair(
    first: *const sift_abi::PgNode,
    second: *const sift_abi::PgNode,
) -> Result<u64, SiftError> {
    native::expression(first.cast_mut(), 13, second.cast_mut())
}
#[inline]
pub(super) fn function_collation(expr: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    native::expression(expr, 18, 0)
}
#[inline]
pub(super) fn security_quals(rte: *const sift_abi::PgNode) -> Result<u64, SiftError> {
    native::expression(rte.cast_mut(), 16, 0)
}
#[inline]
pub(super) fn bitmap_subset(left: *mut sift_abi::PgNode, right: u64) -> Result<u64, SiftError> {
    native::expression(left, 7, right)
}
pub(super) use native::examine_rtes;
pub(super) use native::levels_up;
pub(super) use native::nulling_rels;
pub(super) use native::skip_subqueries;
#[inline]
pub(super) fn alias_name(rte: *const sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    native::rte_alias((rte.cast_mut()) as usize as u64).map(|p| p)
}
#[inline]
pub(super) fn localize_var(var: *const sift_abi::PgNode) -> Result<u64, SiftError> {
    native::rebase_var((var.cast_mut()) as usize as u64)
}
pub(super) use native::skip_join_aliases as skip_aliases;
#[inline]
pub(super) fn change_vars(
    node: *const sift_abi::PgNode,
    old: u64,
    new: u64,
) -> Result<u64, SiftError> {
    native::change(node.cast_mut(), 0, old, new)
}
#[inline]
pub(super) fn append_unique(list: u64, item: u64) -> Result<u64, SiftError> {
    native::change(list, 7, item, 0)
}
#[inline]
pub(super) fn singleton_member(bitmap: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    native::change(bitmap, 4, 0, 0)
}
#[inline]
pub(super) fn append_qual(
    plan: *const sift_abi::PgNode,
    expr: *const sift_abi::PgNode,
) -> Result<u64, SiftError> {
    native::state(plan.cast_mut(), 5, expr.cast_mut(), ptr::null_mut(), 0)
}
#[inline]
pub(super) fn nullif_args(expr: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    native::state(expr, 7, 0, ptr::null_mut(), 0)
}
#[inline]
pub(super) fn delete_first(list: *const PgList) -> Result<u64, SiftError> {
    native::pop(list as *mut _)
}
#[inline]
pub(super) fn copy_bitmap(bitmap: u64) -> Result<u64, SiftError> {
    native::operand(12, bitmap, 0, 0, ptr::null_mut())
}
#[inline]
pub(super) fn not_arg(expr: u64) -> Result<u64, SiftError> {
    native::operand(13, expr, 0, 0, ptr::null_mut())
}
#[inline]
pub(super) fn add_members(left: u64, right: u64) -> Result<u64, SiftError> {
    native::operand(9, left, right, 0, ptr::null_mut())
}
#[inline]
pub(super) fn difference(left: u64, right: u64) -> Result<u64, SiftError> {
    native::operand(11, left, right, 0, ptr::null_mut())
}
#[inline]
pub(super) fn build_superset(
    callback: u64,
    have: *mut sift_abi::PgNode,
    context: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    native::superset(callback, have, context)
}
#[inline]
pub(super) fn attribute_name(
    desc: *mut sift_abi::PgNode,
    index: u64,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    native::attname(desc, index)
}
pub(super) use native::relkind as relation_kind;
#[inline]
pub(super) fn average_width(oid: u32, attno: u64) -> Result<u64, SiftError> {
    native::width(u64::from(oid), attno)
}
#[inline]
pub(super) fn deterministic(collation: u64) -> Result<u64, SiftError> {
    native::guc(2, collation)
}
#[inline]
pub(super) fn type_kind(oid: u32) -> Result<u64, SiftError> {
    native::type_info(0, u64::from(oid))
}
#[inline]
pub(super) fn range_subtype(oid: u32) -> Result<u64, SiftError> {
    native::type_info(1, u64::from(oid))
}
#[inline]
pub(super) fn base_type(oid: u32) -> Result<u64, SiftError> {
    native::type_info(8, u64::from(oid))
}
#[inline]
pub(super) fn multirange_range(oid: u32) -> Result<u64, SiftError> {
    native::type_info(2, u64::from(oid))
}
#[inline]
pub(super) fn subscript_handler(oid: u64) -> Result<u64, SiftError> {
    native::type_info(6, oid)
}
#[inline]
pub(super) fn attributes(
    oid: u32,
    buffer: *const sift_abi::PgNode,
    capacity: u64,
) -> Result<u64, SiftError> {
    native::record_types(u64::from(oid), buffer as *mut _, capacity)
}
#[inline]
pub(super) fn family_proc(
    family: u64,
    left: u64,
    right: u64,
    proc_id: u64,
) -> Result<u64, SiftError> {
    native::operators(4, family, left, right, proc_id)
}
#[inline]
pub(super) fn volatility(function: u32) -> Result<u64, SiftError> {
    native::catalog_check(4, u64::from(function))
}
#[inline]
pub(super) fn row_security(relation: u64, owner: u64) -> Result<u64, SiftError> {
    native::rls(0, relation, owner)
}
pub(super) use native::opcode as operator_function;
pub(super) use native::opfamily_member as family_member;
#[inline]
pub(super) fn access_method(oid: u64) -> Result<u64, SiftError> {
    native::relation(9, oid, 0)
}
#[inline]
pub(super) fn close_relation(relation: *const sift_abi::PgNode) -> Result<u64, SiftError> {
    native::relation(1, relation.cast_mut(), 0)
}
#[inline]
pub(super) fn check_constraints(rte: u64) -> Result<u64, SiftError> {
    native::relation(16, rte, 0)
}
#[inline]
pub(super) fn unlock_relation(
    relation: *const sift_abi::PgNode,
    lock: u64,
) -> Result<u64, SiftError> {
    native::relation(13, relation.cast_mut(), lock)
}
#[inline]
pub(super) fn path_cost(
    path: *const sift_abi::PgNode,
    startup: f64,
    total: f64,
) -> Result<u64, SiftError> {
    native::set_cost(path as *mut _, startup.to_bits(), total.to_bits())
}
#[inline]
pub(super) fn fetch_rte(root: *mut sift_abi::PgNode, index: u64) -> Result<u64, SiftError> {
    native::rte(root, index)
}
#[inline]
pub(super) fn memoize_rls(
    root: *const sift_abi::HostPlannerInfo,
    callback: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    native::callback((root.cast_mut()).cast(), callback)
}
#[inline]
pub(super) fn set_rows(relation: *const sift_abi::PgNode, rows: f64) -> Result<u64, SiftError> {
    native::join_path(12, relation.cast_mut(), rows.to_bits(), 0, 0, 0, 0, 0, 0)
}
#[inline]
pub(super) fn plan_subquery(root: u64, query: u64, alias: u64) -> Result<u64, SiftError> {
    native::join_path(9, root, query, alias, 0, 0, 0, 0, 0)
}
#[inline]
pub(super) fn member_column(
    input: *mut sift_abi::PgNode,
    attno: u64,
    column: *const sift_abi::PgNode,
) -> Result<u64, SiftError> {
    native::json(5, input, attno, column.cast_mut(), 0, 0, 0)
}
#[inline]
pub(super) fn virtual_column(
    attno: u64,
    kind: u64,
    oid: u32,
    index: u64,
    column: *const sift_abi::PgNode,
) -> Result<u64, SiftError> {
    native::json(6, attno, kind, u64::from(oid), index, column.cast_mut(), 0)
}
#[inline]
pub(super) fn add_target(
    targets: *const sift_abi::PgNode,
    expr: *const sift_abi::PgNode,
    name: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    native::upper(17, targets.cast_mut(), expr.cast_mut(), name, 0, 0, 0, 0)
}
#[inline]
pub(super) fn add_column(
    target: *const sift_abi::PgNode,
    column: *const sift_abi::PgNode,
) -> Result<u64, SiftError> {
    native::upper(5, 1, target.cast_mut(), column.cast_mut(), 0, 0, 0, 0)
}
#[inline]
pub(super) fn cost_target(
    root: *const sift_abi::HostPlannerInfo,
    target: *const sift_abi::PgNode,
) -> Result<u64, SiftError> {
    native::upper(5, 3, root.cast_mut(), target.cast_mut(), 0, 0, 0, 0)
}
#[inline]
pub(super) fn expression_role(
    shape: *const sift_abi::PgNode,
    expr: *const sift_abi::PgNode,
) -> Result<u64, SiftError> {
    native::upper(9, shape.cast_mut(), expr.cast_mut(), 0, 0, 0, 0, 0)
}
#[inline]
pub(super) fn collect_queries(query: u64) -> Result<u64, SiftError> {
    native::upper(1, query, 0, 0, 0, 0, 0, 0)
}
#[inline]
pub(super) fn join_role(
    shape: *mut sift_abi::PgNode,
    var: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    native::upper(8, shape, var, 0, 0, 0, 0, 0)
}
#[inline]
pub(super) fn report(
    kind: u64,
    category: u64,
    message: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    native::upper(6, kind, category, message, 0, 0, 0, 0)
}
#[inline]
pub(super) fn add_new_column(
    target: *const sift_abi::PgNode,
    column: *const sift_abi::PgNode,
) -> Result<u64, SiftError> {
    native::upper(5, 2, target.cast_mut(), column.cast_mut(), 0, 0, 0, 0)
}
#[inline]
pub(super) fn constant_value(node: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    native::const_value(node)
}
#[inline]
pub(super) fn json_flags(node: *const sift_abi::PgNode) -> Result<u64, SiftError> {
    native::literal(node as *mut _, 4, 0)
}
#[inline]
pub(super) fn json_args(
    node: *const sift_abi::PgNode,
    left: *const sift_abi::PgNode,
    right: *const sift_abi::PgNode,
) -> Result<u64, SiftError> {
    native::jsonpath(3, node.cast_mut(), left as *mut _, right as *mut _)
}
#[inline]
pub(super) fn json_arg(
    node: *const sift_abi::PgNode,
    arg: *const sift_abi::PgNode,
) -> Result<u64, SiftError> {
    native::jsonpath(2, node.cast_mut(), arg as *mut _, ptr::null_mut())
}
#[inline]
pub(super) fn free(pointer: *const sift_abi::PgNode) -> Result<u64, SiftError> {
    native::free(pointer as *mut _)
}
#[inline]
pub(super) fn delete_context(context: *const sift_abi::PgNode) -> Result<u64, SiftError> {
    native::reset(3, context.cast_mut(), 0)
}
#[inline]
pub(super) fn reset_context(context: *const sift_abi::PgNode) -> Result<u64, SiftError> {
    native::reset(2, context.cast_mut(), 0)
}
#[inline]
pub(super) fn unpack_derive(
    spec: *const sift_abi::PgNode,
    values: *const sift_abi::PgNode,
    index: u64,
) -> Result<u64, SiftError> {
    native::unpack(1, spec.cast_mut(), values.cast_mut(), index)
}
#[inline]
pub(super) fn unpack_prune(
    values: *const sift_abi::PgNode,
    spec: *const sift_abi::PgNode,
) -> Result<u64, SiftError> {
    native::unpack(3, values.cast_mut(), spec.cast_mut(), 0)
}
#[inline]
pub(super) fn bind_params(
    spec: *const sift_abi::PgNode,
    params: *const sift_abi::PgNode,
) -> Result<u64, SiftError> {
    native::unpack(8, spec.cast_mut(), params.cast_mut(), 0)
}
#[inline]
pub(super) fn bind_input(
    input: *const sift_abi::PgNode,
    estate: *const sift_abi::PgExecutorState,
) -> Result<u64, SiftError> {
    native::bind(
        3,
        input.cast_mut(),
        estate.cast_mut(),
        0,
        0,
        ptr::null_mut(),
        ptr::null_mut(),
    )
}
#[inline]
pub(super) fn close_index(index: *const sift_abi::PgNode, lock: u64) -> Result<u64, SiftError> {
    native::close(3, index.cast_mut(), lock)
}
#[inline]
pub(super) fn close_table(relation: *const sift_abi::PgNode, lock: u64) -> Result<u64, SiftError> {
    native::close(1, relation.cast_mut(), lock)
}
#[inline]
pub(super) fn enter_source(
    source: *const sift_abi::PgNode,
    table: u64,
    snapshot: u64,
) -> Result<u64, SiftError> {
    native::explain(1, source.cast_mut(), table, snapshot, 0)
}
#[inline]
pub(super) fn close_source(
    source: *const sift_abi::PgNode,
    table: u64,
    lock: u64,
) -> Result<u64, SiftError> {
    native::explain(2, source.cast_mut(), table, lock, 0)
}
#[inline]
pub(super) fn sip_budget() -> Result<u64, SiftError> {
    native::explain(3, 0, 0, 0, 0)
}
#[inline]
pub(super) fn init_table(
    input: *const sift_abi::PgNode,
    table: *const sift_abi::PgNode,
) -> Result<u64, SiftError> {
    native::visibility(
        4,
        0,
        input.cast_mut(),
        table.cast_mut(),
        ptr::null_mut(),
        ptr::null_mut(),
        ptr::null_mut(),
        0,
        0,
        ptr::null_mut(),
    )
}
#[inline]
pub(super) fn change_params(
    child: *const sift_abi::PgNode,
    changed: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    native::visibility(
        4,
        7,
        child.cast_mut(),
        changed,
        ptr::null_mut(),
        ptr::null_mut(),
        ptr::null_mut(),
        0,
        0,
        ptr::null_mut(),
    )
}
#[inline]
pub(super) fn rescan(child: *const sift_abi::PgNode) -> Result<u64, SiftError> {
    native::visibility(
        4,
        8,
        child.cast_mut(),
        ptr::null_mut(),
        ptr::null_mut(),
        ptr::null_mut(),
        ptr::null_mut(),
        0,
        0,
        ptr::null_mut(),
    )
}
#[inline]
pub(super) fn array_length(array: u64) -> Result<u64, SiftError> {
    native::join_path(14, array, 0, 0, 0, 0, 0, 0, 0)
}
#[inline]
pub(super) fn append_restriction(
    relation: *const sift_abi::PgNode,
    clause: *const sift_abi::PgNode,
) -> Result<u64, SiftError> {
    native::make(
        8,
        9,
        relation.cast_mut(),
        clause.cast_mut(),
        0,
        0,
        ptr::null_mut(),
        0,
        ptr::null_mut(),
    )
}
#[inline]
pub(super) fn subquery_path(
    relation: *const sift_abi::PgNode,
    path: *const sift_abi::PgNode,
    total: f64,
) -> Result<u64, SiftError> {
    native::make(
        8,
        7,
        relation.cast_mut(),
        path.cast_mut(),
        total.to_bits(),
        0,
        ptr::null_mut(),
        0,
        ptr::null_mut(),
    )
}
#[inline]
pub(super) fn register_lateral(
    root: *const sift_abi::HostPlannerInfo,
    parent: u64,
    plan: *const sift_abi::PgNode,
) -> Result<u64, SiftError> {
    native::upper(7, root.cast_mut(), parent, plan.cast_mut(), 0, 0, 0, 0)
}
#[inline]
pub(super) fn parameter_count(params: *const sift_abi::PgNode) -> Result<u64, SiftError> {
    native::unpack(9, params.cast_mut(), ptr::null_mut(), 0)
}
#[inline]
pub(super) fn set_attribute(var: *const sift_abi::PgNode, attno: u64) -> Result<u64, SiftError> {
    native::var_att(var as *mut _, attno)
}
#[inline]
pub(super) fn replace_int(list: *const PgList, index: u64, value: u64) -> Result<u64, SiftError> {
    native::set_int(list as *mut _, index, value)
}
#[inline]
pub(super) fn compare_costs(
    left: *const sift_abi::PgNode,
    right: *const sift_abi::PgNode,
) -> Result<u64, SiftError> {
    native::join_path(5, left.cast_mut(), right.cast_mut(), 0, 0, 0, 0, 0, 0)
}
#[inline]
pub(super) fn copy_permissions(
    root: *const sift_abi::HostPlannerInfo,
    rte: *const sift_abi::PgNode,
) -> Result<u64, SiftError> {
    native::join_path(8, root.cast_mut(), rte.cast_mut(), 0, 0, 0, 0, 0, 0)
}
#[inline]
pub(super) fn set_subroot(
    relation: *const sift_abi::PgNode,
    root: *const sift_abi::HostPlannerInfo,
) -> Result<u64, SiftError> {
    native::join_path(13, relation.cast_mut(), root.cast_mut(), 0, 0, 0, 0, 0, 0)
}
#[inline]
pub(super) fn init_plan(
    root: *const sift_abi::HostPlannerInfo,
    subroot: u64,
    param: *const sift_abi::PgNode,
) -> Result<u64, SiftError> {
    native::join_path(
        11,
        root.cast_mut(),
        subroot,
        param.cast_mut(),
        0,
        0,
        0,
        0,
        0,
    )
}
#[inline]
pub(super) fn index_relation(oid: u32) -> Result<u64, SiftError> {
    native::relation(7, u64::from(oid), 0)
}
#[inline]
pub(super) fn chunk_context(glob: u64) -> Result<u64, SiftError> {
    native::upper(31, glob, 0, 0, 0, 0, 0, 0)
}
#[inline]
pub(super) fn columns_read(spec: *const sift_abi::PgNode) -> Result<u64, SiftError> {
    native::scan_cost(6, spec.cast_mut(), ptr::null_mut(), 0, 0, 0, 0)
}
#[inline]
pub(super) fn init_index(
    input: *const sift_abi::PgNode,
    index: *const sift_abi::PgNode,
) -> Result<u64, SiftError> {
    native::visibility(
        4,
        1,
        input.cast_mut(),
        index.cast_mut(),
        ptr::null_mut(),
        ptr::null_mut(),
        ptr::null_mut(),
        0,
        0,
        ptr::null_mut(),
    )
}
#[inline]
pub(super) fn predicate_lock(
    heap: *const sift_abi::PgNode,
    snapshot: *const sift_abi::HostSnap,
) -> Result<u64, SiftError> {
    native::visibility(
        4,
        6,
        heap.cast_mut(),
        (snapshot.cast_mut()).cast(),
        ptr::null_mut(),
        ptr::null_mut(),
        ptr::null_mut(),
        0,
        0,
        ptr::null_mut(),
    )
}
#[inline]
pub(super) fn integer_key(oid: u32, datum: u64) -> Result<u64, SiftError> {
    native::int_key(u64::from(oid), datum)
}
#[inline]
pub(super) fn add_var(
    input: *const sift_abi::PgNode,
    var: *const sift_abi::PgNode,
) -> Result<u64, SiftError> {
    native::bind(
        0,
        input.cast_mut(),
        var.cast_mut(),
        0,
        0,
        ptr::null_mut(),
        ptr::null_mut(),
    )
}
#[inline]
pub(super) fn implied_equalities(
    root: u64,
    join: u64,
    outer: u64,
    inner: u64,
) -> Result<u64, SiftError> {
    native::upper(32, root, join, outer, inner, 0, 0, 0)
}
#[inline]
pub(super) fn reset_tuple(context: *const sift_abi::PgNode) -> Result<u64, SiftError> {
    native::slot(
        5,
        context.cast_mut(),
        0,
        ptr::null_mut(),
        ptr::null_mut(),
        0,
    )
}
#[inline]
pub(super) fn end_scan(
    slot: *const sift_abi::HostSlot,
    scan: *const sift_abi::PgNode,
) -> Result<u64, SiftError> {
    native::slot(
        6,
        (slot.cast_mut()).cast(),
        scan.cast_mut(),
        ptr::null_mut(),
        ptr::null_mut(),
        0,
    )
}
#[inline]
pub(super) fn set_scan(
    node: *mut sift_abi::PgNode,
    state: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    native::custom_state(node, 1, state)
}
#[inline]
pub(super) fn disown(owner: *const sift_abi::PgNode) -> Result<u64, SiftError> {
    native::owned(owner.cast_mut(), ptr::null_mut(), ptr::null_mut(), 1)
}
#[inline]
pub(super) fn rescan_custom(node: *const sift_abi::PgNode) -> Result<u64, SiftError> {
    native::custom_state(node.cast_mut(), 6, ptr::null_mut())
}
#[inline]
pub(super) fn explain_lookup(
    explain: *const sift_abi::PgExplainState,
    oid: u32,
) -> Result<u64, SiftError> {
    native::explain(6, explain.cast_mut(), 1, u64::from(oid), 0)
}
#[inline]
pub(super) fn explain_keys(explain: *const sift_abi::PgExplainState) -> Result<u64, SiftError> {
    native::explain(6, explain.cast_mut(), 2, 0, 0)
}
#[inline]
pub(super) fn explain_fetches(
    explain: *const sift_abi::PgExplainState,
    count: u64,
) -> Result<u64, SiftError> {
    native::explain(6, explain.cast_mut(), 3, count, 0)
}
#[inline]
pub(super) fn string_hash(node: *const sift_abi::PgNode) -> Result<u64, SiftError> {
    native::hash(node as *mut _)
}
#[inline]
pub(super) fn append_rte(
    root: *const sift_abi::HostPlannerInfo,
    rte: *const sift_abi::PgNode,
) -> Result<u64, SiftError> {
    native::make(
        8,
        4,
        root.cast_mut(),
        rte.cast_mut(),
        0,
        0,
        ptr::null_mut(),
        0,
        ptr::null_mut(),
    )
}
#[inline]
pub(super) fn restriction_flags(
    clause: *const sift_abi::PgNode,
    pushed: u64,
    pseudo: u64,
) -> Result<u64, SiftError> {
    native::make(
        8,
        10,
        clause.cast_mut(),
        pushed,
        pseudo,
        0,
        ptr::null_mut(),
        0,
        ptr::null_mut(),
    )
}
#[inline]
pub(super) fn default_family(oid: u32) -> Result<u64, SiftError> {
    native::family(u64::from(oid))
}
#[inline]
pub(super) fn count_scan(index: *const sift_abi::PgNode) -> Result<u64, SiftError> {
    native::close(6, index.cast_mut(), 0)
}
#[inline]
pub(super) fn closing_dimension(shape: *const sift_abi::PgNode) -> Result<u64, SiftError> {
    native::upper(10, shape.cast_mut(), 0, 0, 0, 0, 0, 0)
}
#[inline]
pub(super) fn parallel_workers(
    relation: *const sift_abi::PgNode,
    pages: u64,
) -> Result<u64, SiftError> {
    native::worker_count(relation as *mut _, pages)
}
pub(super) fn append_named_target(
    tlist: *mut sift_abi::PgNode,
    expr: *mut sift_abi::PgNode,
    name: &str,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    native::upper_ptr(
        17,
        tlist,
        expr,
        name.as_ptr().cast_mut().cast::<sift_abi::PgNode>(),
        0,
        0,
        0,
        0,
    )
}
pub(super) fn node_parts(kind: u64, node: *mut sift_abi::PgNode) -> Result<[u64; 8], SiftError> {
    let none = core::ptr::null_mut();
    native::make_raw(kind, node, 0, 0, 0, 0, none, 0, none)
}
