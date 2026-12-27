use core::ffi::c_void;
use sift_abi::{HostMemCtx, HostRel, HostSnap, SiftErrBuf, SiftStatus};
unsafe extern "C" {
    pub(super) fn sift_f2s_pg_table_open_w4_table_open_fact(
        p0: *mut c_void,
        out_p1: *mut *mut c_void,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_f2s_table_open_fact_nowait(
        p0: *mut c_void,
        out_p1: *mut *mut c_void,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_f2s_lock_heap_nowait(
        p0: *mut c_void,
        out_p1: *mut *mut c_void,
        out_u1: *mut u64,
        out_u2: *mut u64,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_table_open_collect_derived_vec(
        u1: u64,
        out_p0: *mut *mut c_void,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_try_relation_open(
        u1: u64,
        out_p0: *mut *mut c_void,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_index_open(
        u1: u64,
        out_p0: *mut *mut c_void,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_try_index_open_nowait(
        u1: u64,
        out_p0: *mut *mut c_void,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_scope_fact_oid(
        p0: *mut c_void,
        out_u1: *mut u64,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    #[cfg(feature = "testing")]
    pub(super) fn sift_f2s_pg_relation_open(
        u1: u64,
        out_p0: *mut *mut c_void,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_f2s_lock_oid_nowait(
        u1: u64,
        out_u2: *mut u64,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_conn_relation_oid(
        p0: *mut c_void,
        p1: *mut c_void,
        u1: u64,
        out_u2: *mut u64,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_relid_relam(
        u1: u64,
        out_u2: *mut u64,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_derived_base_oid(
        p0: *mut c_void,
        u1: u64,
        out_u2: *mut u64,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_am_oid_is_derived(
        u1: u64,
        out_u2: *mut u64,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_list_lookup_option(
        p0: *mut c_void,
        out_p1: *mut *mut c_void,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_relation_get_index_list(
        p0: *mut c_void,
        out_p1: *mut *mut c_void,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_catalog_ams(
        out_u1: *mut u64,
        out_u2: *mut u64,
        out_u3: *mut u64,
        out_u4: *mut u64,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_relation_get_index_predicate(
        p0: *mut c_void,
        out_p1: *mut *mut c_void,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_relation_get_index_expressions(
        p0: *mut c_void,
        out_p1: *mut *mut c_void,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_pull_var_clause(
        p0: *mut c_void,
        out_p1: *mut *mut c_void,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_predicate_implied_by(
        p0: *mut c_void,
        p1: *mut c_void,
        out_u1: *mut u64,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_derived_predicate_ok(
        p0: *mut c_void,
        out_u1: *mut u64,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_scope_resolve(
        p0: *mut c_void,
        p1: *mut c_void,
        u1: u64,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_scope_journals_validate(error: *mut SiftErrBuf) -> SiftStatus;
    pub(super) fn sift_f2s_pg_scope_keystores(
        p0: *mut c_void,
        p1: *mut c_void,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_scope_take(
        i0: i64,
        p0: *mut c_void,
        p1: *mut HostSnap,
        p2: *mut c_void,
        out_i1: *mut i64,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_scope_vouch(
        i0: i64,
        p0: *mut c_void,
        p1: *mut c_void,
        p2: *mut HostSnap,
        out_i1: *mut i64,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_scope_changed(
        i0: i64,
        p0: *mut c_void,
        p1: *mut c_void,
        p2: *mut HostSnap,
        p3: *mut c_void,
        p4: *mut sift_pg_base::abi::engine::CSiftKeyMap,
        p5: *mut c_void,
        u1: u64,
        u2: u64,
        out_i1: *mut i64,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_scope_has_journal(
        i0: i64,
        p0: *mut c_void,
        out_u1: *mut u64,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_scope_relation(
        p0: *mut c_void,
        p1: *mut c_void,
        p2: *mut c_void,
        out_i1: *mut i64,
        out_i2: *mut i64,
        out_p3: *mut *mut c_void,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_scope_relation_index(
        p0: *mut c_void,
        p1: *mut c_void,
        p2: *mut c_void,
        out_i1: *mut i64,
        out_i2: *mut i64,
        out_p3: *mut *mut c_void,
        out_u1: *mut u64,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_scope_hop_index(
        i0: i64,
        p0: *mut c_void,
        p1: *mut c_void,
        p2: *mut c_void,
        out_i1: *mut i64,
        out_i2: *mut i64,
        out_p3: *mut *mut c_void,
        out_u1: *mut u64,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_lappend_int(
        i0: i64,
        p0: *mut c_void,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_lappend(
        p0: *mut c_void,
        p1: *mut c_void,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_lappend_oid(
        p0: *mut c_void,
        u1: u64,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_split_identifier_string(
        p0: *mut c_void,
        out_p1: *mut *mut c_void,
        out_u1: *mut u64,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_is_in_parallel_mode_register_latest_snap(
        out_p0: *mut *mut HostSnap,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_get_latest_snapshot(
        out_p0: *mut *mut HostSnap,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_register_snapshot_w6b_latest_snapshot(
        out_p0: *mut *mut HostSnap,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_register_snapshot_w6b_tx_snapshot(
        out_p0: *mut *mut c_void,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_vacuum_maint_snap(
        u1: u64,
        out_p0: *mut *mut HostSnap,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_stage_has_pending(
        p0: *mut c_void,
        p1: *mut HostSnap,
        out_i0: *mut i64,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_derived_request_delayed(
        p0: *mut c_void,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_tbl_f2_fold_col_deltas(
        p0: *mut c_void,
        u1: u64,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_part_granule_dir(
        p0: *mut c_void,
        p1: *mut sift_pg_col::host::types::CSiftPart,
        out_p2: *mut *mut c_void,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_part_read_granule_cols(
        p0: *mut c_void,
        p1: *mut sift_pg_col::host::types::CSiftPart,
        p2: *mut c_void,
        p3: *mut c_void,
        u1: u64,
        out_p4: *mut *mut c_void,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_part_read_granule_into(
        rel: *mut HostRel,
        part: *mut sift_pg_col::host::types::CSiftPart,
        want: *const bool,
        gd: *const sift_abi::ffi::CSiftGranuleDesc,
        rec: *mut core::ffi::c_char,
        u1: u64,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_part_read_ranges(
        i0: i64,
        p0: *mut c_void,
        p1: *mut sift_pg_col::host::types::CSiftPart,
        p2: *mut c_void,
        p3: *mut c_void,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_part_read_nonnull_rows(
        i0: i64,
        p0: *mut c_void,
        p1: *mut sift_pg_col::host::types::CSiftPart,
        p2: *mut c_void,
        p3: *mut c_void,
        u1: u64,
        out_u2: *mut u64,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_part_read_vers(
        p0: *mut c_void,
        p1: *mut sift_pg_col::host::types::CSiftPart,
        p2: *mut c_void,
        u1: u64,
        out_p3: *mut *mut c_void,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_part_read_tstride(
        p0: *mut c_void,
        p1: *mut sift_pg_col::host::types::CSiftPart,
        u1: u64,
        out_i0: *mut i64,
        out_p2: *mut *mut c_void,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_part_read_tids(
        p0: *mut c_void,
        p1: *mut sift_pg_col::host::types::CSiftPart,
        p2: *mut c_void,
        u1: u64,
        out_p3: *mut *mut c_void,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_part_dict_load(
        i0: i64,
        p0: *mut c_void,
        p1: *mut sift_pg_col::host::types::CSiftPart,
        out_p2: *mut *mut c_void,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_tier_host_prime(
        i0: i64,
        p0: *mut c_void,
        p1: *mut c_void,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_granule_open_part(
        rel: *mut HostRel,
        part: *mut sift_pg_col::host::types::CSiftPart,
        rec: *const core::ffi::c_char,
        gd: *const sift_abi::ffi::CSiftGranuleDesc,
        view: *mut crate::scope::store::cfg::structs::CGranuleView,
        u1: u64,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_granule_tids(
        p0: *mut c_void,
        p1: *mut c_void,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_granule_ints(
        i0: i64,
        p0: *mut c_void,
        p1: *mut c_void,
        p2: *mut c_void,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_granule_f8(
        i0: i64,
        p0: *mut c_void,
        p1: *mut c_void,
        p2: *mut c_void,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_granule_strs(
        i0: i64,
        p0: *mut c_void,
        p1: *mut c_void,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_granule_str_codes(
        i0: i64,
        p0: *mut c_void,
        p1: *mut c_void,
        p2: *mut c_void,
        p3: *mut c_void,
        out_u1: *mut u64,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_granule_point_strs(
        i0: i64,
        p0: *mut c_void,
        p1: *mut c_void,
        p2: *mut c_void,
        u1: u64,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_granule_point_ints(
        i0: i64,
        p0: *mut c_void,
        p1: *mut c_void,
        p2: *mut c_void,
        p3: *mut c_void,
        u1: u64,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_granule_point_f8(
        i0: i64,
        p0: *mut c_void,
        p1: *mut c_void,
        p2: *mut c_void,
        p3: *mut c_void,
        u1: u64,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_granule_tags(
        i0: i64,
        p0: *mut c_void,
        p1: *mut c_void,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_build_col_map(
        p0: *mut c_void,
        p1: *mut c_void,
        p2: *mut sift_pg_col::host::types::CSiftPart,
        out_p3: *mut *mut c_void,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_derived_part_id(
        p0: *mut c_void,
        out_u1: *mut u64,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_pag_group(
        i0: i64,
        p0: *mut c_void,
        p1: *mut c_void,
        u1: u64,
        out_i1: *mut i64,
        out_p2: *mut *mut c_void,
        out_u2: *mut u64,
        out_u3: *mut u64,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_pag_measure(
        i0: i64,
        i1: i64,
        p0: *mut c_void,
        p1: *mut c_void,
        out_u1: *mut u64,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_dict_pred_prepare(
        p0: *mut c_void,
        p1: *mut c_void,
        out_p2: *mut *mut c_void,
        out_u1: *mut u64,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_col_delta_data_head(
        p0: *mut c_void,
        p1: *mut c_void,
        u1: u64,
        u2: u64,
        out_u3: *mut u64,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_col_delta_disk_reader(
        p0: *mut c_void,
        u1: u64,
        u2: u64,
        u3: u64,
        out_u4: *mut u64,
        out_u5: *mut u64,
        out_u6: *mut u64,
        out_u7: *mut u64,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_palloc(
        p0: *mut c_void,
        p1: *mut c_void,
        u1: u64,
        u2: u64,
        u3: u64,
        out_p2: *mut *mut c_void,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_col_delta_patch_next(
        p0: *mut c_void,
        out_i0: *mut i64,
        out_p1: *mut *mut c_void,
        out_u1: *mut u64,
        out_u2: *mut u64,
        out_u3: *mut u64,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_cdi_snapshot_map(
        p0: *mut c_void,
        p1: *mut c_void,
        p2: *mut c_void,
        p3: *mut sift_pg_col::host::types::CSiftPart,
        p4: *mut c_void,
        u1: u64,
        out_p6: *mut *mut c_void,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_open(
        i0: i64,
        p0: *mut c_void,
        p1: *mut sift_pg_col::host::types::CSiftPart,
        p2: *mut c_void,
        p3: *mut c_void,
        out_p4: *mut *mut c_void,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_next(
        p0: *mut c_void,
        out_p1: *mut *mut c_void,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_col_delta_page_hdr(
        i0: i64,
        p0: *mut c_void,
        out_u2: *mut u64,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_rowbuf_cell(
        i0: i64,
        i1: i64,
        p0: *mut c_void,
        p1: *mut c_void,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_keystore_open(
        u1: u64,
        out_p0: *mut *mut c_void,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_keystore_close(p0: *mut c_void, error: *mut SiftErrBuf)
    -> SiftStatus;
    pub(super) fn sift_f2s_pg_keymap_bytes(
        i0: i64,
        p0: *mut sift_pg_base::abi::engine::CSiftKeyMap,
        p1: *mut c_void,
        out_p2: *mut *mut c_void,
        out_u1: *mut u64,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_keystore_find_code(
        p0: *mut sift_pg_base::abi::engine::CSiftKeyMap,
        p1: *mut c_void,
        p2: *mut c_void,
        u1: u64,
        out_i0: *mut i64,
        out_u2: *mut u64,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_keystore_word_codes(
        p0: *mut c_void,
        p1: *mut c_void,
        p2: *mut c_void,
        p3: *mut c_void,
        p4: *mut c_void,
        p5: *mut c_void,
        u1: u64,
        u2: u64,
        out_u3: *mut u64,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_keystore_find(
        i0: i64,
        p0: *mut c_void,
        out_u1: *mut u64,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_cdict_intern(
        p0: *mut c_void,
        p1: *mut c_void,
        u1: u64,
        out_u2: *mut u64,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_pair_iter_close(
        p0: *mut c_void,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_uncommitted_guard_track_part(
        p0: *mut sift_abi::HostBuildGuard,
        p1: *mut c_void,
        u1: u64,
        u2: u64,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_derived_identity(
        p0: *mut c_void,
        p1: *mut sift_pg_table::types::CSiftF2Store,
        p2: *mut c_void,
        p3: *mut c_void,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_col_meta_read_transform_find_lineage_ref(
        p0: *mut c_void,
        p1: *mut c_void,
        out_u1: *mut u64,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_run_in_subxact(
        p0: *mut c_void,
        p1: *mut c_void,
        u1: u64,
        u2: u64,
        out_u3: *mut u64,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_u64set_init(
        p0: *mut c_void,
        u1: u64,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_u64set_add(
        p0: *mut c_void,
        u1: u64,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_u64set_free(p0: *mut c_void, error: *mut SiftErrBuf) -> SiftStatus;
    pub(super) fn sift_f2s_pg_par_pool_start(
        i0: i64,
        p0: *mut c_void,
        p1: *mut c_void,
        p2: *mut c_void,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_dsa_allocate(
        p0: *mut c_void,
        p1: *mut c_void,
        u1: u64,
        out_u2: *mut u64,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_dsa_free(
        p0: *mut c_void,
        u1: u64,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_par_barrier_await(
        i0: i64,
        i1: i64,
        p0: *mut c_void,
        p1: *mut c_void,
        out_u1: *mut u64,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_par_enter(
        out_p0: *mut *mut c_void,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_register_snapshot_w6b_par_setup(
        i0: i64,
        p0: *mut c_void,
        p1: *mut HostSnap,
        u1: u64,
        u2: u64,
        out_u3: *mut u64,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_par_launch(
        i0: i64,
        p0: *mut c_void,
        p1: *mut c_void,
        p2: *mut c_void,
        p3: *mut c_void,
        out_i1: *mut i64,
        out_u1: *mut u64,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_scope_am_options(
        p0: *mut c_void,
        p1: *mut c_void,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_null_test(
        p0: *mut c_void,
        out_i0: *mut i64,
        out_u1: *mut u64,
        out_u2: *mut u64,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_create_executor_state(
        p0: *mut c_void,
        p1: *mut c_void,
        out_p2: *mut *mut c_void,
        out_p3: *mut *mut c_void,
        out_p4: *mut *mut c_void,
        out_p5: *mut *mut c_void,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_exec_clear_tuple(
        p0: *mut c_void,
        p1: *mut c_void,
        out_p2: *mut *mut HostMemCtx,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_pred_match(
        i0: i64,
        i1: i64,
        i2: i64,
        i3: i64,
        p0: *mut c_void,
        p1: *mut c_void,
        p2: *mut c_void,
        p3: *mut c_void,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_exec_store_virtual_tuple(
        p0: *mut c_void,
        p1: *mut c_void,
        p2: *mut c_void,
        p3: *mut HostMemCtx,
        out_u1: *mut u64,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_chunk_open_col(
        i0: i64,
        p0: *mut c_void,
        p1: *mut c_void,
        out_i1: *mut i64,
        out_p2: *mut *mut c_void,
        out_u1: *mut u64,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_chunk_row_valid(
        p0: *mut c_void,
        u1: u64,
        out_u2: *mut u64,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_chunk_close(p0: *mut c_void, error: *mut SiftErrBuf) -> SiftStatus;
    pub(super) fn sift_f2s_pg_tuplesort_begin_datum(
        i0: i64,
        out_p0: *mut *mut c_void,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_scope_note_map_sort_put(
        p0: *mut c_void,
        p1: *mut c_void,
        u1: u64,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_tuplesort_performsort(
        p0: *mut c_void,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_tuplesort_getdatum(
        p0: *mut c_void,
        p1: *mut c_void,
        out_u1: *mut u64,
        out_u2: *mut u64,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_tuplesort_end(p0: *mut c_void, error: *mut SiftErrBuf) -> SiftStatus;
    pub(super) fn sift_f2s_pg_ixscan_init2(
        i0: i64,
        i1: i64,
        i2: i64,
        p0: *mut c_void,
        p1: *mut c_void,
        p2: *mut c_void,
        p3: *mut HostSnap,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_ixscan_rescan(
        p0: *mut c_void,
        p1: *mut c_void,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_ixscan_next(
        p0: *mut c_void,
        out_u1: *mut u64,
        out_u2: *mut u64,
        out_u3: *mut u64,
        out_u4: *mut u64,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_ixscan_end(p0: *mut c_void, error: *mut SiftErrBuf) -> SiftStatus;
    pub(super) fn sift_f2s_pg_scope_key_eq_init(
        i0: i64,
        p0: *mut c_void,
        u1: u64,
        u2: u64,
        u3: u64,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_construct_array(
        i0: i64,
        i1: i64,
        i2: i64,
        p0: *mut c_void,
        p1: *mut c_void,
        u1: u64,
        u2: u64,
        out_p2: *mut *mut c_void,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_scope_key_datum(
        i0: i64,
        p0: *mut sift_pg_base::abi::engine::CSiftKeyMap,
        u1: u64,
        out_u2: *mut u64,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_scope_key_code(
        p0: *mut sift_pg_base::abi::engine::CSiftKeyMap,
        u1: u64,
        u2: u64,
        out_i0: *mut i64,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_transaction_id_precedes(
        i0: i64,
        p0: *mut c_void,
        u1: u64,
        u2: u64,
        out_u4: *mut u64,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_f2s_pred_with_nonnull(
        i0: i64,
        i1: i64,
        p0: *mut c_void,
        p1: *mut c_void,
        p2: *mut c_void,
        out_u1: *mut u64,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_ix_att_pos(
        i0: i64,
        p0: *mut c_void,
        out_i1: *mut i64,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_probe_key(
        p0: *mut c_void,
        u1: u64,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_w5b_key_index(
        p0: *mut c_void,
        out_u1: *mut u64,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_conn_probe_begin_on(
        i0: i64,
        p0: *mut c_void,
        p1: *mut HostSnap,
        p2: *mut c_void,
        p3: *mut c_void,
        p4: *mut c_void,
        p5: *mut c_void,
        u1: u64,
        u2: u64,
        u3: u64,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_conn_pred_test(
        p0: *mut c_void,
        p1: *mut c_void,
        out_u1: *mut u64,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_slot_getattr(
        i0: i64,
        i1: i64,
        p0: *mut c_void,
        out_u1: *mut u64,
        out_u2: *mut u64,
        out_u3: *mut u64,
        out_u4: *mut u64,
        out_u5: *mut u64,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_xlog_start(
        p0: *mut c_void,
        p1: *mut c_void,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_xlog_register(
        p0: *mut c_void,
        p1: *mut c_void,
        u1: u64,
        out_p2: *mut *mut c_void,
        out_p3: *mut *mut c_void,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_page_expect(
        p0: *mut c_void,
        p1: *mut c_void,
        p2: *mut c_void,
        u1: u64,
        u2: u64,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_page_sum_ok(
        p0: *mut c_void,
        out_u1: *mut u64,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_page_seal(p0: *mut c_void, error: *mut SiftErrBuf) -> SiftStatus;
    pub(super) fn sift_f2s_pg_xlog_done(p0: *mut c_void, error: *mut SiftErrBuf) -> SiftStatus;
    pub(super) fn sift_f2s_pg_xlog_catch_release(
        p0: *mut c_void,
        u1: u64,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_part_page_block(
        p0: *mut c_void,
        u1: u64,
        out_u2: *mut u64,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_page_get_data(
        p0: *mut c_void,
        out_p1: *mut *mut c_void,
        out_u1: *mut u64,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_buffer_get_block_number(
        i0: i64,
        p0: *mut c_void,
        out_p1: *mut *mut c_void,
        out_p2: *mut *mut c_void,
        out_u1: *mut u64,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(super) fn sift_f2s_pg_mem_allocset_create(
        p0: *mut c_void,
        u1: u64,
        u2: u64,
        u3: u64,
        error: *mut SiftErrBuf,
    ) -> SiftStatus;
}
