use core::ffi::{c_char, c_int, c_void};
macro_rules! read {
    ($name:ident($($arg:ident: $ty:ty),*) -> $ret:ty) => {
        #[inline]
        pub(super) fn $name($($arg:$ty),*) -> $ret {
            unsafe extern "C" { fn $name($($arg:$ty),*) -> $ret; }
            unsafe { $name($($arg),*) }
        }
    }
}
read!(sift_pdl_rel_oid(p0: *const c_void) -> u32);
read!(sift_pdl_rel_am(p0: *const c_void) -> u32);
read!(sift_pdl_rel_kind(p0: *const c_void) -> u64);
read!(sift_pdl_persistence(p0: *const c_void) -> u64);
read!(sift_pdl_is_partition(p0: *const c_void) -> u64);
read!(sift_pdl_owner(p0: *const c_void) -> u64);
read!(sift_pdl_rel_name(p0: *const c_void) -> *const c_char);
read!(sift_pdl_rel_options(p0: *const c_void) -> *const c_void);
read!(sift_pdl_rel_number(p0: *const c_void) -> u32);
read!(sift_pdl_tablespace(p0: *const c_void) -> u32);
read!(sift_pdl_database(p0: *const c_void) -> u32);
read!(sift_pdl_indrelid(p0: *const c_void) -> u32);
read!(sift_pdl_index_flags(p0: *const c_void) -> u64);
read!(sift_pdl_natts(p0: *const c_void) -> i32);
read!(sift_pdl_index_natts(p0: *const c_void) -> u64);
read!(sift_pdl_index_nkeys(p0: *const c_void) -> u64);
read!(sift_pdl_indkey(p0: *const c_void) -> *const i16);
read!(sift_pdl_indoption(p0: *const c_void) -> *const i16);
read!(sift_pdl_indcollation(p0: *const c_void) -> *const u32);
read!(sift_pdl_opfamily(p0: *const c_void) -> *const u32);
read!(sift_pdl_opcintype(p0: *const c_void) -> *const u32);
read!(sift_pdl_blocks(p0: *const c_void) -> u32);
read!(sift_pdl_attname(p0: *const c_void, p1: usize) -> u64);
read!(sift_pdl_atttype(p0: *const c_void, p1: usize) -> u64);
read!(sift_pdl_not_null(p0: *const c_void, p1: usize) -> u64);
read!(sift_pdl_parallel_workers(p0: *const c_void) -> i32);
read!(sift_pdl_local(p0: *const c_void) -> u64);
read!(sift_pdl_proj_am() -> u32);
read!(sift_pdl_preagg_am() -> u32);
read!(sift_pdl_scope_am() -> u32);
read!(sift_pdl_col_am() -> u32);
read!(sift_pdl_tbl_am() -> u32);
read!(sift_pdl_proj_vtable() -> u64);
read!(sift_pdl_preagg_vtable() -> u64);
read!(sift_pdl_scope_vtable() -> u64);
read!(sift_pdl_my_database() -> u32);
read!(sift_pdl_parallel_mode() -> u64);
read!(sift_pdl_parallel_worker() -> u64);
read!(sift_pdl_worker_number() -> i32);
pub(super) fn sift_pdl_current_context() -> *mut sift_abi::HostMemCtx {
    unsafe { sift_pg_base::pg::mcxt::mcxt_current() }
}
read!(sift_pdl_invalidations() -> u64);
read!(sift_pdl_command_id() -> u32);
read!(sift_pdl_subxid() -> u32);
read!(sift_pdl_wal_bytes() -> u64);
read!(sift_pdl_refresh_threshold() -> i32);
read!(sift_pdl_refresh_scale() -> u64);
read!(sift_pdl_refresh_delay() -> i32);
read!(sift_pdl_async_maintenance() -> u64);
read!(sift_pdl_maintenance_flags() -> u64);
read!(sift_pdl_max_workers() -> i32);
read!(sift_pdl_max_maintenance_workers() -> i32);
read!(sift_pdl_max_dims() -> c_int);
read!(sift_pdl_max_measures() -> c_int);
read!(sift_pdl_max_leaves() -> c_int);
read!(sift_pdl_max_offset() -> u64);
read!(sift_pdl_list_len(p0: *const c_void) -> i32);
read!(sift_pdl_list_oid(p0: *const c_void, p1: usize) -> u32);
read!(sift_pdl_list_ptr(p0: *const c_void, p1: usize) -> *mut c_void);
read!(sift_pdl_bms_next(p0: *const sift_abi::PgBitmapset, p1: usize) -> i32);
read!(sift_pdl_bms_has(p0: *const c_void, p1: usize) -> u64);
read!(sift_pdl_concurrent(p0: *const c_void) -> u64);
read!(sift_pdl_workers(p0: *const c_void) -> i32);
read!(sift_pdl_set_workers(p0: *const c_void, p1: usize) -> u64);
read!(sift_pdl_vacuum_info(p0: *const c_void, p1: *const c_void) -> u64);
read!(sift_pdl_vacuum_result(p0: *const c_void, p1: *const c_void) -> u64);
read!(sift_pdl_build_result(p0: *const c_void, p1: usize) -> u64);
read!(sift_pdl_ddl_stmt(p0: *const c_void, p1: *const c_void) -> u64);
read!(sift_pdl_partition_cmd(p0: *const c_void, p1: *const c_void) -> u64);
read!(sift_pdl_error_code(p0: *const sift_abi::PgErrorData) -> i32);
read!(sift_pdl_check_lag(p0: *const c_void) -> u64);
read!(sift_pdl_leader(p0: *const c_void, p1: *const c_void) -> u64);
read!(sift_pdl_worker(p0: *const c_void, p1: *const c_void) -> u64);
read!(sift_pdl_worker_heap(p0: *const c_void, p1: *const c_void) -> u64);
read!(sift_pdl_store_natts(p0: *const c_void) -> i32);
read!(sift_pdl_store_first(p0: *const c_void) -> *const i32);
read!(sift_pdl_store_ncols(p0: *const c_void) -> u64);
read!(sift_pdl_store_nkey(p0: *const c_void) -> i32);
read!(sift_pdl_store_sort(p0: *const c_void) -> *const u8);
read!(sift_pdl_store_keys(p0: *const c_void) -> *const u16);
read!(sift_pdl_schema_hash(p0: *const c_void) -> u32);
read!(sift_pdl_schema(p0: *const c_void) -> u64);
read!(sift_pdl_worker_size() -> usize);
read!(sift_pdl_node_tag(p0: *const c_void) -> u64);
read!(sift_pdl_var(p0: *const c_void, p1: *const c_void) -> u64);
read!(sift_pdl_constant(p0: *const c_void, p1: *const c_void) -> u64);
read!(sift_pdl_relabel(p0: *const c_void) -> *mut c_void);
read!(sift_pdl_null_test(p0: *const c_void, p1: *const c_void) -> u64);
read!(sift_pdl_bool_test(p0: *const c_void, p1: *const c_void) -> u64);
read!(sift_pdl_bool_expr(p0: *const c_void, p1: *const c_void) -> u64);
read!(sift_pdl_coalesce(p0: *const c_void, p1: *const c_void) -> u64);
read!(sift_pdl_function(p0: *const c_void, p1: *const c_void) -> u64);
read!(sift_pdl_operator(p0: *const c_void, p1: *const c_void) -> u64);
read!(sift_pdl_scalar_array_expr(p0: *const c_void, p1: *const c_void) -> u64);
read!(sift_pdl_column_fields(p0: *const c_void) -> *const c_void);
read!(sift_pdl_func_call(p0: *const c_void, p1: *const c_void) -> u64);
read!(sift_pdl_literal(p0: *const c_void, p1: *const c_void) -> u64);
read!(sift_pdl_raw_expr(p0: *const c_void, p1: *const c_void) -> u64);
read!(sift_pdl_target(p0: *const c_void, p1: *const c_void) -> u64);
read!(sift_pdl_string(p0: *const c_void) -> *const c_char);
read!(sift_pdl_snapshot(p0: *const sift_abi::HostSnap, p1: *const c_void) -> u64);
read!(sift_pdl_btree_usable(p0: *const c_void, p1: *const sift_abi::HostSnap) -> u64);
read!(sift_pdl_xmin_pending(p0: *const c_void, p1: *const sift_abi::HostSnap) -> u64);
read!(sift_pdl_has_predicate(p0: *const c_void) -> u64);
read!(sift_pdl_no_expr(p0: *const c_void) -> u64);
read!(sift_pdl_validation_room(p0: *const c_void, p1: usize) -> u64);
read!(sift_pdl_cache_room(p0: *const c_void, p1: usize) -> u64);
read!(sift_pdl_chunk_context(p0: *const c_void) -> *mut c_void);
read!(sift_pdl_hash_bytes(p0: *const c_void, p1: usize) -> u32);
read!(sift_pdl_popcount(p0: *const c_void, p1: usize) -> u64);
read!(sift_pdl_interval(p0: usize, p1: *const c_void) -> u64);
read!(sift_pdl_cache_fields(p0: *const c_void, p1: *const c_void) -> u64);
read!(sift_pdl_scan_key(p0: *const c_void, p1: *const c_void) -> u64);
read!(sift_pdl_scan_argument(p0: *const c_void, p1: usize) -> u64);
read!(sift_pdl_tuple_table(p0: *const c_void) -> *mut c_void);
read!(sift_pdl_scan_key_size() -> usize);
read!(sift_pdl_cache_size() -> usize);
read!(sift_pdl_integer_type(p0: usize) -> u64);
read!(sift_pdl_list_lookup(p0: *const c_void) -> c_int);
#[cfg(feature = "testing")]
read!(sift_pdl_dependency_stats(p0: *const c_void, p1: *const c_void) -> u64);
#[cfg(feature = "testing")]
read!(sift_pdl_dependency_hit() -> u64);
#[cfg(feature = "testing")]
read!(sift_pdl_dependency_scan() -> u64);
#[cfg(feature = "testing")]
read!(sift_pdl_note_reads(p0: usize, p1: usize) -> u64);
#[cfg(feature = "testing")]
read!(sift_pdl_read_stats(p0: *const c_void) -> u64);
#[cfg(feature = "testing")]
read!(sift_pdl_cancel() -> u64);
#[cfg(feature = "testing")]
read!(sift_pdl_entity_batches() -> u32);
#[cfg(feature = "testing")]
read!(sift_pdl_note_batches(p0: usize) -> u64);
#[cfg(feature = "testing")]
read!(sift_pdl_arguments(p0: *const c_void, p1: *const c_void) -> u64);
#[cfg(feature = "testing")]
read!(sift_pdl_date_month(p0: usize) -> i32);
#[cfg(feature = "testing")]
read!(sift_pdl_first_key(p0: *const c_void) -> i32);
#[cfg(feature = "testing")]
read!(sift_pdl_compact_globals(p0: *const c_void) -> u64);
#[cfg(feature = "testing")]
read!(sift_pdl_request_keys() -> *mut u64);
read!(sift_pdl_pg_strip_relabel(p0: *mut c_void) -> u64);
read!(sift_pdl_pg_strip_relabel_const(p0: *mut c_void) -> u64);
read!(sift_pdl_pg_is_notclause(p0: *mut c_void) -> u64);
read!(sift_pdl_pg_get_notclausearg(p0: *mut c_void) -> u64);
read!(sift_pdl_pg_index_ready(p0: *mut c_void) -> u64);
read!(sift_pdl_pg_isolation_is_serializable() -> u64);
read!(sift_pdl_pg_hash_get_num_entries(p0: *mut c_void) -> u64);
read!(sift_pdl_pg_f24_cost_synopsis_write_allowed() -> u64);
read!(sift_pdl_pg_f25_write_allowed() -> u64);
read!(sift_pdl_pg_f2_granule_rows() -> u64);
read!(sift_pdl_pg_preagg_decl_disabled(p0: *const c_char) -> u64);
read!(sift_pdl_pg_catmemo_valid(u0: u64) -> u64);
read!(sift_pdl_pg_list_member_oid(p0: *mut c_void, u0: u64) -> u64);
read!(sift_pdl_pg_memory_context_switch_to(p0: *mut sift_abi::HostMemCtx) -> u64);
