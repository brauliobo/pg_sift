/*
 * core/handler.c - module init, GUCs, reloptions, catalog cache and the
 * index AM handler. All PG_FUNCTION_INFO_V1 declarations live here.
 */
#include "postgres.h"

#ifdef __GLIBC__
#include <malloc.h>
#endif

#include "access/amapi.h"
#include "access/htup_details.h"
#include "access/reloptions.h"
#include "access/xact.h"
#include "catalog/namespace.h"
#include "catalog/pg_proc.h"
#include "catalog/pg_type_d.h"
#include "commands/defrem.h"
#include "commands/vacuum.h"
#include "datatype/timestamp.h"
#include "fmgr.h"
#include "funcapi.h"
#include "nodes/value.h"
#include "utils/catcache.h"
#include "utils/fmgrprotos.h"
#include "utils/guc.h"
#include "utils/inval.h"
#include "utils/lsyscache.h"
#include "utils/rel.h"
#include "utils/syscache.h"

#include "col/f2/agg/format.h"
#include "col/f2/vacuum/run.h"
#include "col/f2/l0/stage.h"
#include "core/maint/options.h"
#include "core/catalog.h"
#include "core/progress.h"
#include "col/f2/tier/host.h"
#include "core/cachebudget.h"
#include "core/dispatch.h"
#include "core/f2/manifest/manifest.h"
#include "core/f2/vm_xlog.h"
#include "core/memtrack.h"
#include "core/nan_fold.h"
#include "core/shm/budget.h"
#include "core/sift.h"
#include "core/explain.h"
#include "core/limits.h"
#include "core/quarantine/quarantine.h"
#include "core/wal_conflict.h"
#include "core/worker.h"
#include "core/maint/drain.h"
#include "core/maint/maint.h"
#include "core/maint/sched.h"
#include "agg/agg.h"
#include "agg/expr/str.h"
#include "agg/gpu/cfg.h"
#include "agg/ht/ht.h"
#include "agg/kern/kern.h"
#include "agg/refuse.h"
#include "col/hll.h"
#include "core/par/radix.h"
#include "col/f2/agg/proj/sort_plan.h"
#include "col/granule/cfilt/simd.h"
#include "col/like/simd.h"
#include "bm25/am.h"
#include "bm25/analyze/analyze.h"
#include "bm25/posting/posting.h"
#include "bm25/segment/segment.h"
#include "bm25/wbuf.h"
#include "core/sbbf.h"
#include "bm25/bitmap/bitmap.h"
#include "col/f1/am.h"
#include "col/f2/scan/ord_stream.h"
#include "col/f1/store_ops.h"
#include "core/simd_kern.h"
#include "col/codec/codec.h"
#include "core/cpu.h"
#include "bm25/kernels/kernels.h"
#include "bm25/merge/merge.h"
#include "core/ops.h"
#include "bm25/prefix.h"
#include "table/f1/table.h"
#include "table/f2/vm/vm.h"
#include "core/visibility/visibility.h"
#include "bm25/pushdown.h"
#include "col/shred/shred.h"
#include "core/sql/sql.h"
#include "core/build_id.h"
#include "core/build_guard.h"
#include "core/xlog.h"
#include "agg/settings.h"
#include "agg/test_gucs.h"

PG_MODULE_MAGIC_EXT(.name = "pg_sift", .version = SIFT_BUILD_ID);

PG_FUNCTION_INFO_V1(sift_handler);
PG_FUNCTION_INFO_V1(sift_match);
PG_FUNCTION_INFO_V1(sift_match_idx);
PG_FUNCTION_INFO_V1(sift_match_support);
PG_FUNCTION_INFO_V1(sift_matchsel);
PG_FUNCTION_INFO_V1(sift_score);
PG_FUNCTION_INFO_V1(sift_max_score);
PG_FUNCTION_INFO_V1(sift_highlight);
PG_FUNCTION_INFO_V1(sift_tokenize);
PG_FUNCTION_INFO_V1(sift_parse_query);
PG_FUNCTION_INFO_V1(sift_field_query);
PG_FUNCTION_INFO_V1(sift_promote);
PG_FUNCTION_INFO_V1(sift_merge);
PG_FUNCTION_INFO_V1(sift_segments);
PG_FUNCTION_INFO_V1(sift_segment_postings);
PG_FUNCTION_INFO_V1(sift_verify);
PG_FUNCTION_INFO_V1(sift_facet_counts);
PG_FUNCTION_INFO_V1(sift_version);
PG_FUNCTION_INFO_V1(sift_build_info);
PG_FUNCTION_INFO_V1(sift_json_build_object);
PG_FUNCTION_INFO_V1(sift_index_info);
PG_FUNCTION_INFO_V1(sift_index_format);
PG_FUNCTION_INFO_V1(sift_worker_state);
PG_FUNCTION_INFO_V1(sift_worker_history);
PG_FUNCTION_INFO_V1(sift_col_handler);
PG_FUNCTION_INFO_V1(sift_col_index_info);
PG_FUNCTION_INFO_V1(sift_col_extents);
PG_FUNCTION_INFO_V1(sift_col_space);
PG_FUNCTION_INFO_V1(sift_col_shrink_history);
PG_FUNCTION_INFO_V1(sift_col_segments);
PG_FUNCTION_INFO_V1(sift_col_leaves);
PG_FUNCTION_INFO_V1(sift_col_sections);
PG_FUNCTION_INFO_V1(sift_col_verify);
PG_FUNCTION_INFO_V1(sift_col_repair);
PG_FUNCTION_INFO_V1(sift_col_promote);
PG_FUNCTION_INFO_V1(sift_col_merge);
PG_FUNCTION_INFO_V1(sift_col_maintain);
PG_FUNCTION_INFO_V1(sift_col_maintenance_due);
PG_FUNCTION_INFO_V1(sift_col_maintenance_status);
PG_FUNCTION_INFO_V1(sift_col_suggest_paths);

int			sift_max_expansions = 512;
bool		sift_enable_scan = true;
bool		sift_parallel_scan = true;
bool		sift_rls_scores = false;
bool		sift_prefetch = true;
bool		sift_vis_page_cache = true;
bool		sift_async_maintenance = true;
int			sift_maintenance_work_mem = -1;
int			sift_derived_refresh_delay = 30000;
int			sift_derived_refresh_threshold = 1000;
double		sift_derived_refresh_scale_factor = 0.01;

void
sift_maint_register_options(relopt_kind maint_relopt_kind)
{
	add_bool_reloption(maint_relopt_kind, "maintenance_enabled", "Allow background maintenance", true, ShareUpdateExclusiveLock);
	add_int_reloption(maint_relopt_kind, "maintenance_cost_delay", "Pacing delay in ms", -1, -1, 100, ShareUpdateExclusiveLock);
	add_int_reloption(maint_relopt_kind, "maintenance_wal_rate", "WAL ceiling in kB/s", -1, -1, 1048576, ShareUpdateExclusiveLock);
}

static bool
check_maint_mem(int *kb, void **extra, GucSource source)
{
	return *kb == -1 || *kb >= 1024;
}

int			sift_maintenance_naptime = 2000;
int			sift_maintenance_cost_delay = 0;
int			sift_maintenance_wal_rate = 0;
int			sift_vacuum_rewrite_limit = 0;
uint64		sift_xlog_pages_written;
int			sift_format_version = SIFT_F2_FMT_2_4;
int			sift_format_write_ceiling = SIFT_F2_FMT_2_4;
int			sift_format_24_compat = SIFT_F24_COMPAT_LATEST;

static const struct config_enum_entry format_version_options[] = {
	{"2.0", SIFT_F2_FMT_2_0, false},
	{"2.1", SIFT_F2_FMT_2_1, false},
	{"2.2", SIFT_F2_FMT_2_2, false},
	{"2.3", SIFT_F2_FMT_2_3, false},
	{"2.4", SIFT_F2_FMT_2_4, false},
	{"2.5", SIFT_F2_FMT_2_5, false},
	{NULL, 0, false}
};

static const struct config_enum_entry format_24_compat_options[] = {
	{"base", SIFT_F24_COMPAT_BASE, false},
	{"latest", SIFT_F24_COMPAT_LATEST, false},
	{NULL, 0, false}
};

static relopt_kind sift_relopt_kind;
static SiftCatalog catalog;
SiftCatalogState sift_catalog_state;

/* The kinds of background worker and what each one runs (sift_worker_main dispatches to them) */
static void
define_workers(void)
{
	sift_worker_init();
	sift_worker_define(SIFT_WK_BM25_MAINT, sift_maint_worker_main);
	sift_worker_define(SIFT_WK_BM25_READ_PROMOTE, sift_read_promote_worker_main);
	sift_worker_define(SIFT_WK_COL_MAINT, sift_col_maint_worker_main);
	sift_worker_define(SIFT_WK_COL_READ_PROMOTE, sift_col_read_promote_worker_main);
	sift_worker_define(SIFT_WK_COL_TRACK, sift_col_track_worker_main);
	sift_worker_define(SIFT_WK_COL_ROLLUP, sift_col_rollup_worker_main);
	sift_worker_define(SIFT_WK_COL_ORPHANS, sift_col_track_orphans_main);
	sift_worker_define(SIFT_WK_TBL_MAINT, sift_tbl_maint_worker_main);
	sift_worker_define(SIFT_WK_TBL_SETTLE, sift_tbl_settle_worker_main);
	sift_worker_define(SIFT_WK_QUARANTINE, sift_quarantine_main);
	sift_maint_set_stepper(sift_maint_step);
	sift_maint_drain_install();
	if (process_shared_preload_libraries_in_progress)
		sift_maint_launcher_register();
}

static void
define_gucs(void)
{
	sift_quarantine_define_gucs();
	sift_cache_budget_define_gucs();
	sift_stage_define_gucs();
	sift_shm_budget_define_gucs();
	sift_tier_define_gucs();
	DefineCustomIntVariable("sift.max_expansions",
							"Maximum terms a wildcard, regex or fuzzy leaf may expand to, and a prefix may be scored over.",
							"A prefix with more terms matches all of them and scores as the one term prefix_index would index.",
							&sift_max_expansions, 512, 1, 1000000,
							PGC_SUSET, 0, NULL, NULL, NULL);
	DefineCustomBoolVariable("sift.progress_notices",
							 "Reports index build and maintenance phase transitions.",
							 NULL, &sift_progress_notices, true,
							 PGC_USERSET, 0, NULL, NULL, NULL);
	DefineCustomBoolVariable("sift.enable_scan",
							 "Enables the sift custom scan (ranked and unordered).",
							 NULL, &sift_enable_scan, true,
							 PGC_USERSET, 0, NULL, NULL, NULL);
	DefineCustomBoolVariable("sift.parallel_scan",
							 "Lets the planner use parallel sift scans and counts (they pay off on large, heap-bound scans only).",
							 NULL, &sift_parallel_scan, true,
							 PGC_USERSET, 0, NULL, NULL, NULL);
	DefineCustomBoolVariable("sift.rls_scores",
							 "Lets a ranked scan serve a role under a row-level security policy.",
							 "The scores count the rows the policy hides: document frequencies and field lengths come from the whole index. Off, such a role gets no ranked scan and sift.score() raises an error.",
							 &sift_rls_scores, false,
							 PGC_SUSET, 0, NULL, NULL, NULL);
#ifdef SIFT_TESTING
	DefineCustomBoolVariable("sift.prefetch",
							 "Reads ahead the heap pages an unordered scan is about to visit.",
							 NULL, &sift_prefetch, true,
							 PGC_USERSET, 0, NULL, NULL, NULL);
	DefineCustomBoolVariable("sift.vis_page_cache",
							 "Keeps, for the rest of a scan, the visibility of the rows of a heap page the scan reads twice.",
							 NULL, &sift_vis_page_cache, true,
							 PGC_USERSET, 0, NULL, NULL, NULL);
#endif
	DefineCustomBoolVariable("sift.standby_conflicts",
							 "Logs the reuse of released blocks as a recovery conflict, so a standby without hot_standby_feedback waits for or cancels the queries that may still read them.",
							 "Off, such a query fails with \"segment recycled during scan, retry\" when the blocks it reads are reused.",
							 &sift_standby_conflicts, true,
							 PGC_SUSET, 0, NULL, NULL, NULL);
	DefineCustomBoolVariable("sift.async_maintenance",
							 "Promotes and merges segments in a dynamic background worker.",
							 NULL, &sift_async_maintenance, true,
							 PGC_SUSET, 0, sift_maint_check_async, sift_maint_assign_async, NULL);
	DefineCustomIntVariable("sift.derived_refresh_delay", "Coalesce automatic derived refreshes for this long.",
							NULL, &sift_derived_refresh_delay, 30000, 0, INT_MAX, PGC_SIGHUP, GUC_UNIT_MS, NULL, NULL, NULL);
	DefineCustomIntVariable("sift.derived_refresh_threshold", "Dirty rows before early refresh, plus the scaled live rows.",
							NULL, &sift_derived_refresh_threshold, 1000, 0, INT_MAX, PGC_SIGHUP, 0, NULL, NULL, NULL);
	DefineCustomRealVariable("sift.derived_refresh_scale_factor", "Live row fraction added to the refresh threshold.",
							 NULL, &sift_derived_refresh_scale_factor, 0.01, 0, 1, PGC_SIGHUP, 0, NULL, NULL, NULL);
	DefineCustomIntVariable("sift.max_derived_workers", "Maximum simultaneous automatic derived refreshes.",
							NULL, &sift_max_derived_workers, 1, 0, SIFT_MAINT_MAX_WORKERS, PGC_SIGHUP, 0, NULL, NULL, NULL);
	DefineCustomIntVariable("sift.maintenance_work_mem", "Background maintenance memory in kB (-1 inherits maintenance_work_mem).",
							NULL, &sift_maintenance_work_mem, -1, -1, MAX_KILOBYTES, PGC_SIGHUP, GUC_UNIT_KB, check_maint_mem, NULL, NULL);
	DefineCustomIntVariable("sift.maintenance_naptime",
							"Time between background maintenance workers of an index; a worker stays this long after it starts.",
							NULL, &sift_maintenance_naptime, 2000, 200, 60000,
							PGC_SIGHUP, GUC_UNIT_MS, NULL, sift_maint_assign_naptime, NULL);
	DefineCustomIntVariable("sift.maintenance_cost_delay",
							"Milliseconds the maintenance worker sleeps after every 16 pages (128 kB) its merges read or write, 0 to run them at full speed.",
							NULL, &sift_maintenance_cost_delay, 0, 0, 100,
							PGC_SUSET, GUC_UNIT_MS, NULL, NULL, NULL);
	DefineCustomIntVariable("sift.maintenance_wal_rate",
							"Kilobytes of WAL per second the merges of the maintenance worker may write, 0 for adaptive ceiling.",
							"When 0, the shared adaptive WAL ceiling is 8 MB/s at full pace, 4 MB/s under moderate load and 1 MB/s when throttled, with further standby backoff.",
							&sift_maintenance_wal_rate, 0, 0, 1048576,
							PGC_SUSET, GUC_UNIT_KB, NULL, NULL, NULL);
	DefineCustomIntVariable("sift.vacuum_rewrite_limit",
							"Maximum MB of parts rewritten per non-aggressive background VACUUM pass (0 = unlimited).",
							"VACUUM FREEZE, anti-wraparound autovacuum and a VACUUM someone runs are never cut short; a round of the move of the end of the file "
							"into free blocks below it, which holds the table or index under an exclusive lock, copies at most this much.",
							&sift_vacuum_rewrite_limit, 0, 0, INT_MAX,
							PGC_SUSET, GUC_UNIT_MB, NULL, NULL, NULL);
	DefineCustomEnumVariable("sift.format_version", "On-disk Format Major 2 version written for new relations (2.4, 2.3, 2.2, 2.1, or 2.0).",
							 "Existing Format 2.0-2.3 relations preserve their minor on-disk until explicitly upgraded.", &sift_format_version, SIFT_F2_FMT_2_4, format_version_options, PGC_USERSET, 0, NULL, NULL, NULL);
	DefineCustomEnumVariable("sift.format_write_ceiling", "Cluster-wide maximum Format Major 2 minor version writers may emit (2.4, 2.3, 2.2, 2.1, or 2.0).",
							 "Caps new relations and progressive online upgrades during rolling cluster upgrades.", &sift_format_write_ceiling, SIFT_F2_FMT_2_4, format_version_options, PGC_SIGHUP, 0, NULL, NULL, NULL);
	DefineCustomEnumVariable("sift.format_24_compat", "Intra-Format 2.4 feature compatibility level (base or latest).",
							 "Set to base during rolling upgrades from earlier Format 2.4 binaries to suppress post-base capability bits while preserving Format 2.4 pre-aggregate coverage.", &sift_format_24_compat, SIFT_F24_COMPAT_LATEST, format_24_compat_options, PGC_SIGHUP, 0, NULL, NULL, NULL);
#ifdef SIFT_TESTING
	sift_handler_test_gucs();
#endif
	sift_pushdown_init();
	sift_ops_init();
}

static relopt_enum_elt_def analyzer_names[] = {
	{"text", SIFT_ANALYZER_TEXT},
	{"keyword", SIFT_ANALYZER_KEYWORD},
	{(const char *) NULL}
};

static void
define_reloptions(void)
{
	sift_relopt_kind = add_reloption_kind();

	sift_maint_register_options(sift_relopt_kind);
	add_real_reloption(sift_relopt_kind, "k1", "BM25 term frequency saturation",
					   SIFT_DEFAULT_K1, 0.0, 1000.0, AccessExclusiveLock);
	add_real_reloption(sift_relopt_kind, "b", "BM25 document length normalization",
					   SIFT_DEFAULT_B, 0.0, 1.0, AccessExclusiveLock);
	add_string_reloption(sift_relopt_kind, "stemmer",
						 "Stemmer: none, en (Snowball English) or the name of a text search configuration (german, simple, ...; psql \\dF lists them)",
						 "", sift_analyze_validate_stemmer, AccessExclusiveLock);
	add_bool_reloption(sift_relopt_kind, "case_folding", "Fold case",
					   true, AccessExclusiveLock);
	add_bool_reloption(sift_relopt_kind, "accent_folding", "Strip accents",
					   true, AccessExclusiveLock);
	add_int_reloption(sift_relopt_kind, "write_buffer_limit",
					  "Write buffer size in kB before it is sealed for promotion",
					  SIFT_DEFAULT_WRITE_BUFFER_LIMIT, 64, 1048576, ShareUpdateExclusiveLock);
	/* The 2.0.0 spelling of write_buffer_limit, accepted forever */
	add_int_reloption(sift_relopt_kind, "mutable_limit",	/* DEPRECATED ALIAS */
					  "Deprecated alias of write_buffer_limit",
					  SIFT_DEFAULT_WRITE_BUFFER_LIMIT, 64, 1048576, ShareUpdateExclusiveLock);
	add_int_reloption(sift_relopt_kind, "vacuum_segments",
					  "Directory entries (segments, the write buffer included) VACUUM merges the index down to; more keep VACUUM short and queries slower",
					  SIFT_DEFAULT_VACUUM_SEGMENTS, 1, SIFT_DIR_POLICY_MAX, ShareUpdateExclusiveLock);
	add_int_reloption(sift_relopt_kind, "merge_fanin",
					  "Segments of a size tier that trigger a merge; a lower value merges more often and keeps fewer segments, a higher one merges less",
					  SIFT_DEFAULT_MERGE_FANIN, SIFT_MERGE_MIN_FANIN, SIFT_MERGE_MAX_FANIN, ShareUpdateExclusiveLock);
	add_int_reloption(sift_relopt_kind, "build_segments",
					  "Segments written by CREATE INDEX, 0 for one per build participant",
					  0, 0, SIFT_DIR_POLICY_MAX / 2, AccessExclusiveLock);
	add_bool_reloption(sift_relopt_kind, "positions",
					   "Store word positions, so phrase queries are decided by the index instead of rechecked in the heap (REINDEX to apply)",
					   true, AccessExclusiveLock);
	add_string_reloption(sift_relopt_kind, "fields",
						 "Names of the first sections of the indexed text (split at chr(29)) that queries can search apart: lowercase names separated by commas, as in 'title,body'",
						 "", sift_analyze_validate_fields, AccessExclusiveLock);
	add_int_reloption(sift_relopt_kind, "prefix_index",
					  "Index the first 1..n characters of every word, so prefix queries of up to n characters need no expansion (0 = off, REINDEX to apply)",
					  0, 0, SIFT_MAX_PREFIX_INDEX, AccessExclusiveLock);
	add_enum_reloption(sift_relopt_kind, "analyzer",
					   "Analyzer: text, or keyword to index each whole value as one term (facets, REINDEX to apply)",
					   analyzer_names, SIFT_ANALYZER_TEXT,
					   "Valid values are \"text\" and \"keyword\".", AccessExclusiveLock);
	add_int_reloption(sift_relopt_kind, "dead_rewrite_pct",
					  "Percent of dead documents above which maintenance rewrites a lone segment to drop them (100 never)",
					  SIFT_MERGE_DEAD_PCT, 1, 100, ShareUpdateExclusiveLock);
	add_bool_reloption(sift_relopt_kind, "vacuum_truncate",
					   "VACUUM gives the free blocks at the end of the index file back to the operating system (takes a brief exclusive lock when it can)",
					   true, ShareUpdateExclusiveLock);
}

static void
catalog_invalidate(Datum arg, int cacheid, uint32 hashvalue)
{
	sift_catalog_state = SIFT_CATALOG_UNKNOWN;
	sift_dispatch_invalidate();
}

/*
 * glibc raises the size from which it maps a block to that of the largest it freed, and serves the next arrays of a writer (the accumulators of a segment and the
 * arrays its end builds) from the heap, where what is freed in the middle stays the process's: a build held twice the memory its segments took. Pinning the size keeps
 * those arrays mapped, and unmapped when freed, so that maintenance_work_mem bounds the resident memory (5,000,000 rows at 64 MB: 133 MB peak, 82 MB pinned).
 */
void
sift_host_pin_heap(void)
{
#ifdef __GLIBC__
	mallopt(M_MMAP_THRESHOLD, 128 * 1024);
#endif
}

/* The workspaces of the codec contexts of the backend thread (col/compress.c) count in the cache budget until the end of the transaction (sift_colz_cctx_release) */
MemoryContext
sift_host_codec_context(void)
{
	static MemoryContext codec_cx;

	if (codec_cx == NULL)
		codec_cx = sift_cache_create_context("sift cache codec");
	return codec_cx;
}

/*
 * A session keeps the library it loaded first. A second file of pg_sift (another path, or the same one replaced where the server resolves it again) would define the settings a
 * second time and fail with "attempt to redefine parameter": say what happened instead.
 */
static void
refuse_second_load(void)
{
	void	  **loaded = find_rendezvous_variable("pg_sift_build_id");

	if (*loaded != NULL)
		ereport(ERROR,
				(errcode(ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE),
				 errmsg("this session already holds pg_sift build %s and cannot load build %s", (const char *) *loaded, SIFT_BUILD_ID),
				 errhint("Reconnect: a session keeps the library it loaded first.")));
	*loaded = (void *) SIFT_BUILD_ID;
}

void
_PG_init(void)
{
	refuse_second_load();
	sift_build_guard_init();
	sift_dispatch_begin();
	sift_cpu_init();
	sift_nan_init();
	sift_init();
	sift_cf_simd_init();
	sift_like_simd_init();
	sift_vx_str_init();
	sift_aggk_hash_init();
	sift_ht_simd_init();
	sift_hll_simd_init();
	sift_radix_simd_init();
	sift_vis_init();
	sift_quarantine_plan_init();
	sift_kernels_init();
	sift_col_kernels_init();
	sift_sbbf_init();
	sift_analyze_init();
	sift_seg_init();
	sift_wbuf_init();
	sift_post_init();
	sift_col_init();
	sift_bm25_maint_init();
	sift_col_maint_init();
	sift_shred_init();
	sift_cc_kernels_init();
	define_gucs();
	define_workers();
	define_reloptions();
	sift_planner_init();
	sift_hybrid_init();
	sift_agg_cte_init();
	sift_agg_order_init();
	sift_agg_proj_sort_plan_init();
	sift_f2_ord_plan_init();
	sift_agg_define_gucs();
	sift_f2_agg_format_init();
	sift_f1_store_ops_init();
	sift_gpu_agg_init_gucs();
	sift_explain_init();
	sift_agg_refuse_init();
	sift_tbl_init();
	sift_mf_combine_init();
	sift_tbl_vm_recycle_init();
	sift_vm_xlog_init();
	sift_dispatch_end();
#ifdef SIFT_TESTING
	sift_leak_test_init();
	sift_memcensus_init();
	sift_memtrack_define_test_gucs();
	sift_agg_define_test_gucs();
	sift_limits_init();
#endif
	/* after the last GUC is defined: a value set before the library loaded is applied to its GUC, not dropped with the placeholder */
	MarkGUCPrefixReserved("sift");
	sift_syscache_register(AMOID, catalog_invalidate, (Datum) 0);
	sift_syscache_register(NAMESPACEOID, catalog_invalidate, (Datum) 0);
	sift_syscache_register(PROCOID, catalog_invalidate, (Datum) 0);
	sift_syscache_register(OPEROID, catalog_invalidate, (Datum) 0);
}

/* The candidates of the name, as LookupFuncName takes them, but without its USAGE check on the schema: a role without it (any writer of a sift_table) must still run */
static Oid
sift_func(Oid nsp, const char *name, int nargs, const Oid *argtypes)
{
	CatCList   *cl = SearchSysCacheList1(PROCNAMEARGSNSP, CStringGetDatum(name));
	Oid			oid = InvalidOid;

	for (int i = 0; i < cl->n_members && !OidIsValid(oid); i++)
	{
		Form_pg_proc p = (Form_pg_proc) GETSTRUCT(&cl->members[i]->tuple);

		if (p->pronamespace == nsp && p->pronargs == nargs && memcmp(p->proargtypes.values, argtypes, nargs * sizeof(Oid)) == 0)
			oid = p->oid;
	}
	ReleaseSysCacheList(cl);
	return oid;
}

bool
sift_catalog_absent(void)
{
	return sift_catalog_state == SIFT_CATALOG_ABSENT;
}

const SiftCatalog *
sift_catalog(void)
{
	static const Oid text2[] = {TEXTOID, TEXTOID};
	static const Oid text2oid[] = {TEXTOID, TEXTOID, OIDOID};
	static const Oid tid1[] = {TIDOID};
	static const Oid any1[] = {ANYOID};
	Oid			nsp;

	if (sift_catalog_state != SIFT_CATALOG_UNKNOWN)
		return &catalog;
	memset(&catalog, 0, sizeof(catalog));
	catalog.am = get_index_am_oid("sift", true);
	catalog.col_am = get_index_am_oid("sift_col", true);
	catalog.proj_am = get_index_am_oid("sift_proj", true);
	catalog.preagg_am = get_index_am_oid("sift_preagg", true);
	catalog.scope_am = get_index_am_oid("sift_scope", true);
	catalog.tbl_am = get_table_am_oid("sift_table", true);
	nsp = get_namespace_oid("sift", true);
	if (OidIsValid(nsp))
	{
		catalog.match_op = OpernameGetOprid(list_make2(makeString("pg_catalog"), makeString("@@>")),
											TEXTOID, TEXTOID);
		catalog.match_func = sift_func(nsp, "match", 2, text2);
		catalog.match_idx_func = sift_func(nsp, "match_idx", 3, text2oid);
		catalog.score_func = sift_func(nsp, "score", 1, tid1);
		catalog.max_score_func = sift_func(nsp, "max_score", 1, tid1);
		catalog.json_build_object_func = sift_func(nsp, "json_build_object", 1, any1);
	}
	sift_catalog_state = (OidIsValid(catalog.am) || OidIsValid(catalog.col_am) || OidIsValid(catalog.tbl_am)) ? SIFT_CATALOG_PRESENT : SIFT_CATALOG_ABSENT;
	return &catalog;
}

static const relopt_parse_elt sift_relopt_tab[] = {
	SIFT_MAINT_RELOPTS,
	{"k1", RELOPT_TYPE_REAL, offsetof(SiftOptions, k1)},
	{"b", RELOPT_TYPE_REAL, offsetof(SiftOptions, b)},
	{"stemmer", RELOPT_TYPE_STRING, offsetof(SiftOptions, stemmer)},
	{"case_folding", RELOPT_TYPE_BOOL, offsetof(SiftOptions, case_folding)},
	{"accent_folding", RELOPT_TYPE_BOOL, offsetof(SiftOptions, accent_folding)},
	{"write_buffer_limit", RELOPT_TYPE_INT, offsetof(SiftOptions, write_buffer_limit)},
	{"mutable_limit", RELOPT_TYPE_INT, offsetof(SiftOptions, mutable_limit)},	/* DEPRECATED ALIAS */
	{"vacuum_segments", RELOPT_TYPE_INT, offsetof(SiftOptions, vacuum_segments)},
	{"merge_fanin", RELOPT_TYPE_INT, offsetof(SiftOptions, merge_fanin)},
	{"build_segments", RELOPT_TYPE_INT, offsetof(SiftOptions, build_segments)},
	{"prefix_index", RELOPT_TYPE_INT, offsetof(SiftOptions, prefix_index)},
	{"fields", RELOPT_TYPE_STRING, offsetof(SiftOptions, fields)},
	{"analyzer", RELOPT_TYPE_ENUM, offsetof(SiftOptions, analyzer)},
	{"positions", RELOPT_TYPE_BOOL, offsetof(SiftOptions, positions)},
	{"dead_rewrite_pct", RELOPT_TYPE_INT, offsetof(SiftOptions, dead_rewrite_pct)},
	{"vacuum_truncate", RELOPT_TYPE_BOOL, offsetof(SiftOptions, vacuum_truncate)},
};

/* The options of one statement are parsed more than once (the check, then the stored value): a name is said once for each statement */
static bool
relopt_first_mention(const char *name)
{
	static TimestampTz stmt;
	static char said[8][NAMEDATALEN];
	static int	nsaid;
	TimestampTz now = GetCurrentStatementStartTimestamp();

	if (now != stmt)
	{
		stmt = now;
		nsaid = 0;
	}
	for (int i = 0; i < nsaid; i++)
		if (strcmp(said[i], name) == 0)
			return false;
	if (nsaid < lengthof(said))
		strlcpy(said[nsaid++], name, NAMEDATALEN);
	return true;
}

/* A relation in a message: its quoted name, or its OID when the relation is gone (a background worker's context runs after a DROP) */
const char *
sift_rel_label(Oid relid)
{
	const char *name = get_rel_name(relid);

	return name != NULL ? psprintf("\"%s\"", name) : psprintf("OID %u", relid);
}

/* An older name of a reloption that stays accepted: said where the option is written (CREATE and ALTER INDEX), never when the stored options are only read */
void
sift_relopt_alias_notice(const char *old, const char *new)
{
	if (relopt_first_mention(old))
		ereport(NOTICE,
				(errmsg("reloption \"%s\" is the older name of \"%s\"", old, new),
				 errhint("Use \"%s\"; the older name keeps working.", new)));
}

/* A reloption that a release removed stays accepted and is ignored, so that an index that stores it, a dump and ALTER INDEX keep working; said where it is written */
void
sift_relopt_removed_notice(const char *name)
{
	if (relopt_first_mention(name))
		ereport(NOTICE,
				(errmsg("reloption \"%s\" is deprecated and ignored", name),
				 errhint("Drop it with RESET (%s) in an ALTER INDEX statement of the index.", name)));
}

static bytea *
sift_amoptions(Datum reloptions, bool validate)
{
	SiftOptions *o = (SiftOptions *) build_reloptions(reloptions, validate, sift_relopt_kind,
													  sizeof(SiftOptions), sift_relopt_tab, lengthof(sift_relopt_tab));

	bool		alias_given = false,
				new_given = false;

	/* given, even as its default: relopt_parse_elt has no isset_offset in PostgreSQL 19, so the list says it on every version */
	if (o != NULL)
		foreach_ptr(DefElem, def, untransformRelOptions(reloptions))
		{
			o->accent_folding_set |= strcmp(def->defname, "accent_folding") == 0;
			new_given |= strcmp(def->defname, "write_buffer_limit") == 0;
			if (strcmp(def->defname, "mutable_limit") == 0)
			{
				alias_given = true;
				if (validate)
					sift_relopt_alias_notice("mutable_limit", "write_buffer_limit");
			}
		}
	/* the new name wins when both are given, even with its default value */
	if (alias_given && !new_given)
		o->write_buffer_limit = o->mutable_limit;	/* DEPRECATED ALIAS */
	if (validate && o != NULL && o->prefix_index > sift_limit(prefix_index, SIFT_MAX_PREFIX_INDEX))
		ereport(ERROR, (errcode(ERRCODE_INVALID_PARAMETER_VALUE),
						errmsg("invalid prefix_index option \"%d\": must be between 0 and %d",
							   o->prefix_index, (int) sift_limit(prefix_index, SIFT_MAX_PREFIX_INDEX))));
	return (bytea *) o;
}

#ifdef SIFT_TESTING
extern const void *sift_col_test_reloptions(const relopt_parse_elt **tab, int *n);
extern const void *sift_proj_test_reloptions(const relopt_parse_elt **tab, int *n);
extern const void *sift_preagg_test_reloptions(const relopt_parse_elt **tab, int *n);
extern const void *sift_scope_test_reloptions(const relopt_parse_elt **tab, int *n);

PG_FUNCTION_INFO_V1(sift_test_reloptions);

/*
 * Access method, name, type and default of every reloption of an index access method as registered: the options struct of an index with none set,
 * read through the table that parses them. An enum shows its symbol.
 */
Datum
sift_test_reloptions(PG_FUNCTION_ARGS)
{
	ReturnSetInfo *rsi = (ReturnSetInfo *) fcinfo->resultinfo;
	const char *ams[] = {"sift", "sift_col", "sift_proj", "sift_preagg", "sift_scope"};
	const relopt_parse_elt *tabs[lengthof(ams)] = {sift_relopt_tab};
	int			ns[lengthof(ams)] = {lengthof(sift_relopt_tab)};
	const char *base[lengthof(ams)];

	base[0] = (const char *) sift_amoptions((Datum) 0, false);
	base[1] = sift_col_test_reloptions(&tabs[1], &ns[1]);
	base[2] = sift_proj_test_reloptions(&tabs[2], &ns[2]);
	base[3] = sift_preagg_test_reloptions(&tabs[3], &ns[3]);
	base[4] = sift_scope_test_reloptions(&tabs[4], &ns[4]);
	InitMaterializedSRF(fcinfo, 0);
	for (int a = 0; a < lengthof(ams); a++)
		for (int i = 0; i < ns[a]; i++)
		{
			const relopt_parse_elt *e = &tabs[a][i];
			const char *p = base[a] + e->offset;
			const char *type = "", *dflt = "";
			Datum		vals[4];
			bool		nulls[4] = {false};

			switch (e->opttype)
			{
				case RELOPT_TYPE_BOOL:
					type = "bool";
					dflt = *(const bool *) p ? "true" : "false";
					break;
				case RELOPT_TYPE_INT:
					type = "int";
					dflt = psprintf("%d", *(const int *) p);
					break;
				case RELOPT_TYPE_REAL:
					type = "real";
					dflt = psprintf("%.15g", *(const double *) p);
					break;
				case RELOPT_TYPE_ENUM:
					type = "enum";
					dflt = psprintf("%d", *(const int *) p);
					break;
				case RELOPT_TYPE_STRING:
					type = "string";
					dflt = *(const int *) p ? base[a] + *(const int *) p : "";
					break;
				default:		/* PostgreSQL 19 has RELOPT_TYPE_TERNARY: none of ours is one */
					break;
			}
			vals[0] = CStringGetTextDatum(ams[a]);
			vals[1] = CStringGetTextDatum(e->optname);
			vals[2] = CStringGetTextDatum(type);
			vals[3] = CStringGetTextDatum(dflt);
			tuplestore_putvalues(rsi->setResult, rsi->setDesc, vals, nulls);
		}
	return (Datum) 0;
}
#endif

const SiftOptions *
sift_index_options(Relation index)
{
	static SiftOptions defaults = {
		.k1 = SIFT_DEFAULT_K1,
		.b = SIFT_DEFAULT_B,
		.case_folding = true,
		.accent_folding = true,
		.write_buffer_limit = SIFT_DEFAULT_WRITE_BUFFER_LIMIT,
		.vacuum_segments = SIFT_DEFAULT_VACUUM_SEGMENTS,
		.merge_fanin = SIFT_DEFAULT_MERGE_FANIN,
		.positions = true,
		.dead_rewrite_pct = SIFT_MERGE_DEAD_PCT,
		.vacuum_truncate = true,
	};

	if (index->rd_options)
		return (const SiftOptions *) index->rd_options;
	defaults.write_buffer_limit = (int) sift_limit(write_buffer_kb, SIFT_DEFAULT_WRITE_BUFFER_LIMIT);
	return &defaults;
}

const char *
sift_options_stemmer(const SiftOptions *opts)
{
	return opts->stemmer ? (const char *) opts + opts->stemmer : "";
}

const char *
sift_options_fields(const SiftOptions *opts)
{
	return opts->fields ? (const char *) opts + opts->fields : "";
}

static bool
sift_amvalidate(Oid opclassoid)
{
	return true;
}

/* What the sift access methods share: bitmap scans only, no ordering, a parallel build (makeNode zeroes the rest) */
IndexAmRoutine *
sift_am_routine(int strategies, int support, bool multicol)
{
	IndexAmRoutine *am = makeNode(IndexAmRoutine);

	am->amstrategies = strategies;
	am->amsupport = support;
	am->amcanmulticol = am->amoptionalkey = multicol;
	am->amcanbuildparallel = am->amusemaintenanceworkmem = true;
	/* the leader calls the cleanup, which owes its space step to the end of the parallel phase (core/maint/vacuum_owed.c) */
	am->amparallelvacuumoptions = VACUUM_OPTION_PARALLEL_BULKDEL;
	am->amkeytype = InvalidOid;
	return am;
}

Datum
sift_result_row(FunctionCallInfo fcinfo, Datum *values, bool *nulls)
{
	TupleDesc	tupdesc;

	SIFT_INVARIANT(get_call_result_type(fcinfo, NULL, &tupdesc) == TYPEFUNC_COMPOSITE, "return type must be a row type");
	return HeapTupleGetDatum(heap_form_tuple(BlessTupleDesc(tupdesc), values, nulls));
}

#if PG_VERSION_NUM >= 180000
/* The strategy of the operator a UNIQUE key is compared with (INSERT ... ON CONFLICT): sift.=== of the operator classes */
static StrategyNumber
sift_amtranslatecmptype(CompareType cmptype, Oid opfamily)
{
	return cmptype == COMPARE_EQ ? SIFT_STRATEGY_KEY_EQUAL : InvalidStrategy;
}
#endif

Datum
sift_handler(PG_FUNCTION_ARGS)
{
	IndexAmRoutine *am = sift_am_routine(SIFT_STRATEGY_KEY_EQUAL, 0, false);

	am->amparallelvacuumoptions = 0;
	am->amcaninclude = true;
	am->amcanmulticol = am->amcanunique = true;
	am->ambuild = sift_ambuild;
	am->ambuildempty = sift_ambuildempty;
	am->aminsert = sift_aminsert;
	am->ambulkdelete = sift_ambulkdelete;
	am->amvacuumcleanup = sift_amvacuumcleanup;
	am->amcostestimate = sift_amcostestimate;
	am->amoptions = sift_amoptions;
	am->ambuildphasename = sift_ambuildphasename;
	am->amvalidate = sift_amvalidate;
	am->ambeginscan = sift_ambeginscan;
	am->amrescan = sift_amrescan;
	am->amgetbitmap = sift_amgetbitmap;
	am->amgettuple = sift_amgettuple;
#if PG_VERSION_NUM >= 180000
	am->amtranslatecmptype = sift_amtranslatecmptype;
#endif
	am->amendscan = sift_amendscan;
	PG_RETURN_POINTER(am);
}
