//! The `sift.*` settings.

use core::ffi::{c_char, c_int, c_void};

#[cfg(feature = "testing")]
use crate::abi::consts::{GUC_NOT_IN_SAMPLE, SIFT_DIR_POLICY_MAX};
use crate::abi::consts::{GUC_UNIT_KB, GUC_UNIT_MB, GUC_UNIT_MS, PGC_SIGHUP, PGC_SUSET};
#[cfg(feature = "testing")]
use crate::crt::entry::sift_vis_page_cache;
use crate::crt::entry::{
    sift_maintenance_cost_delay, sift_maintenance_naptime, sift_maintenance_wal_rate, sift_max_derived_workers,
    sift_standby_conflicts, sift_vacuum_rewrite_limit,
};
use crate::crt::host::cache_prog::sift_cache_budget_define_gucs;
use crate::crt::host::pg_syms::{
    sift_async_maintenance, sift_format_version, sift_format_write_ceiling, sift_maintenance_work_mem,
    sift_parallel_scan,
};
use crate::crt::host::shm_budget::sift_shm_budget_define_gucs;
use crate::crt::host::worker_par::sift_ops_init;
#[cfg(feature = "testing")]
use crate::crt::test::gucs::{sift_col_btree_test_gucs, sift_handler_test_gucs};
#[cfg(feature = "testing")]
use crate::f1::build::{SIFT_BUILD_SOURCE_AUTO, SIFT_BUILD_SOURCE_HEAP};
#[cfg(feature = "testing")]
use crate::f1::dml::wbuf;
use crate::maint::runtime::{sift_maint_assign_async, sift_maint_assign_naptime, sift_maint_check_async};
use sift_bm25::plan_ast_consts::{SIFT_PUSHDOWN_FORCE, SIFT_PUSHDOWN_OFF, SIFT_PUSHDOWN_ON};
use sift_pg_agg_exec::abi::misc as exec;
use sift_pg_agg_exec::consts::{SIFT_GPU_OFF, SIFT_GPU_ON};
use sift_pg_agg_exec::gpu::worker_api::SIFT_GPU_AUTO;
use sift_pg_agg_plan_cold::plan::quarantine::pg_entry::sift_on_corruption;
use sift_pg_base::pg::setting::{Bool, Choice, ChoiceValue, Int, Real, Text};
use sift_pg_base::pg_settings;
use sift_pg_base::sys::pg::GucSource;

unsafe extern "C" {
    static mut sift_max_expansions: c_int;
    static mut sift_progress_notices: bool;
    static mut sift_enable_scan: bool;
    static mut sift_rls_scores: bool;
    #[cfg(feature = "testing")]
    static mut sift_prefetch: bool;
    static mut sift_derived_refresh_delay: c_int;
    static mut sift_derived_refresh_threshold: c_int;
    static mut sift_derived_refresh_scale_factor: f64;
    static mut sift_format_24_compat: c_int;
    static mut sift_gpu_mode: c_int;
    static mut sift_gpu_min_rows: c_int;
    static mut sift_gpu_device: *mut c_char;
    static mut sift_gpu_cache_mb: c_int;
    static mut sift_enable_col_scan: bool;
    static mut sift_filter_pushdown: c_int;
    static mut sift_dead_rewrite_pct: c_int;
    #[cfg(feature = "testing")]
    static mut sift_agg_scope: bool;
}
sift_pg_base::pg_extern! {
    fn sift_tier_define_gucs();
}
static FORMAT_VERSION_OPTS: [ChoiceValue; 7] = [
    ChoiceValue::new(c"2.0", 0),
    ChoiceValue::new(c"2.1", 1),
    ChoiceValue::new(c"2.2", 2),
    ChoiceValue::new(c"2.3", 3),
    ChoiceValue::new(c"2.4", 4),
    ChoiceValue::new(c"2.5", 5),
    ChoiceValue::END,
];
static FORMAT_24_COMPAT_OPTS: [ChoiceValue; 3] =
    [ChoiceValue::new(c"base", 0), ChoiceValue::new(c"latest", 1), ChoiceValue::END];
static ON_CORRUPTION: [ChoiceValue; 3] =
    [ChoiceValue::new(c"quarantine", 1), ChoiceValue::new(c"error", 0), ChoiceValue::END];
static GPU_MODES: [ChoiceValue; 6] = [
    ChoiceValue::new(c"off", SIFT_GPU_OFF),
    ChoiceValue::new(c"auto", SIFT_GPU_AUTO),
    ChoiceValue::new(c"on", SIFT_GPU_ON),
    ChoiceValue::alias(c"true", SIFT_GPU_ON),
    ChoiceValue::alias(c"false", SIFT_GPU_OFF),
    ChoiceValue::END,
];
static PUSHDOWN_MODES: [ChoiceValue; 6] = [
    ChoiceValue::new(c"off", SIFT_PUSHDOWN_OFF),
    ChoiceValue::new(c"on", SIFT_PUSHDOWN_ON),
    ChoiceValue::new(c"force", SIFT_PUSHDOWN_FORCE),
    ChoiceValue::alias(c"false", SIFT_PUSHDOWN_OFF),
    ChoiceValue::alias(c"true", SIFT_PUSHDOWN_ON),
    ChoiceValue::END,
];
#[cfg(feature = "testing")]
static BUILD_SOURCES: [ChoiceValue; 3] = [
    ChoiceValue::new(c"auto", SIFT_BUILD_SOURCE_AUTO),
    ChoiceValue::new(c"heap", SIFT_BUILD_SOURCE_HEAP),
    ChoiceValue::END,
];
unsafe extern "C-unwind" fn check_maint_mem(kb: *mut c_int, _extra: *mut *mut c_void, _source: GucSource) -> bool {
    unsafe { *kb == -1 || *kb >= 1024 }
}
/// Defines every `sift.*` setting.
pub(super) fn define_gucs() {
    // SAFETY: called once from `_PG_init`; the variables are process globals that only PostgreSQL writes.
    unsafe {
        pg_settings! {
            Choice(c"sift.on_corruption", c"What a sift index does when it finds its own damage: quarantine (leave service, queries run on the heap) or error.", &raw mut sift_on_corruption, 1, &ON_CORRUPTION)
                .long(c"quarantine records the damage, raises the error once, and takes the index out of service: statements plan without it and give the answers of the plain plans, writes and VACUUM skip it with a warning, until REINDEX rebuilds it. error only raises the damage and records nothing (the behaviour before 5.0): an index that is out of service stays out of service until REINDEX, whatever this says.").context(PGC_SUSET);
        }
        sift_cache_budget_define_gucs();
        sift_shm_budget_define_gucs();
        sift_tier_define_gucs();
        pg_settings! {
            Int(c"sift.max_expansions", c"Maximum terms a wildcard, regex or fuzzy leaf may expand to, and a prefix may be scored over.", &raw mut sift_max_expansions, 512, 1, 1_000_000)
                .long(c"A prefix with more terms matches all of them and scores as the one term prefix_index would index.").context(PGC_SUSET);
            Bool(c"sift.progress_notices", c"Reports index build and maintenance phase transitions.", &raw mut sift_progress_notices, true);
            Bool(c"sift.enable_scan", c"Enables the sift custom scan (ranked and unordered).", &raw mut sift_enable_scan, true);
            Bool(c"sift.parallel_scan", c"Lets the planner use parallel sift scans and counts (they pay off on large, heap-bound scans only).", &raw mut sift_parallel_scan, true);
            Bool(c"sift.rls_scores", c"Lets a ranked scan serve a role under a row-level security policy.", &raw mut sift_rls_scores, false)
                .long(c"The scores count the rows the policy hides: document frequencies and field lengths come from the whole index. Off, such a role gets no ranked scan and sift.score() raises an error.").context(PGC_SUSET);
        }
        #[cfg(feature = "testing")]
        {
            pg_settings! {
                Bool(c"sift.prefetch", c"Reads ahead the heap pages an unordered scan is about to visit.", &raw mut sift_prefetch, true);
                Bool(c"sift.vis_page_cache", c"Keeps, for the rest of a scan, the visibility of the rows of a heap page the scan reads twice.", &raw mut sift_vis_page_cache, true);
            }
        }
        pg_settings! {
            Bool(c"sift.standby_conflicts", c"Logs the reuse of released blocks as a recovery conflict, so a standby without hot_standby_feedback waits for or cancels the queries that may still read them.", &raw mut sift_standby_conflicts, true)
                .long(c"Off, such a query fails with \"segment recycled during scan, retry\" when the blocks it reads are reused.").context(PGC_SUSET);
            Bool(c"sift.async_maintenance", c"Promotes and merges segments in a dynamic background worker.", &raw mut sift_async_maintenance, true).context(PGC_SUSET).check(Some(sift_maint_check_async)).assign(Some(sift_maint_assign_async));
            Int(c"sift.derived_refresh_delay", c"Coalesce automatic derived refreshes for this long.", &raw mut sift_derived_refresh_delay, 30000, 0, i32::MAX).context(PGC_SIGHUP).flags(GUC_UNIT_MS);
            Int(c"sift.derived_refresh_threshold", c"Dirty rows before early refresh, plus the scaled live rows.", &raw mut sift_derived_refresh_threshold, 1000, 0, i32::MAX).context(PGC_SIGHUP);
            Real(c"sift.derived_refresh_scale_factor", c"Live row fraction added to the refresh threshold.", &raw mut sift_derived_refresh_scale_factor, 0.01, 0.0, 1.0).context(PGC_SIGHUP);
            Int(c"sift.max_derived_workers", c"Maximum simultaneous automatic derived refreshes.", &raw mut sift_max_derived_workers, 1, 0, 256).context(PGC_SIGHUP);
            Int(c"sift.maintenance_work_mem", c"Background maintenance memory in kB (-1 inherits maintenance_work_mem).", &raw mut sift_maintenance_work_mem, -1, -1, i32::MAX).context(PGC_SIGHUP).flags(GUC_UNIT_KB).check(Some(check_maint_mem));
            Int(c"sift.maintenance_naptime", c"Time between background maintenance workers of an index; a worker stays this long after it starts.", &raw mut sift_maintenance_naptime, 2000, 200, 60000).context(PGC_SIGHUP).flags(GUC_UNIT_MS).assign(Some(sift_maint_assign_naptime));
            Int(c"sift.maintenance_cost_delay", c"Milliseconds the maintenance worker sleeps after every 16 pages (128 kB) its merges read or write, 0 to run them at full speed.", &raw mut sift_maintenance_cost_delay, 0, 0, 100).context(PGC_SUSET).flags(GUC_UNIT_MS);
            Int(c"sift.maintenance_wal_rate", c"Kilobytes of WAL per second the merges of the maintenance worker may write, 0 for adaptive ceiling.", &raw mut sift_maintenance_wal_rate, 0, 0, 1_048_576)
                .long(c"When 0, the shared adaptive WAL ceiling is 8 MB/s at full pace, 4 MB/s under moderate load and 1 MB/s when throttled, with further standby backoff.").context(PGC_SUSET).flags(GUC_UNIT_KB);
            Int(c"sift.vacuum_rewrite_limit", c"Maximum MB of parts rewritten per non-aggressive background VACUUM pass (0 = unlimited).", &raw mut sift_vacuum_rewrite_limit, 0, 0, i32::MAX)
                .long(c"VACUUM FREEZE, anti-wraparound autovacuum and a VACUUM someone runs are never cut short; a round of the move of the end of the file into free blocks below it, which holds the table or index under an exclusive lock, copies at most this much.").context(PGC_SUSET).flags(GUC_UNIT_MB);
            Choice(c"sift.format_version", c"On-disk Format Major 2 version written for new relations (2.4, 2.3, 2.2, 2.1, or 2.0).", &raw mut sift_format_version, 4, &FORMAT_VERSION_OPTS)
                .long(c"Existing Format 2.0-2.3 relations preserve their minor on-disk until explicitly upgraded.");
            Choice(c"sift.format_write_ceiling", c"Cluster-wide maximum Format Major 2 minor version writers may emit (2.4, 2.3, 2.2, 2.1, or 2.0).", &raw mut sift_format_write_ceiling, 4, &FORMAT_VERSION_OPTS)
                .long(c"Caps new relations and progressive online upgrades during rolling cluster upgrades.").context(PGC_SIGHUP);
            Choice(c"sift.format_24_compat", c"Intra-Format 2.4 feature compatibility level (base or latest).", &raw mut sift_format_24_compat, 1, &FORMAT_24_COMPAT_OPTS)
                .long(c"Set to base during rolling upgrades from earlier Format 2.4 binaries to suppress post-base capability bits while preserving Format 2.4 pre-aggregate coverage.").context(PGC_SIGHUP);
        }
        #[cfg(feature = "testing")]
        sift_handler_test_gucs();
        pg_settings! {
            Choice(c"sift.filter_pushdown", c"Ranked scans take the tuples a bitmap of the other quals keeps: off, on (by cost) or force.", &raw mut sift_filter_pushdown, SIFT_PUSHDOWN_ON, &PUSHDOWN_MODES);
            Int(c"sift.dead_rewrite_pct", c"The share of dead rows (percent) at which a part is rewritten without them.", &raw mut sift_dead_rewrite_pct, 10, 1, 100).context(PGC_SUSET);
        }
        sift_ops_init();
    }
    define_table_settings();
    define_aggregate_settings();
    define_gpu_settings();
}
fn define_table_settings() {
    // SAFETY: called once from `_PG_init`; the variables are process globals that only PostgreSQL writes.
    unsafe {
        #[cfg(feature = "testing")]
        {
            sift_col_btree_test_gucs();
            sift_pg_col::test::gucs::define_test_settings();
        }
        pg_settings! {
            Bool(c"sift.enable_col_scan", c"Lets the planner use a sift_col index with the sift.col_*_ops operator classes as a bitmap index scan.", &raw mut sift_enable_col_scan, true)
                .long(c"On by default: the planner chooses it by cost against the b-trees and the sequential scan; off keeps the aggregate scans of SiftAgg only, see docs/COL-SCAN.md.");
            #[cfg(feature = "testing")]
            Bool(c"sift.agg_scope", c"A scan of an index with the option scope answers the rows of a scope key (a join to its scope relation, or IN, EXISTS over it, by that key) from the scope segments of the index.", &raw mut sift_agg_scope, true)
                .long(c"Off: the planner does not recognise the scope forms, and a scan that carries one reads the entity path (the join as written).");
            #[cfg(feature = "testing")]
            Choice(c"sift.col_build_source", c"Where CREATE INDEX and REINDEX of a sift_col index take their rows from: auto or heap.", crate::f1::build::sift_col_build_source.as_ptr(), SIFT_BUILD_SOURCE_AUTO, &BUILD_SOURCES)
                .long(c"auto prices the paths and says its choice in a NOTICE; heap always scans the heap.");
            #[cfg(feature = "testing")]
            Int(c"sift.table_max_segments", c"Test only: the directory entries a sift_table may use.", wbuf::sift_tbl_max_segments.as_ptr(), SIFT_DIR_POLICY_MAX, 8, SIFT_DIR_POLICY_MAX);
            #[cfg(feature = "testing")]
            Int(c"sift.table_vblock_floor", c"Test only: the first virtual block a new write buffer of a sift_table may take.", wbuf::sift_tbl_vblock_floor.as_ptr(), 0, 0, 1 << 30);
            #[cfg(feature = "testing")]
            Int(c"sift.table_init_gate", c"Test only: the first write of a sift_table waits for the advisory lock of this number before it creates the tombstone segment (0 = no gate).", wbuf::sift_tbl_init_gate.as_ptr(), 0, 0, c_int::MAX);
            #[cfg(feature = "testing")]
            Int(c"sift.table_seal_gate", c"Test only: the writer that closed a write buffer of a sift_table waits for the advisory lock of this number before it flags the pages sealed (0 = no gate).", wbuf::sift_tbl_seal_gate.as_ptr(), 0, 0, c_int::MAX);
        }
    }
}
fn define_aggregate_settings() {
    // SAFETY: called once from `_PG_init`; the variables are process globals that only PostgreSQL writes.
    unsafe {
        pg_settings! {
            Bool(c"sift.enable_agg", c"Enables aggregate pushdown into sift_col column indexes (Custom Scan (SiftAgg)).", exec::sift_enable_agg.as_ptr(), true);
            Bool(c"sift.agg_exact_float", c"Adds float8 values in the order of the rows, in one process, instead of the order of the vector kernels, so that a sum repeats to the last bit.", exec::sift_agg_exact_float.as_ptr(), false);
            #[cfg(feature = "testing")]
            Bool(c"sift.enable_dim_cache", c"Caches journal-validated aggregate lookup dimensions across statements.", exec::sift_enable_dim_cache.as_ptr(), true).flags(GUC_NOT_IN_SAMPLE);
            #[cfg(feature = "testing")]
            Bool(c"sift.agg_force", c"A diagnostic: takes the aggregate scan wherever one is possible, whatever the plans cost (an arm that is refused for its shape stays refused).", exec::sift_agg_force.as_ptr(), false)
                .long(c"The scan is priced at a millionth of its cost (the paths with workers and without keep their order) and the inline plan of a shared CTE is kept when it has a scan, to time the plan the cost model refused.").flags(GUC_NOT_IN_SAMPLE);
        }
    }
}
fn define_gpu_settings() {
    // SAFETY: called once from `_PG_init`; the variables are process globals that only PostgreSQL writes.
    unsafe {
        pg_settings! {
            Choice(c"sift.gpu", c"Runs aggregates and top-N scans on a Vulkan device: off, auto (when it is cheaper) or on.", &raw mut sift_gpu_mode, SIFT_GPU_OFF, &GPU_MODES)
                .long(c"A build without Vulkan (make VULKAN=1) runs on the CPU.").context(PGC_SUSET);
            Int(c"sift.gpu_min_rows", c"Rows below which sift.gpu = auto runs on the CPU without asking what the device would cost.", &raw mut sift_gpu_min_rows, 1000000, 0, c_int::MAX).context(PGC_SUSET);
            Text(c"sift.gpu_device", c"The Vulkan device sift.gpu uses: its index, a PCI bus and device (BB:DD), or a part of its name. Empty: the best one.", &raw mut sift_gpu_device, c"".as_ptr()).context(PGC_SUSET);
            Int(c"sift.gpu_cache_mb", c"Device memory, in MB, for the decoded column chunks that stay on the Vulkan device between queries (shared by the server).", &raw mut sift_gpu_cache_mb, 256, 16, 1 << 20).context(PGC_SUSET).flags(GUC_UNIT_MB);
        }
    }
}
