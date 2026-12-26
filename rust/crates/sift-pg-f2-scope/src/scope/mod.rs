//! Live C-ABI FFI for Format 2 scope storage, execution, and unnest (`f2::scope`).

pub mod common;
pub mod exec;
pub(crate) mod leaf;
pub mod store;
pub mod unnest;

/// Transitional alias module preserving `crate::f2b_scope_ffi::*` paths.
#[allow(unused_imports)]
pub mod legacy_b {
    pub use super::store::common::*;
    #[cfg(feature = "testing")]
    pub use super::store::stats_test as stats_test_ffi;
    #[cfg(feature = "testing")]
    pub use super::store::test_rt;
    pub use super::store::{
        absorb as absorb_ffi, absorb_delta_rt, absorb_rt, added_rows, added_rt, am_rt, bridge_rt,
        bridge_skip, build_cur_bridge as build_cur_bridge_ffi, build_fused_rt, build_par_rt,
        build_rt, caches as scope_caches, cfg_api as scope_cfg_api, cfg_hooks as cfg_hooks_ffi,
        cfg_maps as cfg_maps_ffi, cfg_rt, cfg_structs, chunk_cow, chunk_cow_plan, chunk_em,
        chunk_opt_pack, chunk_pack, chunk_pack_main, chunk_pack_tail, chunk_part, chunk_part_pack,
        chunk_part_plan, chunk_planes_io, chunk_tree_opt, chunk_tree_read, chunk_tree_types,
        ckpt_diff_rt, cow_api as scope_cow_api, cow_ext_rt, cow_packed_rt,
        cow_root as cow_root_ffi, cow_root_rt, cow_rt, ctree_flip as ctree_flip_ffi, ctree_open_rt,
        cur_rt, cur_twohop as cur_twohop_ffi, delta_api, delta_journal, delta_range, delta_rt,
        delta_serve, dim_infer as dim_infer_ffi, dims_decode_rt,
        dims_ent_slot as dims_ent_slot_ffi, dims_lin_rt, dims_p1 as dims_p1_ffi, dims_rt,
        dims_slot_ent as dims_slot_ent_ffi, dj_rt, dv_rt, ent_batch as ent_batch_ffi, ent_cb_rt,
        ent_rt, flip_rt, fuse_refresh as fuse_refresh_ffi, fuse_rt, handoff_exec_rt, handoff_rt,
        hooks_exec as hooks_exec_ffi, hooks_exec2 as hooks_exec2_ffi, hot_cache as hot_cache_ffi,
        hot_cache_mvcc, impact_members, impact_rt, impact_slice as impact_slice_ffi,
        io_api as scope_io_api, lineage_api as scope_lineage_api,
        lineage_handoff as lineage_handoff_ffi, lineage_remap as lineage_remap_ffi,
        lineage_rewrite as lineage_rewrite_ffi, lineage_rt, list_cube as list_cube_ffi,
        list_cube_rt, list_decode_rt, list_lineage as list_lineage_ffi,
        list_meas_exec as list_meas_exec_ffi, list_meas_rt, map_cells, map_rows as map_rows_ffi,
        maps_rt, mem_repl_rt, mem_replace, members_scan_rt, misc_utils, mm_count_rt, mm_rt,
        named_parts as named_parts_ffi, open as scope_open_ffi, open_rt, ops_api as scope_ops_api,
        over_core, over_delta_rt, over_dv, over_exec as over_exec_ffi, over_probe_cache,
        over_rowset as over_rowset_ffi, over_rt, pack_open, pack_par, pack_par_opt, pack_par_small,
        pair_pages_rt, pairs_probe as pairs_probe_ffi, pairs_rt, pg_host, pg_leaf, pg_spill_rt,
        plan_synopsis, prebuilt_lineage as prebuilt_lineage_ffi, query_rt, refresh_budget,
        refresh_exec as refresh_exec_ffi, refresh_main_rt, refresh_parts as refresh_parts_ffi,
        refresh_rt, route_members, route_reader as route_reader_ffi, route_rt, scan_rt,
        scan_storage as scan_storage_ffi, scope_open_rt, sibling_preagg as sibling_preagg_ffi,
        sibling_preagg_rt, slot_meta_rt, slot_rt, spill_handoff, spool, state as scope_state_ffi,
        state_extra as scope_state_extra_ffi, storage_api as scope_storage_api, storage_rt,
        store_structs, structs as scope_structs, syn_rt, tail_rt, twohop_rt, v3_rt, w5a_structs,
        w6_externs, w6_structs,
    };
}

/// Transitional alias module preserving `crate::f2f_scope_unnest_ffi::*` paths.
#[allow(unused_imports)]
pub mod legacy_f {
    pub use super::exec::{
        core as scope_core, cte_left as cte_left_ffi, ext as scope_ext, plan as scope_plan_ffi,
        spec_pack as scope_spec_pack_ffi, two_scope,
    };
    pub use super::unnest::{core as unnest_core, two_stream_core as unnest_two_stream};
}

/// Transitional alias module preserving `crate::r3_f2su_ffi::*` paths.
#[allow(unused_imports)]
pub mod legacy_r3 {
    pub use super::common::*;
    pub use super::exec::{
        lookup_dist as scope_lookup_dist, lookup_exec as scope_lookup_exec,
        lookup_prep as scope_lookup_prep, map_dim as scope_map_dim, map_each as scope_map_each,
        merge as scope_merge, read as scope_read, run as scope_run, run_ext as scope_run_ext,
    };
    pub use super::unnest::{
        arms as unnest_arms, dict_map as unnest_dict_map, emit as unnest_emit, par as unnest_par,
        par_gen as unnest_par_gen, run as unnest_run, two_outer as unnest_two_outer,
        two_par as unnest_two_par, two_par_fold as unnest_two_par_fold,
        two_par_stage as unnest_two_par_stage, two_plan as unnest_two_plan,
        two_stream as unnest_two_stream, two_stream_cb as unnest_two_stream_cb,
        where_eval as unnest_where,
    };
}
