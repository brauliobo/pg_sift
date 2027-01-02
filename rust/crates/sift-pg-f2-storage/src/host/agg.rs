use super::*;
use crate::storage::abi::base::{CGranuleDesc, CSecDirEntry, CVariantExcSummary};
use crate::storage::abi::structs::{CSiftColSchema, CSiftF2PartPin};
use crate::storage::build::scan::types::{CPartPreds, CSiftPointCands};
use crate::storage::l0::zone_verdict::SiftZone;
use core::ptr::NonNull;
use sift_abi::handles::{SiftAggElemEval, SiftScopeOps};
pub use sift_pg_base::abi::externs::sift_host_alloc_huge;
#[cfg(feature = "host-pg")]
pub use sift_pg_base::pg::server::sift_host_mcxt_register_cb;
#[cfg(feature = "host-pg")]
pub use sift_pg_base::pg::server::sift_rs_own;
use sift_pg_base::pg::{borrow::PgRef, planning::Planning};
#[cfg(feature = "host-pg")]
pub use sift_pg_col::host::agg::{sift_keymap_same_kind, sift_keymap_type, sift_scope_word_type};
use sift_pg_col::host::types::CSiftPart;
use sift_pg_sys::pg::{IndexOptInfo, RelOptInfo};
#[derive(Debug)]
pub struct AggHost {
    pub sift_f2_bridge_granule_excluded:
        sift_pg_base::host_type!(rs_unsafe, (*const c_void, bool, u64, u64, u64), bool),
    pub sift_f2_tid_range_excludes: sift_pg_base::host_type!(rs_safe, (u64, u64, bool, u64, u64), bool),
    pub sift_rs_card_estimate:
        sift_pg_base::host_type!(rs_unsafe, (*const SiftCardStatsView, *const SiftCardQuery, *mut SiftCardEst), ()),
    pub sift_agg_spec_count_only: sift_pg_base::host_type!(c_unsafe, (*const CSiftAggSpec), bool),
    pub sift_index_quarantined: sift_pg_base::host_type!(c_unsafe, (*mut sift_abi::HostRel), bool),
    pub sift_agg_spec_cubeable: sift_pg_base::host_type!(rs_unsafe, (&CSiftAggSpec, bool, bool, bool), bool),
    pub sift_scope_key_code: sift_pg_base::host_type!(c_unsafe, (u32, *mut CSiftKeyMap, usize), i64),
    pub scope_route_member: sift_pg_base::host_type!(
        rs_unsafe, (&'static SiftScopeOps, Planning<'p>, [Option<PgRef<'p, RelOptInfo>>; 2], Option<PgRef<'p, IndexOptInfo>>, i16),
        Result<Option<(c_int, u32)>, sift_host::SiftError>, 'p
    ),
    pub scope_upper_paths: sift_pg_base::host_type!(
        rs_unsafe, (&'static SiftScopeOps, Planning<'p>, Option<PgRef<'p, RelOptInfo>>, Option<PgRef<'p, RelOptInfo>>, Option<PgRef<'p, sift_abi::PgGroupPathExtra>>),
        Result<(), sift_host::SiftError>, 'p
    ),
    pub scope_route_key: sift_pg_base::host_type!(
        rs_unsafe, (&'static SiftScopeOps, Planning<'p>, [Option<PgRef<'p, RelOptInfo>>; 2], Option<PgRef<'p, IndexOptInfo>>, [i16; 2], bool),
        Result<Option<(c_int, PgRef<'p, sift_pg_sys::Node>, u32)>, sift_host::SiftError>, 'p
    ),
    pub scope_topk_paths: sift_pg_base::host_type!(
        rs_unsafe, (&'static SiftScopeOps, Planning<'p>, Option<PgRef<'p, RelOptInfo>>, PgRef<'p, RelOptInfo>),
        Result<(), sift_host::SiftError>, 'p
    ),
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
        rs_unsafe,
        (&crate::storage::build::scan::sparse_gran::F2DeferredLoadCtx, c_int),
        Result<Option<(crate::storage::l0::zone_verdict::SiftZone, u32)>, sift_host::SiftError>
    ),
    pub sift_f2_deferred_load_elems: sift_pg_base::host_type!(rs_unsafe, (&mut crate::storage::build::scan::sparse_gran::F2DeferredLoadCtx, c_int, &[u16]), Result<(),sift_host::SiftError>),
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
        rs_unsafe, (crate::storage::build::scan::exec_gran::PrefetchWindow<'_>), Result<(), sift_host::SiftError>
    ),
    pub sift_f2_scan_pinned_frontier: sift_pg_base::host_type!(rs_unsafe, (&sift_abi::HostRel, &sift_abi::HostF2Scan, &CSiftColSchema, &mut CSiftF2PartPin, &CPartPreds, &[[u32;2]], Option<&sift_abi::HostPendingIndex>, Option<&sift_abi::HostSnap>), Result<(), sift_host::SiftError>),
    pub sift_f2_scan_point: sift_pg_base::host_type!(rs_unsafe, (&sift_abi::HostRel, &sift_abi::HostF2Scan, &CSiftColSchema, &mut CSiftF2PartPin, bool, &mut CSiftPointCands), Result<bool, sift_host::SiftError>),
    pub sift_f2_scan_stride_begin: sift_pg_base::host_type!(rs_unsafe, (&sift_abi::HostRel, &sift_abi::HostF2Scan, &mut CSiftF2PartPin, &mut CPartPreds), Result<(), sift_host::SiftError>),
    pub sift_f2_scan_stride_mask: sift_pg_base::host_type!(rs_unsafe, (&sift_abi::HostRel, &crate::storage::abi::structs::CSiftPart, &CPartPreds, u32, c_int, &mut [u64]), Result<(), sift_host::SiftError>),
    pub sift_f2_walk_units_frontier: sift_pg_base::host_type!(rs_unsafe, (
        &sift_abi::HostRel, &sift_abi::HostF2Scan, &sift_pg_table::types::CPlanSnapshot,
        Option<&sift_abi::HostSnap>, &[u64],
        &mut dyn FnMut(&crate::storage::build::scan::types::CF2Unit) -> Result<(), sift_host::SiftError>
    ), Result<(), sift_host::SiftError>),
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
        rs_safe,
        (&sift_abi::HostRel, &sift_abi::HostRel, &sift_abi::HostRel),
        Result<f64, sift_host::SiftError>
    ),
    pub sift_agg_preagg_compile_qual: sift_pg_base::host_type!(rs_unsafe, (Option<&sift_abi::PgNode>, &mut CSiftPreaggQual, &mut c_int), Result<bool, sift_host::SiftError>),
    pub sift_agg_preagg_row_dim: sift_pg_base::host_type!(rs_safe, (&sift_pg_base::abi::sift_types::SiftColDef), bool),
    pub sift_agg_preagg_find_cal_dim: sift_pg_base::host_type!(
        rs_safe,
        (&GranuleOffer<'_>, &crate::storage::preagg::types::SiftPreaggCubeDesc, c_int, c_int, i64, i64, bool),
        c_int
    ),
    pub sift_agg_preagg_find_dim_kind:
        sift_pg_base::host_type!(rs_safe, (&crate::storage::preagg::types::SiftPreaggCubeDesc, c_int, u32), c_int),
    pub sift_agg_preagg_find_dim:
        sift_pg_base::host_type!(rs_safe, (&crate::storage::preagg::types::SiftPreaggCubeDesc, c_int), c_int),
    pub sift_agg_preagg_find_dist:
        sift_pg_base::host_type!(rs_safe, (&crate::storage::preagg::types::SiftPreaggCubeDesc, c_int), c_int),
    pub sift_agg_preagg_find_meas:
        sift_pg_base::host_type!(rs_safe, (&crate::storage::preagg::types::SiftPreaggCubeDesc, c_int), c_int),
    pub sift_agg_preagg_fn_map: sift_pg_base::host_type!(rs_safe, (u32), bool),
    pub sift_agg_preagg_fn_ok: sift_pg_base::host_type!(rs_safe, (u32), bool),
    pub sift_agg_preagg_fcols_cubeable: sift_pg_base::host_type!(rs_unsafe, (&CSiftAggSpec), bool),
    pub sift_agg_colstat_forget: sift_pg_base::host_type!(c_unsafe, (*const sift_abi::ffi::CRelFileLocator), ()),
    pub sift_f2_call_part_sink: sift_pg_base::host_type!(
        c_unsafe,
        (&sift_abi::HostF2Scan, *const sift_pg_base::abi::sift_types::CSiftPartDesc, bool, *mut bool),
        bool
    ),
    pub sift_f2_call_sink: sift_pg_base::host_type!(rs_unsafe, (*mut sift_abi::HostF2Scan, *const CF2Batch), ()),
    pub sift_f2_agg_range_prune: sift_pg_base::host_type!(c_unsafe, (u32, *const sift_abi::PgList), f64),
    pub sift_f2_scan_bridge_granule_miss: sift_pg_base::host_type!(
        rs_unsafe,
        (&sift_abi::HostF2Scan, bool, &sift_pg_col::host::types::CTidIndexEntry),
        bool
    ),
    pub sift_f2_scan_part_skip: sift_pg_base::host_type!(
        rs_unsafe,
        (&sift_abi::HostF2Scan, bool, &sift_pg_base::abi::sift_types::CSiftPartDesc),
        bool
    ),
    pub sift_f2_scan_bridge_probe: sift_pg_base::host_type!(rs_unsafe, (*mut sift_abi::HostRel, *mut sift_abi::HostF2Scan, *const c_void, u32, *mut c_void, *const c_void, *const c_void, *const sift_abi::HostPendingIndex, bool, *mut sift_abi::HostSnap, *mut u64, *mut *mut u64, *mut u64, *mut bool, *mut bool), Result<c_int, sift_host::SiftError>),
    pub sift_f2_scan_slab_bridge: sift_pg_base::host_type!(
        rs_unsafe,
        (&sift_abi::HostF2Scan, &[u64]),
        Result<Option<core::ptr::NonNull<u64>>, sift_host::SiftError>
    ),
    pub sift_f2_scan_tid_granule_miss: sift_pg_base::host_type!(
        rs_unsafe,
        (&sift_abi::HostF2Scan, bool, &sift_pg_col::host::types::CTidIndexEntry),
        bool
    ),
    pub sift_f2_scan_lead_range: sift_pg_base::host_type!(
        c_unsafe,
        (*mut sift_abi::HostRel, *const sift_pg_sys::pg::ScanKeyData, c_int),
        CSiftF2KeyRange
    ),
    pub sift_f2_scan_set_plan: sift_pg_base::host_type!(c_unsafe, (*mut c_void, *const c_void), ()),
    pub sift_f2_scan_used_cols: sift_pg_base::host_type!(
        rs_unsafe,
        (&sift_abi::HostF2Scan, &sift_pg_table::col::api::SiftColSchema, &mut [bool]),
        usize
    ),
    pub sift_f2_row_verdict: sift_pg_base::host_type!(rs_unsafe, (&SiftColSchema, &sift_abi::HostF2Scan, &[crate::f2::storage::abi::structs::CColView], &[bool], c_int), Result<u32, sift_host::SiftError>),
    pub sift_f2_scan_window: sift_pg_base::host_type!(rs_unsafe, (&sift_abi::HostF2Scan, &mut [u64]), u32),
    pub sift_f2_prune_exclude_part: sift_pg_base::host_type!(rs_unsafe, (&sift_abi::HostRel, &[crate::storage::part::pull_prune::abi::CSiftColPrune], &SiftColSchema, &CSiftPart, Option<&CSecDirEntry>, &[Option<NonNull<SiftZone>>], u32, u32, &[CVariantExcSummary]), Result<bool, sift_host::SiftError>),
    pub sift_f2_prune_preload_zones: sift_pg_base::host_type!(
        rs_unsafe,
        (
            &sift_abi::HostRel,
            &[crate::storage::part::pull_prune::abi::CSiftColPrune],
            &CSiftPart,
            Option<&CSecDirEntry>
        ),
        Result<Option<Vec<Option<NonNull<SiftZone>>>>, sift_host::SiftError>
    ),
    pub sift_f2_sparse_preload_zones: sift_pg_base::host_type!(rs_unsafe, (&sift_abi::HostRel, &CSiftPart, Option<&CSecDirEntry>, &SiftColSchema, &[crate::storage::l0::zone_verdict::SiftColPred], &[u32], &mut [SiftZone], &mut [bool]), Result<(), sift_host::SiftError>),
    pub sift_f2_zones_exclude_part: sift_pg_base::host_type!(rs_unsafe, (&sift_abi::HostRel, &sift_abi::HostF2Scan, &SiftColSchema, &CSiftPart, Option<&CSecDirEntry>, &[Option<NonNull<SiftZone>>], u32, u32, &[CVariantExcSummary]), Result<bool, sift_host::SiftError>),
    pub sift_f2_zones_filter_batch: sift_pg_base::host_type!(
        rs_unsafe,
        (
            &sift_abi::HostRel,
            &sift_abi::HostF2Scan,
            &SiftColSchema,
            &CSiftPart,
            Option<&CSecDirEntry>,
            &[Option<NonNull<SiftZone>>],
            &[u32],
            &[CGranuleDesc],
            &[CVariantExcSummary]
        ),
        Result<Vec<bool>, sift_host::SiftError>
    ),
    pub sift_f2_prune_leaves: sift_pg_base::host_type!(
        rs_unsafe,
        (&[crate::f2::storage::part::pull_prune::abi::CSiftColPrune], &mut [bool]),
        ()
    ),
    pub sift_f2_zone_admits: sift_pg_base::host_type!(rs_unsafe, (&sift_abi::HostRel, &SiftColSchema, &mut CSiftF2PartPin, &crate::storage::part::pull_prune::abi::CSiftColPrune, u32, u32, &[CVariantExcSummary], &[i16]), Result<bool, sift_host::SiftError>),
    pub sift_f2_zones_exclude: sift_pg_base::host_type!(rs_unsafe, (&sift_abi::HostRel, &sift_abi::HostF2Scan, &SiftColSchema, &mut CSiftF2PartPin, u32, u32, &[CVariantExcSummary]), Result<bool, sift_host::SiftError>),
    pub sift_f2_zones_leaves: sift_pg_base::host_type!(rs_unsafe, (&sift_abi::HostF2Scan, &mut [bool]), ()),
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
    pub sift_r3_rs_num64_datum: sift_pg_base::host_type!(rs_safe, (i64, u8), Result<u64, sift_host::SiftError>),
    pub sift_col_plan_synopsis_has_preagg: sift_pg_base::host_type!(
        rs_unsafe,
        (&sift_abi::HostRel, *const sift_abi::handles::SiftPlanSnapshot, *mut bool),
        bool
    ),
    pub sift_col_plan_synopsis_has_preagg_meta:
        sift_pg_base::host_type!(rs_unsafe, (&sift_abi::HostRel, *mut bool), bool),
    pub sift_col_plan_synopsis_refresh: sift_pg_base::host_type!(c_unsafe, (*mut sift_abi::HostRel, bool, bool), ()),
    pub fmix64: sift_pg_base::host_type!(rs_safe, (u64), u64),
    pub sift_agg_qual_private_strategy: sift_pg_base::host_type!(c_unsafe, (u32, u32), c_int),
    pub sift_op_strategies:
        sift_pg_base::host_type!(rs_safe, (u32), Result<*mut sift_abi::PgList, sift_host::SiftError>),
    pub sift_agg_json_text_unambiguous: sift_pg_base::host_type!(c_unsafe, (*const c_char), bool),
    pub sift_store_deconstruct_array: sift_pg_base::host_type!(
        c_unsafe,
        (*mut sift_pg_sys::pg::ArrayType, u32, *mut *mut usize, *mut *mut bool, *mut c_int),
        ()
    ),
    pub sift_agg_scaled_numeric: sift_pg_base::host_type!(c_unsafe, (sift_abi::ffi::CSiftI128, c_int), u64),
    pub zone_day_window: sift_pg_base::host_type!(
        rs_safe,
        (PgRef<'_, sift_pg_sys::pg::pg_tz>, sift_pg_base::pg::McxtRef<'_>, i64),
        Result<(i64, i64, i64, i32), sift_host::SiftError>
    ),
    pub zone_is_utc: sift_pg_base::host_type!(c_unsafe, (*const c_void), bool),
    pub sift_numeric_int8: sift_pg_base::host_type!(
        rs_safe,
        (Option<PgRef<'_, sift_pg_sys::pg::NumericData>>),
        Result<(i64, bool), sift_host::SiftError>
    ),
    pub sift_text_bytes_equal: sift_pg_base::host_type!(c_safe, (u32), bool),
    pub agg_node_quiet: sift_pg_base::host_type!(c_unsafe, (*mut sift_abi::PgNode), bool),
    pub agg_node_may_raise: sift_pg_base::host_type!(c_safe, (Option<PgRef<'_, sift_pg_sys::pg::Node>>), bool),
    pub agg_node_has_exec_param: sift_pg_base::host_type!(c_unsafe, (*const sift_abi::PgNode), bool),
    pub agg_node_alone: sift_pg_base::host_type!(c_unsafe, (*mut sift_abi::PgNode), bool),
    pub sift_agg_cells_pgexpr_ok: sift_pg_base::host_type!(c_safe, (Option<PgRef<'_, sift_abi::PgNode>>), bool),
    pub agg_coll_det: sift_pg_base::host_type!(rs_safe, (u32), Result<bool, sift_host::SiftError>),
    pub agg_date_in_range: sift_pg_base::host_type!(c_safe, (Option<PgRef<'_, sift_pg_sys::pg::Node>>, i32, i32), bool),
    pub sift_agg_in_lists_cost: sift_pg_base::host_type!(
        rs_safe,
        (Option<PgRef<'_, sift_abi::HostIndexOptInfo>>, sift_pg_base::pg::borrow::PgListRef<'_, sift_pg_sys::pg::Node>),
        f64
    ),
    pub sift_agg_const_array_len: sift_pg_base::host_type!(c_safe, (Option<PgRef<'_, sift_pg_sys::pg::Node>>), u32),
    pub sift_agg_rel_card_view:
        sift_pg_base::host_type!(c_safe, (u32, bool), *const sift_abi::handles::SiftCardStatsView),
    pub sift_col_leaf_clustering: sift_pg_base::host_type!(
        c_unsafe,
        (*mut sift_col_am::cluster::SiftClusterZone, i64, i64, f64, *mut sift_pg_col::host::types::SiftLeafClust),
        ()
    ),
    pub sift_col_emit_clustering_row: sift_pg_base::host_type!(
        c_safe,
        (
            Option<&mut sift_pg_sys::pg::ReturnSetInfo>,
            Option<&sift_abi::HostRel>,
            c_int,
            Option<&sift_pg_base::abi::sift_types::SiftColDef>,
            i64,
            Option<&sift_pg_col::host::types::SiftLeafClust>,
            bool
        ),
        ()
    ),
    pub sift_conn_specs:
        sift_pg_base::host_type!(c_safe, (Option<&sift_abi::HostRel>), *mut sift_pg_col::host::types::SiftConnSpecsC),
    pub sift_conn_specs_free: sift_pg_base::host_type!(c_unsafe, (*mut sift_pg_col::host::types::SiftConnSpecsC), ()),
    pub sift_conn_auto: sift_pg_base::host_type!(c_safe, (Option<&sift_abi::HostRel>, Option<&sift_abi::HostRel>), ()),
    pub sift_col_auto_paths: sift_pg_base::host_type!(
        c_unsafe,
        (*mut sift_abi::HostRel, *mut sift_abi::HostRel, *const sift_abi::handles::SiftColSample),
        ()
    ),
    pub phase_visit: sift_pg_base::host_type!(rs_safe, (c_int), ()),
    pub api_open_rel: sift_pg_base::host_type!(rs_safe, (u32, c_int), Result<(usize, bool), sift_host::SiftError>),
    pub sift_api_check_desc:
        sift_pg_base::host_type!(c_unsafe, (*mut sift_abi::PgTupleDesc, *const u32, c_int, c_int), ()),
    pub sift_stats_share: sift_pg_base::host_type!(c_safe, (c_int, i64), ()),
    pub sift_f2_num64_cell: sift_pg_base::host_type!(
        c_safe,
        (usize, u8, Option<&sift_abi::HostMemCtx>, &mut sift_pg_base::abi::CSiftCell),
        ()
    ),
    pub sift_f2_num64_datum: sift_pg_base::host_type!(c_safe, (i64, u8), usize),
    pub sift_f2_num64_exception_datum:
        sift_pg_base::host_type!(c_unsafe, (*const c_char, u32, Option<&sift_abi::HostMemCtx>), usize),
    pub sift_f2_attr_num64: sift_pg_base::host_type!(c_unsafe, (*const c_void, &mut u8), bool),
    pub sift_scope_specs: sift_pg_base::host_type!(c_safe, (&sift_abi::HostRel), *mut c_void),
    pub sift_conn_relation_oid:
        sift_pg_base::host_type!(c_unsafe, (u32, *const c_char, *const c_char, c_int, bool), u32),
    #[cfg(feature = "testing")]
    pub sift_f2_pull_begin: sift_pg_base::host_type!(
        c_safe,
        (&sift_abi::HostRel, Option<&sift_abi::HostSnap>, &crate::storage::part::pull_prune::abi::CSiftF2PullSpec),
        *mut c_void
    ),
    #[cfg(feature = "testing")]
    pub sift_f2_pull_next:
        sift_pg_base::host_type!(c_safe, (Option<&mut sift_abi::handles::SiftF2Pull>), *const c_void),
    #[cfg(feature = "testing")]
    pub sift_f2_pull_end: sift_pg_base::host_type!(c_safe, (Option<&mut sift_abi::handles::SiftF2Pull>), ()),
    #[cfg(feature = "testing")]
    pub sift_f2_agg_card_view:
        sift_pg_base::host_type!(rs_safe, (u32, bool), *const sift_abi::handles::SiftCardStatsView),
}
