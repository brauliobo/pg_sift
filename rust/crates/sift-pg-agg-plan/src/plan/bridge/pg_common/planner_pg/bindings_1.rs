use core::ffi::c_void;
use sift_abi::{SiftErrBuf, SiftStatus};
unsafe extern "C" {
    pub(super) fn sift_pg_plan_hybrid_b_chunk(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        u_0: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_hybrid_b_chunk_pages(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        u_0: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_sift_asof_next(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        u_0: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_star_lazy_probe(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        u_0: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_agg_star_fit_raw_push(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        p_3: *mut c_void,
        i_1: i64,
        u_0: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_agg_star_fit_push(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        i_1: i64,
        u_0: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_spill_get(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        p_3: *mut c_void,
        p_4: *mut c_void,
        u_0: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_gj_bits_get(
        p_0: *mut c_void,
        u_0: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_sift_join_match_fn(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        u_0: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_spill_create(
        p_0: *mut c_void,
        u_0: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_gj_bits_open(
        p_0: *mut c_void,
        u_0: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_rs_own(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_3: *mut c_void,
        u_0: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_mem_allocset_create(
        p_0: *mut c_void,
        p_2: *mut c_void,
        u_0: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_memory_context_switch_to(
        p_0: *mut c_void,
        u_0: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_list_make1(
        p_0: *mut c_void,
        u_0: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_expression_tree_mutator(
        p_0: *mut c_void,
        p_2: *mut c_void,
        u_0: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_lappend(
        p_0: *mut c_void,
        p_1: *mut c_void,
        u_0: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_make_var(
        i_1: i64,
        u_0: *mut u64,
        u_1: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_hybrid_b_emit(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_sift_asof_retain(
        p_0: *mut c_void,
        p_1: *mut c_void,
        u_0: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_star_lazy_close(
        p_0: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_spill_put(
        p_0: *mut c_void,
        p_1: *mut c_void,
        u_0: u64,
        u_1: u64,
        u_2: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_spill_rewind(
        p_0: *mut c_void,
        u_0: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_spill_drop(
        p_0: *mut c_void,
        u_0: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_spill_free(p_0: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
    pub(super) fn sift_pg_plan_gj_bits_set(
        p_0: *mut c_void,
        u_0: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_gj_bits_close(p_0: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
    pub(super) fn sift_pg_plan_sift_star_unmatched_fn(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        i_1: i64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_list_free(p_0: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
    pub(super) fn sift_pg_plan_agg_unnest_array_rte(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        i_1: *mut i64,
        u_0: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_agg_numeric_nan(
        p_0: *mut c_void,
        p_1: *mut *mut c_void,
        p_2: *mut *mut c_void,
        u_0: u64,
        u_1: u64,
        u_2: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_date_to_ts(
        i_0: i64,
        i_1: *mut i64,
        i_2: *mut i64,
        u_0: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_datum_get_timestamp(
        i_0: *mut i64,
        i_1: *mut i64,
        i_2: i64,
        i_3: i64,
        u_0: u64,
        u_1: u64,
        u_2: u64,
        u_3: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_get_opcode(u_0: *mut u64, err: *mut SiftErrBuf) -> SiftStatus;
    pub(super) fn sift_pg_plan_get_commutator(u_0: *mut u64, err: *mut SiftErrBuf) -> SiftStatus;
    pub(super) fn sift_pg_plan_get_negator(u_0: *mut u64, err: *mut SiftErrBuf) -> SiftStatus;
    pub(super) fn sift_pg_plan_lookup_type_cache(u_0: *mut u64, err: *mut SiftErrBuf)
    -> SiftStatus;
    pub(super) fn sift_pg_plan_get_op_opfamily_strategy(
        u_0: *mut u64,
        u_1: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_expr_type(
        p_0: *mut c_void,
        u_0: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_lookup_type_cache_6_6(
        u_0: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_wait_event_extension_new(
        u_0: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_limit(u_0: *mut u64, err: *mut SiftErrBuf) -> SiftStatus;
    pub(super) fn sift_pg_plan_get_element_type(
        p_0: *mut c_void,
        u_0: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_oid_is_valid(u_0: *mut u64, err: *mut SiftErrBuf) -> SiftStatus;
    pub(super) fn sift_pg_plan_func_volatile(u_0: *mut u64, err: *mut SiftErrBuf) -> SiftStatus;
    pub(super) fn sift_pg_plan_contain_volatile_functions(
        p_0: *mut c_void,
        u_0: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_datum_get_cstring(u_0: *mut u64, err: *mut SiftErrBuf)
    -> SiftStatus;
    pub(super) fn sift_pg_plan_text_datum_get_cstring(
        u_0: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_text_datum_get_cstring_7_0(
        p_0: *mut *mut c_void,
        u_0: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_datum_get_interval_p(
        i_1: *mut i64,
        i_2: *mut i64,
        i_3: *mut i64,
        u_0: u64,
        u_1: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_xtime_bound(
        i_1: *mut i64,
        i_2: *mut i64,
        i_3: *mut i64,
        u_0: u64,
        u_1: u64,
        u_2: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_datum_get_float8(
        u_0: *mut u64,
        u_1: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_barrier_init(p_0: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
    pub(super) fn sift_pg_plan_barrier_attach(
        p_0: *mut c_void,
        i_1: *mut i64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_barrier_detach(p_0: *mut c_void, err: *mut SiftErrBuf)
    -> SiftStatus;
    pub(super) fn sift_pg_plan_barrier_arrive_and_wait(
        p_0: *mut c_void,
        u_0: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_shm_register_before_exit(err: *mut SiftErrBuf) -> SiftStatus;
    pub(super) fn sift_pg_plan_sift_jpar_build_fn(
        p_0: *mut c_void,
        p_1: *mut c_void,
        u_0: u64,
        u_1: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_agg_type_native(
        i_1: *mut i64,
        u_0: u64,
        u_1: *mut u64,
        u_2: *mut u64,
        u_3: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_distinct_numeric_wire(
        p_1: *mut *mut c_void,
        u_0: u64,
        u_1: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_pg_detoast_datum(
        p_1: *mut *mut c_void,
        u_0: u64,
        u_1: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_pg_detoast_datum_packed(
        p_1: *mut *mut c_void,
        p_2: *mut *mut c_void,
        u_0: u64,
        u_1: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_int_key(
        i_1: *mut i64,
        u_0: u64,
        u_1: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_datum_get_uuidp(
        p_1: *mut *mut c_void,
        u_0: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_slot_getattr(
        p_0: *mut c_void,
        i_1: i64,
        u_0: *mut u64,
        u_1: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_int_key_9_7(
        p_0: *mut c_void,
        i_1: *mut i64,
        i_2: *mut i64,
        u_0: u64,
        u_1: u64,
        u_2: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_conn_integer_type(
        u_0: u64,
        u_1: u64,
        u_2: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_scan_key_entry_initialize(
        p_0: *mut c_void,
        i_1: i64,
        u_0: u64,
        u_1: u64,
        u_2: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_keystore_open(
        i_1: i64,
        u_0: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_keystore_close(p_0: *mut c_void, err: *mut SiftErrBuf)
    -> SiftStatus;
    pub(super) fn sift_pg_plan_keystore_find(
        p_0: *mut c_void,
        p_1: *mut *mut c_void,
        p_2: *mut *mut c_void,
        i_1: i64,
        u_0: *mut u64,
        u_1: *mut u64,
        u_2: *mut u64,
        u_3: u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_keystore_refresh(
        p_0: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_keystore_intern(
        p_0: *mut c_void,
        p_1: *mut c_void,
        p_2: *mut c_void,
        p_3: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_keystore_find_code(
        p_0: *mut c_void,
        p_1: *mut c_void,
        u_0: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_pg_plan_keystore_string(
        p_0: *mut c_void,
        p_1: *mut *mut c_void,
        u_0: u64,
        u_1: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}
