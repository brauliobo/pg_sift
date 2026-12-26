//! Transitional module aliases preserving legacy wave paths for active sibling
//! branches and integration tests.

#![allow(unused_imports)]

pub mod storage {
    pub use crate::f2::storage::abi::PG_MAX_ALLOC_SIZE;
    #[cfg(feature = "host-pg")]
    pub use crate::f2::storage::col_delta;
    pub(crate) use crate::f2::storage::common::{
        collect_c_blobs, host_palloc, host_palloc_copy, host_palloc_slice, host_pfree,
        host_repalloc,
    };
    pub use crate::f2::storage::cube::{core as cube, fit as cube_fit};
    pub use crate::f2::storage::meta::{
        aux_budget, daymask, key_enc, key_marks, key_plan, key_plan_probe, lazy, mstats,
        mstats_build, stats, ttl, ux,
    };
    #[cfg(feature = "host-pg")]
    pub use crate::f2::storage::store;
    pub use crate::f2::storage::tier::{
        core as tier, obj as tier_obj, obj_parse as tier_obj_parse,
    };
}

pub mod flip3 {
    pub use crate::f2::storage::codec::{
        blob as codec_blob_ffi, cfilt_simd as cfilt_simd_ffi, core as codec_ffi,
        kern as codec_kern_ffi, shred_kern as shred_kern_ffi, shred_spec as shred_spec_ffi,
    };
    #[cfg(feature = "host-pg")]
    pub use crate::f2::storage::codec::{
        cfilt_cc as cfilt_cc_ffi, granule_float as granule_float_ffi,
        granule_promo as granule_promo_ffi, granule_tid as granule_tid_ffi,
        shred_dyn as shred_dyn_ffi, skip as skip_ffi,
    };
    pub(crate) use crate::f2::storage::common::corrupt_data;
    #[cfg(feature = "host-pg")]
    pub use crate::f2::storage::cube::{
        list as cube_list_ffi, meas as cube_meas_ffi, opt_v2 as cube_opt_v2_ffi,
    };
    pub use crate::f2::storage::meta::{
        planner_math as planner_math_ffi, rel_view as rel_view_ffi,
    };
    #[cfg(feature = "host-pg")]
    pub use crate::f2::storage::tier::page as tier_page_ffi;
}

#[cfg(feature = "host-pg")]
pub mod derived_compact {
    pub use crate::f2::storage::abi::{
        INVALID_BLOCK_NUMBER, SIFT_BOUND_BYTES, SIFT_MANIFEST_TIME_COLS, SiftColDeltaAnchor,
        SiftPartBuf, SiftPartDesc, SiftPartitionEntry, SiftSpan,
    };
    pub(crate) use crate::f2::storage::common::read_u32_le;
    pub use crate::f2::storage::common::{
        host_alloc_bytes, host_free_ptr, part_buf_append, part_buf_free, part_buf_reserve,
        read_u64_le,
    };
    pub use crate::f2::storage::compact::{core as compact, epoch as compact_epoch};
    pub use crate::f2::storage::cube::scope;
    pub use crate::f2::storage::derived::core as derived;
    pub use crate::f2::storage::preagg::{
        rollup as preagg_rollup, soa as preagg_soa, types as preagg_types,
    };
}

#[cfg(feature = "host-pg")]
pub mod part_l0 {
    pub use crate::f2::storage::codec::{cfilt_kern, cfilt_types, cfilt_vert};
    pub(crate) use crate::f2::storage::common::{host_alloc_raw, host_grow_copy};
    pub use crate::f2::storage::l0::{
        delvec_wire as delvec_l0_wire, rdep, rdep_read, rowbuf_reorder, rowbuf_sort, vers_codec,
        zone_verdict,
    };
}

#[cfg(feature = "host-pg")]
pub mod pc {
    pub use crate::f2::storage::abi::{
        CSiftFfiFrame, sift_ffi_frame_pop, sift_ffi_frame_push, sift_host_pg_mcxt_delete,
        sift_host_pg_mcxt_reset, sift_pg_raise_status,
    };
    pub(crate) use crate::f2::storage::common::{copy_slice_to_pg, err_from_buf};
    pub use crate::f2::storage::common::{
        opt_cstr_str, pg_alloc_cur, pg_alloc_in, pg_mcxt_delete, pg_mcxt_reset, pg_rs_call,
        pg_rs_call_out, pg_rs_seg_call,
    };
    pub use crate::f2::storage::compact::{
        lineage as compact_lineage, plan as compact_plan, skip as compact_skip_ffi, vacuum_vm,
        xform as compact_xform_ffi,
    };
    pub use crate::f2::storage::derived::{apply as derived_apply, split as derived_split};
    pub use crate::f2::storage::lookup::{
        build_read as lookup_build_read_ffi, codecs as lookup_codecs_ffi,
        decl_cache as lookup_decl_cache_ffi, deps_writer as lookup_deps_writer_ffi,
        dict as lookup_dict_ffi, impact as lookup_impact_ffi, raw_map as lookup_raw_map,
        raw_remap as lookup_raw_remap, route as lookup_route_ffi,
    };
    pub use crate::f2::storage::preagg::{
        engine as preagg_engine, v2_add as preagg_v2_add, v2_join as preagg_v2_join,
        v2_read as preagg_v2_read, v2_stage as preagg_v2_stage, v2_wire as preagg_v2_wire,
    };
    pub use crate::f2::storage::tier::{
        cache as tier_cache_ffi, cache_api as tier_cache_api, cache_batch as tier_cache_batch_ffi,
        cache_io as tier_cache_io_ffi, curl_cb as tier_curl_cb,
        curl_policy as tier_curl_policy_ffi, fc_api as tier_fc_api, fc_shm as tier_fc_shm_ffi,
        io as tier_io, misc as tier_misc_ffi, nvmeseg as tier_nvmeseg, policy as tier_policy_ffi,
        prefetch as tier_prefetch, remote as tier_remote, remote_api as tier_remote_api,
        remote_batch as tier_remote_batch, s3 as tier_s3, s3_api as tier_s3_api,
        s3_multi as tier_s3_multi, s3_open as tier_s3_open, step as tier_step_ffi,
        step_run as tier_step_run, sweep as tier_sweep, upload as tier_upload, vac as tier_vac_ffi,
    };
}

#[cfg(feature = "host-pg")]
pub mod f2d_storage_ffi {
    pub use crate::f2::storage::abi::base as abi;
    pub use crate::f2::storage::abi::granule as granule_abi;
    pub use crate::f2::storage::abi::structs as abi_structs;
    pub use crate::f2::storage::col_delta::delta_reader as delta_reader_api;
    pub(crate) use crate::f2::storage::common::{
        check_eb, compact_visit, corrupt_data_err, corrupt_err, err_from_buf, invalid_err,
        limit_err, oom_err, unsupported_err,
    };
    pub use crate::f2::storage::compact::{
        corr_row as compact_corr_row_ffi, dict as compact_dict_ffi, digest as compact_digest_ffi,
        exec as compact_exec_ffi, exec_core as compact_core_ffi, hybrid_dict as hybrid_dict_ffi,
        hybrid_emit as hybrid_emit_ffi, hybrid_exec as hybrid_exec_ffi,
        hybrid_ops as hybrid_ops_ffi, hybrid_splice as hybrid_splice_ffi, sink as compact_sink_ffi,
        vac_orch as vac_orch_ffi, vac_req_seal as vac_req_seal_ffi, vac_run as vac_run_ffi,
        walk as compact_walk_api, xform_batch as xform_batch_ffi,
        xform_capture as xform_capture_ffi, xform_draft as xform_draft_ffi,
        xform_gc as xform_gc_ffi, xform_log as xform_log_ffi, xform_ops as xform_ops_ffi,
        xform_resolve as xform_resolve_api, xform_root_cache as xform_root_cache_ffi,
    };
    pub use crate::f2::storage::granule::{
        api as granules_api, codes as granule_codes_ffi, core as granule_core_ffi,
        frame as granule_frame_ffi, fsst as granule_fsst_ffi, promo as granule_promo_ffi,
        put as granule_put_ffi,
    };
    pub use crate::f2::storage::l0::{
        batch_codec as l0_batch_codec_ffi, gc_retire as l0_gc_retire_ffi,
    };
    pub use crate::f2::storage::meta::{defaults as f2_defaults_ffi, plan as f2_meta_plan_ffi};
    pub use crate::f2::storage::part::{
        agg_totals as part_agg_totals_ffi, granule_state as part_granule_state_ffi,
        marks as marks_ffi, packed as part_packed_ffi, pin_scan as part_pin_scan_ffi,
        point_dir as point_dir_ffi, preferred as part_preferred_ffi, prune as prune_ffi,
        pull_prune as pull_prune_ffi, sec_comp as part_sec_comp_ffi, skip_build as skip_build_ffi,
        skip_probe as skip_probe_ffi, tid as tid_ffi, vis as part_vis_ffi,
    };
    pub use crate::f2::storage::root::{
        api as f2_storage_api, cache as f2_cache_ffi, check as f2_check_ffi,
        dml as f2_root_dml_ffi, entry as f2_root_ffi, host as f2_root_host,
        journal as f2_journal_ffi, maint as f2_root_maint_ffi, ops as f2_ops_api, pg_prims,
        plan as f2_root_plan_ffi, rel as f2_root_rel_ffi, scan as f2_root_scan_ffi,
        scope_api as f2_storage_scope_api, stor_pg, tail as f2_tail_ffi,
        trampolines as trampolines_api, view as view_api,
    };
    #[cfg(feature = "testing")]
    pub use crate::f2::storage::test_sql;
    pub use crate::f2::storage::tier::build_anchor as build_tier_anchor_ffi;
}

#[cfg(feature = "host-pg")]
pub mod r3_f2_gp_ffi {
    pub use crate::f2::storage::abi::granule_gp as granule_abi;
    pub use crate::f2::storage::build::{
        bl_pg, core as build_ffi, du_pg, hooks as f2d_rust_hooks, hooks_b as f2d_rust_hooks_b,
        hooks_c as f2d_rust_hooks_c, hooks_d as f2d_rust_hooks_d, hooks_e as f2d_rust_hooks_e,
        hooks_f as f2d_rust_hooks_f, proj as proj_ffi, proj_scan as proj_scan_ffi,
        scan as scan_ffi, stage_slice as stage_slice_ffi, stream_aux as stream_aux_ffi,
    };
    pub use crate::f2::storage::codec::p1 as p1_codecs_ffi;
    pub use crate::f2::storage::common::MAX_ALLOC_SIZE;
    pub(crate) use crate::f2::storage::common::{
        col_f8_key, corrupt_err, err_from_buf, host_realloc, invalid_err, limit_err, maxalign_u64,
        opt_raw_slice, raw_slice, raw_slice_mut, scope_alloc, scope_alloc_huge, scope_alloc_t,
        scope_free, status_from_eb, unsupported_err, write_opt,
    };
    pub use crate::f2::storage::common::{maxalign, mcxt_alloc, range_within};
    pub use crate::f2::storage::granule::{
        dec as granule_dec_ffi, enc as granule_enc_ffi, enc_str as granule_enc_str_ffi,
        filter as granule_filter_ffi, part as granule_part_ffi, str_simd as granule_str_simd_ffi,
        vec as granule_vec_ffi,
    };
    pub use crate::f2::storage::l0::{
        del_ops as del_ops_ffi, delvec as delvec_ffi, gbuf as gbuf_ffi, ops as l0_ffi,
        rowbuf as rowbuf_ffi, uniq as uniq_ffi,
    };
    pub use crate::f2::storage::part::base as f2_part_ffi;
}
