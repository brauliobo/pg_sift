//! Planner settings, limits, constants, method tables, and struct sizes ported from `postgres/ast/node.c`.
use crate::plan::host::snapshot::{ApPathSettings, ApPlanMethods, ApPlannerSettings, ApScanSettings, ApStoreSettings};
use core::ffi::{c_double, c_int, c_void};
use core::mem::size_of;
use core::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};
use sift_pg_sys::pg;
use sift_plan_ir::host_snapshot_records::{ApExpressionLimits, ApPlanLimits, ApPlannerConstants};

use sift_pg_sys::version::{JSON_NULL_CAST_RAISES as SIFT_JSON_NULL_CAST_RAISES, PG_VERSION_NUM};

const SIFT_BLK_PAGES: u64 = 16;
const SIFT_RADIX_CHUNK_SIZE: u64 = 65_536;
const BLCKSZ: u64 = 8_192;
const DEBUG_PARALLEL_OFF: c_int = 0;
const PG_UTF8: c_int = 6;
const INNER_VAR: u32 = (-1i32) as u32;
const OUTER_VAR: u32 = (-2i32) as u32;
const INDEX_VAR: u32 = (-3i32) as u32;
const FIRST_LOW_INVALID_ATTNO: u32 = (-7i32) as u32;
const FIRST_NORMAL_OID: u64 = 16_384;

#[cfg(feature = "testing")]
#[repr(C)]
struct SiftPlanWork {
    btrees: u64,
    specs: u64,
    legs: u64,
}

#[repr(C)]
struct SiftCatalogPrefix {
    _pad0: u32,
    col_am: u32,
    proj_am: u32,
    preagg_am: u32,
    scope_am: u32,
    tbl_am: u32,
    match_op: u32,
    match_func: u32,
    match_idx_func: u32,
    score_func: u32,
    max_score_func: u32,
}

unsafe extern "C" {
    static sift_enable_agg: bool;
    static sift_agg_force: bool;
    static sift_agg_scope: AtomicBool;
    static sift_agg_exact_float: bool;
    static sift_parallel_scan: bool;
    static mut sift_planning_without_sift_agg: bool;
    static mut sift_explain_refusals: bool;
    static sift_refuse_notice: bool;
    static sift_refuse_count: bool;
    static sift_format_version: c_int;
    static sift_agg_par_min_rows: AtomicI32;
    static sift_enable_scan: bool;
    static sift_enable_col_scan: bool;
    fn sift_cache_scan_bytes() -> usize;
    fn sift_ap_semi_planning() -> bool;
    static sift_agg_group_path_methods: c_void;
    static sift_agg_plan_methods: c_void;
    static sift_agg_ordered_plan_methods: c_void;
    fn sift_agg_push_methods() -> *const c_void;
    #[cfg(feature = "testing")]
    static sift_limit_eff: [i64; 212];
    #[cfg(feature = "testing")]
    static sift_plan_work: *mut SiftPlanWork;
}

#[inline]
fn limit_val(idx: usize, default: i64) -> u64 {
    #[cfg(feature = "testing")]
    {
        let _ = default;
        unsafe { sift_limit_eff[idx] as u64 }
    }
    #[cfg(not(feature = "testing"))]
    {
        let _ = idx;
        default as u64
    }
}

#[unsafe(no_mangle)]
pub static mut sift_ap_plan_gen: u64 = 0;
static SIFT_AP_PLAN_SEQ: AtomicU64 = AtomicU64::new(0);

#[unsafe(no_mangle)]
pub extern "C" fn sift_ap_plan_cache_begin() {
    let mut g = SIFT_AP_PLAN_SEQ.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
    if g == 0 {
        g = SIFT_AP_PLAN_SEQ.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
    }
    unsafe { sift_ap_plan_gen = g };
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_ap_plan_cache_end() {
    unsafe { sift_ap_plan_gen = 0 };
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_ap_set_without_agg(value: bool) {
    unsafe {
        sift_planning_without_sift_agg = value;
        if sift_ap_plan_gen != 0 {
            sift_ap_plan_cache_begin();
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_ap_set_explain_refusals(value: bool) {
    unsafe {
        sift_explain_refusals = value;
        if sift_ap_plan_gen != 0 {
            sift_ap_plan_cache_begin();
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_ap_set_hashjoin(value: bool) {
    unsafe {
        pg::enable_hashjoin = value;
        if sift_ap_plan_gen != 0 {
            sift_ap_plan_cache_begin();
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_ap_count_specs() {
    #[cfg(feature = "testing")]
    unsafe {
        if !sift_plan_work.is_null() {
            (*sift_plan_work).specs += 1;
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_ap_count_legs() {
    #[cfg(feature = "testing")]
    unsafe {
        if !sift_plan_work.is_null() {
            (*sift_plan_work).legs += 1;
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ap_planner_settings(out: *mut ApPlannerSettings) {
    let bit = |b: bool, shift: u32| u64::from(b) << shift;
    unsafe {
        let flags = bit(sift_enable_agg, 0)
            | bit(sift_agg_force, 1)
            | bit(sift_agg_scope.load(Ordering::Relaxed), 2)
            | bit(sift_agg_exact_float, 3)
            | bit(sift_parallel_scan, 4)
            | bit(pg::parallel_leader_participation, 5)
            | bit(sift_planning_without_sift_agg, 6)
            | bit(SIFT_JSON_NULL_CAST_RAISES, 7)
            | bit(pg::enable_nestloop, 8)
            | bit(pg::enable_indexscan, 9)
            | bit(pg::enable_hashagg, 10)
            | bit(pg::enable_hashjoin, 11)
            | bit(pg::enable_seqscan, 12)
            | bit(sift_explain_refusals, 13)
            | bit(sift_refuse_notice, 14)
            | bit(sift_refuse_count, 15)
            | bit(pg::debug_parallel_query != DEBUG_PARALLEL_OFF, 16);
        *out = ApPlannerSettings {
            current_context: pg::CurrentMemoryContext.cast(),
            transaction_context: pg::TopTransactionContext.cast(),
            flags,
            work_budget: (pg::work_mem.max(1) as u64) * 1024,
            cache_bytes: sift_cache_scan_bytes() as u64,
            parallel_cost_bits: pg::parallel_tuple_cost.to_bits(),
            block_size: BLCKSZ | (SIFT_BLK_PAGES << 32),
            version: u64::from(PG_VERSION_NUM) | (u64::from(sift_format_version as u32) << 32),
            work_mem: i64::from(pg::work_mem),
            max_workers: i64::from(pg::max_parallel_workers_per_gather),
            cache_pages: i64::from(pg::effective_cache_size),
            min_rows: i64::from(sift_agg_par_min_rows.load(Ordering::Relaxed)),
            operator_cost: pg::cpu_operator_cost as c_double,
            tuple_cost: pg::cpu_tuple_cost as c_double,
            index_cost: pg::cpu_index_tuple_cost as c_double,
            seq_cost: pg::seq_page_cost as c_double,
            random_cost: pg::random_page_cost as c_double,
            setup_cost: pg::parallel_setup_cost as c_double,
        };
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ap_expression_limits(out: *mut ApExpressionLimits) {
    unsafe {
        *out = ApExpressionLimits {
            case_conds: limit_val(122, 4),
            arith_tokens: limit_val(123, 32),
            arith_stack: limit_val(124, 8),
            topk_items: limit_val(125, 12),
            topk_k: limit_val(127, 65_536),
            lock_k: limit_val(128, 4_096),
            union_arms: limit_val(185, 64),
            union_distinct: limit_val(186, 512),
        };
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ap_plan_limits(out: *mut ApPlanLimits) {
    unsafe {
        *out = ApPlanLimits {
            cte_steps: limit_val(178, 4_096),
            derived: limit_val(117, 64),
            in_elems: limit_val(179, 4_096),
            memo_entries: limit_val(0, 256),
            scope_members: limit_val(174, 1_073_741_799),
            first_oid: FIRST_NORMAL_OID,
            join_vars: u64::from(INNER_VAR) | (u64::from(OUTER_VAR) << 32),
            index_vars: u64::from(INDEX_VAR) | (u64::from(FIRST_LOW_INVALID_ATTNO) << 32),
        };
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ap_planner_constants(out: *mut ApPlannerConstants) {
    unsafe {
        let is_utf8 = u64::from(pg::GetDatabaseEncoding() == PG_UTF8);
        let max_len = pg::pg_database_encoding_max_length() as u64;
        *out = ApPlannerConstants {
            group_agg: u64::from(pg::UpperRelationKind::UPPERREL_GROUP_AGG.0),
            distinct: u64::from(pg::UpperRelationKind::UPPERREL_DISTINCT.0),
            ordered: u64::from(pg::UpperRelationKind::UPPERREL_ORDERED.0),
            final_stage: u64::from(pg::UpperRelationKind::UPPERREL_FINAL.0),
            encoding: 6u64 | (is_utf8 << 16) | (max_len << 24),
            plan_sizes: (size_of::<pg::RelOptInfo>() as u64)
                | ((size_of::<pg::IndexOptInfo>() as u64) << 16)
                | ((size_of::<pg::Query>() as u64) << 32)
                | ((size_of::<pg::RangeTblEntry>() as u64) << 48),
            store_sizes: 24u64 | (600u64 << 16) | (296u64 << 32),
        };
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ap_plan_methods(out: *mut ApPlanMethods) {
    unsafe {
        *out = ApPlanMethods {
            group: (&raw const sift_agg_group_path_methods).cast_mut(),
            scan: (&raw const sift_agg_plan_methods).cast_mut(),
            ordered: (&raw const sift_agg_ordered_plan_methods).cast_mut(),
            push: sift_agg_push_methods().cast_mut(),
        };
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ap_path_settings(out: *mut ApPathSettings) {
    unsafe {
        let flags = u64::from(pg::enable_sort)
            | (u64::from(pg::enable_mergejoin) << 1)
            | (u64::from(pg::enable_nestloop) << 2)
            | (u64::from(pg::enable_indexscan) << 3)
            | (u64::from(pg::debug_parallel_query != DEBUG_PARALLEL_OFF) << 4)
            | (u64::from(sift_enable_scan) << 5)
            | (u64::from(SIFT_JSON_NULL_CAST_RAISES) << 6);
        *out = ApPathSettings {
            distinct_expr: u64::from(pg::NodeTag::T_DistinctExpr.0),
            custom_scan: u64::from(pg::NodeTag::T_CustomScan.0),
            null_if: u64::from(pg::NodeTag::T_NullIfExpr.0),
            seq_scan: u64::from(pg::NodeTag::T_SeqScan.0),
            values_scan: u64::from(pg::NodeTag::T_ValuesScan.0),
            index_only: u64::from(pg::NodeTag::T_IndexOnlyScan.0),
            flags,
            disable_cost: pg::disable_cost,
            parallel_cost: pg::parallel_tuple_cost,
            granule_rows: (limit_val(157, 8_192) as i32) as f64,
        };
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ap_store_settings(out: *mut ApStoreSettings) {
    unsafe {
        let cat = &*crate::plan_path_pg::hybrid::scope_cat::sift_catalog_ptr().cast::<SiftCatalogPrefix>();
        *out = ApStoreSettings {
            block_limits: SIFT_BLK_PAGES | (limit_val(116, 3) << 16) | (limit_val(100, 65_536) << 32),
            slot_sizes: 64u64 | (32u64 << 16) | (32u64 << 32) | (SIFT_RADIX_CHUNK_SIZE << 48),
            match_op: u64::from(cat.match_op),
            match_func: u64::from(cat.match_func),
            match_index: u64::from(cat.match_idx_func),
            format_version: u64::from(sift_format_version as u32),
            semi_planning: u64::from(sift_ap_semi_planning()),
            array_size: 72,
        };
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ap_scan_settings(out: *mut ApScanSettings) {
    unsafe {
        let cat = &*crate::plan_path_pg::hybrid::scope_cat::sift_catalog_ptr().cast::<SiftCatalogPrefix>();
        let flags = u64::from(sift_enable_col_scan)
            | (u64::from(pg::parallel_leader_participation) << 1)
            | (u64::from(sift_explain_refusals) << 2)
            | ((limit_val(134, 64) & 0xFFFF) << 8)
            | ((limit_val(126, 16) & 0xFFFF) << 24)
            | ((limit_val(110, 4_096) & 0xFFFF) << 40);
        *out = ApScanSettings {
            col_am: u64::from(cat.col_am),
            scope_am: u64::from(cat.scope_am),
            table_am: u64::from(cat.tbl_am),
            preagg_am: u64::from(cat.preagg_am),
            proj_am: u64::from(cat.proj_am),
            score: u64::from(cat.score_func),
            max_score: u64::from(cat.max_score_func),
            flags,
            buffers: i64::from(pg::NBuffers),
            hash_multiplier: pg::hash_mem_multiplier,
        };
    }
}

const AP_SIZES: [u16; 43] = [
    29192,
    96,
    40,
    96,
    40,
    120,
    6320,
    96,
    2064,
    26544,
    2056,
    1568,
    8,
    32,
    size_of::<pg::Interval>() as u16,
    280,
    32,
    424,
    16,
    80,
    size_of::<pg::ScanKeyData>() as u16,
    size_of::<pg::IndexRuntimeKeyInfo>() as u16,
    72,
    64,
    40,
    1040,
    48,
    48,
    384,
    600,
    44,
    112,
    size_of::<pg::FmgrInfo>() as u16,
    40,
    64,
    56,
    2128,
    size_of::<pg::SortSupportData>() as u16,
    144,
    12,
    512,
    40,
    13216,
];

#[unsafe(no_mangle)]
pub extern "C" fn sift_ap_struct_size(id: u64) -> u64 {
    AP_SIZES.get(id as usize).copied().map_or(0, u64::from)
}
