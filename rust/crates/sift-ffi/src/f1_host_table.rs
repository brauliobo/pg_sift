//! The engine services `sift-pg-f1` calls, bound to their implementations in this crate.

use sift_pg_f1::host::{F1Host, register_host};

macro_rules! pg_services {
    ($($($module:ident)::+ => [$($name:ident),+ $(,)?]),+ $(,)?) => {
        $(
            #[cfg(feature = "host-pg")]
            use $($module)::+::{$($name),+};
        )+
        static TABLE: F1Host = F1Host {
            sift_agg_refusal_row: crate::agg::plan::ir::shape_refuse::sift_agg_refusal_row,
            sift_rs_cc_drop: crate::f2::storage::codec::core::sift_rs_cc_drop,
            sift_rs_cc_get: crate::f2::storage::codec::core::sift_rs_cc_get,
            sift_rs_cc_open: crate::f2::storage::codec::core::sift_rs_cc_open,
            #[cfg(all(feature = "host-pg", feature = "testing"))]
            sift_stream_dict_count: sift_pg_runtime::root::col::dictcache_api::sift_stream_dict_count,
            #[cfg(feature = "host-pg")]
            sift_agg_star_joins_none: |star| unsafe {
                crate::agg::plan::star::run_exports::sift_agg_star_joins_none(star.cast())
            },
            $($(#[cfg(feature = "host-pg")] $name,)+)+
        };
    };
}

pg_services! {
    crate::agg::plan::bridge::pg_common => [sift_agg_class],
    crate::agg::plan::maint::col_am => [sift_rs_col_is_scope_journal],
    crate::agg::plan::maint::entry => [
        promote_locked, sift_index_quarantined, sift_maint_inputs, sift_mops_of,
        sift_mops_rewrite_ex,
    ],
    crate::agg::plan::node::misc => [sift_agg_spec_cubeable],
    crate::agg::plan::pb::exports::part3 => [sift_agg_json_float_int],
    crate::agg::plan::qual::exports => [sift_agg_bq_text],
    crate::agg::plan::quarantine::orch => [sift_index_known_out],
    crate::agg::plan::scope::col_keys => [sift_keymap_type, sift_member_hash_bytes],
    crate::agg::plan::scope::keymap => [
        sift_keymap_column_refusal, sift_keymap_hold, sift_keymap_member_hash, sift_keymap_release,
        sift_member_hash, sift_scope_key_code, sift_scope_key_datum,
    ],
    crate::agg::plan::unnest::cursor => [sift_unnest_count_bits, sift_unnest_float_int],
    crate::agg::plan::unnest::elements => [sift_agg_elem_col_vec, sift_agg_elem_null_cast_raises],
    crate::agg::plan::unnest::pairs => [sift_un_month_column],
    crate::agg::plan::unnest::path_filter => [sift_agg_unnest_path_recheck_rows],
    crate::agg::plan::unnest::test_eval => [sift_agg_elem_leaf_pred, sift_agg_ext_required_elems],
    crate::f2::manifest::fm_leaf => [sift_r3_cache_delete_context],
    crate::f2::scope::unnest::run::host => [sift_agg_spec_vatt_col],
    sift_pg_runtime::crt::cachebudget_evict => [
        sift_cache_limit_bytes, sift_cache_register, sift_cache_scan_bytes, sift_cache_tick,
        sift_cache_used_in_xact, sift_rs_r3_cache_commit, sift_rs_r3_cache_room,
    ],
    sift_pg_runtime::crt::cachebudget_ops => [sift_cache_delete_context, sift_rs_r3_cache_adopt_in],
    sift_pg_runtime::crt::dispatch => [sift_subxact_callback, sift_xact_callback, sift_xact_touch],
    sift_pg_runtime::crt::entry_pg_ops_ext => [sift_catalog],
    sift_pg_runtime::crt::errctx_extlock => [
        sift_errctx_pop, sift_errctx_push, sift_errctx_push_diagnostic, sift_extension_any_held,
        sift_extension_unlock, sift_rs_r3_check_step, sift_rs_r3_extension_lock,
    ],
    sift_pg_runtime::crt::host::cache_prog => [
        sift_cache_adopt, sift_cache_adopt_in, sift_cache_free, sift_cache_room,
    ],
    sift_pg_runtime::crt::host::io_stream => [sift_wt_abort],
    sift_pg_runtime::crt::host::runtime => [sift_horizon_removable],
    sift_pg_runtime::crt::host::shm_budget_host => [sift_shm_register_before_exit],
    sift_pg_runtime::crt::memtrack => [
        sift_mem_budget_bytes, sift_mem_init_sub, sift_mem_maint_kb, sift_mem_pressure,
        sift_mem_trim_os, sift_mem_used,
    ],
    sift_pg_runtime::crt::meta_peek => [sift_rs_r3_meta_resolve_major],
    sift_pg_runtime::crt::ops_inspect => [sift_log_maint, sift_warn_due],
    sift_pg_runtime::crt::reader => [
        sift_rs_r3_sr_get, sift_rs_r3_sr_init, sift_rs_r3_sr_read_ranges, sift_sr_point,
        sift_sr_release, sift_sr_unlock,
    ],
    sift_pg_runtime::crt::reads => [
        sift_col_marks_note, sift_col_marks_take, sift_cwbuf_decoded_note, sift_reads_pending,
        sift_scans_paid,
    ],
    sift_pg_runtime::crt::small_pg => [sift_wait_event],
    sift_pg_runtime::crt::sortruns => [
        sift_rs_r3_srun_add, sift_rs_r3_srun_cur_chunk, sift_rs_r3_srun_cur_init,
        sift_rs_r3_srun_cur_peek, sift_rs_r3_srun_range, sift_srun_cur_seek, sift_srun_init,
        sift_srun_reset,
    ],
    sift_pg_runtime::crt::verify => [
        sift_rs_r3_store_block_extents, sift_rs_r3_store_immutable_extents,
        sift_rs_r3_store_orphans, sift_rs_r3_store_segment_blocks_since,
    ],
    sift_pg_runtime::crt::writer => [sift_rs_r3_sw_finish, sift_rs_r3_sw_write],
    sift_pg_runtime::csys::dsmreg_entry => [sift_dsm_unmap],
    sift_pg_runtime::csys::shm_dsmreg => [sift_dsm_why],
    sift_pg_runtime::csys::sql_api => [sift_api_shrink_blocked_by, sift_inspect_set_busy],
    sift_pg_runtime::csys::vis => [
        sift_rs_vis_begin, sift_rs_vis_blocks_allvisible, sift_rs_vis_range_allvisible,
    ],
    sift_pg_runtime::maint::core_ops => [sift_maint_unlock],
    sift_pg_runtime::maint::pace_crash => [sift_maint_standby_info],
    sift_pg_runtime::maint::pacer => [sift_pacer_note_lock_yield],
    sift_pg_runtime::maint::vacuum => [sift_vacuum_rewrite_cap],
    sift_pg_runtime::root::col::cluster => [sift_col_leaf_clustering],
    sift_pg_runtime::root::col::dictcache_api => [
        sift_cdict_cache_budget, sift_cdict_parsed_bytes, sift_cdict_retire, sift_cseg_bisect,
        sift_cseg_bisect_find, sift_cseg_bisect_slots, sift_cseg_dict_asked, sift_cseg_dict_heavy,
        sift_cseg_dict_nokeep, sift_cseg_dict_peek, sift_cseg_dict_spent, sift_cseg_gordh_find,
        sift_cseg_gordh_grew, sift_cseg_gordh_keep, sift_cseg_head_find, sift_cseg_head_keep,
        sift_cseg_lens_find, sift_cseg_lens_keep, sift_cseg_pts_find, sift_cseg_pts_keep,
        sift_cseg_sets_find, sift_cseg_sets_keep, sift_cseg_zones_find, sift_cseg_zones_keep,
    ],
    sift_pg_runtime::root::col::jsonb => [sift_col_shred_leaf],
    sift_pg_runtime::root::col::types => [
        sift_col_def_typid, sift_col_int_datum, sift_col_key_numeric, sift_col_leaf_store,
        sift_col_numeric_scale, sift_col_type_of_oid,
    ],
}

pub fn register() {
    register_host(&TABLE);
}

#[cfg(feature = "host-pg")]
const _: () = {
    use crate::agg::plan::{abi::unnest, consts};
    use core::mem::{align_of, offset_of, size_of};
    use sift_pg_f1::engine as f1;
    macro_rules! layout {
        ($a:ty, $b:ty, $($field:ident),+) => {
            assert!(size_of::<$a>() == size_of::<$b>());
            assert!(align_of::<$a>() == align_of::<$b>());
            $(assert!(offset_of!($a, $field) == offset_of!($b, $field));)+
        };
    }
    assert!(f1::ELEM_UNNEST == unnest::SAGG_E_UNNEST);
    assert!(f1::ELEM_PATH == unnest::SAGG_E_PATH);
    assert!(f1::ELEM_INT_ARRAY == unnest::SAGG_E_ELEMS_INT);
    assert!(f1::ELEM_MEMBERS == unnest::SAGG_E_MEMBERS);
    assert!(f1::ELEM_EACH == unnest::SAGG_E_EACH);
    assert!(f1::ELEM_EACH_TEXT == unnest::SAGG_E_EACH_TEXT);
    assert!(f1::UNNEST_JOIN == unnest::SIFT_UN_FN_JOIN);
    assert!(f1::UNNEST_EXISTS == unnest::SIFT_UN_FN_EXISTS);
    assert!(f1::UNNEST_GROUPS == unnest::SIFT_UN_FN_GROUPS);
    assert!(f1::NO_GATHER == consts::SIFT_GATHER_NONE);
    assert!(f1::INNER_VARNO == consts::INNER_VAR);
    assert!(f1::DEFAULT_COLLATION == consts::DEFAULT_COLLATION_OID);
    layout!(
        f1::HybridScan,
        crate::agg::plan::hybrid::state::CSiftHybridScan,
        heap,
        index,
        snap,
        keys,
        nkeys,
        ext_preds,
        n_ext_preds,
        leaves,
        nleaves,
        bridge,
        granules_seen,
        granules_skipped,
        parts_skipped,
        heap_decide,
        quals
    );
    layout!(
        f1::ScanArm,
        sift_pg_agg_abi::CSiftAggScanArm,
        spec,
        group,
        stats,
        gate,
        star
    );
    layout!(
        f1::PathBound,
        unnest::CSiftAggPathBound,
        stream,
        slot,
        value
    );
    layout!(
        f1::UnnestColumn,
        unnest::CSiftUnColumn,
        r#type,
        month,
        nan_refused
    );
    layout!(
        f1::UnnestLayout,
        unnest::CSiftUnLayout,
        cols,
        etype,
        ndims,
        index,
        arg
    );
};
