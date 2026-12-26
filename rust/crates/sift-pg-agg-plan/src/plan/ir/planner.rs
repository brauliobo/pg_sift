//! PG-version-independent C-ABI FFI bridge for `QueryIr`, `StoreCatalogSnapshot`,
//! `PlanDecision`, and sans-IO `CteTrialDriver`, backed by `sift-plan-ir` and
//! `sift-planner`.

use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use std::ffi::CString;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_plan_ir::{
    CteIr, CteMaterialize, CustomPathSpec, ExistingPathSummary, HookStage, IndexId, PathCost,
    PgCostParams, PgNodeId, PgRuntimeCaps, PlanAction, PlanDecision, PlanWorkCounters, QueryFlags,
    QueryIr, RelId, RelIr, RewriteVariantKind, RteKind, SiftSourceRef, StoreCaps,
    StoreCatalogSnapshot, StoreIndexSnapshot, StoreSchema, StoreStats, UpperKind,
};
use sift_planner::{
    CteTrialDriver, CteVariantId, DriverStep, PlannedStmtSummary, PlannerConfig, plan_query,
};

use crate::ffi_guard;
use crate::plan::common::{req_mut, req_ref};
use crate::plan::cost::model::SiftRsPbCostParams;

pub use crate::plan::abi::ir::SiftRsQueryIr;

/// Opaque handle owning a `StoreCatalogSnapshot`.
#[derive(Debug)]
pub struct SiftRsStoreCatalog {
    inner: StoreCatalogSnapshot,
}

/// Opaque handle owning a `PlanDecision` plus NUL-terminated refusal strings.
#[derive(Debug)]
pub struct PlannerDecisionWithRefusals {
    inner: PlanDecision,
    refusal_arms: Vec<CString>,
    refusal_slugs: Vec<CString>,
    refusal_details: Vec<CString>,
}

/// Opaque handle owning a sans-IO `CteTrialDriver`.
#[derive(Debug)]
pub struct CteDriverWithCsv {
    inner: CteTrialDriver,
    last_inline_csv: CString,
    last_keep_csv: CString,
}

/// C-ABI mirror of `PlannerConfig` (`src/host_pg/plan_bridge.h`).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct SiftRsPbPlannerConfig {
    pub enable_agg: bool,
    pub enable_scope: bool,
    pub enable_star: bool,
    pub enable_unnest: bool,
    pub enable_hybrid: bool,
    pub enable_fuse: bool,
    pub enable_cte_rewrite: bool,
    pub enable_adaptive_keys: bool,
    pub force_agg: bool,
}

impl From<SiftRsPbPlannerConfig> for PlannerConfig {
    fn from(c: SiftRsPbPlannerConfig) -> Self {
        Self {
            enable_agg: c.enable_agg,
            enable_scope: c.enable_scope,
            enable_star: c.enable_star,
            enable_unnest: c.enable_unnest,
            enable_hybrid: c.enable_hybrid,
            enable_fuse: c.enable_fuse,
            enable_cte_rewrite: c.enable_cte_rewrite,
            enable_adaptive_keys: c.enable_adaptive_keys,
            force_agg: c.force_agg,
        }
    }
}

/// C-ABI mirror of `PlanWorkCounters` (`src/host_pg/plan_bridge.h`).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct SiftRsPlanDiagnostics {
    pub card_estimates: u32,
    pub scope_checks: u32,
    pub cte_variants_tried: u32,
    pub paths_emitted: u32,
}

impl From<PlanWorkCounters> for SiftRsPlanDiagnostics {
    fn from(w: PlanWorkCounters) -> Self {
        Self {
            card_estimates: w.card_estimates,
            scope_checks: w.scope_checks,
            cte_variants_tried: w.cte_variants_tried,
            paths_emitted: w.paths_emitted,
        }
    }
}

/// C-ABI summary of one `PlanAction` returned to `host_pg/plan_emit.c`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct SiftRsPlanActionSummary {
    /// `0=TryQueryVariant, 1=AddCustomPath, 2=AddOrderedAggPath, 3=SetRelRows,
    ///  4=PriceDistinctSorts, 5=AddUnionSemiProbe, 6=ApplyRankSorts`
    pub action_kind: u32,
    /// For `AddCustomPath`: `0=SingleAgg .. 11=BatchAgg`;
    /// for `TryQueryVariant`: `RewriteVariantKind` ordinal.
    pub sub_kind: u32,
    pub rel_id: u32,
    pub index_id: u32,
    pub workers: i32,
    pub startup_cost: f64,
    pub total_cost: f64,
    pub rows: f64,
}

/// C-ABI summary of one refusal recorded inside a `PlanDecision`.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct SiftRsPlanRefusalView {
    pub arm: *const c_char,
    pub slug: *const c_char,
    pub detail: *const c_char,
    pub category: u32,
    pub of_shape: bool,
    pub refused_rows: f64,
    pub has_costs: bool,
    pub scan_cost: f64,
    pub normal_cost: f64,
}

/// C-ABI input for `CteTrialDriver::feed` (`PlannedStmtSummary`).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct SiftRsPbStmtSummary {
    pub has_variant: bool,
    pub variant: u32,
    pub startup_cost: f64,
    pub total_cost: f64,
    pub has_equiv_plain_cost: bool,
    pub equiv_plain_cost: f64,
    pub runs_agg_scan: bool,
    pub has_scope: bool,
    pub has_parallel_append: bool,
    pub repeated_lateral_work: bool,
    pub union_scans_safe: bool,
    pub full_join_order_needed: bool,
}

/// C-ABI output of `CteTrialDriver::begin` / `feed`.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct SiftRsPbCteStep {
    /// `0 = PlanVariant`, `1 = Done`
    pub is_done: bool,
    pub variant: u32,
    pub startup_cost: f64,
    pub total_cost: f64,
    pub runs_agg_scan: bool,
    pub variants_evaluated: u32,
    pub pin_join_origins: bool,
    pub drop_redundant_lineage_quals: bool,
    pub scope_only_inline: bool,
    pub lateral_share: bool,
    pub union_buckets: bool,
    pub inline_ctes_csv: *const c_char,
    pub keep_ctes_csv: *const c_char,
}

#[inline]
fn hook_stage_from_c(stage: u32, upper_kind: u32) -> HookStage {
    match stage {
        0 => HookStage::PlannerTop,
        1 => HookStage::RelPaths,
        2 => HookStage::JoinPaths,
        _ => HookStage::UpperPaths(match upper_kind {
            0 => UpperKind::GroupAgg,
            1 => UpperKind::Window,
            2 => UpperKind::Distinct,
            3 => UpperKind::Order,
            4 => UpperKind::Limit,
            _ => UpperKind::Final,
        }),
    }
}

#[inline]
const fn cte_variant_to_u32(v: CteVariantId) -> u32 {
    match v {
        CteVariantId::Original => 0,
        CteVariantId::DimInlined => 1,
        CteVariantId::KeptDimensions => 2,
        CteVariantId::CteInlined => 3,
        CteVariantId::LateralShared => 4,
        CteVariantId::UnionBuckets => 5,
    }
}

#[inline]
const fn cte_variant_from_u32(v: u32) -> CteVariantId {
    match v {
        0 => CteVariantId::Original,
        1 => CteVariantId::DimInlined,
        2 => CteVariantId::KeptDimensions,
        3 => CteVariantId::CteInlined,
        4 => CteVariantId::LateralShared,
        _ => CteVariantId::UnionBuckets,
    }
}

#[inline]
const fn rewrite_kind_to_u32(k: RewriteVariantKind) -> u32 {
    match k {
        RewriteVariantKind::Original => 0,
        RewriteVariantKind::DimInlined => 1,
        RewriteVariantKind::KeptDimensions => 2,
        RewriteVariantKind::CteInlined => 3,
        RewriteVariantKind::LateralShared => 4,
        RewriteVariantKind::UnionBuckets => 5,
        RewriteVariantKind::UnionCollapsed => 6,
        RewriteVariantKind::SharedFactReduce => 7,
        RewriteVariantKind::AdaptiveKeyRoute => 8,
        RewriteVariantKind::FlatRewrite => 9,
    }
}

fn summarize_action(a: &PlanAction) -> SiftRsPlanActionSummary {
    match a {
        PlanAction::TryQueryVariant(d) => SiftRsPlanActionSummary {
            action_kind: 0,
            sub_kind: rewrite_kind_to_u32(d.variant),
            ..SiftRsPlanActionSummary::default()
        },
        PlanAction::AddCustomPath(spec) => {
            let (sub_kind, rel, idx, workers, cost, rows) = match spec {
                CustomPathSpec::SingleAgg(d) => (
                    0,
                    d.fact_rel.0,
                    d.index_id.0,
                    d.workers,
                    d.cost,
                    d.est_groups,
                ),
                CustomPathSpec::JoinStarAgg(d) => (
                    1,
                    d.fact_rel.0,
                    d.index_id.0,
                    d.workers,
                    d.cost,
                    d.est_groups,
                ),
                CustomPathSpec::UnnestAgg(d) => {
                    (2, d.fact_rel.0, d.index_id.0, 0, d.cost, d.est_rows)
                }
                CustomPathSpec::ScopeCube(d) => (3, d.fact_rel.0, d.index_id.0, 0, d.cost, d.rows),
                CustomPathSpec::ScopeScan(d) => (4, d.fact_rel.0, d.index_id.0, 0, d.cost, d.rows),
                CustomPathSpec::ScopeTopK(d) => {
                    (5, d.fact_rel.0, d.index_id.0, 0, d.cost, f64::from(d.limit))
                }
                CustomPathSpec::HybridScan(d) => (6, d.rel.0, d.col_index_id.0, 0, d.cost, 0.0),
                CustomPathSpec::GraceHashJoin(d) => {
                    (7, d.outer_rel.0, d.inner_rel.0, 0, d.cost, d.rows)
                }
                CustomPathSpec::AsofJoin(d) => (8, d.fact_rel.0, d.dim_rel.0, 0, d.cost, d.rows),
                CustomPathSpec::TopNRows(d) => {
                    (9, d.rel.0, d.index_id.0, 0, d.cost, d.limit as f64)
                }
                CustomPathSpec::WindowFirst(d) => (10, d.rel.0, d.index_id.0, 0, d.cost, d.rows),
                CustomPathSpec::BatchAgg(d) => (11, d.outer_rel.0, d.index_id.0, 0, d.cost, d.rows),
            };
            SiftRsPlanActionSummary {
                action_kind: 1,
                sub_kind,
                rel_id: rel,
                index_id: idx,
                workers,
                startup_cost: cost.startup,
                total_cost: cost.total,
                rows,
            }
        }
        PlanAction::AddOrderedAggPath(d) => {
            let mut s = SiftRsPlanActionSummary {
                action_kind: 2,
                rel_id: d.target_rel.0,
                rows: d.rows,
                ..SiftRsPlanActionSummary::default()
            };
            s.startup_cost = d.cost.startup;
            s.total_cost = d.cost.total;
            s
        }
        PlanAction::SetRelRows { rel, rows } => SiftRsPlanActionSummary {
            action_kind: 3,
            rel_id: rel.0,
            rows: *rows,
            ..SiftRsPlanActionSummary::default()
        },
        PlanAction::PriceDistinctSorts {
            output_rel,
            extra_cost,
        } => SiftRsPlanActionSummary {
            action_kind: 4,
            rel_id: output_rel.0,
            total_cost: *extra_cost,
            ..SiftRsPlanActionSummary::default()
        },
        PlanAction::AddUnionSemiProbe(d) => {
            let mut s = SiftRsPlanActionSummary {
                action_kind: 5,
                rel_id: d.fact_rel.0,
                index_id: d.index_id.0,
                rows: d.rows,
                ..SiftRsPlanActionSummary::default()
            };
            s.startup_cost = d.cost.startup;
            s.total_cost = d.cost.total;
            s
        }
        PlanAction::ApplyRankSorts(d) => SiftRsPlanActionSummary {
            action_kind: 6,
            sub_kind: d.winref,
            rows: d.limit_k as f64,
            ..SiftRsPlanActionSummary::default()
        },
    }
}

// ============================================================================
// QueryIr & StoreCatalogSnapshot Builders
// ============================================================================

/// Creates a new `SiftRsQueryIr` for the given hook stage.
pub extern "C" fn sift_rs_pb_query_ir_new(
    hook_stage: u32,
    upper_kind: u32,
    query_level: u16,
    flags_bits: u32,
) -> *mut SiftRsQueryIr {
    let mut ir = QueryIr::new(hook_stage_from_c(hook_stage, upper_kind));
    ir.query_level = query_level;
    ir.flags = QueryFlags::from_bits(flags_bits);
    Box::into_raw(Box::new(SiftRsQueryIr { inner: ir }))
}

/// Drops a `SiftRsQueryIr`.
///
/// # Safety
/// `ir` must be null or returned by `sift_rs_pb_query_ir_new` and not yet dropped.
pub unsafe extern "C" fn sift_rs_pb_query_ir_drop(ir: *mut c_void) {
    if !ir.is_null() {
        // SAFETY: `ir` was allocated via `Box::into_raw`.
        unsafe { drop(Box::from_raw(ir.cast::<SiftRsQueryIr>())) };
    }
}

/// Configures cost parameters and PG major version capability flags on `ir`.
///
/// # Safety
/// `ir` and `params` must be valid pointers.
pub unsafe extern "C" fn sift_rs_query_ir_set_env(
    ir: *mut SiftRsQueryIr,
    pg_major: u16,
    params: *const SiftRsPbCostParams,
) {
    // SAFETY: caller passes valid pointers.
    let Some(q) = (unsafe { ir.as_mut() }) else {
        return;
    };
    q.inner.pg_caps = PgRuntimeCaps {
        pg_major,
        ..PgRuntimeCaps::default()
    };
    // SAFETY: `params` is null or valid readable.
    if let Some(p) = unsafe { params.as_ref() } {
        q.inner.cost_params = PgCostParams::from(*p);
    }
}

/// Appends a base relation to `ir`, returning its `RelId`.
///
/// # Safety
/// `ir` must be valid; `name` must be null or a NUL-terminated UTF-8 string.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_pb_query_ir_add_rel(
    ir: *mut SiftRsQueryIr,
    rti: u32,
    rte_kind: u32,
    rel_oid: u32,
    name: *const c_char,
    pg_rows: f64,
    pg_pages: f64,
    allvis_frac: f64,
    is_partitioned: bool,
    has_sift_source: bool,
    sift_index_id: u32,
    is_sift_table: bool,
) -> u32 {
    // SAFETY: caller passes valid `ir`.
    let Some(q) = (unsafe { ir.as_mut() }) else {
        return 0;
    };
    let rname = if name.is_null() {
        String::new()
    } else {
        // SAFETY: caller passes valid NUL-terminated C string.
        unsafe { CStr::from_ptr(name) }
            .to_string_lossy()
            .into_owned()
    };
    let mut rel = RelIr::table(rti, rel_oid, rname, pg_rows);
    rel.rte_kind = match rte_kind {
        0 => RteKind::Relation,
        1 => RteKind::Subquery,
        2 => RteKind::Join,
        3 => RteKind::Function,
        4 => RteKind::TableFunc,
        5 => RteKind::Values,
        6 => RteKind::Cte,
        7 => RteKind::NamedTupleStore,
        _ => RteKind::Result,
    };
    rel.pg_pages = pg_pages;
    rel.allvis_frac = allvis_frac;
    rel.is_partitioned = is_partitioned;
    if has_sift_source {
        rel.sift_source = Some(SiftSourceRef {
            is_table: is_sift_table,
            source_oid: rel_oid,
            index_ids: vec![IndexId(sift_index_id)],
        });
    }
    let RelId(id) = q.inner.push_rel(rel);
    id
}

/// Appends a CTE summary to `ir`.
///
/// # Safety
/// `ir` must be valid; `name` must be null or a NUL-terminated UTF-8 string.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_pb_query_ir_add_cte(
    ir: *mut SiftRsQueryIr,
    name: *const c_char,
    recursive: bool,
    materialize: u32,
    ref_count: u32,
    is_dimension_like: bool,
    is_scope_pairs: bool,
    has_sift_scan: bool,
    has_raising_expr: bool,
    has_lateral_ref: bool,
    est_rows: f64,
) {
    // SAFETY: caller passes valid `ir`.
    let Some(q) = (unsafe { ir.as_mut() }) else {
        return;
    };
    let cname = if name.is_null() {
        String::new()
    } else {
        // SAFETY: caller passes valid NUL-terminated C string.
        unsafe { CStr::from_ptr(name) }
            .to_string_lossy()
            .into_owned()
    };
    q.inner.ctes.push(CteIr {
        name: cname,
        recursive,
        materialize: match materialize {
            1 => CteMaterialize::Always,
            2 => CteMaterialize::Never,
            _ => CteMaterialize::Default,
        },
        ref_count,
        is_dimension_like,
        is_scope_pairs,
        has_sift_scan,
        has_raising_expr,
        has_lateral_ref,
        est_rows,
        body: None,
    });
}

/// Records an existing candidate PG path summary on `ir`.
///
/// # Safety
/// `ir` must be valid.
pub unsafe extern "C" fn sift_rs_pb_query_ir_add_existing_path(
    ir: *mut SiftRsQueryIr,
    pg_node: u32,
    is_sift_path: bool,
    is_ordered: bool,
    is_native_index_lookup: bool,
    startup_cost: f64,
    total_cost: f64,
    rows: f64,
) {
    // SAFETY: caller passes valid `ir`.
    if let Some(q) = unsafe { ir.as_mut() } {
        q.inner.existing_paths.push(ExistingPathSummary {
            pg_node: PgNodeId(pg_node),
            is_sift_path,
            is_ordered,
            is_native_index_lookup,
            cost: PathCost::new(startup_cost, total_cost),
            rows,
        });
    }
}

/// Creates a new `SiftRsStoreCatalog`.
pub extern "C" fn sift_rs_store_catalog_new() -> *mut SiftRsStoreCatalog {
    Box::into_raw(Box::new(SiftRsStoreCatalog {
        inner: StoreCatalogSnapshot::default(),
    }))
}

/// Drops a `SiftRsStoreCatalog`.
///
/// # Safety
/// `cat` must be null or returned by `sift_rs_store_catalog_new` and not yet dropped.
pub unsafe extern "C" fn sift_rs_store_catalog_drop(cat: *mut c_void) {
    if !cat.is_null() {
        // SAFETY: `cat` was allocated via `Box::into_raw`.
        unsafe { drop(Box::from_raw(cat.cast::<SiftRsStoreCatalog>())) };
    }
}

/// Adds a Sift columnar index / `sift_table` snapshot to `cat`, returning its `IndexId`.
///
/// # Safety
/// `cat` must be valid; `name` and `am_name` must be null or NUL-terminated UTF-8 strings.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_store_catalog_add_index(
    cat: *mut SiftRsStoreCatalog,
    index_oid: u32,
    rel_oid: u32,
    name: *const c_char,
    am_name: *const c_char,
    is_table: bool,
    is_partial: bool,
    predicate_implied: bool,
    live_rows: f64,
    stored_bytes: u64,
    total_granules: u64,
    nparts: u32,
    nfiles: u32,
    allvis_frac: f64,
) -> u32 {
    // SAFETY: caller passes valid `cat`.
    let Some(c) = (unsafe { cat.as_mut() }) else {
        return 0;
    };
    let idx_name = if name.is_null() {
        String::new()
    } else {
        // SAFETY: caller passes valid C string.
        unsafe { CStr::from_ptr(name) }
            .to_string_lossy()
            .into_owned()
    };
    let am = if am_name.is_null() {
        "sift_col".to_owned()
    } else {
        // SAFETY: caller passes valid C string.
        unsafe { CStr::from_ptr(am_name) }
            .to_string_lossy()
            .into_owned()
    };
    let snap = StoreIndexSnapshot {
        index_oid,
        rel_oid,
        name: idx_name,
        am_name: am,
        is_table,
        is_partial,
        predicate_implied,
        caps: StoreCaps::f2_default(),
        schema: StoreSchema {
            is_table,
            ..StoreSchema::default()
        },
        stats: StoreStats {
            live_rows,
            stored_bytes,
            total_granules,
            nparts,
            nfiles,
            allvis_frac,
            row_frac: 1.0,
            addr_frac: 1.0,
            preagg_answered_share: 0.0,
        },
        scopes: Vec::new(),
    };
    let IndexId(id) = c.inner.push(snap);
    id
}

// ============================================================================
// Top-level `plan_query` Entrypoint & Decision Inspection
// ============================================================================

/// Runs the pure-Rust planner (`sift_planner::plan_query`) over `ir` + `cat` + `cfg`.
///
/// # Safety
/// `ir`, `cat`, `cfg`, `out` must be valid pointers; `err` null or valid writable `SiftErrBuf`.
pub unsafe extern "C" fn sift_rs_pb_plan_query(
    ir: *const SiftRsQueryIr,
    cat: *const SiftRsStoreCatalog,
    cfg: *const SiftRsPbPlannerConfig,
    out: *mut *mut PlannerDecisionWithRefusals,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller passes valid `ir`, `cat`, `out`.
        let q = unsafe { req_ref(ir, "sift_rs_pb_plan_query ir") }?;
        // SAFETY: caller passes valid `cat`.
        let c = unsafe { req_ref(cat, "sift_rs_pb_plan_query catalog") }?;
        // SAFETY: caller passes valid writable `out`.
        let out_slot = unsafe { req_mut(out, "sift_rs_pb_plan_query out") }?;
        // SAFETY: `cfg` is null (use defaults) or valid readable.
        let pcfg = unsafe { cfg.as_ref() }
            .copied()
            .map(PlannerConfig::from)
            .unwrap_or_default();
        let dec = plan_query(&q.inner, &c.inner, &pcfg);
        let to_cs = |s: &str| CString::new(s).unwrap_or_default();
        let refusal_arms = dec.refusals.iter().map(|r| to_cs(&r.arm)).collect();
        let refusal_slugs = dec.refusals.iter().map(|r| to_cs(r.slug.slug())).collect();
        let refusal_details = dec.refusals.iter().map(|r| to_cs(&r.detail)).collect();
        *out_slot = Box::into_raw(Box::new(PlannerDecisionWithRefusals {
            inner: dec,
            refusal_arms,
            refusal_slugs,
            refusal_details,
        }));
        Ok(())
    })
}

/// Drops a `PlannerDecisionWithRefusals`.
///
/// # Safety
/// `d` must be null or returned by `sift_rs_pb_plan_query` and not yet dropped.
pub unsafe extern "C" fn sift_rs_pb_decision_drop(d: *mut c_void) {
    if !d.is_null() {
        // SAFETY: `d` was allocated via `Box::into_raw`.
        unsafe { drop(Box::from_raw(d.cast::<PlannerDecisionWithRefusals>())) };
    }
}

/// Returns number of emitted `PlanAction`s in `d`.
///
/// # Safety
/// `d` must be null or a valid readable `PlannerDecisionWithRefusals`.
pub unsafe extern "C" fn sift_rs_decision_action_count(
    d: *const PlannerDecisionWithRefusals,
) -> u32 {
    // SAFETY: caller passes valid handle.
    unsafe { d.as_ref() }.map_or(0, |dec| dec.inner.actions.len() as u32)
}

/// Reads the `idx`-th `PlanAction` summary into `out`.
///
/// # Safety
/// `d` and `out` must be valid pointers.
pub unsafe extern "C" fn sift_rs_decision_action_at(
    d: *const PlannerDecisionWithRefusals,
    idx: u32,
    out: *mut SiftRsPlanActionSummary,
) -> bool {
    // SAFETY: caller passes valid pointers.
    let (Some(dec), Some(slot)) = (unsafe { d.as_ref() }, unsafe { out.as_mut() }) else {
        return false;
    };
    let Some(act) = dec.inner.actions.get(idx as usize) else {
        return false;
    };
    *slot = summarize_action(act);
    true
}

/// Returns number of recorded refusals in `d`.
///
/// # Safety
/// `d` must be null or a valid readable `PlannerDecisionWithRefusals`.
pub unsafe extern "C" fn sift_rs_decision_refusal_count(
    d: *const PlannerDecisionWithRefusals,
) -> u32 {
    // SAFETY: caller passes valid handle.
    unsafe { d.as_ref() }.map_or(0, |dec| dec.inner.refusals.len() as u32)
}

/// Reads the `idx`-th refusal into `out`.
///
/// # Safety
/// `d` and `out` must be valid pointers; strings remain valid until `sift_rs_pb_decision_drop(d)`.
pub unsafe extern "C" fn sift_rs_decision_refusal_at(
    d: *const PlannerDecisionWithRefusals,
    idx: u32,
    out: *mut SiftRsPlanRefusalView,
) -> bool {
    // SAFETY: caller passes valid pointers.
    let (Some(dec), Some(slot)) = (unsafe { d.as_ref() }, unsafe { out.as_mut() }) else {
        return false;
    };
    let i = idx as usize;
    let Some(r) = dec.inner.refusals.get(i) else {
        return false;
    };
    *slot = SiftRsPlanRefusalView {
        arm: dec.refusal_arms[i].as_ptr(),
        slug: dec.refusal_slugs[i].as_ptr(),
        detail: dec.refusal_details[i].as_ptr(),
        category: r.category as u32,
        of_shape: r.of_shape,
        refused_rows: r.refused_rows,
        has_costs: r.scan_cost.is_some() || r.normal_cost.is_some(),
        scan_cost: r.scan_cost.unwrap_or(0.0),
        normal_cost: r.normal_cost.unwrap_or(-1.0),
    };
    true
}

/// Reads planner work counters from `d`.
///
/// # Safety
/// `d` and `out` must be valid pointers.
pub unsafe extern "C" fn sift_rs_decision_diagnostics(
    d: *const PlannerDecisionWithRefusals,
    out: *mut SiftRsPlanDiagnostics,
) {
    // SAFETY: caller passes valid pointers.
    if let (Some(dec), Some(slot)) = (unsafe { d.as_ref() }, unsafe { out.as_mut() }) {
        *slot = SiftRsPlanDiagnostics::from(dec.inner.diagnostics);
    }
}

// ============================================================================
// Sans-IO `CteTrialDriver` Entrypoints
// ============================================================================

fn write_cte_step(drv: &mut CteDriverWithCsv, step: DriverStep, out: &mut SiftRsPbCteStep) {
    match step {
        DriverStep::PlanVariant(op) => {
            drv.last_inline_csv = CString::new(op.inline_ctes.join(",")).unwrap_or_default();
            drv.last_keep_csv = CString::new(op.keep_ctes.join(",")).unwrap_or_default();
            *out = SiftRsPbCteStep {
                is_done: false,
                variant: cte_variant_to_u32(op.variant),
                startup_cost: 0.0,
                total_cost: 0.0,
                runs_agg_scan: false,
                variants_evaluated: 0,
                pin_join_origins: op.pin_join_origins,
                drop_redundant_lineage_quals: op.drop_redundant_lineage_quals,
                scope_only_inline: op.scope_only_inline,
                lateral_share: op.lateral_share,
                union_buckets: op.union_buckets,
                inline_ctes_csv: drv.last_inline_csv.as_ptr(),
                keep_ctes_csv: drv.last_keep_csv.as_ptr(),
            };
        }
        DriverStep::Done(w) => {
            drv.last_inline_csv = CString::default();
            drv.last_keep_csv = CString::default();
            *out = SiftRsPbCteStep {
                is_done: true,
                variant: cte_variant_to_u32(w.variant),
                startup_cost: w.cost.startup,
                total_cost: w.cost.total,
                runs_agg_scan: w.runs_agg_scan,
                variants_evaluated: w.variants_evaluated,
                pin_join_origins: false,
                drop_redundant_lineage_quals: false,
                scope_only_inline: false,
                lateral_share: false,
                union_buckets: false,
                inline_ctes_csv: ptr::null(),
                keep_ctes_csv: ptr::null(),
            };
        }
    }
}

/// Creates a new sans-IO `CteDriverWithCsv`.
///
/// # Safety
/// `cfg` must be null or a valid readable `SiftRsPbPlannerConfig`.
pub unsafe extern "C" fn sift_rs_pb_cte_driver_new(
    cfg: *const SiftRsPbPlannerConfig,
) -> *mut CteDriverWithCsv {
    // SAFETY: `cfg` is null or valid readable.
    let pcfg = unsafe { cfg.as_ref() }
        .copied()
        .map(PlannerConfig::from)
        .unwrap_or_default();
    Box::into_raw(Box::new(CteDriverWithCsv {
        inner: CteTrialDriver::new(pcfg),
        last_inline_csv: CString::default(),
        last_keep_csv: CString::default(),
    }))
}

/// Drops a `CteDriverWithCsv`.
///
/// # Safety
/// `drv` must be null or returned by `sift_rs_pb_cte_driver_new` and not yet dropped.
pub unsafe extern "C" fn sift_rs_pb_cte_driver_drop(drv: *mut c_void) {
    if !drv.is_null() {
        // SAFETY: `drv` was allocated via `Box::into_raw`.
        unsafe { drop(Box::from_raw(drv.cast::<CteDriverWithCsv>())) };
    }
}

/// Starts multi-variant CTE planning on `ir` + `cat`, returning the first step.
///
/// # Safety
/// `drv`, `ir`, `cat`, `step_out` must be valid; `err` null or valid writable `SiftErrBuf`.
pub unsafe extern "C" fn sift_rs_pb_cte_driver_begin(
    drv: *mut CteDriverWithCsv,
    ir: *const SiftRsQueryIr,
    cat: *const SiftRsStoreCatalog,
    step_out: *mut SiftRsPbCteStep,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller passes valid `drv`, `ir`, `cat`, `step_out`.
        let d = unsafe { req_mut(drv, "sift_rs_pb_cte_driver_begin driver") }?;
        // SAFETY: caller passes valid `ir`.
        let q = unsafe { req_ref(ir, "sift_rs_pb_cte_driver_begin ir") }?;
        // SAFETY: caller passes valid `cat`.
        let c = unsafe { req_ref(cat, "sift_rs_pb_cte_driver_begin catalog") }?;
        // SAFETY: caller passes valid writable `step_out`.
        let out = unsafe { req_mut(step_out, "sift_rs_pb_cte_driver_begin step_out") }?;
        let step = d.inner.begin(&q.inner, &c.inner);
        write_cte_step(d, step, out);
        Ok(())
    })
}

/// Feeds a PG `PlannedStmt` summary into `drv`, returning the next variant or final winner.
///
/// # Safety
/// `drv`, `summary`, `step_out` must be valid; `err` null or valid writable `SiftErrBuf`.
pub unsafe extern "C" fn sift_rs_pb_cte_driver_feed(
    drv: *mut CteDriverWithCsv,
    summary: *const SiftRsPbStmtSummary,
    step_out: *mut SiftRsPbCteStep,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller passes valid `drv`, `summary`, `step_out`.
        let d = unsafe { req_mut(drv, "sift_rs_pb_cte_driver_feed driver") }?;
        // SAFETY: caller passes valid `summary`.
        let s = unsafe { req_ref(summary, "sift_rs_pb_cte_driver_feed summary") }?;
        // SAFETY: caller passes valid writable `step_out`.
        let out = unsafe { req_mut(step_out, "sift_rs_pb_cte_driver_feed step_out") }?;
        let ps = PlannedStmtSummary {
            variant: if s.has_variant {
                Some(cte_variant_from_u32(s.variant))
            } else {
                None
            },
            cost: PathCost::new(s.startup_cost, s.total_cost),
            equiv_plain_cost: if s.has_equiv_plain_cost {
                Some(s.equiv_plain_cost)
            } else {
                None
            },
            runs_agg_scan: s.runs_agg_scan,
            has_scope: s.has_scope,
            has_parallel_append: s.has_parallel_append,
            repeated_lateral_work: s.repeated_lateral_work,
            union_scans_safe: s.union_scans_safe,
            full_join_order_needed: s.full_join_order_needed,
        };
        let step = d.inner.feed(ps);
        write_cte_step(d, step, out);
        Ok(())
    })
}

// Keep `c_int` imported cleanly.
const _: c_int = 0;
