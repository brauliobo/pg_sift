//! Transitional module aliases preserving legacy wave paths for active sibling
//! branches and integration tests.

#![allow(unused_imports)]

pub mod storage {
    pub(crate) use crate::f2_store::abi::PG_MAX_ALLOC_SIZE;
    #[cfg(feature = "host-pg")]
    pub use crate::f2_store::col_delta;
    pub(crate) use crate::f2_store::common::{
        collect_c_blobs, host_palloc, host_palloc_copy, host_palloc_slice, host_pfree,
        host_repalloc,
    };
    pub use crate::f2_store::cube::{core as cube, fit as cube_fit};
    pub use crate::f2_store::meta::{
        aux_budget, daymask, key_enc, key_marks, key_plan, key_plan_probe, lazy, mstats,
        mstats_build, stats, ttl, ux,
    };
    #[cfg(feature = "host-pg")]
    pub use crate::f2_store::store;
    pub use crate::f2_store::tier::{core as tier, obj as tier_obj, obj_parse as tier_obj_parse};
}

pub mod flip3 {
    pub use crate::f2_store::codec::{
        blob as codec_blob_ffi, cfilt_simd as cfilt_simd_ffi, core as codec_ffi,
        kern as codec_kern_ffi, shred_kern as shred_kern_ffi, shred_spec as shred_spec_ffi,
    };
    #[cfg(feature = "host-pg")]
    pub use crate::f2_store::codec::{
        cfilt_cc as cfilt_cc_ffi, granule_float as granule_float_ffi,
        granule_promo as granule_promo_ffi, granule_tid as granule_tid_ffi,
        shred_dyn as shred_dyn_ffi, skip as skip_ffi,
    };
    pub(crate) use crate::f2_store::common::corrupt_data;
    #[cfg(feature = "host-pg")]
    pub use crate::f2_store::cube::{
        list as cube_list_ffi, meas as cube_meas_ffi, opt_v2 as cube_opt_v2_ffi,
    };
    pub use crate::f2_store::meta::{planner_math as planner_math_ffi, rel_view as rel_view_ffi};
    #[cfg(feature = "host-pg")]
    pub use crate::f2_store::tier::page as tier_page_ffi;
}

#[cfg(feature = "host-pg")]
pub mod derived_compact {
    pub use crate::f2_store::abi::{
        INVALID_BLOCK_NUMBER, SIFT_BOUND_BYTES, SIFT_MANIFEST_TIME_COLS, SiftColDeltaAnchor,
        SiftPartBuf, SiftPartDesc, SiftPartitionEntry, SiftSpan,
    };
    pub(crate) use crate::f2_store::common::{
        host_alloc_bytes, host_free_ptr, part_buf_append, part_buf_free, part_buf_reserve,
        read_u32_le, read_u64_le,
    };
    pub use crate::f2_store::compact::{core as compact, epoch as compact_epoch};
    pub use crate::f2_store::cube::scope;
    pub use crate::f2_store::derived::core as derived;
    pub use crate::f2_store::preagg::{
        rollup as preagg_rollup, soa as preagg_soa, types as preagg_types,
    };
}

#[cfg(feature = "host-pg")]
pub mod part_l0 {
    pub use crate::f2_store::codec::{cfilt_kern, cfilt_types, cfilt_vert};
    pub(crate) use crate::f2_store::common::{host_alloc_raw, host_grow_copy};
    pub use crate::f2_store::l0::{
        delvec_wire as delvec_l0_wire, rdep, rdep_read, rowbuf_reorder, rowbuf_sort, vers_codec,
        zone_verdict,
    };
}

#[cfg(feature = "host-pg")]
pub mod pc {
    pub(crate) use crate::f2_store::abi::{
        CSiftFfiFrame, sift_ffi_frame_pop, sift_ffi_frame_push, sift_host_pg_mcxt_delete,
        sift_host_pg_mcxt_reset, sift_pg_raise_status,
    };
    pub(crate) use crate::f2_store::common::{
        copy_slice_to_pg, err_from_buf, opt_cstr_str, pg_alloc_cur, pg_alloc_in, pg_mcxt_delete,
        pg_mcxt_reset, pg_rs_call, pg_rs_call_out, pg_rs_seg_call,
    };
    pub use crate::f2_store::compact::{
        lineage as compact_lineage, plan as compact_plan, skip as compact_skip_ffi, vacuum_vm,
        xform as compact_xform_ffi,
    };
    pub use crate::f2_store::derived::{apply as derived_apply, split as derived_split};
    pub use crate::f2_store::lookup::{
        build_read as lookup_build_read_ffi, codecs as lookup_codecs_ffi,
        decl_cache as lookup_decl_cache_ffi, deps_writer as lookup_deps_writer_ffi,
        dict as lookup_dict_ffi, impact as lookup_impact_ffi, raw_map as lookup_raw_map,
        raw_remap as lookup_raw_remap, route as lookup_route_ffi,
    };
    pub use crate::f2_store::preagg::{
        engine as preagg_engine, v2_add as preagg_v2_add, v2_join as preagg_v2_join,
        v2_read as preagg_v2_read, v2_stage as preagg_v2_stage, v2_wire as preagg_v2_wire,
    };
    pub use crate::f2_store::tier::{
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
