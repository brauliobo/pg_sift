use super::native;
use core::ptr;
pub(super) use native::current as current_context;
pub(super) use native::relkind as relation_kind;
pub(super) use native::skip_join_aliases as skip_aliases;
pub(super) use native::{examine_rtes, levels_up, nulling_rels, skip_subqueries};
pub(super) use native::{opcode as operator_function, opfamily_member as family_member};
use sift_abi::PgList;
use sift_host::SiftError;
pub(super) fn node_parts(kind: u64, node: *mut sift_abi::PgNode) -> Result<[u64; 8], SiftError> {
    let none = core::ptr::null_mut();
    native::make_raw(kind, node, 0, 0, 0, 0, none, 0, none)
}

macro_rules! ile_leaves {
    ($($name:ident($($arg:ident: $ty:ty),*) -> $ret:ty => $body:expr;)*) => {$(
        #[inline] pub(super) fn $name($($arg: $ty),*) -> $ret { $body }
    )*};
}
ile_leaves! {
    pull_vars(node: *mut sift_abi::PgNode) -> Result<u64, SiftError> => native::vars(node);
    check_stack() -> Result<u64, SiftError> => native::expression(ptr::null_mut(), 4, 0);
    list_pair(first: *const sift_abi::PgNode, second: *const sift_abi::PgNode) -> Result<u64, SiftError> => native::expression(first.cast_mut(), 13, second.cast_mut());
    function_collation(expr: *mut sift_abi::PgNode) -> Result<u64, SiftError> => native::expression(expr, 18, 0);
    security_quals(rte: *const sift_abi::PgNode) -> Result<u64, SiftError> => native::expression(rte.cast_mut(), 16, 0);
    bitmap_subset(left: *mut sift_abi::PgNode, right: u64) -> Result<u64, SiftError> => native::expression(left, 7, right);
    localize_var(var: *const sift_abi::PgNode) -> Result<u64, SiftError> => native::rebase_var((var.cast_mut()) as usize as u64);
    change_vars(node: *const sift_abi::PgNode, old: u64, new: u64) -> Result<u64, SiftError> => native::change(node.cast_mut(), 0, old, new);
    append_unique(list: u64, item: u64) -> Result<u64, SiftError> => native::change(list, 7, item, 0);
    singleton_member(bitmap: *mut sift_abi::PgNode) -> Result<u64, SiftError> => native::change(bitmap, 4, 0, 0);
    append_qual(plan: *const sift_abi::PgNode, expr: *const sift_abi::PgNode) -> Result<u64, SiftError> => native::state(plan.cast_mut(), 5, expr.cast_mut(), ptr::null_mut(), 0);
    nullif_args(expr: *mut sift_abi::PgNode) -> Result<u64, SiftError> => native::state(expr, 7, 0, ptr::null_mut(), 0);
    delete_first(list: *const PgList) -> Result<u64, SiftError> => native::pop(list as *mut _);
    copy_bitmap(bitmap: u64) -> Result<u64, SiftError> => native::operand(12, bitmap, 0, 0, ptr::null_mut());
    not_arg(expr: u64) -> Result<u64, SiftError> => native::operand(13, expr, 0, 0, ptr::null_mut());
    add_members(left: u64, right: u64) -> Result<u64, SiftError> => native::operand(9, left, right, 0, ptr::null_mut());
    difference(left: u64, right: u64) -> Result<u64, SiftError> => native::operand(11, left, right, 0, ptr::null_mut());
    build_superset(callback: u64, have: *mut sift_abi::PgNode, context: *mut sift_abi::PgNode) -> Result<u64, SiftError> => native::superset(callback, have, context);
    attribute_name(desc: *mut sift_abi::PgNode, index: u64) -> Result<*mut sift_abi::PgNode, SiftError> => native::attname(desc, index);
    average_width(oid: u32, attno: u64) -> Result<u64, SiftError> => native::width(u64::from(oid), attno);
    deterministic(collation: u64) -> Result<u64, SiftError> => native::guc(2, collation);
    type_kind(oid: u32) -> Result<u64, SiftError> => native::type_info(0, u64::from(oid));
    range_subtype(oid: u32) -> Result<u64, SiftError> => native::type_info(1, u64::from(oid));
    base_type(oid: u32) -> Result<u64, SiftError> => native::type_info(8, u64::from(oid));
    multirange_range(oid: u32) -> Result<u64, SiftError> => native::type_info(2, u64::from(oid));
    subscript_handler(oid: u64) -> Result<u64, SiftError> => native::type_info(6, oid);
    attributes(oid: u32, buffer: *const sift_abi::PgNode, capacity: u64) -> Result<u64, SiftError> => native::record_types(u64::from(oid), buffer as *mut _, capacity);
    family_proc(family: u64, left: u64, right: u64, proc_id: u64) -> Result<u64, SiftError> => native::operators(4, family, left, right, proc_id);
    volatility(function: u32) -> Result<u64, SiftError> => native::catalog_check(4, u64::from(function));
    row_security(relation: u64, owner: u64) -> Result<u64, SiftError> => native::rls(0, relation, owner);
    access_method(oid: u64) -> Result<u64, SiftError> => native::relation(9, oid, 0);
    close_relation(relation: *const sift_abi::PgNode) -> Result<u64, SiftError> => native::relation(1, relation.cast_mut(), 0);
    check_constraints(rte: u64) -> Result<u64, SiftError> => native::relation(16, rte, 0);
    unlock_relation(relation: *const sift_abi::PgNode, lock: u64) -> Result<u64, SiftError> => native::relation(13, relation.cast_mut(), lock);
    fetch_rte(root: *mut sift_abi::PgNode, index: u64) -> Result<u64, SiftError> => native::rte(root, index);
    member_column(input: *mut sift_abi::PgNode, attno: u64, column: *const sift_abi::PgNode) -> Result<u64, SiftError> => native::json(5, input, attno, column.cast_mut(), 0, 0, 0);
    virtual_column(attno: u64, kind: u64, oid: u32, index: u64, column: *const sift_abi::PgNode) -> Result<u64, SiftError> => native::json(6, attno, kind, u64::from(oid), index, column.cast_mut(), 0);
    constant_value(node: *mut sift_abi::PgNode) -> Result<u64, SiftError> => native::const_value(node);
    json_flags(node: *const sift_abi::PgNode) -> Result<u64, SiftError> => native::literal(node as *mut _, 4, 0);
    json_args(node: *const sift_abi::PgNode, left: *const sift_abi::PgNode, right: *const sift_abi::PgNode) -> Result<u64, SiftError> => native::jsonpath(3, node.cast_mut(), left as *mut _, right as *mut _);
    json_arg(node: *const sift_abi::PgNode, arg: *const sift_abi::PgNode) -> Result<u64, SiftError> => native::jsonpath(2, node.cast_mut(), arg as *mut _, ptr::null_mut());
    free(pointer: *const sift_abi::PgNode) -> Result<u64, SiftError> => native::free(pointer as *mut _);
    delete_context(context: *const sift_abi::PgNode) -> Result<u64, SiftError> => native::reset(3, context.cast_mut(), 0);
    reset_context(context: *const sift_abi::PgNode) -> Result<u64, SiftError> => native::reset(2, context.cast_mut(), 0);
    unpack_derive(spec: *const sift_abi::PgNode, values: *const sift_abi::PgNode, index: u64) -> Result<u64, SiftError> => native::unpack(1, spec.cast_mut(), values.cast_mut(), index);
    unpack_prune(values: *const sift_abi::PgNode, spec: *const sift_abi::PgNode) -> Result<u64, SiftError> => native::unpack(3, values.cast_mut(), spec.cast_mut(), 0);
    bind_params(spec: *const sift_abi::PgNode, params: *const sift_abi::PgNode) -> Result<u64, SiftError> => native::unpack(8, spec.cast_mut(), params.cast_mut(), 0);
    bind_input(input: *const sift_abi::PgNode, estate: *const sift_abi::PgExecutorState) -> Result<u64, SiftError> => native::bind( 3, input.cast_mut(), estate.cast_mut(), 0, 0, ptr::null_mut(), ptr::null_mut(), );
    close_index(index: *const sift_abi::PgNode, lock: u64) -> Result<u64, SiftError> => native::close(3, index.cast_mut(), lock);
    close_table(relation: *const sift_abi::PgNode, lock: u64) -> Result<u64, SiftError> => native::close(1, relation.cast_mut(), lock);
    enter_source(source: *const sift_abi::PgNode, table: u64, snapshot: u64) -> Result<u64, SiftError> => native::explain(1, source.cast_mut(), table, snapshot, 0);
    close_source(source: *const sift_abi::PgNode, table: u64, lock: u64) -> Result<u64, SiftError> => native::explain(2, source.cast_mut(), table, lock, 0);
    sip_budget() -> Result<u64, SiftError> => native::explain(3, 0, 0, 0, 0);
    init_table(input: *const sift_abi::PgNode, table: *const sift_abi::PgNode) -> Result<u64, SiftError> => native::visibility( 4, 0, input.cast_mut(), table.cast_mut(), ptr::null_mut(), ptr::null_mut(), ptr::null_mut(), 0, 0, ptr::null_mut(), );
    change_params(child: *const sift_abi::PgNode, changed: *mut sift_abi::PgNode) -> Result<u64, SiftError> => native::visibility( 4, 7, child.cast_mut(), changed, ptr::null_mut(), ptr::null_mut(), ptr::null_mut(), 0, 0, ptr::null_mut(), );
    rescan(child: *const sift_abi::PgNode) -> Result<u64, SiftError> => native::visibility( 4, 8, child.cast_mut(), ptr::null_mut(), ptr::null_mut(), ptr::null_mut(), ptr::null_mut(), 0, 0, ptr::null_mut(), );
    append_restriction(relation: *const sift_abi::PgNode, clause: *const sift_abi::PgNode) -> Result<u64, SiftError> => native::make( 8, 9, relation.cast_mut(), clause.cast_mut(), 0, 0, ptr::null_mut(), 0, ptr::null_mut(), );
    subquery_path(relation: *const sift_abi::PgNode, path: *const sift_abi::PgNode, total: f64) -> Result<u64, SiftError> => native::make( 8, 7, relation.cast_mut(), path.cast_mut(), total.to_bits(), 0, ptr::null_mut(), 0, ptr::null_mut(), );
    parameter_count(params: *const sift_abi::PgNode) -> Result<u64, SiftError> => native::unpack(9, params.cast_mut(), ptr::null_mut(), 0);
    set_attribute(var: *const sift_abi::PgNode, attno: u64) -> Result<u64, SiftError> => native::var_att(var as *mut _, attno);
    replace_int(list: *const PgList, index: u64, value: u64) -> Result<u64, SiftError> => native::set_int(list as *mut _, index, value);
    index_relation(oid: u32) -> Result<u64, SiftError> => native::relation(7, u64::from(oid), 0);
    init_index(input: *const sift_abi::PgNode, index: *const sift_abi::PgNode) -> Result<u64, SiftError> => native::visibility( 4, 1, input.cast_mut(), index.cast_mut(), ptr::null_mut(), ptr::null_mut(), ptr::null_mut(), 0, 0, ptr::null_mut(), );
    predicate_lock(heap: *const sift_abi::PgNode, snapshot: *const sift_abi::HostSnap) -> Result<u64, SiftError> => native::visibility( 4, 6, heap.cast_mut(), (snapshot.cast_mut()).cast(), ptr::null_mut(), ptr::null_mut(), ptr::null_mut(), 0, 0, ptr::null_mut(), );
    integer_key(oid: u32, datum: u64) -> Result<u64, SiftError> => native::int_key(u64::from(oid), datum);
    add_var(input: *const sift_abi::PgNode, var: *const sift_abi::PgNode) -> Result<u64, SiftError> => native::bind( 0, input.cast_mut(), var.cast_mut(), 0, 0, ptr::null_mut(), ptr::null_mut(), );
    reset_tuple(context: *const sift_abi::PgNode) -> Result<u64, SiftError> => native::slot( 5, context.cast_mut(), 0, ptr::null_mut(), ptr::null_mut(), 0, );
    end_scan(slot: *const sift_abi::HostSlot, scan: *const sift_abi::PgNode) -> Result<u64, SiftError> => native::slot( 6, (slot.cast_mut()).cast(), scan.cast_mut(), ptr::null_mut(), ptr::null_mut(), 0, );
    set_scan(node: *mut sift_abi::PgNode, state: *mut sift_abi::PgNode) -> Result<u64, SiftError> => native::custom_state(node, 1, state);
    disown(owner: *const sift_abi::PgNode) -> Result<u64, SiftError> => native::owned(owner.cast_mut(), ptr::null_mut(), ptr::null_mut(), 1);
    rescan_custom(node: *const sift_abi::PgNode) -> Result<u64, SiftError> => native::custom_state(node.cast_mut(), 6, ptr::null_mut());
    explain_lookup(explain: *const sift_abi::PgExplainState, oid: u32) -> Result<u64, SiftError> => native::explain(6, explain.cast_mut(), 1, u64::from(oid), 0);
    explain_keys(explain: *const sift_abi::PgExplainState) -> Result<u64, SiftError> => native::explain(6, explain.cast_mut(), 2, 0, 0);
    explain_fetches(explain: *const sift_abi::PgExplainState, count: u64) -> Result<u64, SiftError> => native::explain(6, explain.cast_mut(), 3, count, 0);
    string_hash(node: *const sift_abi::PgNode) -> Result<u64, SiftError> => native::hash(node as *mut _);
    append_rte(root: *const sift_abi::HostPlannerInfo, rte: *const sift_abi::PgNode) -> Result<u64, SiftError> => native::make( 8, 4, root.cast_mut(), rte.cast_mut(), 0, 0, ptr::null_mut(), 0, ptr::null_mut(), );
    restriction_flags(clause: *const sift_abi::PgNode, pushed: u64, pseudo: u64) -> Result<u64, SiftError> => native::make( 8, 10, clause.cast_mut(), pushed, pseudo, 0, ptr::null_mut(), 0, ptr::null_mut(), );
    default_family(oid: u32) -> Result<u64, SiftError> => native::family(u64::from(oid));
    count_scan(index: *const sift_abi::PgNode) -> Result<u64, SiftError> => native::close(6, index.cast_mut(), 0);
}
