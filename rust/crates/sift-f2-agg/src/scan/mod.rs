//! Core Format 2 granule scan engine (`src/col/f2/agg/scan*.c`).
//!
//! Coordinates:
//! - Granule zone pruning & `FILTER` proof elision ([`filter_proof`])
//! - Fused multi-arm `arms_sink()` with RAII proof guards ([`arms`])
//! - Map member / JSONB exception decoding with deferred 3VL raise masks ([`member`])
//! - Block-0 cost synopsis, `SEC_AGG_TOTALS` O(1) shortcuts, and Top-N pruning ([`shortcuts`])
//! - `sift_table` morsel planning and execution.

pub mod fill_engine;
pub mod fill_vec;
pub mod frontier;
pub mod map_match;
pub mod plan;
pub mod sink_pull;
pub mod source_batch;
pub mod source_merge;

pub use frontier::{
    FrontierBound, FrontierGran, FrontierPart, OrdRowCmpKeysArgs, OrdWin, PrefetchSpans,
    RescanBound, attr_num64_scale, dyn_int_range, live_rows_mask, ord_cur_granule_lookup,
    ord_fan_in_window, ord_heap_heapify, ord_heap_sift_down, ord_req_keep, ord_row_cmp_keys,
    range_bound_limits, rescan_rows_window, router_is_sparse, sort_frontier_grans,
    sort_frontier_parts, store_attr_leaves, table_dict_leaves_mask,
};
pub use sink_pull::{
    SIFT_COLTAG_ARRAY, SIFT_COLTAG_BOOLEAN, SIFT_COLTAG_JNULL, SIFT_COLTAG_NONE,
    SIFT_COLTAG_NUMBER, SIFT_COLTAG_OBJECT, SIFT_COLTAG_ROOTKEY, SIFT_COLTAG_STRING,
    SIFT_COLTAG_UNKNOWN, SIFT_COLTAG_UNSURE, SIFT_ELEM_KIND_VALUE, elem_kind_val, elem_unheld,
    fill_jtype_slice, init_live_mask, jtype_name, live_any, live_slice_any,
    poison_parents_from_exc, pull_array_unheld, pull_gen_skipped, pull_holds_payload,
    pull_vec_cell_size, push_unique_leaf,
};
