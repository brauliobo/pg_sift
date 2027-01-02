#include "postgres.h"
#include "core/pg.h"
#include "core/store/ops.h"
#include "optimizer/pathnode.h"
#include "storage/lock.h"
#ifdef __GLIBC__
#include <malloc.h>
#endif
#include "access/amapi.h"
#include "access/heapam.h"
#include "access/reloptions.h"
#include "access/xact.h"
#include "catalog/heap.h"
#include "catalog/indexing.h"
#include "catalog/namespace.h"
#include "catalog/pg_class.h"
#include "catalog/pg_database.h"
#include "catalog/pg_proc.h"
#include "catalog/pg_type_d.h"
#include "commands/defrem.h"
#include "commands/tablecmds.h"
#include "commands/trigger.h"
#include "commands/vacuum.h"
#include "common/shortest_dec.h"
#include "funcapi.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/plancat.h"
#include "storage/dsm_registry.h"
#include "storage/proc.h"
#include "storage/read_stream.h"
#include "storage/smgr.h"
#include "utils/array.h"
#include "utils/catcache.h"
#include "utils/dsa.h"
#include "utils/float.h"
#include "utils/fmgroids.h"
#include "utils/fmgrprotos.h"
#include "utils/guc.h"
#include "utils/hsearch.h"
#include "utils/inval.h"
#include "utils/json.h"
#include "utils/jsonfuncs.h"
#include "utils/lsyscache.h"
#include "utils/relfilenumbermap.h"
#include "utils/syscache.h"
#ifdef SIFT_TESTING
#include "common/pg_prng.h"
#endif
#include "bm25/ffi.h"
#include "col/pg.h"
#include "core/cachebudget.h"
#include "core/build_id.h"
#include "core/runtime.h"
#include "core/code_id.h"
#include "core/ffi.h"
#include "core/f1/page.h"
#include "core/limits.h"
#include "core/maint/ffi.h"
#include "core/scan_types.h"
#include "core/span.h"
#include "postgres/ffi.h"
#include "col/ffi.h"
#include "postgres/callbacks/rt.h"
PG_MODULE_MAGIC_EXT(.name = "pg_sift", .version = SIFT_BUILD_ID);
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
PG_FUNCTION_INFO_V1(sift_col_maintain);
PG_FUNCTION_INFO_V1(sift_col_maintenance_due);
PG_FUNCTION_INFO_V1(sift_col_maintenance_status);
PG_FUNCTION_INFO_V1(sift_col_suggest_paths);
PG_FUNCTION_INFO_V1(sift_quarantine_rows);
PG_FUNCTION_INFO_V1(sift_meta_quarantined);
#ifdef SIFT_TESTING
PG_FUNCTION_INFO_V1(sift_test_reloptions);
PG_FUNCTION_INFO_V1(sift_test_quarantine_active);
#endif
int			sift_max_expansions = 512, sift_maintenance_work_mem = -1, sift_derived_refresh_delay = 30000, sift_derived_refresh_threshold = 1000;
int			sift_maintenance_naptime = 2000, sift_maintenance_cost_delay = 0, sift_maintenance_wal_rate = 0, sift_vacuum_rewrite_limit = 0;
int			sift_format_version = 4, sift_format_write_ceiling = 4, sift_format_24_compat = 1, sift_on_corruption = SIFT_ON_CORRUPTION_QUARANTINE;
bool		sift_enable_scan = true, sift_parallel_scan = true, sift_rls_scores = false, sift_prefetch = true, sift_vis_page_cache = true, sift_async_maintenance = true;
double		sift_derived_refresh_scale_factor = 0.01;
uint64		sift_xlog_pages_written;
SiftCatalogState sift_catalog_state;
#ifdef SIFT_TESTING
int			sift_test_vis_pause = 0, sift_test_vis_jitter_us = 0, sift_test_bulkdelete_gate = 0, sift_test_mutant = 0;
bool		sift_test_count_gate, sift_test_cleanup_gate, sift_test_stay_gate, sift_test_shrink_gate, sift_test_merge_gate, sift_test_worker_gate;
bool		sift_test_release_gate, sift_test_export_gate, sift_test_drop_gate, sift_test_build_gate, sift_test_alter_gate, sift_test_step_gate;
bool		sift_test_repair_gate, sift_test_check_gate, sift_test_par_gate, sift_test_rebuild_gate, sift_test_intern_gate;
char	   *sift_test_dsm_fail = NULL, sift_dsm_test_build[SIFT_DSM_CODE_ID_BYTES];
SiftDsmDeferred sift_dsm_deferred[SIFT_DSM_DEFERRED_MAX];
#endif
StaticAssertDecl(BLCKSZ - MAXALIGN(SizeOfPageHeaderData) == 8168 && SIFT_OFFMASK_WORDS == 8 && offsetof(SiftVis, heap_pages) + sizeof(int64) == sizeof(SiftVis), "SiftVis ABI");
extern Datum sift_rs_core_cb(uint32 id, void *a, uint64 b);
static const relopt_parse_elt sift_relopt_tab[] = {
	SIFT_MAINT_RELOPTS,
	{"k1", RELOPT_TYPE_REAL, offsetof(SiftOptions, k1)}, {"b", RELOPT_TYPE_REAL, offsetof(SiftOptions, b)},
	{"stemmer", RELOPT_TYPE_STRING, offsetof(SiftOptions, stemmer)}, {"case_folding", RELOPT_TYPE_BOOL, offsetof(SiftOptions, case_folding)},
	{"accent_folding", RELOPT_TYPE_BOOL, offsetof(SiftOptions, accent_folding)}, {"write_buffer_limit", RELOPT_TYPE_INT, offsetof(SiftOptions, write_buffer_limit)},
	{"mutable_limit", RELOPT_TYPE_INT, offsetof(SiftOptions, mutable_limit)}, {"vacuum_segments", RELOPT_TYPE_INT, offsetof(SiftOptions, vacuum_segments)},
	{"merge_fanin", RELOPT_TYPE_INT, offsetof(SiftOptions, merge_fanin)}, {"build_segments", RELOPT_TYPE_INT, offsetof(SiftOptions, build_segments)},
	{"prefix_index", RELOPT_TYPE_INT, offsetof(SiftOptions, prefix_index)}, {"fields", RELOPT_TYPE_STRING, offsetof(SiftOptions, fields)},
	{"analyzer", RELOPT_TYPE_ENUM, offsetof(SiftOptions, analyzer)}, {"positions", RELOPT_TYPE_BOOL, offsetof(SiftOptions, positions)},
	{"dead_rewrite_pct", RELOPT_TYPE_INT, offsetof(SiftOptions, dead_rewrite_pct)}, {"vacuum_truncate", RELOPT_TYPE_BOOL, offsetof(SiftOptions, vacuum_truncate)},
};
extern uint32 sift_relopt_kind;
static void dir_init_cb(SIFT_DSM_INIT_ARGS) { sift_rs_core_cb(2, ptr, 0); }
static void flag_forget_cb(void *arg) { sift_rs_core_cb(5, arg, 0); }
static void quarantine_xact_cb(XactEvent ev, void *arg) {
	if (sift_xact_is_end(ev))
		sift_rs_core_cb(6, arg, 0);
}
static void adjust_indexes(PlannerInfo *root pg_attribute_unused(), Oid relid pg_attribute_unused(), RelOptInfo *rel)
{
	const SiftCatalog *cat = sift_catalog();
	ListCell   *lc;
	foreach(lc, rel->indexlist) {
		IndexOptInfo *ii = lfirst_node(IndexOptInfo, lc);
		Relation	idx;
		if (ii->hypothetical ||
			(ii->relam != cat->am && ii->relam != cat->col_am && ii->relam != cat->preagg_am && ii->relam != cat->proj_am && ii->relam != cat->scope_am))
			continue;
		if (ii->relam == cat->am)
			ii->amhasgettuple = false;
		idx = index_open(ii->indexoid, NoLock);
		if (sift_index_quarantined(idx)) {
			rel->indexlist = foreach_delete_current(rel->indexlist, lc);
			sift_quarantine_planned(idx);
		}
		index_close(idx, NoLock);
	}
}
SIFT_REL_INFO_HOOK(quarantine, adjust_indexes)
static Datum nan_call2(PGFunction fn, Datum a, Datum b) {
	LOCAL_FCINFO(fc, 2);
	InitFunctionCallInfoData(*fc, NULL, 2, InvalidOid, NULL, NULL);
	fc->args[0] = (NullableDatum) {.value = a};
	fc->args[1] = (NullableDatum) {.value = b};
	return fn(fc);
}
SIFT_PG_LEAF(sift_entry_pg_reloptions, (void **arg_p0, uint64 arg_u640, bool arg_b0, void **arg_p1, int32 *arg_i320, SiftErrBuf *err)) {
	(*arg_p0) = build_reloptions((Datum) arg_u640, arg_b0, (relopt_kind) sift_relopt_kind, sizeof(SiftOptions), sift_relopt_tab, lengthof(sift_relopt_tab));
	(*arg_p1) = (*arg_p0) ? untransformRelOptions((Datum) arg_u640) : NIL;
	(*arg_i320) = list_length((List *) (*arg_p1));
} SIFT_PG_END
SIFT_PG_LEAF(sift_entry_pg_build_info, (void **arg_p0, void **arg_p1, bool *arg_b0, SiftErrBuf *err)) {
	(*arg_p0) = find_rendezvous_variable("pg_sift_build_id");
	(*arg_p1) = (void *) SIFT_BUILD_ID;
	(*arg_b0) = process_shared_preload_libraries_in_progress;
} SIFT_PG_END
SIFT_PG_LEAF(sift_entry_pg_catalog, (int32 arg_i320, uint32 *arg_u320, void *arg_p0, uint32 *arg_u321, int32 arg_i321, void *arg_p1, SiftErrBuf *err)) {
	if (arg_i320 <= 3)
		(*arg_u320) = arg_i320 == 0	  ? get_index_am_oid(arg_p0, true)
					  : arg_i320 == 1 ? get_table_am_oid(arg_p0, true)
					  : arg_i320 == 2 ? get_namespace_oid(arg_p0, true)
									  : OpernameGetOprid(list_make2(makeString("pg_catalog"), makeString("@@>")),
														 TEXTOID, TEXTOID);
	else {
		CatCList   *cl = SearchSysCacheList1(PROCNAMEARGSNSP, CStringGetDatum(arg_p0));
		for (int i = 0; i < cl->n_members && !OidIsValid((*arg_u321)); i++) {
			Form_pg_proc p = (Form_pg_proc) GETSTRUCT(&cl->members[i]->tuple);
			if (p->pronamespace == (*arg_u320) && p->pronargs == arg_i321 && memcmp(p->proargtypes.values, arg_p1, arg_i321 * sizeof(Oid)) == 0)
				(*arg_u321) = p->oid;
		}
		ReleaseSysCacheList(cl);
	}
} SIFT_PG_END
SIFT_PG_LEAF(sift_entry_pg_result_set, (int32 arg_i320, void *arg_p0, void **arg_p1, void *arg_p2, uint64 *arg_u640, int32 *arg_i322, SiftErrBuf *err)) {
	if (arg_i320 == 0)
		InitMaterializedSRF(arg_p0, 0);
	else if (arg_i320 == 1)
		tuplestore_putvalues(((ReturnSetInfo *) ((FunctionCallInfo) arg_p0)->resultinfo)->setResult, ((ReturnSetInfo *) ((FunctionCallInfo) arg_p0)->resultinfo)->setDesc, (*arg_p1), arg_p2);
	else if (arg_i320 == 2)
		(*arg_u640) = (uint64) CStringGetTextDatum(arg_p0);
	else {
		(*arg_p1) = (void *) sift_relopt_tab;
		(*arg_i322) = lengthof(sift_relopt_tab);
	}
} SIFT_PG_END
SIFT_PG_LEAF(sift_entry_pg_stats, (uint64 arg_u640, int32 arg_i320, uint64 arg_u641, uint32 arg_u320, uint32 arg_u321, uint64 *arg_u642, SiftErrBuf *err)) {
	Datum		st3[3] = {Float8GetDatum(1.0), (Datum) arg_u640, Float8GetDatum(0.0)};
	double sum = arg_i320 == SIFT_NAN_PL8 ? DatumGetFloat8(nan_call2(float8pl, (Datum) arg_u640, (Datum) arg_u641))
				 : arg_i320 == SIFT_NAN_PL4
					 ? (double) DatumGetFloat4(nan_call2(float4pl, (Datum) arg_u320, (Datum) arg_u321))
					 : ((const float8 *) ARR_DATA_PTR(DatumGetArrayTypeP(
						   nan_call2(arg_i320 == SIFT_NAN_ACC8 ? float8_accum : float4_accum,
									 PointerGetDatum(construct_array(st3, 3, FLOAT8OID, sizeof(float8), FLOAT8PASSBYVAL, TYPALIGN_DOUBLE)),
									 arg_i320 == SIFT_NAN_ACC8 ? (Datum) arg_u641 : (Datum) arg_u321))))[1];
	memcpy(&(*arg_u642), &sum, 8);
} SIFT_PG_END
SiftStatus sift_entry_pg_hash(int32 arg_i320, void *arg_p0, void **arg_p1, int64 *arg_i640, int64 *arg_i641, int64 *arg_i642, int64 *arg_i643, SiftErrBuf *err)
{
	if (arg_i320 == 2)
		MemoryContextRegisterResetCallback(arg_p0, (*arg_p1));
	else if (arg_i320 == 4)
		(*arg_p1) = ((Relation) arg_p0)->rd_options;
	else if (arg_i320 == 6) {
		(*arg_i640) = sift_limit(write_buffer_kb, SIFT_DEFAULT_WRITE_BUFFER_LIMIT);
		(*arg_i641) = sift_limit(prefix_index, SIFT_MAX_PREFIX_INDEX);
		(*arg_i642) = sift_limit(quarantine_entries, 1024);
		(*arg_i643) = sift_limit_or(shared_tables, 1024);
	}
	return SIFT_STATUS_OK;
}
SIFT_PG_LEAF(sift_entry_pg_meta_format, (void *arg_p0, uint32 *arg_u320, uint32 *arg_u321, bool *arg_b0, bool arg_b1, uint32 *arg_u322, SiftErrBuf *err)) {
	SiftMetaPeek pk = sift_meta_peek_format(arg_p0);
	const SiftInspectOps *ops = pk.status == SIFT_FMT_KNOWN ? sift_meta_quarantine_ops(pk) : NULL;
	(*arg_u320) = (uint32) pk.status;
	(*arg_u321) = pk.flags;
	(*arg_b0) = ops != NULL && ops->quarantine_on_write;
	if (arg_b1) {
		if (pk.status == SIFT_FMT_BAD)
			SIFT_CORRUPT((Relation) arg_p0, "Block 0 is not a metapage.");
		(*arg_u322) = ops && ops->quarantine_flags ? ops->quarantine_flags(arg_p0) : pk.flags;
	}
} SIFT_PG_END
SIFT_PG_LEAF(sift_entry_pg_quarantine_info, (bool *arg_b0, void *arg_p0, int32 *arg_i320, void *arg_p1, uint64 arg_u640, SiftErrBuf *err)) {
	(*arg_b0) = sift_quar_meta_info(arg_p0, &(*arg_i320), arg_p1, (size_t) arg_u640);
} SIFT_PG_END
SIFT_PG_LEAF(sift_entry_pg_quarantine_mark, (void *arg_p0, int32 arg_i321, void *arg_p2, SiftErrBuf *err)) {
	Relation	idx = arg_p0;
	SiftMetaPeek pk = sift_meta_peek_format(idx);
	if (pk.status == SIFT_FMT_BAD)
		SIFT_CORRUPT(idx, "Block 0 is not a metapage.");
	if (pk.status != SIFT_FMT_KNOWN)
		ereport(ERROR, (errcode(ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE), errmsg("the metapage of sift index \"%s\" cannot hold the quarantine flag", RelationGetRelationName(idx)), errhint("REINDEX INDEX %s rebuilds it in a format this release reads.", sift_index_ident(idx))));
	sift_meta_quarantine_ops(pk)->quarantine_mark(idx, (pk.flags & SIFT_META_QUARANTINED) != 0, arg_i321, arg_p2);
	(void) GetCurrentTransactionId();
	CacheInvalidateRelcacheByRelid(RelationGetRelid(idx));
} SIFT_PG_END
SIFT_PG_LEAF(sift_entry_pg_quarantine_worker, (int32 arg_i320, uint32 *arg_u320, void **arg_p0, void **arg_p1, bool *arg_b0, int32 *arg_i321, uint64 arg_u640, SiftErrBuf *err)) {
	if (arg_i320 == 0)
		sift_xact_callback(quarantine_xact_cb, NULL);
	else if (arg_i320 == 1 && !sift_maint_register_worker_oid((*arg_u320), SIFT_WK_QUARANTINE, (*arg_p0)))
		(void) sift_maint_enqueue_here(&(SiftMaintReq) {.db = MyDatabaseId, .rel = (*arg_u320), .kind = SIFT_MK_QUARANTINE_MARK, .tier = SIFT_MAINT_TIER_DEFAULT});
	else if (arg_i320 == 2)
		(*arg_p1) = (void *) sift_index_ident((*arg_p0));
	else if (arg_i320 == 3) {
		for (MemoryContextCallback *cb = ((MemoryContext) (*arg_p0))->reset_cbs; cb != NULL; cb = cb->next)
			(*arg_b0) |= cb->func == flag_forget_cb;
		if (!(*arg_b0))
			MemoryContextRegisterResetCallback((*arg_p0), (((MemoryContextCallback *) (*arg_p1))->func = flag_forget_cb, (*arg_p1)));
	} else if (arg_i320 == 4) {
		ErrorData  *ed = CopyErrorData();
		const char *tx = ed->detail ? ed->detail : ed->message;
		(*arg_i321) = ed->sqlerrcode;
		if (tx != NULL && (*arg_p0) != NULL && arg_u640 > 1) {
			int			clen = pg_mbcliplen(tx, strlen(tx), (int) arg_u640 - 1);
			if (clen > 0)
				memcpy((*arg_p0), tx, (Size) clen);
		}
		FreeErrorData(ed);
	} else if (arg_i320 == 5)
		(*arg_p1) = sift_may_inspect_rel((*arg_u320)) ? sift_try_open_listed((*arg_u320), AccessShareLock, &(*arg_b0)) : NULL;
	else if (arg_i320 == 6)
		relation_close((*arg_p0), AccessShareLock);
	else if (arg_i320 == 7)
		(*arg_u320) = sift_maint_worker_connect((Datum) arg_u640, (*arg_p0));
	else if (arg_i320 == 8)
		(SetCurrentStatementStartTimestamp(), StartTransactionCommand(), (*arg_p0) = sift_try_open_index((*arg_u320), RowExclusiveLock));
	else if (arg_i320 == 9)
		((*arg_p0) ? index_close((*arg_p0), RowExclusiveLock) : (void) 0, CommitTransactionCommand());
	else if (arg_i320 == 10)
		AbortCurrentTransaction();
} SIFT_PG_END
SIFT_PG_LEAF(sift_entry_pg_named_segment, (void **arg_p2, void *arg_p0, uint64 arg_u640, void *arg_p1, bool *arg_b0, SiftErrBuf *err)) {
	(*arg_p2) = sift_get_named_dsm_segment(arg_p0, (Size) arg_u640, arg_p1 ? (SiftDsmInit) arg_p1 : dir_init_cb, &(*arg_b0));
} SIFT_PG_END
SIFT_PG_LEAF(sift_entry_pg_init_lock, (int32 arg_i320, bool arg_b0, int32 *arg_i321, void *arg_p0, void *arg_p1, SiftErrBuf *err)) {
	if (arg_i320 == 0)
		LWLockAcquire(AddinShmemInitLock, arg_b0 ? LW_EXCLUSIVE : LW_SHARED);
	else if (arg_i320 == 1)
		LWLockRelease(AddinShmemInitLock);
	else if (arg_i320 == 3)
		(*arg_i321) = sift_tranche_new(arg_p0);
	else if (arg_i320 == 4)
		sift_tranche_register((*arg_i321), arg_p0);
	else
		SIFT_INVARIANT(false, "%s (%s)", (const char *) arg_p0, (const char *) arg_p1);
} SIFT_PG_END
void _PG_init(void) {
	sift_ffi_bind_backend();
	sift_rs_core_cb(0, NULL, 0);
}
Datum sift_quarantine_rows(PG_FUNCTION_ARGS) { return sift_rs_core_cb(10, fcinfo, 0); }
Datum sift_meta_quarantined(PG_FUNCTION_ARGS) { PG_RETURN_BOOL(sift_rs_core_cb(11, NULL, PG_GETARG_OID(0)) != 0); }
void sift_quarantine_plan_init(void) { quarantine_install(); }
void sift_quarantine_main(Datum main_arg) { sift_rs_core_cb(12, NULL, (uint64) main_arg); }
const char *sift_library_build(void) { return SIFT_CODE_ID; }
#ifdef SIFT_TESTING
Datum sift_test_reloptions(PG_FUNCTION_ARGS) { return sift_rs_core_cb(13, fcinfo, 0); }
Datum sift_test_quarantine_active(PG_FUNCTION_ARGS) { PG_RETURN_DATUM(sift_rs_core_cb(14, fcinfo, 0)); }
void sift_test_bm25_spool_wait(void) {
	if (!IsInParallelMode() && !IsParallelWorker())
		SIFT_SPILL_GATE(SIFT_TEST_PHASE_BM25_MERGE_SPILL);
}
#endif
int64 bm25_pg_merge_bound(int64 fanin, int64 readers) {
	SiftPhaseInputs inp = sift_phase_inputs();
	inp.fanin = sift_bound_value((int) fanin);
	inp.feasible_readers = sift_bound_value((int) readers);
	return (int64) sift_resource_bound(sift_resource_id(bm25_merge_step_select, inputs_segments, segments), &inp).value;
}
void bm25_pg_visit_merge_phase(bool claim) {
	sift_phase_visit(claim ? sift_resource_id(bm25_merge_choose, claim_all_visits, count) : sift_resource_id(bm25_merge_choose, merge_locked_visits, count));
}
int64 bm25_pg_merge_input_limit(void) {
	return (int64) sift_phase_inputs().lim_bm25_merge_inputs.value;
}
static void run_step_tramp(void *arg) {
	void **step = arg;
	SIFT_TEST_GATE(sift_test_step_gate && MyBackendType == B_BG_WORKER, 17);
	((StepFn) step[2]) (step[0], step[1], step[3]);
}
BM25_TRY(bm25_pg_run_subxact, (Relation index, SiftWriteTarget *writer, void *callback, void *arg, void **result, SiftErrBuf *err)) {
	void *step[] = {index, writer, callback, arg};
	*result = sift_run_in_subxact(run_step_tramp, step, NULL, NULL, SIFT_SUBXACT_CATCH_CANCEL);
} BM25_END
