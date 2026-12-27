use super::*;
unsafe extern "C" {

    pub(super) fn sift_ile_append(
        arg0: *mut c_void,
        arg1: *mut c_void,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ile_append_int(
        arg0: *mut c_void,
        arg1: u64,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ile_append_oid(
        arg0: *mut c_void,
        arg1: u64,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ile_concat(
        arg0: *mut c_void,
        arg1: *mut c_void,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ile_copy_list(
        arg0: *mut c_void,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ile_nth_int(arg0: *mut c_void, arg1: u64, out: *mut u64) -> SiftStatus;
    pub(super) fn sift_ile_set_int(
        arg0: *mut c_void,
        arg1: u64,
        arg2: u64,
        out: *mut u64,
    ) -> SiftStatus;
    pub(super) fn sift_ile_set_pointer(
        arg0: *mut c_void,
        arg1: u64,
        arg2: *mut c_void,
        out: *mut u64,
    ) -> SiftStatus;
    pub(super) fn sift_ile_int_list(
        arg0: *mut c_void,
        arg1: u64,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ile_list_ints(
        arg0: u64,
        arg1: *mut c_void,
        arg2: u64,
        out: *mut u64,
    ) -> SiftStatus;
    pub(super) fn sift_ile_var(
        arg0: u64,
        arg1: u64,
        arg2: u64,
        arg3: u64,
        arg4: u64,
        arg5: u64,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ile_constant(
        arg0: u64,
        arg1: u64,
        arg2: u64,
        arg3: u64,
        arg4: u64,
        arg5: u64,
        arg6: u64,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ile_string(
        arg0: *mut c_void,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ile_string_value(arg0: *mut c_void, out: *mut u64) -> SiftStatus;
    pub(super) fn sift_ile_var_att(arg0: *mut c_void, arg1: u64, out: *mut u64) -> SiftStatus;
    pub(super) fn sift_ile_plain_var(arg0: *mut c_void, out: *mut u64) -> SiftStatus;
    pub(super) fn sift_ile_partition(arg0: u64, arg1: u64, out: *mut u64) -> SiftStatus;
    pub(super) fn sift_ile_coercion(arg0: *mut c_void, out: *mut u64) -> SiftStatus;
    pub(super) fn sift_ile_restriction(arg0: *mut c_void, out: *mut u64) -> SiftStatus;
    pub(super) fn sift_ile_equivalence(arg0: *mut c_void, out: *mut u64) -> SiftStatus;
    pub(super) fn sift_ile_member(arg0: *mut c_void, out: *mut u64) -> SiftStatus;
    pub(super) fn sift_ile_join(arg0: *mut c_void, out: *mut u64) -> SiftStatus;
    pub(super) fn sift_ile_bitmap(
        arg0: u64,
        arg1: u64,
        arg2: u64,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ile_attributes(
        arg0: *mut c_void,
        arg1: u64,
        arg2: *mut c_void,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ile_vars(
        arg0: *mut c_void,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ile_varnos(
        arg0: *mut c_void,
        arg1: *mut c_void,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ile_clauses(
        arg0: *mut c_void,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ile_constants(out: *mut u64) -> SiftStatus;
    pub(super) fn sift_ile_targets(arg0: *mut c_void, out: *mut u64) -> SiftStatus;
    pub(super) fn sift_ile_placeholder(arg0: *mut c_void, out: *mut u64) -> SiftStatus;
    pub(super) fn sift_ile_source_at(arg0: *mut c_void, arg1: u64, out: *mut u64) -> SiftStatus;
    pub(super) fn sift_ile_current(out: *mut u64) -> SiftStatus;
    pub(super) fn sift_ile_boolean(
        arg0: u64,
        arg1: *mut c_void,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ile_function(
        arg0: u64,
        arg1: u64,
        arg2: *mut c_void,
        arg3: u64,
        arg4: u64,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ile_parameter(
        arg0: u64,
        arg1: u64,
        arg2: u64,
        arg3: u64,
        arg4: u64,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ile_expression(
        arg0: u64,
        arg1: u64,
        arg2: u64,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ile_query_children(
        arg0: *mut c_void,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ile_copy_index(
        arg0: u64,
        arg2: u64,
        arg3: u64,
        arg4: u64,
        arg5: u64,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ile_examine_rtes() -> u64;
    pub(super) fn sift_ile_skip_subqueries() -> u64;
    pub(super) fn sift_ile_skip_join_aliases() -> u64;
    pub(super) fn sift_ile_nulling_rels(var: *const c_void) -> *const c_void;
    pub(super) fn sift_ile_rebase_var(var: *mut c_void);
    pub(super) fn sift_ile_levels_up(node: *const c_void) -> u32;
    pub(super) fn sift_ile_rte_alias(rte: *const c_void) -> *const core::ffi::c_char;
    pub(super) fn sift_ile_change(
        arg0: u64,
        arg1: u64,
        arg2: u64,
        arg3: u64,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ile_state(
        arg0: u64,
        arg1: u64,
        arg2: u64,
        arg3: u64,
        arg4: u64,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ile_cons(
        arg0: *mut c_void,
        arg1: *mut c_void,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ile_pop(
        arg0: *mut c_void,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ile_operand(
        arg0: u64,
        arg1: u64,
        arg2: u64,
        arg3: u64,
        arg4: *mut c_void,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ile_path_info(arg1: *mut c_void, out: *mut u64) -> SiftStatus;
    pub(super) fn sift_ile_make(
        arg0: u64,
        arg1: u64,
        arg2: u64,
        arg3: u64,
        arg4: u64,
        arg5: u64,
        arg6: u64,
        arg7: u64,
        arg8: u64,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ile_superset(
        arg0: u64,
        arg1: *mut c_void,
        arg2: *mut c_void,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ile_attname(arg0: *mut c_void, arg1: u64, out: *mut u64) -> SiftStatus;
    pub(super) fn sift_ile_cost(
        arg0: *mut c_void,
        arg1: u64,
        arg2: u64,
        arg3: u64,
        out: *mut u64,
    ) -> SiftStatus;
    pub(super) fn sift_ile_having(arg0: *mut c_void, out: *mut u64) -> SiftStatus;
    pub(super) fn sift_ile_opname(arg0: u64, out: *mut u64, err: *mut SiftErrBuf) -> SiftStatus;
    pub(super) fn sift_ile_family(arg0: u64, out: *mut u64, err: *mut SiftErrBuf) -> SiftStatus;
    pub(super) fn sift_ile_family_contains(
        arg0: u64,
        arg1: u64,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ile_relkind(arg0: u64, out: *mut u64, err: *mut SiftErrBuf) -> SiftStatus;
    pub(super) fn sift_ile_relname(arg0: u64, out: *mut u64, err: *mut SiftErrBuf) -> SiftStatus;
    pub(super) fn sift_ile_width(
        arg0: u64,
        arg1: u64,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ile_catalog(out: *mut u64, err: *mut SiftErrBuf) -> SiftStatus;
    pub(super) fn sift_ile_store(
        arg0: u64,
        arg1: u64,
        arg2: u64,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ile_guc(
        arg0: u64,
        arg1: u64,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ile_funcname(arg0: u64, out: *mut u64, err: *mut SiftErrBuf) -> SiftStatus;
    pub(super) fn sift_ile_atttype(
        arg0: u64,
        arg1: u64,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ile_type_info(
        arg0: u64,
        arg1: u64,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_ile_type_cache(arg0: u64, out: *mut u64, err: *mut SiftErrBuf)
    -> SiftStatus;
    pub(super) fn sift_ile_record_types(
        arg0: u64,
        arg1: *mut c_void,
        arg2: u64,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}
