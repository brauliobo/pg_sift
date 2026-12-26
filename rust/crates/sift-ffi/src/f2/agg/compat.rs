//! Transitional module aliases preserving legacy `f2e_f2agg_ffi` and `f2_source` paths
//! for active sibling branches and integration tests.

#![allow(unused_imports)]

pub mod f2e_f2agg_ffi {
    pub(crate) use crate::f2::agg::abi_readers;
    pub(crate) use crate::f2::agg::abi_readers::*;
    pub use crate::f2::agg::common::PG_MAX_ALLOC_SIZE;
    pub(crate) use crate::f2::agg::common::{
        dict_lookup_str, ensure_u32_buf, fmix64, fnv1a_64, host_alloc_in, host_alloc_typed,
        host_free_ptr, host_realloc_ptr, make_sift_vec, pg_f8_cmp, preagg_trunc_stride,
        slice_from_raw_mut_opt, slice_from_raw_opt,
    };
    pub(crate) use crate::f2::agg::leaf::{bridge as leaf_bridge, ops as leaf_f2e};
    pub use crate::f2::agg::map::{
        abi as map_abi, bind as map_bind_ffi, bound as map_bound_ffi, contract as map_contract_ffi,
        cover as map_cover_ffi, dim as map_dim_ffi, emit as map_emit_ffi, fold as map_fold_ffi,
        kmap as map_kmap_ffi, month_day as map_preagg_month_day,
    };
    pub(crate) use crate::f2::agg::map_helpers;
    pub(crate) use crate::f2::agg::map_helpers::*;
    pub use crate::f2::agg::preagg::{
        cells as preagg_cells, core as preagg_core_ffi, cost_hdr as preagg_cost_hdr,
        count as preagg_count, dist as preagg_dist, elem as preagg_elem,
        elem_month as preagg_elem_month, elem_where as preagg_elem_where, filter as preagg_filter,
        live as preagg_live_ffi, map as preagg_map, patch as preagg_patch, scope as preagg_scope,
        soa as preagg_soa, source_plan as preagg_source_plan_ffi,
        source_preds as preagg_source_preds, time as preagg_time,
    };
    pub use crate::f2::agg::proj::merge as proj_merge;
    pub use crate::f2::agg::scan::{
        batch as agg_source_batch, bridge as scan_bridge, chunk_filter as scan_chunk_filter,
        fill as scan_fill_ffi, topn_unnest as scan_topn_unnest_ffi, unit_zones,
        verdict as scan_verdict, zones as scan_zones,
    };
    pub use crate::f2::agg::sink::image as sink_ext_image;
    pub use crate::f2::agg::source::{
        check_aux as check_aux_ffi, check_aux_api, col_delta as col_delta_ffi,
        derived_keys_bind as derived_keys_bind_ffi, pred, pred_ext, root as f2_root_ffi,
        store_prune, totals as agg_totals,
    };
    pub use crate::f2::agg::stats::{card_mstats, card_shm, colstat, synopsis};
    pub use crate::f2::agg::two::star_read as two_preagg_star_read;
}

pub mod f2_source {
    pub use crate::f2::agg::common;
    pub(crate) use crate::f2::agg::common::*;
    pub(crate) use crate::f2::agg::consts;
    pub use crate::f2::agg::leaf::{
        pg_bridge_a, pg_bridge_a2, pg_bridge_a3, pg_bridge_b, pg_leaf, pg_leaf_ext, pg_req,
        trampolines, trampolines_ext,
    };
    pub use crate::f2::agg::map::{
        cohort_kmap, cohort_kmap as agg_cohort_kmap_ffi, dpred as map_dpred,
    };
    pub use crate::f2::agg::preagg::{live_elem as preagg_live_elem, ord as preagg_ord};
    pub use crate::f2::agg::proj::{
        am as proj_am, ctx as proj_ctx, ctx_key as proj_ctx_key, host as host_proj,
        host_store as proj_host_store, ord_frontier, ord_ops, ord_ops as migrated_ord_ops,
        ord_ops_ext, qual_ops, qual_ops as migrated_qual_ops, qual_store, sort as proj_sort,
        sort_exec as proj_sort_exec, sort_ios as proj_sort_ios, sort_open as proj_sort_open,
    };
    pub use crate::f2::agg::scan::{
        am_exec as scan_am_exec, fetch_part as scan_fetch_part, frontier as scan_frontier,
        frontier_pin as scan_frontier_pin, ord_cursor as scan_ord_cursor,
        ord_emit as scan_ord_emit, ord_exec as scan_ord_exec, ord_stream as scan_ord_stream,
        rescan as scan_rescan, zones_dyn,
    };
    pub use crate::f2::agg::sink::{
        child as sink_ext_child, core as sink_ext_core, granule as sink_ext_granule,
        helpers as sink_ext_helpers, patch as sink_ext_patch, slice as sink_ext_slice,
        table as sink_ext_table,
    };
    pub use crate::f2::agg::source::{
        datum_sink as agg_datum_sink, plan_injective as agg_plan_injective,
        qual_dim as agg_qual_dim, read as agg_read, read_ext as agg_read_ext,
        scan_arms as agg_scan_arms, small as agg_small, store_ops_prefetch, store_plan,
        store_schema_ops, table_arms as agg_table_arms,
    };
    pub use crate::f2::agg::two::{
        core as agg_two_core_ffi, core as two_core, fill as agg_two_fill_ffi, fill as two_fill,
        fold as two_fold, preagg as two_preagg, shared as two_shared,
    };
}
