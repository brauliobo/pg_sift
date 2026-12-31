use super::*;
use sift_abi::handles::{SiftAggElemEval, SiftScopeOps};
pub use sift_pg_base::abi::externs::sift_host_alloc_huge;
#[cfg(feature = "host-pg")]
pub use sift_pg_base::pg::server::sift_host_mcxt_register_cb;
#[cfg(feature = "host-pg")]
pub use sift_pg_base::pg::server::sift_rs_own;
#[cfg(feature = "host-pg")]
pub use sift_pg_col::host::agg::sift_gpu_dead_count;
pub use sift_pg_col::host::agg::{sift_keymap_same_kind, sift_keymap_type, sift_scope_word_type};
fn host() -> &'static AggHost {
    &super::host().agg
}
sift_pg_base::host_table! {
AggHost;
rs_unsafe fn sift_f2_bridge_granule_excluded(br: *const c_void, remapped: bool, tid_min: u64, tid_max: u64, blk_bloom: u64) -> bool;
rs_safe fn sift_f2_tid_range_excludes(lo: u64, hi: u64, remapped: bool, tid_min: u64, tid_max: u64) -> bool;
rs_unsafe fn sift_rs_card_estimate(s: *const SiftCardStatsView, q: *const SiftCardQuery, out: *mut SiftCardEst);
c_unsafe fn sift_agg_spec_count_only(spec: *const CSiftAggSpec) -> bool;
c_unsafe fn sift_index_quarantined(index: *mut sift_abi::HostRel) -> bool;
rs_unsafe fn sift_agg_spec_cubeable(spec: *const CSiftAggSpec, sketches: bool, paths: bool, sets: bool) -> bool;
rs_unsafe fn sift_afilt_dense(af: *const SiftAdaptiveFilter) -> bool;
rs_unsafe fn sift_afilt_granule_done(af: *mut SiftAdaptiveFilter, survived: bool);
rs_unsafe fn sift_afilt_init(af: *mut SiftAdaptiveFilter, init: *const SiftConjunctInit, n: c_int, io_cold: bool);
rs_unsafe fn sift_afilt_order(af: *const SiftAdaptiveFilter) -> *const c_int;
rs_unsafe fn sift_afilt_record(
    af: *mut SiftAdaptiveFilter,
    slot: c_int,
    rows_in: u32,
    rows_out: u32,
    cpu_ns: f64,
    io_bytes: u32,
    granule_rows: u32,
);
rs_unsafe fn sift_afilt_reset(af: *mut SiftAdaptiveFilter, init: *const SiftConjunctInit, io_cold: bool);
rs_unsafe fn sift_afilt_sample_cpu(af: *const SiftAdaptiveFilter) -> bool;
rs_unsafe fn sift_afilt_skipped(af: *mut SiftAdaptiveFilter, slot: c_int);
rs_safe fn sift_cost_class_ns(c: c_int) -> f64;
c_unsafe fn sift_scope_key_code(typid: u32, km: *mut CSiftKeyMap, d: usize) -> i64;
rs_unsafe fn sift_agg_scope_route_member(
    scope: *const sift_abi::handles::SiftScopeOps,
    root: *mut sift_abi::HostPlannerInfo,
    fact: *mut sift_abi::HostRelOptInfo,
    dim: *mut sift_abi::HostRelOptInfo,
    ix: *mut sift_abi::HostIndexOptInfo,
    fact_att: i16,
    ord: *mut c_int,
    summary: *mut u32,
) -> bool;
c_unsafe fn sift_agg_scope_upper_paths(
    scope: *const SiftScopeOps,
    root: *mut sift_abi::HostPlannerInfo,
    input_rel: *mut sift_abi::HostRelOptInfo,
    output_rel: *mut sift_abi::HostRelOptInfo,
    extra: *mut sift_abi::PgGroupPathExtra,
);
rs_unsafe fn sift_agg_scope_route_key(
    scope: *const sift_abi::handles::SiftScopeOps,
    root: *mut sift_abi::HostPlannerInfo,
    fact: *mut sift_abi::HostRelOptInfo,
    pairs: *mut sift_abi::HostRelOptInfo,
    ix: *mut sift_abi::HostIndexOptInfo,
    fact_att: i16,
    pairs_att: i16,
    ord: *mut c_int,
    keys: *mut *mut sift_pg_sys::pg::Expr,
    summary: *mut u32,
) -> bool;
rs_unsafe fn sift_agg_scope_topk_paths(
    scope: *const sift_abi::handles::SiftScopeOps,
    root: *mut sift_abi::HostPlannerInfo,
    input_rel: *mut sift_abi::HostRelOptInfo,
    output_rel: *mut sift_abi::HostRelOptInfo,
);
c_unsafe fn sift_agg_elem_cells_ok_f2(
    spec: *const CSiftAggSpec,
    ee: *const SiftAggElemEval,
    dims: *mut u64,
    allow_vqual: bool,
    allow_month: bool,
) -> bool;
rs_unsafe fn sift_agg_elem_filter_only(spec_ptr: *const CSiftAggSpec, ee: *const sift_abi::handles::SiftAggElemEval) -> u64;
rs_unsafe fn sift_unnest_any(
    lay_ptr: *const sift_abi::ffi::CSiftArrayLayout,
    hits: *const u64,
    parent_mask: *const u64,
    doc_valid: *const u64,
    true_out: *mut u64,
    known_out: *mut u64,
);
rs_unsafe fn sift_unnest_count_codes(
    code0: *const u32,
    valid0: *const u64,
    code1: *const u32,
    valid1: *const u64,
    ncodes1: u32,
    sel: *const u64,
    lo: u32,
    hi: u32,
    cells: *mut u64,
);
rs_unsafe fn sift_unnest_done(
    input: *const CSiftUnnestIn,
    cur: *const sift_planner::unnest_exec::CSiftUnnestCursor,
) -> bool;
rs_unsafe fn sift_unnest_elem_mask(input: *const CSiftUnnestIn, out: *mut u64, lo: *mut u32, hi: *mut u32) -> u32;
rs_unsafe fn sift_unnest_expand(
    input: *const CSiftUnnestIn,
    cur: *mut sift_planner::unnest_exec::CSiftUnnestCursor,
    parent_idx: *mut u32,
    elem_idx: *mut u32,
    cap: u32,
    fallback: *mut u64,
) -> u32;
rs_unsafe fn sift_unnest_semi(input: *const CSiftUnnestIn, hit_out: *mut u64, fallback: *mut u64) -> u32;
rs_unsafe fn sift_unnest_weights(input: *const CSiftUnnestIn, weight: *mut u32, fallback: *mut u64) -> u64;
c_unsafe fn sift_agg_elem_eval_open(cx: *mut sift_abi::HostMemCtx, quals: *const sift_abi::PgList) -> *mut sift_abi::handles::SiftAggElemEval;
rs_unsafe fn sift_pg_map_granule_rows() -> u32;
rs_unsafe fn f2_rel_fields(rel: *mut sift_abi::HostRel, with_blks: bool, err: *mut SiftErrBuf) -> (SiftStatus,ScanRelationFields);
c_unsafe fn sift_f2_ambeginscan(index: *mut sift_abi::HostRel, nkeys: c_int, norderbys: c_int) -> *mut c_void;
c_unsafe fn sift_f2_amendscan(scan: *mut c_void);
c_unsafe fn sift_f2_amgetbitmap(scan: *mut sift_abi::HostF2Scan, tbm: *mut c_void) -> i64;
c_unsafe fn sift_f2_amrescan(
    scan: *mut c_void,
    scankey: *mut c_void,
    nscankeys: c_int,
    orderbys: *mut c_void,
    norderbys: c_int,
);
c_unsafe fn sift_f2_deferred_leaf_zone(
    ctx: *mut c_void,
    leaf: c_int,
    z: *mut crate::f2::storage::abi::SiftZone,
    nr: *mut u32,
) -> bool;
c_unsafe fn sift_f2_deferred_load_elems(ctx: *mut c_void, leaf: c_int, elems: *const u16, nelems: c_int);
c_unsafe fn sift_f2_ops_leaf_holds(r: u32, t: bool, a: c_int, c: c_int) -> bool;
c_unsafe fn sift_f2_ord_gettuple(scan: *mut sift_abi::HostF2Scan, dir: c_int) -> bool;
c_unsafe fn sift_f2_ord_markpos(scan: *mut c_void);
c_unsafe fn sift_f2_ord_restrpos(scan: *mut sift_abi::HostF2Scan);
rs_unsafe fn sift_f2_part_dicts_answer(
    rel: *mut sift_abi::HostRel,
    s: *mut sift_abi::HostF2Scan,
    _e: *const crate::f2::storage::abi::structs::CSiftPartitionEntry,
    hcd: bool,
    pin: *mut crate::f2::storage::abi::structs::CSiftF2PartPin,
    px: *const sift_abi::HostPendingIndex,
) -> bool;
rs_unsafe fn sift_f2_prefetch_window(
    rel: *mut sift_abi::HostRel,
    s: *mut sift_abi::HostF2Scan,
    pin: *mut crate::f2::storage::abi::structs::CSiftF2PartPin,
    pp: *const c_void,
    schema: *const crate::f2::storage::abi::structs::CSiftColSchema,
    dir: *const crate::f2::storage::abi::base::CGranuleDesc,
    zones: *const *const crate::f2::storage::abi::SiftZone,
    bz: *const crate::f2::storage::abi::SiftZone,
    g0: u32,
    w: *mut c_void,
    tix: *const c_void,
    snap: *mut sift_abi::HostSnap,
    oz: *mut *const crate::f2::storage::abi::SiftZone,
    oe: *mut bool,
    px: *const sift_abi::HostPendingIndex,
);
rs_unsafe fn sift_f2_scan_pinned_frontier(
    rel: *mut sift_abi::HostRel,
    s: *mut sift_abi::HostF2Scan,
    schema: *const crate::f2::storage::abi::structs::CSiftColSchema,
    pin: *mut crate::f2::storage::abi::structs::CSiftF2PartPin,
    pp: *const c_void,
    spans: *const c_void,
    nspans: c_int,
    px: *const sift_abi::HostPendingIndex,
    snap: *mut sift_abi::HostSnap,
);
rs_unsafe fn sift_f2_scan_point(
    rel: *mut sift_abi::HostRel,
    s: *const sift_abi::HostF2Scan,
    schema: *const crate::f2::storage::abi::structs::CSiftColSchema,
    pin: *mut crate::f2::storage::abi::structs::CSiftF2PartPin,
    patched: bool,
    cands: *mut c_void,
) -> *mut c_void;
c_unsafe fn sift_f2_scan_sink(
    scan: *mut sift_abi::HostF2Scan,
    sink: *const c_void,
    arg: *mut c_void,
    leaves: *const c_int,
    nleaves: c_int,
);
rs_unsafe fn sift_f2_scan_sink_maybe(
    scan: *mut sift_abi::HostF2Scan,
    sink: *const c_void,
    arg: *mut c_void,
    leaves: *const c_int,
    nleaves: c_int,
);
rs_unsafe fn sift_f2_scan_stride_begin(
    rel: *mut sift_abi::HostRel,
    s: *const sift_abi::HostF2Scan,
    pin: *mut crate::f2::storage::abi::structs::CSiftF2PartPin,
    pp: *mut c_void,
);
rs_unsafe fn sift_f2_scan_stride_mask(
    rel: *mut sift_abi::HostRel,
    part: *const crate::f2::storage::abi::structs::CSiftPart,
    pp: *const c_void,
    g: u32,
    nrows: c_int,
    active: *mut u64,
);
rs_unsafe fn sift_f2_walk_units_frontier(
    rel: *mut sift_abi::HostRel,
    s: *mut c_void,
    plan: *const c_void,
    snap: *mut sift_abi::HostSnap,
    staged: *const u64,
    nstaged: c_int,
    fn_cb: *const c_void,
    arg: *mut c_void,
);
rs_unsafe fn sift_f2_zones_answer(
    rel: *mut sift_abi::HostRel,
    s: *mut sift_abi::HostF2Scan,
    pin: *mut crate::f2::storage::abi::structs::CSiftF2PartPin,
    _e: *const crate::f2::storage::abi::structs::CSiftPartitionEntry,
    hcd: bool,
    d: *const sift_pg_base::abi::sift_types::CSiftPartDesc,
    px: *const sift_abi::HostPendingIndex,
) -> bool;
rs_unsafe fn sift_store_prefetch_advance(p: *mut c_void, cur_g: u32);
rs_unsafe fn sift_store_prefetch_close(p: *mut c_void);
rs_unsafe fn sift_store_prefetch_morsel(p: *mut c_void, g_lo: u32, g_hi: u32);
rs_unsafe fn sift_store_prefetch_window(p: *mut c_void, cur_g: u32);
rs_unsafe fn sift_agg_derived_preagg_share(heap: *mut sift_abi::HostRel, index: *mut sift_abi::HostRel, base: *mut sift_abi::HostRel) -> f64;
rs_unsafe fn sift_agg_preagg_compile_qual(
    clause: *const sift_abi::PgNode,
    q: *mut CSiftPreaggQual,
    nleaves: *mut c_int,
) -> bool;
rs_unsafe fn sift_agg_preagg_row_dim(d: *const sift_pg_base::abi::sift_types::SiftColDef) -> bool;
rs_unsafe fn sift_agg_preagg_find_cal_dim(
    o: *const CSiftF2GranOffer,
    cd: *const crate::f2::storage::compact::hybrid::splice::CSiftPreaggCubeDesc,
    raw_leaf: c_int,
    phys_leaf: c_int,
    target_stride: i64,
    origin: i64,
    date_source: bool,
) -> c_int;
rs_unsafe fn sift_agg_preagg_find_dim_kind(
    cd: *const crate::f2::storage::compact::hybrid::splice::CSiftPreaggCubeDesc,
    leaf: c_int,
    kind: u32,
) -> c_int;
rs_unsafe fn sift_agg_preagg_find_dim(
    cd: *const crate::f2::storage::compact::hybrid::splice::CSiftPreaggCubeDesc,
    leaf: c_int,
) -> c_int;
rs_unsafe fn sift_agg_preagg_find_dist(
    cd: *const crate::f2::storage::compact::hybrid::splice::CSiftPreaggCubeDesc,
    leaf: c_int,
) -> c_int;
rs_unsafe fn sift_agg_preagg_find_meas(
    cd: *const crate::f2::storage::compact::hybrid::splice::CSiftPreaggCubeDesc,
    leaf: c_int,
) -> c_int;
rs_safe fn sift_agg_preagg_fn_map(fn_id: u32) -> bool;
rs_safe fn sift_agg_preagg_fn_ok(fn_id: u32) -> bool;
rs_unsafe fn sift_agg_preagg_fcols_cubeable(spec: *const sift_abi::handles::SiftAggSpec) -> bool;
c_unsafe fn sift_f2_amcanreturn(index: *mut sift_abi::HostRel, attno: c_int) -> bool;
c_unsafe fn sift_f2_call_part_sink(
    s: *mut sift_abi::HostF2Scan,
    d: *const sift_pg_base::abi::sift_types::CSiftPartDesc,
    clean: bool,
    tids_unneeded: *mut bool,
) -> bool;
rs_unsafe fn sift_f2_call_sink(s: *mut sift_abi::HostF2Scan, b: *const CF2Batch);
c_unsafe fn sift_f2_agg_range_prune(indexoid: u32, quals: *const sift_abi::PgList) -> f64;
rs_unsafe fn sift_f2_scan_bridge_granule_miss(
    s: *mut sift_abi::HostF2Scan,
    cd_map: *const c_void,
    g: u32,
    tix: *const sift_abi::ffi::CSiftTidIndexEntry,
) -> bool;
rs_unsafe fn sift_f2_scan_bridge_part_skip(
    s: *mut sift_abi::HostF2Scan,
    has_col_delta: bool,
    d: *const sift_pg_base::abi::sift_types::CSiftPartDesc,
) -> bool;
rs_unsafe fn sift_f2_scan_bridge_probe(
    rel: *mut sift_abi::HostRel,
    s: *mut sift_abi::HostF2Scan,
    cd_map: *const c_void,
    g: u32,
    lg: *mut c_void,
    v: *const c_void,
    dg: *const c_void,
    px: *const sift_abi::HostPendingIndex,
    pend_hit: bool,
    snap: *mut sift_abi::HostSnap,
    active: *mut u64,
    tids_out: *mut *mut u64,
    dead_out: *mut u64,
    any_dead_out: *mut bool,
    dv_done_out: *mut bool,
) -> Result<c_int, sift_host::SiftError>;
rs_unsafe fn sift_f2_scan_slab_bridge(s: *mut sift_abi::HostF2Scan, tids: *const u64, n: c_int) -> *mut u64;
rs_unsafe fn sift_f2_scan_tid_granule_miss(
    s: *const sift_abi::HostF2Scan,
    cd_map: *const c_void,
    g: u32,
    tix: *const sift_abi::ffi::CSiftTidIndexEntry,
) -> bool;
rs_unsafe fn sift_f2_scan_tid_part_skip(
    s: *const sift_abi::HostF2Scan,
    has_col_delta: bool,
    d: *const sift_pg_base::abi::sift_types::CSiftPartDesc,
) -> bool;
rs_unsafe fn sift_f2_cfilt_apply_res(
    res: u32,
    mask: *mut u64,
    recheck: *const u64,
    has_recheck: bool,
    nrows: u32,
    active: *mut u64,
    nactive: *mut u32,
    decided: *mut bool,
) -> bool;
rs_unsafe fn sift_f2_colview_decoded_bytes(
    cv: *const crate::f2::storage::abi::structs::CColView,
    n: c_int,
    rows: *const u16,
    nrows: c_int,
) -> u64;
rs_unsafe fn sift_f2_scan_decode_payload_views(
    s: *const sift_abi::HostF2Scan,
    schema: *const SiftColSchema,
    v: *const c_void,
    n: c_int,
    rows: *const u16,
    nrows: c_int,
    views: *mut crate::f2::storage::abi::structs::CColView,
) -> Result<(), sift_host::SiftError>;
rs_unsafe fn sift_f2_scan_decode_pred_views(
    s: *const sift_abi::HostF2Scan,
    schema: *const SiftColSchema,
    v: *const c_void,
    decided: *const bool,
    n: c_int,
    rows: *const u16,
    nrows: c_int,
    views: *mut crate::f2::storage::abi::structs::CColView,
) -> Result<(), sift_host::SiftError>;
rs_unsafe fn sift_f2_pending_granule(
    cd_map: *const c_void,
    g: u32,
    px: *const sift_abi::HostPendingIndex,
    tix: *const sift_abi::ffi::CSiftTidIndexEntry,
) -> bool;
c_unsafe fn sift_f2_scan_lead_range(
    index: *mut sift_abi::HostRel,
    keys: *const sift_pg_sys::pg::ScanKeyData,
    nkeys: c_int,
) -> CSiftF2KeyRange;
c_unsafe fn sift_f2_scan_set_plan(scan: *mut c_void, plan: *const c_void);
rs_unsafe fn sift_f2_scan_set_bridge(scan: *mut c_void, bridge: *const c_void, seen: *mut u64, skipped: *mut u64);
rs_unsafe fn sift_f2_scan_skip_parts(scan: *mut c_void, gens: *const u64, ngens: c_int);
rs_unsafe fn sift_f2_scan_used_cols(
    s: *const sift_abi::HostF2Scan,
    schema: *const SiftColSchema,
    used: *mut bool,
    all_used: *mut bool,
) -> c_int;
rs_unsafe fn sift_f2_heap_verdict(s: *const sift_abi::HostF2Scan, decided: *const bool) -> u32;
rs_unsafe fn sift_f2_row_verdict(
    schema: *const SiftColSchema,
    s: *const sift_abi::HostF2Scan,
    views: *const crate::f2::storage::abi::structs::CColView,
    decided: *const bool,
    r: c_int,
) -> u32;
rs_unsafe fn sift_f2_scan_window(s: *mut sift_abi::HostF2Scan, active: *mut u64, n: c_int) -> u32;
rs_unsafe fn sift_f2_entry_meets_keys(e: *const c_void, ks: *const CSiftF2KeySetPrefix) -> bool;
rs_unsafe fn sift_f2_prune_exclude_part(rel: *mut sift_abi::HostRel, zones: *const crate::f2::storage::part::pull_prune::abi::CSiftColPrune, nzones: c_int, schema: *const SiftColSchema, part: *const sift_abi::handles::SiftPart, zs: *const c_void, zone_by_leaf: *const *const crate::f2::storage::abi::SiftZone, g: u32, nrows: u32, exc: *const c_void, nexc: c_int) -> Result<bool, sift_host::SiftError>;
rs_unsafe fn sift_f2_prune_preload_zones(rel: *mut sift_abi::HostRel, zones: *const crate::f2::storage::part::pull_prune::abi::CSiftColPrune, nzones: c_int, part: *const sift_abi::handles::SiftPart, zs: *const c_void, zone_by_leaf: *mut *mut crate::f2::storage::abi::SiftZone) -> Result<*mut *mut crate::f2::storage::abi::SiftZone, sift_host::SiftError>;
rs_unsafe fn sift_f2_sparse_preload_zones(rel: *mut sift_abi::HostRel, part: *const sift_abi::handles::SiftPart, zs: *const core::ffi::c_void, schema: *const sift_pg_col::host::types::SiftColSchema, preds: *const crate::storage::l0::zone_verdict::SiftColPred, npreds: core::ffi::c_int, gids: *const u32, ng: u32, pred_z: *mut crate::storage::l0::zone_verdict::SiftZone, has_pred_z: *mut bool) -> Result<(), sift_host::SiftError>;
rs_unsafe fn sift_f2_zones_exclude_part(rel: &sift_abi::HostRel, s: &sift_abi::HostF2Scan, schema: *const SiftColSchema, part: *const sift_abi::handles::SiftPart, zs: *const c_void, zone_by_leaf: *const *const crate::f2::storage::abi::SiftZone, g: u32, nrows: u32, exc: *const c_void, nexc: c_int) -> Result<bool, sift_host::SiftError>;
rs_unsafe fn sift_f2_zones_filter_batch(rel: &sift_abi::HostRel, s: &sift_abi::HostF2Scan, schema: *const SiftColSchema, part: *const sift_abi::handles::SiftPart, zs: *const c_void, zone_by_leaf: *const *const crate::f2::storage::abi::SiftZone, gids: *const u32, gds: *const c_void, ng: u32, exc: *const c_void, nexc: c_int) -> Result<*mut bool, sift_host::SiftError>;
rs_unsafe fn sift_f2_prune_leaves(
    zones: *const crate::f2::storage::part::pull_prune::abi::CSiftColPrune,
    nzones: c_int,
    leaves: *mut bool,
);
rs_unsafe fn sift_f2_zone_admits(rel: *mut sift_abi::HostRel, schema: *const SiftColSchema, pin: *mut sift_abi::handles::SiftF2PartPin, z: *const crate::f2::storage::part::pull_prune::abi::CSiftColPrune, g: u32, nrows: u32, exc: *const c_void, nexc: c_int, phys: *const i16) -> Result<bool, sift_host::SiftError>;
rs_unsafe fn sift_f2_zones_exclude(rel: *mut sift_abi::HostRel, s: *const sift_abi::HostF2Scan, schema: *const sift_pg_col::host::types::SiftColSchema, pin: *mut sift_abi::handles::SiftF2PartPin, g: u32, nrows: u32, exc: *const core::ffi::c_void, nexc: core::ffi::c_int) -> Result<bool, sift_host::SiftError>;
rs_unsafe fn sift_f2_zones_leaves(s: *const sift_abi::HostF2Scan, leaves: *mut bool);
rs_unsafe fn sift_f2_pull_stats(p: *const c_void) -> *const c_void;
c_unsafe fn sift_aux_check(p: *const CSiftAuxPart, tag: u16, sec: *const c_void, len: u64) -> *const c_char;
c_unsafe fn sift_aux_check_absent(p: *const CSiftAuxPart, tag: u16) -> *const c_char;
c_safe fn sift_aux_checked(tag: u16) -> bool;
c_unsafe fn sift_aux_schema(
    p: *const CSiftAuxPart,
    sec: *const u8,
    len: u64,
    s: *mut CSiftAuxSchema,
) -> *const c_char;
rs_unsafe fn sift_f2_collation_undecided(p: *const crate::f2::storage::l0::zone_verdict::SiftColPred) -> bool;
rs_unsafe fn sift_f2_pred_int_refuse(
    d: *const sift_pg_base::abi::sift_types::SiftColDef,
    p: *const crate::f2::storage::l0::zone_verdict::SiftColPred,
    cv: *const crate::f2::storage::abi::structs::CColView,
    n: c_int,
    sel: *mut u64,
) -> bool;
rs_unsafe fn sift_f2_pred_row(
    d: *const sift_pg_base::abi::sift_types::SiftColDef,
    p: *const crate::f2::storage::l0::zone_verdict::SiftColPred,
    ps: *mut CSiftPredSet,
    cv: *const crate::f2::storage::abi::structs::CColView,
    r: c_int,
) -> u32;
rs_unsafe fn sift_f2_undecided(
    d: *const sift_pg_base::abi::sift_types::SiftColDef,
    p: *const crate::f2::storage::l0::zone_verdict::SiftColPred,
) -> bool;
c_unsafe fn sift_f2_pred_i64_set(
    ps: *mut CSiftPredSet,
    p: *const crate::f2::storage::l0::zone_verdict::SiftColPred,
    n: *mut u32,
) -> *const i64;
c_unsafe fn sift_f2_pred_sets_new(cx: *mut HostMemCtx, n: c_int) -> *mut CSiftPredSet;
rs_unsafe fn sift_store_prefetch_was_offered(r: *mut c_void, g: u32, answered: *mut bool) -> bool;
rs_unsafe fn sift_store_gen_skipped(gens: *const u64, n: c_int, part_gen: u64) -> bool;
rs_unsafe fn sift_store_time_may_hold(
    w: *const CSiftStoreTimeWindow,
    bounds_valid: bool,
    tmin: i64,
    tmax: i64,
    dirty: bool,
) -> bool;
rs_unsafe fn sift_r3_rs_num64_datum(key: i64, scale: u8, out: *mut u64, err: *mut SiftErrBuf) -> SiftStatus;
rs_unsafe fn sift_col_plan_synopsis_has_preagg(rel: *mut sift_abi::HostRel, plan: *const sift_abi::handles::SiftPlanSnapshot, known_out: *mut bool) -> bool;
rs_unsafe fn sift_col_plan_synopsis_has_preagg_meta(rel: *mut sift_abi::HostRel, known_out: *mut bool) -> bool;
c_unsafe fn sift_col_plan_synopsis_refresh(rel: *mut sift_abi::HostRel, is_table: bool, local_only: bool);
rs_safe fn fmix64(x: u64) -> u64;
}
