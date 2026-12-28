pub mod connection_api;
pub mod connection_journal;
pub mod index_api;
pub mod index_maintenance;
pub mod index_options;
pub mod orchestration;
pub mod predicate_values;
pub mod relation_access;
pub mod relation_schema;
pub mod sql;
pub mod tramps;
pub use connection_api as tramps_c;
pub use index_api as tramps_b;
pub use index_options as host_b;
#[unsafe(no_mangle)]
pub static sift_vtbl_col_am: sift_pg_base::FnTable<72> = sift_pg_base::FnTable([
    connection_api::sift_attr_is_fk as *const (),
    connection_api::sift_attr_is_unique as *const (),
    connection_api::sift_chain_root as *const (),
    connection_api::sift_col_alter_reconcile as *const (),
    connection_api::sift_col_check as *const (),
    connection_api::sift_col_options_paths as *const (),
    connection_api::sift_col_options_preagg as *const (),
    connection_api::sift_col_parse_compression as *const (),
    connection_api::sift_col_plan_memo as *const (),
    connection_api::sift_col_sketch_columns as *const (),
    connection_api::sift_col_track_ctid as *const (),
    connection_api::sift_col_track_entry as *const (),
    connection_api::sift_col_track_index_live as *const (),
    connection_api::sift_col_track_reconcile as *const (),
    connection_api::sift_conn_route_check_parents as *const (),
    connection_api::sift_ixscan_end as *const (),
    connection_api::xtime_bound as *const (),
    index_api::key_value as *const (),
    index_api::scan_preds as *const (),
    index_api::sift_col_am_oid as *const (),
    index_api::sift_col_att_expr as *const (),
    index_api::sift_col_format_major as *const (),
    index_api::sift_col_handed_sel as *const (),
    index_api::sift_col_index_defs as *const (),
    index_api::sift_col_index_oid_engine as *const (),
    index_api::sift_col_index_stale as *const (),
    index_api::sift_col_is_index as *const (),
    index_api::sift_col_is_index_oid as *const (),
    index_api::sift_col_key_preds as *const (),
    index_api::sift_col_leaf_name as *const (),
    index_api::sift_col_ops as *const (),
    index_api::sift_col_or_consts as *const (),
    index_api::sift_col_peer_close as *const (),
    index_api::sift_col_peer_open as *const (),
    index_api::sift_col_plan_end as *const (),
    index_api::sift_col_plan_rel as *const (),
    index_api::sift_col_rel_built as *const (),
    index_api::sift_col_rel_file_view as *const (),
    index_api::sift_col_rel_file_view_close as *const (),
    index_api::sift_col_rel_private as *const (),
    index_api::sift_col_rel_rowcxt as *const (),
    index_api::sift_conn_parents as *const (),
    index_api::sift_conn_route_serving as *const (),
    index_api::sift_jrnl_covers_rows as *const (),
    index_api::sift_jrnl_on as *const (),
    index_api::sift_jrnl_take as *const (),
    index_api::sift_jrnl_unchanged as *const (),
    index_api::sift_scope_journal_read_stamp as *const (),
    orchestration::sift_rs_col_expand_ko_offsets as *const (),
    orchestration::sift_rs_col_sqlstate_for_tag as *const (),
    orchestration::sift_rs_col_track_is_xact_end as *const (),
    tramps::am_col_amoptions as *const (),
    tramps::sift_col_drain_writers as *const (),
    tramps::sift_col_flush_held as *const (),
    tramps::sift_col_is_scope_journal as *const (),
    tramps::sift_col_key_order_auto_pending as *const (),
    tramps::sift_col_ops_of_major as *const (),
    tramps::sift_col_options_key_cut as *const (),
    tramps::sift_col_options_key_cut_auto as *const (),
    tramps::sift_col_options_key_order_auto as *const (),
    tramps::sift_col_options_order_array_columns as *const (),
    tramps::sift_col_options_order_array_group as *const (),
    tramps::sift_col_paths_redecide as *const (),
    tramps::sift_col_validate_compression as *const (),
    tramps::sift_col_warn_f2_build_relopts as *const (),
    tramps::sift_col_warn_f2_deprecated_relopts as *const (),
    tramps::sift_ix_att_pos as *const (),
    tramps::sift_ixscan_init as *const (),
    tramps::sift_ixscan_init2 as *const (),
    tramps::sift_ixscan_next as *const (),
    tramps::sift_ixscan_next_slot as *const (),
    tramps::sift_ixscan_rescan as *const (),
]);
