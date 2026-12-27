use super::native;
use core::ffi::c_void;
use sift_host::SiftError;

#[inline]
pub(super) fn pull_vars(node: u64) -> Result<u64, SiftError> {
    native::vars(node as *mut _)
}
#[inline]
pub(super) fn current_context() -> Result<u64, SiftError> {
    native::current()
}
#[inline]
pub(super) fn check_stack() -> Result<u64, SiftError> {
    native::expression(0, 4, 0)
}
#[inline]
pub(super) fn list_pair(first: *const c_void, second: *const c_void) -> Result<u64, SiftError> {
    native::expression(first as usize as u64, 13, second as usize as u64)
}
#[inline]
pub(super) fn function_collation(expr: u64) -> Result<u64, SiftError> {
    native::expression(expr, 18, 0)
}
#[inline]
pub(super) fn security_quals(rte: *const c_void) -> Result<u64, SiftError> {
    native::expression(rte as usize as u64, 16, 0)
}
#[inline]
pub(super) fn bitmap_subset(left: u64, right: u64) -> Result<u64, SiftError> {
    native::expression(left, 7, right)
}
#[inline]
pub(super) fn nulling_rels(var: u64) -> Result<u64, SiftError> {
    native::nulling_rels(var)
}
#[inline]
pub(super) fn examine_rtes() -> Result<u64, SiftError> {
    native::examine_rtes()
}
#[inline]
pub(super) fn skip_subqueries() -> Result<u64, SiftError> {
    native::skip_subqueries()
}
#[inline]
pub(super) fn levels_up(node: u64) -> Result<u64, SiftError> {
    native::levels_up(node)
}
#[inline]
pub(super) fn alias_name(rte: *const c_void) -> Result<u64, SiftError> {
    native::rte_alias(rte as usize as u64).map(|p| p as u64)
}
#[inline]
pub(super) fn localize_var(var: *const c_void) -> Result<u64, SiftError> {
    native::rebase_var(var as usize as u64)
}
#[inline]
pub(super) fn skip_aliases() -> Result<u64, SiftError> {
    native::skip_join_aliases()
}
#[inline]
pub(super) fn change_vars(node: *const c_void, old: u64, new: u64) -> Result<u64, SiftError> {
    native::change(node as usize as u64, 0, old, new)
}
#[inline]
pub(super) fn append_unique(list: u64, item: u64) -> Result<u64, SiftError> {
    native::change(list, 7, item, 0)
}
#[inline]
pub(super) fn singleton_member(bitmap: u64) -> Result<u64, SiftError> {
    native::change(bitmap, 4, 0, 0)
}
#[inline]
pub(super) fn append_qual(plan: *const c_void, expr: *const c_void) -> Result<u64, SiftError> {
    native::state(plan as usize as u64, 5, expr as usize as u64, 0, 0)
}
#[inline]
pub(super) fn nullif_args(expr: u64) -> Result<u64, SiftError> {
    native::state(expr, 7, 0, 0, 0)
}
#[inline]
pub(super) fn delete_first(list: *const sift_abi::PgList) -> Result<u64, SiftError> {
    native::pop(list as *mut _)
}
#[inline]
pub(super) fn copy_bitmap(bitmap: u64) -> Result<u64, SiftError> {
    native::operand(12, bitmap, 0, 0, core::ptr::null_mut())
}
#[inline]
pub(super) fn not_arg(expr: u64) -> Result<u64, SiftError> {
    native::operand(13, expr, 0, 0, core::ptr::null_mut())
}
#[inline]
pub(super) fn add_members(left: u64, right: u64) -> Result<u64, SiftError> {
    native::operand(9, left, right, 0, core::ptr::null_mut())
}
#[inline]
pub(super) fn difference(left: u64, right: u64) -> Result<u64, SiftError> {
    native::operand(11, left, right, 0, core::ptr::null_mut())
}
#[inline]
pub(super) fn build_superset(callback: u64, have: u64, context: u64) -> Result<u64, SiftError> {
    native::superset(callback, have as *mut _, context as *mut _)
}
#[inline]
pub(super) fn attribute_name(desc: u64, index: u64) -> Result<u64, SiftError> {
    native::attname(desc as *mut _, index)
}
#[inline]
pub(super) fn relation_kind(oid: u64) -> Result<u64, SiftError> {
    native::relkind(oid)
}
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
pub(super) fn attributes(oid: u32, buffer: *const c_void, capacity: u64) -> Result<u64, SiftError> {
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
pub(super) fn check_user(permissions: *const c_void, rte: *const c_void) -> Result<u64, SiftError> {
    native::rls(1, permissions as usize as u64, rte as usize as u64)
}
#[inline]
pub(super) fn row_security(relation: u64, owner: u64) -> Result<u64, SiftError> {
    native::rls(0, relation, owner)
}
#[inline]
pub(super) fn operator_function(operator: u64) -> Result<u64, SiftError> {
    native::opcode(operator)
}
#[inline]
pub(super) fn family_member(
    family: u64,
    left: u64,
    right: u64,
    strategy: u64,
) -> Result<u64, SiftError> {
    native::opfamily_member(family, left, right, strategy)
}
#[inline]
pub(super) fn access_method(oid: u64) -> Result<u64, SiftError> {
    native::relation(9, oid, 0)
}
#[inline]
pub(super) fn close_relation(relation: *const c_void) -> Result<u64, SiftError> {
    native::relation(1, relation as usize as u64, 0)
}
#[inline]
pub(super) fn check_constraints(rte: u64) -> Result<u64, SiftError> {
    native::relation(16, rte, 0)
}
#[inline]
pub(super) fn unlock_relation(relation: *const c_void, lock: u64) -> Result<u64, SiftError> {
    native::relation(13, relation as usize as u64, lock)
}
#[inline]
pub(super) fn path_cost(path: *const c_void, startup: f64, total: f64) -> Result<u64, SiftError> {
    native::set_cost(path as *mut _, startup.to_bits(), total.to_bits())
}
#[inline]
pub(super) fn fetch_rte(root: u64, index: u64) -> Result<u64, SiftError> {
    native::rte(root as *mut _, index)
}
#[inline]
pub(super) fn memoize_rls(
    root: *const sift_abi::HostPlannerInfo,
    callback: u64,
) -> Result<u64, SiftError> {
    native::callback(root as usize as u64, callback)
}
#[inline]
pub(super) fn set_rows(relation: *const c_void, rows: f64) -> Result<u64, SiftError> {
    native::join_path(
        12,
        relation as usize as u64,
        rows.to_bits(),
        0,
        0,
        0,
        0,
        0,
        0,
    )
}
#[inline]
pub(super) fn plan_subquery(root: u64, query: u64, alias: u64) -> Result<u64, SiftError> {
    native::join_path(9, root, query, alias, 0, 0, 0, 0, 0)
}
#[inline]
pub(super) fn member_column(
    input: u64,
    attno: u64,
    column: *const c_void,
) -> Result<u64, SiftError> {
    native::json(5, input, attno, column as usize as u64, 0, 0, 0)
}
#[inline]
pub(super) fn virtual_column(
    attno: u64,
    kind: u64,
    oid: u32,
    index: u64,
    column: *const c_void,
) -> Result<u64, SiftError> {
    native::json(
        6,
        attno,
        kind,
        u64::from(oid),
        index,
        column as usize as u64,
        0,
    )
}
#[inline]
pub(super) fn add_target(
    targets: *const c_void,
    expr: *const c_void,
    name: u64,
) -> Result<u64, SiftError> {
    native::upper(
        17,
        targets as usize as u64,
        expr as usize as u64,
        name,
        0,
        0,
        0,
        0,
    )
}
#[inline]
pub(super) fn add_column(target: *const c_void, column: *const c_void) -> Result<u64, SiftError> {
    native::upper(
        5,
        1,
        target as usize as u64,
        column as usize as u64,
        0,
        0,
        0,
        0,
    )
}
#[inline]
pub(super) fn cost_target(
    root: *const sift_abi::HostPlannerInfo,
    target: *const c_void,
) -> Result<u64, SiftError> {
    native::upper(
        5,
        3,
        root as usize as u64,
        target as usize as u64,
        0,
        0,
        0,
        0,
    )
}
#[inline]
pub(super) fn expression_role(shape: *const c_void, expr: *const c_void) -> Result<u64, SiftError> {
    native::upper(
        9,
        shape as usize as u64,
        expr as usize as u64,
        0,
        0,
        0,
        0,
        0,
    )
}
#[inline]
pub(super) fn collect_queries(query: u64) -> Result<u64, SiftError> {
    native::upper(1, query, 0, 0, 0, 0, 0, 0)
}
#[inline]
pub(super) fn join_role(shape: u64, var: u64) -> Result<u64, SiftError> {
    native::upper(8, shape, var, 0, 0, 0, 0, 0)
}
#[inline]
pub(super) fn report(kind: u64, category: u64, message: u64) -> Result<u64, SiftError> {
    native::upper(6, kind, category, message, 0, 0, 0, 0)
}
#[inline]
pub(super) fn add_new_column(
    target: *const c_void,
    column: *const c_void,
) -> Result<u64, SiftError> {
    native::upper(
        5,
        2,
        target as usize as u64,
        column as usize as u64,
        0,
        0,
        0,
        0,
    )
}
#[inline]
pub(super) fn constant_value(node: u64) -> Result<u64, SiftError> {
    native::const_value(node as *mut _)
}
#[inline]
pub(super) fn json_flags(node: *const c_void) -> Result<u64, SiftError> {
    native::literal(node as *mut _, 4, 0)
}
#[inline]
pub(super) fn json_args(
    node: *const c_void,
    left: *const c_void,
    right: *const c_void,
) -> Result<u64, SiftError> {
    native::jsonpath(3, node as usize as u64, left as *mut _, right as *mut _)
}
#[inline]
pub(super) fn json_arg(node: *const c_void, arg: *const c_void) -> Result<u64, SiftError> {
    native::jsonpath(
        2,
        node as usize as u64,
        arg as *mut _,
        core::ptr::null_mut(),
    )
}
#[inline]
pub(super) fn free(pointer: *const c_void) -> Result<u64, SiftError> {
    native::free(pointer as *mut _)
}
#[inline]
pub(super) fn delete_context(context: *const c_void) -> Result<u64, SiftError> {
    native::reset(3, context as usize as u64, 0)
}
#[inline]
pub(super) fn reset_context(context: *const c_void) -> Result<u64, SiftError> {
    native::reset(2, context as usize as u64, 0)
}
#[inline]
pub(super) fn unpack_derive(
    spec: *const c_void,
    values: *const c_void,
    index: u64,
) -> Result<u64, SiftError> {
    native::unpack(1, spec as usize as u64, values as usize as u64, index)
}
#[inline]
pub(super) fn unpack_prune(values: *const c_void, spec: *const c_void) -> Result<u64, SiftError> {
    native::unpack(3, values as usize as u64, spec as usize as u64, 0)
}
#[inline]
pub(super) fn bind_params(spec: *const c_void, params: *const c_void) -> Result<u64, SiftError> {
    native::unpack(8, spec as usize as u64, params as usize as u64, 0)
}
#[inline]
pub(super) fn bind_input(
    input: *const c_void,
    estate: *const sift_abi::PgExecutorState,
) -> Result<u64, SiftError> {
    native::bind(
        3,
        input as usize as u64,
        estate as usize as u64,
        0,
        0,
        0,
        core::ptr::null_mut(),
    )
}
#[inline]
pub(super) fn close_index(index: *const c_void, lock: u64) -> Result<u64, SiftError> {
    native::close(3, index as usize as u64, lock)
}
#[inline]
pub(super) fn close_table(relation: *const c_void, lock: u64) -> Result<u64, SiftError> {
    native::close(1, relation as usize as u64, lock)
}
#[inline]
pub(super) fn enter_source(
    source: *const c_void,
    table: u64,
    snapshot: u64,
) -> Result<u64, SiftError> {
    native::explain(1, source as usize as u64, table, snapshot, 0)
}
#[inline]
pub(super) fn close_source(source: *const c_void, table: u64, lock: u64) -> Result<u64, SiftError> {
    native::explain(2, source as usize as u64, table, lock, 0)
}
#[inline]
pub(super) fn sip_budget() -> Result<u64, SiftError> {
    native::explain(3, 0, 0, 0, 0)
}
#[inline]
pub(super) fn init_table(input: *const c_void, table: *const c_void) -> Result<u64, SiftError> {
    native::visibility(
        4,
        0,
        input as usize as u64,
        table as usize as u64,
        0,
        0,
        0,
        0,
        0,
        core::ptr::null_mut(),
    )
}
#[inline]
pub(super) fn change_params(child: *const c_void, changed: u64) -> Result<u64, SiftError> {
    native::visibility(
        4,
        7,
        child as usize as u64,
        changed,
        0,
        0,
        0,
        0,
        0,
        core::ptr::null_mut(),
    )
}
#[inline]
pub(super) fn rescan(child: *const c_void) -> Result<u64, SiftError> {
    native::visibility(
        4,
        8,
        child as usize as u64,
        0,
        0,
        0,
        0,
        0,
        0,
        core::ptr::null_mut(),
    )
}
#[inline]
pub(super) fn array_length(array: u64) -> Result<u64, SiftError> {
    native::join_path(14, array, 0, 0, 0, 0, 0, 0, 0)
}
#[inline]
pub(super) fn append_restriction(
    relation: *const c_void,
    clause: *const c_void,
) -> Result<u64, SiftError> {
    native::make(
        8,
        9,
        relation as usize as u64,
        clause as usize as u64,
        0,
        0,
        0,
        0,
        0,
    )
}
#[inline]
pub(super) fn subquery_path(
    relation: *const c_void,
    path: *const c_void,
    total: f64,
) -> Result<u64, SiftError> {
    native::make(
        8,
        7,
        relation as usize as u64,
        path as usize as u64,
        total.to_bits(),
        0,
        0,
        0,
        0,
    )
}
#[inline]
pub(super) fn register_lateral(
    root: *const sift_abi::HostPlannerInfo,
    parent: u64,
    plan: *const c_void,
) -> Result<u64, SiftError> {
    native::upper(
        7,
        root as usize as u64,
        parent,
        plan as usize as u64,
        0,
        0,
        0,
        0,
    )
}
#[inline]
pub(super) fn parameter_count(params: *const c_void) -> Result<u64, SiftError> {
    native::unpack(9, params as usize as u64, 0, 0)
}
#[inline]
pub(super) fn set_attribute(var: *const c_void, attno: u64) -> Result<u64, SiftError> {
    native::var_att(var as *mut _, attno)
}
#[inline]
pub(super) fn replace_int(
    list: *const sift_abi::PgList,
    index: u64,
    value: u64,
) -> Result<u64, SiftError> {
    native::set_int(list as *mut _, index, value)
}
#[inline]
pub(super) fn compare_costs(left: *const c_void, right: *const c_void) -> Result<u64, SiftError> {
    native::join_path(
        5,
        left as usize as u64,
        right as usize as u64,
        0,
        0,
        0,
        0,
        0,
        0,
    )
}
#[inline]
pub(super) fn copy_permissions(
    root: *const sift_abi::HostPlannerInfo,
    rte: *const c_void,
) -> Result<u64, SiftError> {
    native::join_path(
        8,
        root as usize as u64,
        rte as usize as u64,
        0,
        0,
        0,
        0,
        0,
        0,
    )
}
#[inline]
pub(super) fn set_subroot(
    relation: *const c_void,
    root: *const sift_abi::HostPlannerInfo,
) -> Result<u64, SiftError> {
    native::join_path(
        13,
        relation as usize as u64,
        root as usize as u64,
        0,
        0,
        0,
        0,
        0,
        0,
    )
}
#[inline]
pub(super) fn init_plan(
    root: *const sift_abi::HostPlannerInfo,
    subroot: u64,
    param: *const c_void,
) -> Result<u64, SiftError> {
    native::join_path(
        11,
        root as usize as u64,
        subroot,
        param as usize as u64,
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
pub(super) fn columns_read(spec: *const c_void) -> Result<u64, SiftError> {
    native::scan_cost(6, spec as usize as u64, 0, 0, 0, 0, 0)
}
#[inline]
pub(super) fn init_index(input: *const c_void, index: *const c_void) -> Result<u64, SiftError> {
    native::visibility(
        4,
        1,
        input as usize as u64,
        index as usize as u64,
        0,
        0,
        0,
        0,
        0,
        core::ptr::null_mut(),
    )
}
#[inline]
pub(super) fn predicate_lock(
    heap: *const c_void,
    snapshot: *const sift_abi::HostSnap,
) -> Result<u64, SiftError> {
    native::visibility(
        4,
        6,
        heap as usize as u64,
        snapshot as usize as u64,
        0,
        0,
        0,
        0,
        0,
        core::ptr::null_mut(),
    )
}
#[inline]
pub(super) fn integer_key(oid: u32, datum: u64) -> Result<u64, SiftError> {
    native::int_key(u64::from(oid), datum)
}
#[inline]
pub(super) fn add_var(input: *const c_void, var: *const c_void) -> Result<u64, SiftError> {
    native::bind(
        0,
        input as usize as u64,
        var as usize as u64,
        0,
        0,
        0,
        core::ptr::null_mut(),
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
pub(super) fn reset_tuple(context: *const c_void) -> Result<u64, SiftError> {
    native::slot(5, context as usize as u64, 0, 0, core::ptr::null_mut(), 0)
}
#[inline]
pub(super) fn end_scan(
    slot: *const sift_abi::HostSlot,
    scan: *const c_void,
) -> Result<u64, SiftError> {
    native::slot(
        6,
        slot as usize as u64,
        scan as usize as u64,
        0,
        core::ptr::null_mut(),
        0,
    )
}
#[inline]
pub(super) fn set_scan(node: u64, state: u64) -> Result<u64, SiftError> {
    native::custom_state(node, 1, state as *mut _)
}
#[inline]
pub(super) fn disown(owner: *const c_void) -> Result<u64, SiftError> {
    native::owned(owner as usize as u64, core::ptr::null_mut(), 0, 1)
}
#[inline]
pub(super) fn rescan_custom(node: *const c_void) -> Result<u64, SiftError> {
    native::custom_state(node as usize as u64, 6, core::ptr::null_mut())
}
#[inline]
pub(super) fn explain_lookup(
    explain: *const sift_abi::PgExplainState,
    oid: u32,
) -> Result<u64, SiftError> {
    native::explain(6, explain as usize as u64, 1, u64::from(oid), 0)
}
#[inline]
pub(super) fn explain_keys(explain: *const sift_abi::PgExplainState) -> Result<u64, SiftError> {
    native::explain(6, explain as usize as u64, 2, 0, 0)
}
#[inline]
pub(super) fn explain_fetches(
    explain: *const sift_abi::PgExplainState,
    count: u64,
) -> Result<u64, SiftError> {
    native::explain(6, explain as usize as u64, 3, count, 0)
}
#[inline]
pub(super) fn string_hash(node: *const c_void) -> Result<u64, SiftError> {
    native::hash(node as *mut _)
}
#[inline]
pub(super) fn append_rte(
    root: *const sift_abi::HostPlannerInfo,
    rte: *const c_void,
) -> Result<u64, SiftError> {
    native::make(
        8,
        4,
        root as usize as u64,
        rte as usize as u64,
        0,
        0,
        0,
        0,
        0,
    )
}
#[inline]
pub(super) fn restriction_flags(
    clause: *const c_void,
    pushed: u64,
    pseudo: u64,
) -> Result<u64, SiftError> {
    native::make(8, 10, clause as usize as u64, pushed, pseudo, 0, 0, 0, 0)
}
#[inline]
pub(super) fn default_family(oid: u32) -> Result<u64, SiftError> {
    native::family(u64::from(oid))
}
#[inline]
pub(super) fn count_scan(index: *const c_void) -> Result<u64, SiftError> {
    native::close(6, index as usize as u64, 0)
}
#[inline]
pub(super) fn closing_dimension(shape: *const c_void) -> Result<u64, SiftError> {
    native::upper(10, shape as usize as u64, 0, 0, 0, 0, 0, 0)
}
#[inline]
pub(super) fn parallel_workers(relation: *const c_void, pages: u64) -> Result<u64, SiftError> {
    native::worker_count(relation as *mut _, pages)
}
