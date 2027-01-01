use super::*;
use sift_abi::handles::{SiftAggElemEval, SiftScopeOps};
pub use sift_pg_base::abi::externs::sift_host_alloc_huge;
#[cfg(feature = "host-pg")]
pub use sift_pg_base::pg::server::sift_host_mcxt_register_cb;
#[cfg(feature = "host-pg")]
pub use sift_pg_base::pg::server::sift_rs_own;
#[cfg(feature = "host-pg")]
pub use sift_pg_col::host::agg::{sift_keymap_same_kind, sift_keymap_type, sift_scope_word_type};
#[derive(Debug)]
pub struct AggHost {
    pub sift_f2_bridge_granule_excluded:
        sift_pg_base::host_type!(rs_unsafe, (*const c_void, bool, u64, u64, u64), bool),
    pub sift_f2_tid_range_excludes: sift_pg_base::host_type!(rs_safe, (u64, u64, bool, u64, u64), bool),
    pub sift_rs_card_estimate:
        sift_pg_base::host_type!(rs_unsafe, (*const SiftCardStatsView, *const SiftCardQuery, *mut SiftCardEst), ()),
    pub sift_agg_spec_count_only: sift_pg_base::host_type!(c_unsafe, (*const CSiftAggSpec), bool),
    pub sift_index_quarantined: sift_pg_base::host_type!(c_unsafe, (*mut sift_abi::HostRel), bool),
    pub sift_agg_spec_cubeable: sift_pg_base::host_type!(rs_unsafe, (*const CSiftAggSpec, bool, bool, bool), bool),
    pub sift_scope_key_code: sift_pg_base::host_type!(c_unsafe, (u32, *mut CSiftKeyMap, usize), i64),
    pub scope_route_member: sift_pg_base::host_type!(
        rs_unsafe,
        (
            *const SiftScopeOps,
            *mut sift_abi::HostPlannerInfo,
            [*mut sift_abi::HostRelOptInfo; 2],
            *mut sift_abi::HostIndexOptInfo,
            i16
        ),
        Result<Option<(c_int, u32)>, sift_host::SiftError>
    ),
    pub scope_upper_paths: sift_pg_base::host_type!(rs_unsafe, (*const SiftScopeOps, *mut sift_abi::HostPlannerInfo, *mut sift_abi::HostRelOptInfo, *mut sift_abi::HostRelOptInfo, *mut sift_abi::PgGroupPathExtra), Result<(), sift_host::SiftError>),
    pub scope_route_key: sift_pg_base::host_type!(
        rs_unsafe,
        (
            *const SiftScopeOps,
            *mut sift_abi::HostPlannerInfo,
            [*mut sift_abi::HostRelOptInfo; 2],
            *mut sift_abi::HostIndexOptInfo,
            [i16; 2],
            bool
        ),
        Result<Option<(c_int, *mut sift_pg_sys::pg::Expr, u32)>, sift_host::SiftError>
    ),
    pub scope_topk_paths: sift_pg_base::host_type!(rs_unsafe, (*const SiftScopeOps, *mut sift_abi::HostPlannerInfo, *mut sift_abi::HostRelOptInfo, *mut sift_abi::HostRelOptInfo), Result<(), sift_host::SiftError>),
    pub sift_agg_elem_cells_ok_f2:
        sift_pg_base::host_type!(c_unsafe, (*const CSiftAggSpec, *const SiftAggElemEval, *mut u64, bool, bool), bool),
    pub sift_agg_elem_filter_only:
        sift_pg_base::host_type!(rs_unsafe, (*const CSiftAggSpec, *const sift_abi::handles::SiftAggElemEval), u64),
    pub sift_unnest_any: sift_pg_base::host_type!(
        rs_unsafe,
        (*const sift_abi::ffi::CSiftArrayLayout, *const u64, *const u64, *const u64, *mut u64, *mut u64),
        ()
    ),
    pub sift_unnest_count_codes: sift_pg_base::host_type!(
        rs_unsafe,
        (*const u32, *const u64, *const u32, *const u64, u32, *const u64, u32, u32, *mut u64),
        ()
    ),
    pub sift_unnest_done: sift_pg_base::host_type!(
        rs_unsafe,
        (*const CSiftUnnestIn, *const sift_planner::unnest_exec::CSiftUnnestCursor),
        bool
    ),
    pub sift_unnest_elem_mask:
        sift_pg_base::host_type!(rs_unsafe, (*const CSiftUnnestIn, *mut u64, *mut u32, *mut u32), u32),
    pub sift_unnest_expand: sift_pg_base::host_type!(
        rs_unsafe,
        (*const CSiftUnnestIn, *mut sift_planner::unnest_exec::CSiftUnnestCursor, *mut u32, *mut u32, u32, *mut u64),
        u32
    ),
    pub sift_unnest_semi: sift_pg_base::host_type!(rs_unsafe, (*const CSiftUnnestIn, *mut u64, *mut u64), u32),
    pub sift_unnest_weights: sift_pg_base::host_type!(rs_unsafe, (*const CSiftUnnestIn, *mut u32, *mut u64), u64),
    pub sift_agg_elem_eval_open: sift_pg_base::host_type!(
        c_unsafe,
        (*mut sift_abi::HostMemCtx, *const sift_abi::PgList),
        *mut sift_abi::handles::SiftAggElemEval
    ),
    pub sift_pg_map_granule_rows: sift_pg_base::host_type!(rs_unsafe, (), u32),
    pub f2_rel_fields: sift_pg_base::host_type!(
        rs_unsafe,
        (*mut sift_abi::HostRel, bool, *mut SiftErrBuf),
        (SiftStatus, ScanRelationFields)
    ),
    pub sift_f2_deferred_leaf_zone: sift_pg_base::host_type!(
        c_unsafe,
        (*mut c_void, c_int, *mut crate::f2::storage::abi::SiftZone, *mut u32),
        bool
    ),
    pub sift_f2_deferred_load_elems: sift_pg_base::host_type!(c_unsafe, (*mut c_void, c_int, *const u16, c_int), ()),
    pub sift_f2_ops_leaf_holds: sift_pg_base::host_type!(c_unsafe, (u32, bool, c_int, c_int), bool),
    pub sift_f2_part_dicts_answer: sift_pg_base::host_type!(
        rs_unsafe,
        (
            *mut sift_abi::HostRel,
            *mut sift_abi::HostF2Scan,
            *const crate::f2::storage::abi::structs::CSiftPartitionEntry,
            bool,
            *mut crate::f2::storage::abi::structs::CSiftF2PartPin,
            *const sift_abi::HostPendingIndex
        ),
        bool
    ),
    pub sift_f2_prefetch_window: sift_pg_base::host_type!(
        rs_unsafe,
        (
            *mut sift_abi::HostRel,
            *mut sift_abi::HostF2Scan,
            *mut crate::f2::storage::abi::structs::CSiftF2PartPin,
            *const c_void,
            *const crate::f2::storage::abi::structs::CSiftColSchema,
            *const crate::f2::storage::abi::base::CGranuleDesc,
            *const *const crate::f2::storage::abi::SiftZone,
            *const crate::f2::storage::abi::SiftZone,
            u32,
            *mut c_void,
            *const c_void,
            *mut sift_abi::HostSnap,
            *mut *const crate::f2::storage::abi::SiftZone,
            *mut bool,
            *const sift_abi::HostPendingIndex
        ),
        ()
    ),
    pub sift_f2_scan_pinned_frontier: sift_pg_base::host_type!(
        rs_unsafe,
        (
            *mut sift_abi::HostRel,
            *mut sift_abi::HostF2Scan,
            *const crate::f2::storage::abi::structs::CSiftColSchema,
            *mut crate::f2::storage::abi::structs::CSiftF2PartPin,
            *const c_void,
            *const c_void,
            c_int,
            *const sift_abi::HostPendingIndex,
            *mut sift_abi::HostSnap
        ),
        ()
    ),
    pub sift_f2_scan_point: sift_pg_base::host_type!(
        rs_unsafe,
        (
            *mut sift_abi::HostRel,
            *const sift_abi::HostF2Scan,
            *const crate::f2::storage::abi::structs::CSiftColSchema,
            *mut crate::f2::storage::abi::structs::CSiftF2PartPin,
            bool,
            *mut c_void
        ),
        *mut c_void
    ),
    pub sift_f2_scan_sink: sift_pg_base::host_type!(
        c_unsafe,
        (*mut sift_abi::HostF2Scan, *const c_void, *mut c_void, *const c_int, c_int),
        ()
    ),
    pub sift_f2_scan_sink_maybe: sift_pg_base::host_type!(
        rs_unsafe,
        (*mut sift_abi::HostF2Scan, *const c_void, *mut c_void, *const c_int, c_int),
        ()
    ),
    pub sift_f2_scan_stride_begin: sift_pg_base::host_type!(
        rs_unsafe,
        (
            *mut sift_abi::HostRel,
            *const sift_abi::HostF2Scan,
            *mut crate::f2::storage::abi::structs::CSiftF2PartPin,
            *mut c_void
        ),
        ()
    ),
    pub sift_f2_scan_stride_mask: sift_pg_base::host_type!(
        rs_unsafe,
        (
            *mut sift_abi::HostRel,
            *const crate::f2::storage::abi::structs::CSiftPart,
            *const c_void,
            u32,
            c_int,
            *mut u64
        ),
        ()
    ),
    pub sift_f2_walk_units_frontier: sift_pg_base::host_type!(
        rs_unsafe,
        (
            *mut sift_abi::HostRel,
            *mut c_void,
            *const c_void,
            *mut sift_abi::HostSnap,
            *const u64,
            c_int,
            *const c_void,
            *mut c_void
        ),
        ()
    ),
    pub sift_f2_zones_answer: sift_pg_base::host_type!(
        rs_unsafe,
        (
            *mut sift_abi::HostRel,
            *mut sift_abi::HostF2Scan,
            *mut crate::f2::storage::abi::structs::CSiftF2PartPin,
            *const crate::f2::storage::abi::structs::CSiftPartitionEntry,
            bool,
            *const sift_pg_base::abi::sift_types::CSiftPartDesc,
            *const sift_abi::HostPendingIndex
        ),
        bool
    ),
    pub sift_store_prefetch_advance: sift_pg_base::host_type!(rs_unsafe, (*mut c_void, u32), ()),
    pub sift_store_prefetch_close: sift_pg_base::host_type!(rs_unsafe, (*mut c_void), ()),
    pub sift_store_prefetch_morsel: sift_pg_base::host_type!(rs_unsafe, (*mut c_void, u32, u32), ()),
    pub sift_store_prefetch_window: sift_pg_base::host_type!(rs_unsafe, (*mut c_void, u32), ()),
    pub sift_agg_derived_preagg_share: sift_pg_base::host_type!(
        rs_unsafe,
        (*mut sift_abi::HostRel, *mut sift_abi::HostRel, *mut sift_abi::HostRel),
        f64
    ),
    pub sift_agg_preagg_compile_qual:
        sift_pg_base::host_type!(rs_unsafe, (*const sift_abi::PgNode, *mut CSiftPreaggQual, *mut c_int), bool),
    pub sift_agg_preagg_row_dim:
        sift_pg_base::host_type!(rs_unsafe, (*const sift_pg_base::abi::sift_types::SiftColDef), bool),
    pub sift_agg_preagg_find_cal_dim: sift_pg_base::host_type!(
        rs_unsafe,
        (
            &GranuleOffer<'_>,
            *const crate::f2::storage::compact::hybrid::splice::CSiftPreaggCubeDesc,
            c_int,
            c_int,
            i64,
            i64,
            bool
        ),
        c_int
    ),
    pub sift_agg_preagg_find_dim_kind: sift_pg_base::host_type!(
        rs_unsafe,
        (*const crate::f2::storage::compact::hybrid::splice::CSiftPreaggCubeDesc, c_int, u32),
        c_int
    ),
    pub sift_agg_preagg_find_dim: sift_pg_base::host_type!(
        rs_unsafe,
        (*const crate::f2::storage::compact::hybrid::splice::CSiftPreaggCubeDesc, c_int),
        c_int
    ),
    pub sift_agg_preagg_find_dist: sift_pg_base::host_type!(
        rs_unsafe,
        (*const crate::f2::storage::compact::hybrid::splice::CSiftPreaggCubeDesc, c_int),
        c_int
    ),
    pub sift_agg_preagg_find_meas: sift_pg_base::host_type!(
        rs_unsafe,
        (*const crate::f2::storage::compact::hybrid::splice::CSiftPreaggCubeDesc, c_int),
        c_int
    ),
    pub sift_agg_preagg_fn_map: sift_pg_base::host_type!(rs_safe, (u32), bool),
    pub sift_agg_preagg_fn_ok: sift_pg_base::host_type!(rs_safe, (u32), bool),
    pub sift_agg_preagg_fcols_cubeable:
        sift_pg_base::host_type!(rs_unsafe, (*const sift_abi::handles::SiftAggSpec), bool),
    pub sift_agg_colstat_forget: sift_pg_base::host_type!(c_unsafe, (*const sift_abi::ffi::CRelFileLocator), ()),
    pub sift_f2_call_part_sink: sift_pg_base::host_type!(
        c_unsafe,
        (*mut sift_abi::HostF2Scan, *const sift_pg_base::abi::sift_types::CSiftPartDesc, bool, *mut bool),
        bool
    ),
    pub sift_f2_call_sink: sift_pg_base::host_type!(rs_unsafe, (*mut sift_abi::HostF2Scan, *const CF2Batch), ()),
    pub sift_f2_agg_range_prune: sift_pg_base::host_type!(c_unsafe, (u32, *const sift_abi::PgList), f64),
    pub sift_f2_scan_bridge_granule_miss: sift_pg_base::host_type!(
        rs_unsafe,
        (*mut sift_abi::HostF2Scan, *const c_void, u32, *const sift_abi::ffi::CSiftTidIndexEntry),
        bool
    ),
    pub sift_f2_scan_bridge_part_skip: sift_pg_base::host_type!(
        rs_unsafe,
        (*mut sift_abi::HostF2Scan, bool, *const sift_pg_base::abi::sift_types::CSiftPartDesc),
        bool
    ),
    pub sift_f2_scan_bridge_probe: sift_pg_base::host_type!(rs_unsafe, (*mut sift_abi::HostRel, *mut sift_abi::HostF2Scan, *const c_void, u32, *mut c_void, *const c_void, *const c_void, *const sift_abi::HostPendingIndex, bool, *mut sift_abi::HostSnap, *mut u64, *mut *mut u64, *mut u64, *mut bool, *mut bool), Result<c_int, sift_host::SiftError>),
    pub sift_f2_scan_slab_bridge:
        sift_pg_base::host_type!(rs_unsafe, (*mut sift_abi::HostF2Scan, *const u64, c_int), *mut u64),
    pub sift_f2_scan_tid_granule_miss: sift_pg_base::host_type!(
        rs_unsafe,
        (*const sift_abi::HostF2Scan, *const c_void, u32, *const sift_abi::ffi::CSiftTidIndexEntry),
        bool
    ),
    pub sift_f2_scan_tid_part_skip: sift_pg_base::host_type!(
        rs_unsafe,
        (*const sift_abi::HostF2Scan, bool, *const sift_pg_base::abi::sift_types::CSiftPartDesc),
        bool
    ),
    pub sift_f2_colview_decoded_bytes: sift_pg_base::host_type!(
        rs_unsafe,
        (*const crate::f2::storage::abi::structs::CColView, c_int, *const u16, c_int),
        u64
    ),
    pub sift_f2_scan_decode_payload_views: sift_pg_base::host_type!(rs_unsafe, (*const sift_abi::HostF2Scan, *const SiftColSchema, *const c_void, c_int, *const u16, c_int, *mut crate::f2::storage::abi::structs::CColView), Result<(), sift_host::SiftError>),
    pub sift_f2_scan_decode_pred_views: sift_pg_base::host_type!(rs_unsafe, (*const sift_abi::HostF2Scan, *const SiftColSchema, *const c_void, *const bool, c_int, *const u16, c_int, *mut crate::f2::storage::abi::structs::CColView), Result<(), sift_host::SiftError>),
    pub sift_f2_pending_granule: sift_pg_base::host_type!(
        rs_unsafe,
        (*const c_void, u32, *const sift_abi::HostPendingIndex, *const sift_abi::ffi::CSiftTidIndexEntry),
        bool
    ),
    pub sift_f2_scan_lead_range: sift_pg_base::host_type!(
        c_unsafe,
        (*mut sift_abi::HostRel, *const sift_pg_sys::pg::ScanKeyData, c_int),
        CSiftF2KeyRange
    ),
    pub sift_f2_scan_set_plan: sift_pg_base::host_type!(c_unsafe, (*mut c_void, *const c_void), ()),
    pub sift_f2_scan_set_bridge:
        sift_pg_base::host_type!(rs_unsafe, (*mut c_void, *const c_void, *mut u64, *mut u64), ()),
    pub sift_f2_scan_skip_parts: sift_pg_base::host_type!(rs_unsafe, (*mut c_void, *const u64, c_int), ()),
    pub sift_f2_scan_used_cols: sift_pg_base::host_type!(
        rs_unsafe,
        (*const sift_abi::HostF2Scan, *const SiftColSchema, *mut bool, *mut bool),
        c_int
    ),
    pub sift_f2_heap_verdict: sift_pg_base::host_type!(rs_unsafe, (*const sift_abi::HostF2Scan, *const bool), u32),
    pub sift_f2_row_verdict: sift_pg_base::host_type!(rs_unsafe, (*const SiftColSchema, *const sift_abi::HostF2Scan, *const crate::f2::storage::abi::structs::CColView, *const bool, c_int), Result<u32, sift_host::SiftError>),
    pub sift_f2_scan_window: sift_pg_base::host_type!(rs_unsafe, (*mut sift_abi::HostF2Scan, *mut u64, c_int), u32),
    pub sift_f2_entry_meets_keys:
        sift_pg_base::host_type!(rs_unsafe, (*const c_void, *const CSiftF2KeySetPrefix), bool),
    pub sift_f2_prune_exclude_part: sift_pg_base::host_type!(rs_unsafe, (*mut sift_abi::HostRel, *const crate::f2::storage::part::pull_prune::abi::CSiftColPrune, c_int, *const SiftColSchema, *const sift_abi::handles::SiftPart, *const c_void, *const *const crate::f2::storage::abi::SiftZone, u32, u32, *const c_void, c_int), Result<bool, sift_host::SiftError>),
    pub sift_f2_prune_preload_zones: sift_pg_base::host_type!(
        rs_unsafe,
        (
            *mut sift_abi::HostRel,
            *const crate::f2::storage::part::pull_prune::abi::CSiftColPrune,
            c_int,
            *const sift_abi::handles::SiftPart,
            *const c_void,
            *mut *mut crate::f2::storage::abi::SiftZone
        ),
        Result<*mut *mut crate::f2::storage::abi::SiftZone, sift_host::SiftError>
    ),
    pub sift_f2_sparse_preload_zones: sift_pg_base::host_type!(rs_unsafe, (*mut sift_abi::HostRel, *const sift_abi::handles::SiftPart, *const core::ffi::c_void, *const sift_pg_col::host::types::SiftColSchema, *const crate::storage::l0::zone_verdict::SiftColPred, core::ffi::c_int, *const u32, u32, *mut crate::storage::l0::zone_verdict::SiftZone, *mut bool), Result<(), sift_host::SiftError>),
    pub sift_f2_zones_exclude_part: sift_pg_base::host_type!(rs_unsafe, (&sift_abi::HostRel, &sift_abi::HostF2Scan, *const SiftColSchema, *const sift_abi::handles::SiftPart, *const c_void, *const *const crate::f2::storage::abi::SiftZone, u32, u32, *const c_void, c_int), Result<bool, sift_host::SiftError>),
    pub sift_f2_zones_filter_batch: sift_pg_base::host_type!(
        rs_unsafe,
        (
            &sift_abi::HostRel,
            &sift_abi::HostF2Scan,
            *const SiftColSchema,
            *const sift_abi::handles::SiftPart,
            *const c_void,
            *const *const crate::f2::storage::abi::SiftZone,
            *const u32,
            *const c_void,
            u32,
            *const c_void,
            c_int
        ),
        Result<*mut bool, sift_host::SiftError>
    ),
    pub sift_f2_prune_leaves: sift_pg_base::host_type!(
        rs_unsafe,
        (*const crate::f2::storage::part::pull_prune::abi::CSiftColPrune, c_int, *mut bool),
        ()
    ),
    pub sift_f2_zone_admits: sift_pg_base::host_type!(rs_unsafe, (*mut sift_abi::HostRel, *const SiftColSchema, *mut sift_abi::handles::SiftF2PartPin, *const crate::f2::storage::part::pull_prune::abi::CSiftColPrune, u32, u32, *const c_void, c_int, *const i16), Result<bool, sift_host::SiftError>),
    pub sift_f2_zones_exclude: sift_pg_base::host_type!(rs_unsafe, (*mut sift_abi::HostRel, *const sift_abi::HostF2Scan, *const sift_pg_col::host::types::SiftColSchema, *mut sift_abi::handles::SiftF2PartPin, u32, u32, *const core::ffi::c_void, core::ffi::c_int), Result<bool, sift_host::SiftError>),
    pub sift_f2_zones_leaves: sift_pg_base::host_type!(rs_unsafe, (*const sift_abi::HostF2Scan, *mut bool), ()),
    pub sift_f2_pull_stats: sift_pg_base::host_type!(rs_unsafe, (*const c_void), *const c_void),
    pub sift_aux_check:
        sift_pg_base::host_type!(c_unsafe, (*const CSiftAuxPart, u16, *const c_void, u64), *const c_char),
    pub sift_aux_check_absent: sift_pg_base::host_type!(c_unsafe, (*const CSiftAuxPart, u16), *const c_char),
    pub sift_aux_checked: sift_pg_base::host_type!(c_safe, (u16), bool),
    pub sift_aux_schema:
        sift_pg_base::host_type!(c_unsafe, (*const CSiftAuxPart, *const u8, u64, *mut CSiftAuxSchema), *const c_char),
    pub sift_f2_collation_undecided:
        sift_pg_base::host_type!(rs_unsafe, (*const crate::f2::storage::l0::zone_verdict::SiftColPred), bool),
    pub sift_f2_pred_int_refuse: sift_pg_base::host_type!(
        rs_unsafe,
        (
            *const sift_pg_base::abi::sift_types::SiftColDef,
            *const crate::f2::storage::l0::zone_verdict::SiftColPred,
            *const crate::f2::storage::abi::structs::CColView,
            c_int,
            *mut u64
        ),
        bool
    ),
    pub sift_f2_pred_row: sift_pg_base::host_type!(rs_unsafe, (*const sift_pg_base::abi::sift_types::SiftColDef, *const crate::f2::storage::l0::zone_verdict::SiftColPred, *mut CSiftPredSet, *const crate::f2::storage::abi::structs::CColView, c_int), Result<u32, sift_host::SiftError>),
    pub sift_f2_undecided: sift_pg_base::host_type!(
        rs_unsafe,
        (*const sift_pg_base::abi::sift_types::SiftColDef, *const crate::f2::storage::l0::zone_verdict::SiftColPred),
        bool
    ),
    pub sift_f2_pred_i64_set: sift_pg_base::host_type!(
        c_unsafe,
        (*mut CSiftPredSet, *const crate::f2::storage::l0::zone_verdict::SiftColPred, *mut u32),
        *const i64
    ),
    pub sift_f2_pred_sets_new: sift_pg_base::host_type!(c_unsafe, (*mut HostMemCtx, c_int), *mut CSiftPredSet),
    pub sift_store_prefetch_was_offered: sift_pg_base::host_type!(rs_unsafe, (*mut c_void, u32, *mut bool), bool),
    pub sift_store_gen_skipped: sift_pg_base::host_type!(rs_unsafe, (*const u64, c_int, u64), bool),
    pub sift_store_time_may_hold:
        sift_pg_base::host_type!(rs_unsafe, (*const CSiftStoreTimeWindow, bool, i64, i64, bool), bool),
    pub sift_r3_rs_num64_datum: sift_pg_base::host_type!(rs_unsafe, (i64, u8, *mut u64, *mut SiftErrBuf), SiftStatus),
    pub sift_col_plan_synopsis_has_preagg: sift_pg_base::host_type!(
        rs_unsafe,
        (*mut sift_abi::HostRel, *const sift_abi::handles::SiftPlanSnapshot, *mut bool),
        bool
    ),
    pub sift_col_plan_synopsis_has_preagg_meta:
        sift_pg_base::host_type!(rs_unsafe, (*mut sift_abi::HostRel, *mut bool), bool),
    pub sift_col_plan_synopsis_refresh: sift_pg_base::host_type!(c_unsafe, (*mut sift_abi::HostRel, bool, bool), ()),
    pub fmix64: sift_pg_base::host_type!(rs_safe, (u64), u64),
}
