use core::cell::Cell;
use core::ffi::c_void;
use std::sync::OnceLock;
#[derive(Copy, Clone, Debug)]
pub(crate) struct ApImmutableTags {
    pub(crate) distinct_expr: u64,
    pub(crate) custom_scan: u64,
    pub(crate) null_if: u64,
    pub(crate) seq_scan: u64,
    pub(crate) values_scan: u64,
    pub(crate) index_only: u64,
    pub(crate) pg_version: u64,
}
#[inline]
pub(crate) fn immutable_tags() -> &'static ApImmutableTags {
    static TAGS: OnceLock<ApImmutableTags> = OnceLock::new();
    TAGS.get_or_init(|| {
        let p = path_settings();
        let s = planner_settings();
        ApImmutableTags {
            distinct_expr: p.distinct_expr,
            custom_scan: p.custom_scan,
            null_if: p.null_if,
            seq_scan: p.seq_scan,
            values_scan: p.values_scan,
            index_only: p.index_only,
            pg_version: s.version & 0xFFFF_FFFF,
        }
    })
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub(crate) struct ApPlannerSettings {
    pub(crate) current_context: *mut c_void,
    pub(crate) transaction_context: *mut c_void,
    pub(crate) flags: u64,
    pub(crate) work_budget: u64,
    pub(crate) cache_bytes: u64,
    pub(crate) parallel_cost_bits: u64,
    pub(crate) block_size: u64,
    pub(crate) version: u64,
    pub(crate) work_mem: i64,
    pub(crate) max_workers: i64,
    pub(crate) cache_pages: i64,
    pub(crate) min_rows: i64,
    pub(crate) operator_cost: f64,
    pub(crate) tuple_cost: f64,
    pub(crate) index_cost: f64,
    pub(crate) seq_cost: f64,
    pub(crate) random_cost: f64,
    pub(crate) setup_cost: f64,
}
unsafe extern "C" {
    fn sift_ap_planner_settings(out: *mut ApPlannerSettings);
    static sift_ap_plan_gen: u64;
    static CurrentMemoryContext: *mut c_void;
}
sift_pg_base::pg_backend_local! {
    static PLAN_SETTINGS_CACHE: Cell<Option<(u64, ApPlannerSettings)>> = const { Cell::new(None) };
    static PLAN_METHODS_CACHE: Cell<Option<ApPlanMethods>> = const { Cell::new(None) };
    static PATH_SETTINGS_CACHE: Cell<Option<(u64, ApPathSettings)>> = const { Cell::new(None) };
    static STORE_SETTINGS_CACHE: Cell<Option<(u64, ApStoreSettings)>> = const { Cell::new(None) };
    static SCAN_SETTINGS_CACHE: Cell<Option<(u64, ApScanSettings)>> = const { Cell::new(None) };
    static AST_MEMO_BUMP: Cell<u32> = const { Cell::new(1) };
}
#[inline]
pub(crate) fn ast_memo_gen() -> u64 {
    // SAFETY: `sift_ap_plan_gen` is a single-threaded PG backend global.
    let pg = unsafe { sift_ap_plan_gen };
    if pg == 0 {
        return 0;
    }
    let bump = AST_MEMO_BUMP.with(Cell::get);
    (pg << 20) ^ u64::from(bump)
}
#[inline]
pub(crate) fn bump_ast_memo_gen() {
    AST_MEMO_BUMP.with(|c| {
        let next = c.get().wrapping_add(1);
        c.set(if next == 0 { 1 } else { next });
    });
}
#[inline]
fn cached_plan_setting<T: Copy + sift_pg_base::zero::FromZeros>(
    get_cached: impl FnOnce() -> Option<(u64, T)>,
    set_cached: impl FnOnce(Option<(u64, T)>),
    fetch: unsafe extern "C" fn(*mut T),
) -> T {
    let plan_gen = unsafe { sift_ap_plan_gen };
    if plan_gen != 0 {
        if let Some((cached_gen, cached)) = get_cached()
            && cached_gen == plan_gen
        {
            return cached;
        }
    }
    let mut settings = T::new_zeroed();
    unsafe { fetch(&raw mut settings) };
    if plan_gen != 0 {
        set_cached(Some((plan_gen, settings)));
    }
    settings
}
#[inline]
pub(crate) fn planner_settings() -> ApPlannerSettings {
    let mut settings = cached_plan_setting(
        || PLAN_SETTINGS_CACHE.with(Cell::get),
        |v| PLAN_SETTINGS_CACHE.with(|c| c.set(v)),
        sift_ap_planner_settings,
    );
    // SAFETY: `CurrentMemoryContext` is a single-threaded PG backend global.
    settings.current_context = unsafe { CurrentMemoryContext };
    settings
}
#[repr(C)]
#[derive(Debug, Default)]
pub(crate) struct ApExpressionLimits {
    pub(crate) case_conds: u64,
    pub(crate) arith_tokens: u64,
    pub(crate) arith_stack: u64,
    pub(crate) topk_items: u64,
    pub(crate) topk_k: u64,
    pub(crate) lock_k: u64,
    pub(crate) union_arms: u64,
    pub(crate) union_distinct: u64,
}
unsafe extern "C" {
    fn sift_ap_expression_limits(out: *mut ApExpressionLimits);
}
pub(crate) fn expression_limits() -> ApExpressionLimits {
    let mut out = ApExpressionLimits::default();
    unsafe { sift_ap_expression_limits(&raw mut out) };
    out
}
#[repr(C)]
#[derive(Debug, Default)]
pub(crate) struct ApPlanLimits {
    pub(crate) cte_steps: u64,
    pub(crate) derived: u64,
    pub(crate) in_elems: u64,
    pub(crate) memo_entries: u64,
    pub(crate) scope_members: u64,
    pub(crate) first_oid: u64,
    pub(crate) join_vars: u64,
    pub(crate) index_vars: u64,
}
unsafe extern "C" {
    fn sift_ap_plan_limits(out: *mut ApPlanLimits);
}
pub(crate) fn plan_limits() -> ApPlanLimits {
    let mut out = ApPlanLimits::default();
    unsafe { sift_ap_plan_limits(&raw mut out) };
    out
}
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub(crate) struct ApPlannerConstants {
    pub(crate) group_agg: u64,
    pub(crate) distinct: u64,
    pub(crate) ordered: u64,
    pub(crate) final_stage: u64,
    pub(crate) encoding: u64,
    pub(crate) plan_sizes: u64,
    pub(crate) store_sizes: u64,
}
unsafe extern "C" {
    fn sift_ap_planner_constants(out: *mut ApPlannerConstants);
}
#[inline]
pub(crate) fn planner_constants() -> ApPlannerConstants {
    static CONSTANTS: OnceLock<ApPlannerConstants> = OnceLock::new();
    *CONSTANTS.get_or_init(|| {
        let mut out = ApPlannerConstants::default();
        unsafe { sift_ap_planner_constants(&raw mut out) };
        out
    })
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub(crate) struct ApPlanMethods {
    pub(crate) group: *mut c_void,
    pub(crate) scan: *mut c_void,
    pub(crate) ordered: *mut c_void,
    pub(crate) push: *mut c_void,
}
unsafe extern "C" {
    fn sift_ap_plan_methods(out: *mut ApPlanMethods);
}
#[inline]
pub(crate) fn plan_methods() -> ApPlanMethods {
    if let Some(m) = PLAN_METHODS_CACHE.with(Cell::get) {
        return m;
    }
    let mut m: ApPlanMethods = sift_pg_base::zero::FromZeros::new_zeroed();
    unsafe { sift_ap_plan_methods(&raw mut m) };
    PLAN_METHODS_CACHE.with(|c| c.set(Some(m)));
    m
}
sift_pg_base::from_zeros!(
    ApPlannerSettings,
    ApPlanMethods,
    ApPathSettings,
    ApStoreSettings,
    ApScanSettings
);
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub(crate) struct ApPathSettings {
    pub(crate) distinct_expr: u64,
    pub(crate) custom_scan: u64,
    pub(crate) null_if: u64,
    pub(crate) seq_scan: u64,
    pub(crate) values_scan: u64,
    pub(crate) index_only: u64,
    pub(crate) flags: u64,
    pub(crate) disable_cost: f64,
    pub(crate) parallel_cost: f64,
    pub(crate) granule_rows: f64,
}
unsafe extern "C" {
    fn sift_ap_path_settings(out: *mut ApPathSettings);
}
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub(crate) struct ApStoreSettings {
    pub(crate) block_limits: u64,
    pub(crate) slot_sizes: u64,
    pub(crate) match_op: u64,
    pub(crate) match_func: u64,
    pub(crate) match_index: u64,
    pub(crate) format_version: u64,
    pub(crate) semi_planning: u64,
    pub(crate) array_size: u64,
}
unsafe extern "C" {
    fn sift_ap_store_settings(out: *mut ApStoreSettings);
    fn sift_ap_semi_planning() -> bool;
}
#[inline]
pub(crate) fn store_settings() -> ApStoreSettings {
    let mut settings = cached_plan_setting(
        || STORE_SETTINGS_CACHE.with(Cell::get),
        |v| STORE_SETTINGS_CACHE.with(|c| c.set(v)),
        sift_ap_store_settings,
    );
    // `ap_semi_planning` toggles around alt-query planning within a single `sift_ap_plan_gen`.
    // SAFETY: `sift_ap_semi_planning` reads a backend-local bool without throwing.
    settings.semi_planning = u64::from(unsafe { sift_ap_semi_planning() });
    settings
}
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub(crate) struct ApScanSettings {
    pub(crate) col_am: u64,
    pub(crate) scope_am: u64,
    pub(crate) table_am: u64,
    pub(crate) preagg_am: u64,
    pub(crate) proj_am: u64,
    pub(crate) score: u64,
    pub(crate) max_score: u64,
    pub(crate) flags: u64,
    pub(crate) buffers: i64,
    pub(crate) hash_multiplier: f64,
}
unsafe extern "C" {
    fn sift_ap_scan_settings(out: *mut ApScanSettings);
}
unsafe extern "C" {
    pub(crate) fn sift_ap_set_without_agg(value: bool);
}
unsafe extern "C" {
    pub(crate) fn sift_ap_set_explain_refusals(value: bool);
}
unsafe extern "C" {
    pub(crate) fn sift_ap_set_hashjoin(value: bool);
}
unsafe extern "C" {
    pub(crate) fn sift_ap_count_specs();
}
unsafe extern "C" {
    pub(crate) fn sift_ap_count_legs();
}
pub(crate) fn path_settings() -> ApPathSettings {
    cached_plan_setting(
        || PATH_SETTINGS_CACHE.with(Cell::get),
        |v| PATH_SETTINGS_CACHE.with(|c| c.set(v)),
        sift_ap_path_settings,
    )
}
pub(crate) fn scan_settings() -> ApScanSettings {
    cached_plan_setting(
        || SCAN_SETTINGS_CACHE.with(Cell::get),
        |v| SCAN_SETTINGS_CACHE.with(|c| c.set(v)),
        sift_ap_scan_settings,
    )
}
