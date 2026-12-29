use crate::preagg::pdl::{SiftErrBuf, SiftError, SiftStatus, c_void};
use core::ffi::{c_char, c_int};
use sift_pg_base::pg::{externs as pge, server as pgs};
leaf!(sift_pdl_pg_build_reloptions(p1: *mut c_void, u0: u64, u1: u64, u2: u64, u3: u64, u4: u64) -> (out_p0: *mut c_void));
leaf!(sift_pdl_pg_add_reloption_kind() -> (out_u0: u64));
leaf!(
    sift_pdl_pg_ereport(i1: i64, p0: *mut c_void, p1: *mut c_void, p2: *mut c_void, u0: u64) -> ()
);
leaf!(sift_pdl_pg_corrupt(p0: *mut c_void, p1: *mut c_void) -> ());
leaf!(sift_pdl_pg_seg_corrupt(p0: *mut c_void, p1: *mut c_void, u0: u64) -> ());
leaf!(sift_pdl_pg_fail_corrupt(p0: *mut c_void) -> ());
leaf!(sift_pdl_pg_aclcheck_error(p0: *mut c_void) -> ());
leaf!(sift_pdl_pg_error_rethrow(p0: *mut sift_abi::PgErrorData) -> ());
leaf!(sift_pdl_pg_subxact_rethrow(p0: *mut sift_abi::PgErrorData) -> ());
leaf!(sift_pdl_pg_subxact_warn_free(p0: *mut sift_abi::PgErrorData, p1: *mut c_void) -> ());
pg_try_fn!(sift_pdl_pg_free_error_data(p0: *mut sift_abi::PgErrorData) -> () => pge::FreeErrorData(p0));
#[inline]
pub(super) fn sift_pdl_pg_check_for_interrupts() -> Result<(), SiftError> {
    sift_pg_base::pg::check_interrupts()
}
pg_try_fn!(sift_pdl_pg_check_stack_depth() -> () => pge::check_stack_depth());
leaf!(sift_pdl_pg_table_open(u0: u64, u1: u64, u2: u64) -> (out_p0: *mut c_void));
pg_try_fn!(sift_pdl_pg_table_close(p0: *mut c_void, u0: u64) -> () => pge::table_close(p0.cast(), u0 as c_int));
leaf!(sift_pdl_pg_index_open(u0: u64, u1: u64, u2: u64) -> (out_p0: *mut c_void));
pg_try_fn!(sift_pdl_pg_index_close(p0: *mut c_void, u0: u64) -> () => pge::index_close(p0.cast(), u0 as c_int));
leaf!(sift_pdl_pg_relation_open(u0: u64, u1: u64, u2: u64) -> (out_p0: *mut c_void));
pg_try_fn!(sift_pdl_pg_relation_close(p0: *mut c_void, u0: u64) -> () => pge::relation_close(p0.cast(), u0 as c_int));
pg_try_fn!(sift_pdl_pg_try_relation_open(u0: u64, u1: u64) -> *mut c_void => pge::try_relation_open(u0 as u32, u1 as c_int).cast());
pg_try_fn!(sift_pdl_pg_try_index_open(u0: u64, u1: u64) -> *mut c_void => pgs::try_index_open(u0 as u32, u1 as c_int).cast());
leaf!(sift_pdl_pg_try_table_open(u0: u64, u1: u64) -> (out_p0: *mut c_void));
leaf!(sift_pdl_pg_try_index_open_nowait(u0: u64, u1: u64) -> (out_p0: *mut c_void));
leaf!(sift_pdl_pg_conditional_lock_relation_oid(u0: u64, u1: u64) -> (out_u0: u64));
pg_try_fn!(sift_pdl_pg_unlock_relation_oid(u0: u64, u1: u64) -> () => pge::UnlockRelationOid(u0 as u32, u1 as c_int));
leaf!(sift_pdl_pg_lock_relation_oid(u0: u64, u1: u64) -> ());
leaf!(sift_pdl_pg_lock_relation(p0: *mut c_void, u0: u64) -> ());
leaf!(sift_pdl_pg_conditional_lock_relation(p0: *mut c_void, u0: u64) -> (out_u0: u64));
leaf!(sift_pdl_pg_cache_invalidate_relcache(p0: *mut c_void) -> ());
leaf!(sift_pdl_pg_relation_get_index_list(p0: *mut c_void) -> (out: *mut c_void));
pg_try_fn!(sift_pdl_pg_index_get_relation(u0: u64, u1: u64) -> u64 => u64::from(pge::IndexGetRelation(u0 as u32, u1 != 0)));
leaf!(sift_pdl_pg_relid_relam(u0: u64) -> (out_u0: u64));
leaf!(sift_pdl_pg_rel_name(u0: u64) -> (out: *mut c_void));
pg_try_fn!(sift_pdl_pg_get_rel_namespace(u0: u64) -> u64 => u64::from(pge::get_rel_namespace(u0 as u32)));
leaf!(sift_pdl_pg_namespace_name(u0: u64) -> (out: *mut c_void));
pg_try_fn!(sift_pdl_pg_get_rel_name(u0: u64) -> *const c_char => pge::get_rel_name(u0 as u32).cast_const());
leaf!(sift_pdl_pg_get_rel_relispartition(u0: u64) -> (out_u0: u64));
leaf!(sift_pdl_pg_get_partition_ancestors(u0: u64) -> (out: *mut c_void));
leaf!(sift_pdl_pg_get_partition_parent(u0: u64, u1: u64) -> (out_u0: u64));
leaf!(sift_pdl_pg_find_inheritance_children(u0: u64, u1: u64) -> (out: *mut c_void));
leaf!(sift_pdl_pg_range_var_get_relid(p0: *mut c_void, u1: u64, u2: u64) -> (out_u0: u64));
leaf!(sift_pdl_pg_get_namespace_oid(p0: *mut c_void, u1: u64) -> (out_u0: u64));
leaf!(sift_pdl_pg_get_relname_relid(p0: *mut c_void, u1: u64) -> (out_u0: u64));
leaf!(sift_pdl_pg_quote_qualified_identifier(p0: *mut c_void, p1: *mut c_void) -> (out: *mut c_void));
leaf!(sift_pdl_pg_quote_identifier(p0: *mut c_void) -> (out: *const c_char));
leaf!(sift_pdl_pg_index_ident(p0: *mut c_void) -> (out: *const c_char));
leaf!(sift_pdl_pg_col_set_option(p0: *mut c_void, p1: *mut c_void, p2: *mut c_void) -> ());
leaf!(sift_pdl_pg_split_identifier_string(p0: *mut c_void, u0: u64) -> (out_p1: *mut c_void, out_u0: u64));
pg_try_fn!(sift_pdl_pg_get_am_name(u0: u64) -> *mut c_void => pge::get_am_name(u0 as u32).cast());
leaf!(sift_pdl_pg_find_base(p0: *mut c_void, u0: u64) -> (out_u0: u64));
leaf!(sift_pdl_pg_base_dependencies(u0: u64, u1: u64, u2: u64) -> ());
leaf!(sift_pdl_pg_update_options(p0: *mut c_void, p1: *mut c_void) -> ());
leaf!(sift_pdl_pg_attach_partition(p0: *mut c_void) -> ());
leaf!(sift_pdl_pg_compare_index_info(p0: *mut c_void, p1: *mut c_void, p2: *mut c_void, p3: *mut c_void) -> (out_u0: u64));
pg_try_fn!(sift_pdl_pg_build_index_info(p0: *mut c_void) -> *mut c_void => pgs::BuildIndexInfo(p0.cast()));
leaf!(sift_pdl_pg_build_attrmap_by_name(p0: *mut c_void, p1: *mut c_void) -> (out: *mut c_void));
leaf!(sift_pdl_pg_free_attrmap(p0: *mut c_void) -> ());
leaf!(sift_pdl_pg_relation_get_index_predicate(p0: *mut c_void) -> (out: *mut c_void));
leaf!(sift_pdl_pg_relation_get_index_expressions(p0: *mut c_void) -> (out: *mut c_void));
leaf!(sift_pdl_pg_predicate_implied_by(p0: *mut c_void, p1: *mut c_void) -> (out_u0: u64));
leaf!(sift_pdl_pg_pull_varattnos(node: *mut c_void, attrs: *mut sift_abi::PgBitmapset) -> (out: *mut sift_abi::PgBitmapset));
leaf!(sift_pdl_pg_node_to_string(p0: *mut c_void) -> (out: *mut c_char));
leaf!(sift_pdl_pg_make_options(p0: *mut c_void, p1: *mut c_void, p2: *mut c_void) -> (out_p0: *mut c_void));
leaf!(sift_pdl_pg_f2_store_open(p0: *mut c_void) -> (out: *mut c_void));
leaf!(sift_pdl_pg_meta_peek_format(p0: *mut c_void, p1: *mut c_void) -> ());
leaf!(sift_pdl_pg_col_rel(p0: *mut c_void, u1: u64, u2: u64, u3: u64, u4: u64) -> (out_p1: *mut c_void, out_u0: u64, out_u1: u64));
leaf!(sift_pdl_pg_describe_columns(p0: *mut c_void, p1: *mut c_void) -> (out_u0: u64));
leaf!(sift_pdl_pg_describe_keys(p0: *mut c_void, p1: *mut c_void, p2: *mut c_void, p3: *mut c_void) -> (out_u0: u64));
leaf!(sift_pdl_pg_scope_journal_managed(u0: u64) -> (out_u0: u64));
leaf!(sift_pdl_pg_append_string_info_string(p0: *mut c_void, p1: *mut c_void) -> ());
leaf!(sift_pdl_pg_validate(p0: *mut c_void, p2: *mut c_void, p3: *mut c_void, u0: u64) -> (out_u0: u64));
leaf!(sift_pdl_pg_prepare(p0: *mut c_void, p1: *mut c_void, p2: *mut c_void, p3: *mut c_void, u0: u64) -> (out_p4: *mut c_void));
leaf!(sift_pdl_pg_base_error(p0: *mut c_void, p1: *mut c_void, p2: *mut c_void, p3: *mut c_void) -> (out_p4: *mut c_void));
leaf!(sift_pdl_pg_covers(p0: *mut c_void, p2: *mut c_void, p3: *mut c_void) -> (out_u0: u64));
leaf!(
    sift_pdl_pg_prepare_build(
        p0: *mut c_void,
        p1: *mut c_void,
        p2: *mut c_void,
        p3: *mut c_void,
    ) -> ()
);
leaf!(sift_pdl_pg_prepare_concurrent_scan(p0: *mut c_void, p1: *mut c_void, p2: *mut c_void) -> ());
leaf!(sift_pdl_pg_progress_build(p0: *mut c_void, p1: *mut c_void, p2: *mut c_void) -> ());
leaf!(sift_pdl_pg_progress_build_end() -> ());
leaf!(sift_pdl_pg_f2_progress_parts(p0: *mut c_void, u0: u64, u1: u64) -> ());
leaf!(sift_pdl_pg_f2_progress_heap(p0: *mut c_void) -> ());
leaf!(sift_pdl_pg_f2_progress_phase(u0: u64) -> ());
leaf!(sift_pdl_pg_col_meta_init(p0: *mut c_void, u0: u64, u1: u64, u2: u64) -> ());
leaf!(sift_pdl_pg_col_meta_read(p0: *mut c_void, p1: *mut c_void) -> ());
leaf!(sift_pdl_pg_concurrent_validation_remember(p0: *mut c_void, p1: *mut c_void) -> ());
leaf!(sift_pdl_pg_concurrent_validation_start(p0: *mut c_void, p1: *mut c_void) -> (out_u0: u64));
leaf!(sift_pdl_pg_concurrent_validation_arm(p0: *mut c_void) -> ());
leaf!(sift_pdl_pg_tbl_defer_derived_build(u0: u64) -> (out_i2: i64));
leaf!(sift_pdl_pg_tbl_track_reindex_build(u0: u64, u1: u64) -> ());
leaf!(sift_pdl_pg_plan_create_index_workers(u0: u64, u1: u64) -> (out_i2: i64));
leaf!(sift_pdl_pg_quarantine_skips(p0: *mut c_void, u0: u64) -> (out_u0: u64));
leaf!(sift_pdl_pg_vacuum_defer(p0: *mut c_void) -> (out_u0: u64));
leaf!(sift_pdl_pg_run_in_subxact(p0: *mut c_void, p1: *mut sift_abi::HostMemCtx, p2: *mut c_void, p3: *mut c_void, u0: u64, u1: u64) -> (out_p0: *mut sift_abi::PgErrorData));
leaf!(sift_pdl_pg_f2_queue_refresh(p0: *mut c_void, p1: *mut c_void, u0: u64) -> ());
leaf!(sift_pdl_pg_f2_queue_refresh_wake(p0: *mut c_void, p1: *mut c_void, u0: u64) -> ());
leaf!(sift_pdl_pg_catmemo_begin() -> (out_u0: u64));
leaf!(sift_pdl_pg_register_demand_cleanup() -> ());
leaf!(sift_pdl_pg_xact_touch() -> ());
leaf!(sift_pdl_pg_push_active_snapshot(p0: *mut c_void) -> ());
leaf!(sift_pdl_pg_pop_active_snapshot() -> ());
leaf!(sift_pdl_pg_horizon_read_guard(p0: *mut c_void) -> (out_u0: u64));
leaf!(sift_pdl_pg_horizon_read_unguard(p0: *mut c_void, u0: u64) -> ());
