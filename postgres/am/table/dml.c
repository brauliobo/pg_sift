#include "postgres.h"
#include "core/pg.h"
#include "access/amapi.h"
#include "access/detoast.h"
#include "access/genam.h"
#include "access/heapam.h"
#include "access/table.h"
#include "access/xact.h"
#include "access/xlog_internal.h"
#include "catalog/index.h"
#include "catalog/namespace.h"
#include "catalog/pg_constraint.h"
#include "catalog/pg_inherits.h"
#include "commands/defrem.h"
#include "commands/event_trigger.h"
#include "commands/tablecmds.h"
#include "commands/trigger.h"
#include "executor/spi.h"
#include "funcapi.h"
#include "pgstat.h"
#include "replication/decode.h"
#include "replication/slot.h"
#include "replication/snapbuild.h"
#include "storage/dsm.h"
#include "storage/lmgr.h"
#include "storage/shm_toc.h"
#include "tcop/pquery.h"
#include "tcop/utility.h"
#include "utils/builtins.h"
#include "utils/fmgroids.h"
#include "utils/fmgrprotos.h"
#include "utils/guc.h"
#include "utils/inval.h"
#include "utils/lsyscache.h"
#include "utils/portal.h"
#include "utils/regproc.h"
#include "utils/syscache.h"
#include "col/ffi.h"
#include "col/pg.h"
#include "core/runtime.h"
#include "core/sift.h"
#include "core/scan_types.h"
#include "core/ffi.h"
#include "postgres/ffi.h"
#include "table/f1/ffi.h"
#include "nodes/pg_list.h"
#include "access/reloptions.h"
#include "catalog/pg_operator_d.h"
#include "catalog/pg_statistic.h"
#include "utils/tuplesort.h"
#include "utils/varlena.h"
#include "col/f1/ffi.h"
#include "col/f1/portable.h"
#include "core/cachebudget.h"
#include "core/cpu.h"
#include "core/span.h"
#include "postgres/callbacks/am.h"
extern uint64 sift_tbl_leaf_q(uint32 op, const void *p0, const void *p1, int64 i0);
extern const struct {
	Datum * (*sift_rs_tbl_slot_values)(TupleDesc desc, TupleTableSlot *slot);
	void (*sift_rs_tbl_slot_values_free)(TupleDesc desc, TupleTableSlot *slot, Datum *values);
	HeapTuple (*sift_tbl_paths_trg_rs)(FunctionCallInfo fcinfo);
	Oid (*sift_tblref_in_rs)(const char *input, Node *context, bool *is_null);
	HeapTuple (*sift_table_option_values_trg_rs)(FunctionCallInfo fcinfo);
	void (*sift_table_options_rs)(FunctionCallInfo fcinfo, Oid relid);
} sift_fn_tbl_12_am_leaf;
#define sift_rs_tbl_slot_values (sift_fn_tbl_12_am_leaf.sift_rs_tbl_slot_values)
#define sift_rs_tbl_slot_values_free (sift_fn_tbl_12_am_leaf.sift_rs_tbl_slot_values_free)
#define sift_tbl_paths_trg_rs (sift_fn_tbl_12_am_leaf.sift_tbl_paths_trg_rs)
#define sift_tblref_in_rs (sift_fn_tbl_12_am_leaf.sift_tblref_in_rs)
#define sift_table_option_values_trg_rs (sift_fn_tbl_12_am_leaf.sift_table_option_values_trg_rs)
#define sift_table_options_rs (sift_fn_tbl_12_am_leaf.sift_table_options_rs)
typedef struct SiftTblChange {
	RelFileLocator rlocator;
	uint32 newlen;
	uint32 oldlen;
} SiftTblChange;
StaticAssertDecl(sizeof(SiftTblChange) == 20, "SiftTblChange must be 20 bytes");
typedef struct IndexHeapLock {
	Oid oid;
	LOCKMODE lock;
} IndexHeapLock;
typedef struct DropIndexSession {
	LockRelId heap;
	LockRelId index;
	List *changed;
} DropIndexSession;
typedef struct BuildSnapshot {
	MemoryContext cx;
	MemoryContextCallback cleanup;
	uint64 blocks;
	uint64 scans;
	void *snapshot;
} BuildSnapshot;
typedef void (*RebindPushCb) (void *, Oid, Oid, Oid, const uint8 *);
typedef void (*OidPushCb) (void *, Oid);
typedef struct RebindEmitArg {
	RebindPushCb cb;
	void *arg;
} RebindEmitArg;
extern int sift_vacuum_parallel_workers;
#define sift_tbl_new_file_ops ((const SiftTableFormatOps *(*)(Relation rel)) sift_vtbl_table_host_pg[58])
#define sift_tbl_wal_set_active ((void (*)(bool active)) sift_vtbl_table_host_pg[74])
#define sift_tbl_wal_rm_identify ((const char *(*)(uint8 info)) sift_vtbl_table_host_pg[73])
#define sift_tbl_wal_rm_desc ((void (*)(StringInfo buf, XLogReaderState *record)) sift_vtbl_table_host_pg[72])
#define sift_tbl_wal_rm_decode ((void (*)(LogicalDecodingContext *ctx, XLogRecordBuffer *buf)) sift_vtbl_table_host_pg[71])
#define sift_tbl_set_option_rs ((void (*)(Oid relid, const char *name, const char *val)) sift_vtbl_table_host_pg[62])
#define sift_tbl_reset_option_rs ((void (*)(Oid relid, const char *name)) sift_vtbl_table_host_pg[61])
#define sift_tbl_opt_stored_rs ((text *(*)(Oid relid, const char *name, bool effective)) sift_vtbl_table_host_pg[59])
#define sift_rs_tbl_clamp_row_est ((double (*)(double nrows)) sift_vtbl_table_host_pg[24])
#define sift_rs_row_pack_set_policy ((int (*)(int pct)) sift_vtbl_table_host_pg[23])
#define sift_rs_row_pack_get_stats ((void (*)(bool reset, uint64_t *blocks, uint64_t *rows, uint64_t *ext)) sift_vtbl_table_host_pg[22])
#define sift_tbl_derived_ddl_entry ((void (*)(FunctionCallInfo fcinfo)) sift_vtbl_table_host_pg[29])
#define sift_tbl_utility_run_entry ((void (*)(PlannedStmt *ps, Node *parse, const char *q, bool ro, int cx, ParamListInfo p, QueryEnvironment *e, DestReceiver *d, QueryCompletion *qc)) sift_vtbl_table_host_pg[65])
#define sift_tbl_prepare_drop_indexes_rs ((void (*)(const DropStmt *stmt, void *sess)) sift_vtbl_table_host_pg[60])
#define sift_tbl_wake_oids ((void (*)(const Oid *oids, int n)) sift_vtbl_table_host_pg[69])
#define sift_tbl_wake_reindexed_cb ((void (*)(int event)) sift_vtbl_table_host_pg[70])
#define sift_tbl_val_forget_cb ((void (*)(void *handle)) sift_vtbl_table_host_pg[66])
#define sift_tbl_val_validate_scan ((void (*)(Relation heap, Relation index, IndexInfo *info, Snapshot snapshot, ValidateIndexState *state)) sift_vtbl_table_host_pg[67])
#ifdef SIFT_TESTING
#define sift_test_f2_row_pack_parts_rs ((char *(*)(Oid relid)) sift_vtbl_table_host_pg_testing[2])
#endif
#define sift_rs_tbl_drop_restore ((void (*)(Oid heap_oid, Oid idx_oid, List *changed)) sift_vtbl_table_host_pg[25])
static const TableAmRoutine sift_tbl_methods;
static ProcessUtility_hook_type prev_utility;
static MemoryContext val_builds_cx;
static TableAmRoutine validation_am;
const SiftTableFormatOps *sift_tbl_ops(Relation rel) { return sift_pg_relation_cache(rel) != NULL ? ((SiftTblRelHeader *) sift_pg_relation_cache(rel))->ops : sift_tbl_ops_of_major(sift_meta_resolve_major(rel)); }
const TableAmRoutine *sift_tbl_routine(void) { return &sift_tbl_methods; }
bool sift_tbl_is_table(Relation rel) { return rel->rd_tableam == &sift_tbl_methods; }
const char *sift_pg_tbl_rel_name(Relation rel) { return RelationGetRelationName(rel); }
Datum *sift_tbl_slot_values(TupleDesc desc, TupleTableSlot *slot) { return sift_rs_tbl_slot_values(desc, slot); }
void sift_tbl_slot_values_free(TupleDesc desc, TupleTableSlot *slot, Datum *values) { sift_rs_tbl_slot_values_free(desc, slot, values); }
#define R_TAM(r) (sift_tbl_ops(r)->tam)
#define S_TAM(s) (((SiftTblScanHeader *) (s))->ops->tam)
#define F_TAM(d) (((SiftTblFetchHeader *) (d))->ops->tam)
static const TupleTableSlotOps *t_slot_cb(Relation r) { return R_TAM(r)->slot_callbacks(r); }
static TableScanDesc t_scan_begin(Relation r, Snapshot s, int nk, struct ScanKeyData *k, ParallelTableScanDesc p, uint32 f) { return R_TAM(r)->scan_begin(r, s, nk, k, p, f); }
static void t_scan_end(TableScanDesc s) { S_TAM(s)->scan_end(s); }
static void t_scan_rescan(TableScanDesc s, struct ScanKeyData *k, bool sp, bool as, bool sy, bool pm) { S_TAM(s)->scan_rescan(s, k, sp, as, sy, pm); }
static bool t_scan_next(TableScanDesc s, ScanDirection d, TupleTableSlot *sl) { return S_TAM(s)->scan_getnextslot(s, d, sl); }
static void t_scan_set_tidr(TableScanDesc s, ItemPointer lo, ItemPointer hi) { S_TAM(s)->scan_set_tidrange(s, lo, hi); }
static bool t_scan_next_tidr(TableScanDesc s, ScanDirection d, TupleTableSlot *sl) { return S_TAM(s)->scan_getnextslot_tidrange(s, d, sl); }
static Size t_par_est(Relation r) { return R_TAM(r)->parallelscan_estimate(r); }
static Size t_par_init(Relation r, ParallelTableScanDesc p) { return R_TAM(r)->parallelscan_initialize(r, p); }
static void t_par_reinit(Relation r, ParallelTableScanDesc p) { R_TAM(r)->parallelscan_reinitialize(r, p); }
static IndexFetchTableData *t_fetch_begin(Relation r SIFT_TAM_FLAGS_PARAM) {
	const SiftTableFormatOps *ops = sift_tbl_ops(r);
	SiftTblFetchHeader *d = (SiftTblFetchHeader *) ops->tam->index_fetch_begin(r SIFT_TAM_FLAGS_ARG);
	d->ops = ops;
#if PG_VERSION_NUM >= 190000
	d->base.flags = flags;
#endif
	return &d->base;
}
static void t_fetch_reset(IndexFetchTableData *d) { F_TAM(d)->index_fetch_reset(d); }
static void t_fetch_end(IndexFetchTableData *d) { F_TAM(d)->index_fetch_end(d); }
static bool t_fetch_tup(IndexFetchTableData *d, ItemPointer tid, Snapshot s, TupleTableSlot *sl, bool *ca, bool *ad) { return F_TAM(d)->index_fetch_tuple(d, tid, s, sl, ca, ad); }
static bool t_fetch_rv(Relation r, ItemPointer tid, Snapshot s, TupleTableSlot *sl) { return R_TAM(r)->tuple_fetch_row_version(r, tid, s, sl); }
static bool t_tid_valid(TableScanDesc s, ItemPointer tid) { return S_TAM(s)->tuple_tid_valid(s, tid); }
static void t_latest_tid(TableScanDesc s, ItemPointer tid) { S_TAM(s)->tuple_get_latest_tid(s, tid); }
static bool t_sat_snap(Relation r, TupleTableSlot *sl, Snapshot s) { return R_TAM(r)->tuple_satisfies_snapshot(r, sl, s); }
static TransactionId t_idx_del(Relation r, TM_IndexDeleteOp *ds) { return R_TAM(r)->index_delete_tuples(r, ds); }
static void t_ins(Relation r, TupleTableSlot *sl, CommandId c, SiftTamOptions o, BulkInsertState b) { R_TAM(r)->tuple_insert(r, sl, c, o, b); }
static void t_ins_spec(Relation r, TupleTableSlot *sl, CommandId c, SiftTamOptions o, BulkInsertState b, uint32 st) { R_TAM(r)->tuple_insert_speculative(r, sl, c, o, b, st); }
static void t_comp_spec(Relation r, TupleTableSlot *sl, uint32 st, bool ok) { R_TAM(r)->tuple_complete_speculative(r, sl, st, ok); }
static void t_multi_ins(Relation r, TupleTableSlot **sl, int n, CommandId c, SiftTamOptions o, BulkInsertState b) { R_TAM(r)->multi_insert(r, sl, n, c, o, b); }
#if PG_VERSION_NUM >= 190000
static TM_Result t_del(Relation r, ItemPointer t, CommandId c, uint32 o, Snapshot s, Snapshot cc, bool w, TM_FailureData *f) { return R_TAM(r)->tuple_delete(r, t, c, o, s, cc, w, f); }
static TM_Result t_upd(Relation r, ItemPointer t, TupleTableSlot *sl, CommandId c, uint32 o, Snapshot s, Snapshot cc, bool w, TM_FailureData *f, LockTupleMode *lm, TU_UpdateIndexes *ui)
{
	return R_TAM(r)->tuple_update(r, t, sl, c, o, s, cc, w, f, lm, ui);
}
#else
static TM_Result t_del(Relation r, ItemPointer t, CommandId c, Snapshot s, Snapshot cc, bool w, TM_FailureData *f, bool cp) { return R_TAM(r)->tuple_delete(r, t, c, s, cc, w, f, cp); }
static TM_Result t_upd(Relation r, ItemPointer t, TupleTableSlot *sl, CommandId c, Snapshot s, Snapshot cc, bool w, TM_FailureData *f, LockTupleMode *lm, TU_UpdateIndexes *ui)
{
	return R_TAM(r)->tuple_update(r, t, sl, c, s, cc, w, f, lm, ui);
}
#endif
static TM_Result t_lock(Relation r, ItemPointer t, Snapshot s, TupleTableSlot *sl, CommandId c, LockTupleMode m, LockWaitPolicy wp, uint8 fl, TM_FailureData *f) { return R_TAM(r)->tuple_lock(r, t, s, sl, c, m, wp, fl, f); }
static void t_fin_bulk(Relation r, SiftTamOptions o) { R_TAM(r)->finish_bulk_insert(r, o); }
static void t_set_new_fl(Relation r, const RelFileLocator *n, char p, TransactionId *fx, MultiXactId *mm) { sift_tbl_new_file_ops(r)->tam->relation_set_new_filelocator(r, n, p, fx, mm); }
static void t_trunc(Relation r) { R_TAM(r)->relation_nontransactional_truncate(r); }
static void t_copy(Relation r, const RelFileLocator *n) { R_TAM(r)->relation_copy_data(r, n); }
static void t_cluster(Relation o, Relation n, Relation oi, bool us, TransactionId ox, SIFT_TAM_CLUSTER_SNAPSHOT TransactionId *xc, MultiXactId *mc, double *nt, double *tv, double *trd)
{
	R_TAM(n)->relation_copy_for_cluster(o, n, oi, us, ox, SIFT_TAM_CLUSTER_SNAPSHOT_ARG xc, mc, nt, tv, trd);
}
static void t_vac(Relation r, SIFT_TAM_VACUUM_PARAMS, BufferAccessStrategy bs) { R_TAM(r)->relation_vacuum(r, params, bs); }
static bool t_ana_blk(TableScanDesc s, ReadStream *rs) { return S_TAM(s)->scan_analyze_next_block(s, rs); }
static bool t_ana_tup(TableScanDesc s, SIFT_TAM_ANALYZE_XMIN double *lr, double *dr, TupleTableSlot *sl) { return S_TAM(s)->scan_analyze_next_tuple(s, SIFT_TAM_ANALYZE_XMIN_ARG lr, dr, sl); }
static double t_idx_build(Relation t, Relation i, struct IndexInfo *ii, bool as, bool av, bool pr, BlockNumber sb, BlockNumber nb, IndexBuildCallback cb, void *cs, TableScanDesc s)
{
	return R_TAM(t)->index_build_range_scan(t, i, ii, as, av, pr, sb, nb, cb, cs, s);
}
static void t_idx_val(Relation t, Relation i, struct IndexInfo *ii, Snapshot s, struct ValidateIndexState *st) { R_TAM(t)->index_validate_scan(t, i, ii, s, st); }
static uint64 t_rel_sz(Relation r, ForkNumber f) { return table_block_relation_size(r, f); }
static bool t_needs_toast(Relation r pg_attribute_unused()) { return false; }
static void t_est_sz(Relation r, int32 *aw, BlockNumber *p, double *t, double *av) { R_TAM(r)->relation_estimate_size(r, aw, p, t, av); }
#if PG_VERSION_NUM >= 180000
static bool t_bmp_tup(TableScanDesc s, TupleTableSlot *sl, bool *rc, uint64 *lp, uint64 *ep) { return S_TAM(s)->scan_bitmap_next_tuple(s, sl, rc, lp, ep); }
#endif
static bool t_samp_blk(TableScanDesc s, struct SampleScanState *st) { return S_TAM(s)->scan_sample_next_block(s, st); }
static bool t_samp_tup(TableScanDesc s, struct SampleScanState *st, TupleTableSlot *sl) { return S_TAM(s)->scan_sample_next_tuple(s, st, sl); }
static const TableAmRoutine sift_tbl_methods = {
	.type = T_TableAmRoutine, .slot_callbacks = t_slot_cb, .scan_begin = t_scan_begin, .scan_end = t_scan_end,
	.scan_rescan = t_scan_rescan, .scan_getnextslot = t_scan_next, .scan_set_tidrange = t_scan_set_tidr,
	.scan_getnextslot_tidrange = t_scan_next_tidr, .parallelscan_estimate = t_par_est, .parallelscan_initialize = t_par_init,
	.parallelscan_reinitialize = t_par_reinit, .index_fetch_begin = t_fetch_begin, .index_fetch_reset = t_fetch_reset,
	.index_fetch_end = t_fetch_end, .index_fetch_tuple = t_fetch_tup, .tuple_fetch_row_version = t_fetch_rv,
	.tuple_tid_valid = t_tid_valid, .tuple_get_latest_tid = t_latest_tid, .tuple_satisfies_snapshot = t_sat_snap,
	.index_delete_tuples = t_idx_del, .tuple_insert = t_ins, .tuple_insert_speculative = t_ins_spec,
	.tuple_complete_speculative = t_comp_spec, .multi_insert = t_multi_ins, .tuple_delete = t_del,
	.tuple_update = t_upd, .tuple_lock = t_lock, .finish_bulk_insert = t_fin_bulk,
	.relation_set_new_filelocator = t_set_new_fl, .relation_nontransactional_truncate = t_trunc,
	.relation_copy_data = t_copy, .relation_copy_for_cluster = t_cluster, .relation_vacuum = t_vac,
	.scan_analyze_next_block = t_ana_blk, .scan_analyze_next_tuple = t_ana_tup, .index_build_range_scan = t_idx_build,
	.index_validate_scan = t_idx_val, .relation_size = t_rel_sz, .relation_needs_toast_table = t_needs_toast,
	.relation_estimate_size = t_est_sz, SIFT_TAM_BITMAP_TUPLE(t_bmp_tup).scan_sample_next_block = t_samp_blk,
	.scan_sample_next_tuple = t_samp_tup,
};
static void tbl_redo(XLogReaderState *record pg_attribute_unused()) {}
static RmgrData tbl_rmgr(const char *name) { return (RmgrData) {.rm_name = name, .rm_redo = tbl_redo, .rm_desc = sift_tbl_wal_rm_desc, .rm_identify = sift_tbl_wal_rm_identify, .rm_decode = sift_tbl_wal_rm_decode}; }
void sift_tbl_init(void) {
	RmgrData cur = tbl_rmgr(SIFT_TBL_RMGR_NAME), leg = tbl_rmgr(SIFT_TBL_LEGACY_RMGR_NAME);
	sift_tbl_f1_init();
	sift_tbl_v2_init();
	sift_tbl_utility_init();
	if (!process_shared_preload_libraries_in_progress)
		return;
	RegisterCustomRmgr(SIFT_TBL_RMGR_ID, &cur);
	RegisterCustomRmgr(SIFT_TBL_LEGACY_RMGR_ID, &leg);
	sift_tbl_wal_set_active(true);
}
void sift_tbl_priced_index_cost(PlannerInfo *root, IndexPath *path, double loop_count, Cost *startup, Cost *total, Selectivity *selectivity, double *correlation, double *pages, SiftTblFetchPrice price) {
	const IndexAmRoutine *am = GetIndexAmRoutineByAmId(path->indexinfo->relam, false);
	am->amcostestimate(root, path, loop_count, startup, total, selectivity, correlation, pages);
	*total += price(root, path, sift_rs_tbl_clamp_row_est(*selectivity * path->indexinfo->rel->tuples), *correlation);
#if PG_VERSION_NUM < 190000
	pfree((void *) am);
#endif
}
static void tbl_utility_next(PlannedStmt *ps, const char *q, bool ro, ProcessUtilityContext cx, ParamListInfo p, QueryEnvironment *e, DestReceiver *d, QueryCompletion *qc) {
	(prev_utility != NULL ? prev_utility : standard_ProcessUtility)(ps, q, ro, cx, p, e, d, qc);
}
static void tbl_utility_ddl(PlannedStmt *ps, const char *q, bool ro, ProcessUtilityContext cx, ParamListInfo p, QueryEnvironment *e, DestReceiver *d, QueryCompletion *qc) {
	Node *parse = ps->utilityStmt;
	DropIndexSession sess = {0};
	volatile bool committed = false, slocked = true;
	if (IsA(parse, DropStmt) && castNode(DropStmt, parse)->concurrent && castNode(DropStmt, parse)->removeType == OBJECT_INDEX) {
		PreventInTransactionBlock(cx == PROCESS_UTILITY_TOPLEVEL, "DROP INDEX CONCURRENTLY");
		sift_tbl_prepare_drop_indexes_rs(castNode(DropStmt, parse), &sess);
	}
	if (!OidIsValid(sess.heap.relId)) {
		sift_tbl_utility_run_entry(ps, parse, q, ro, (int) cx, p, e, d, qc);
		return;
	}
	LockRelationIdForSession(&sess.heap, ShareUpdateExclusiveLock);
	LockRelationIdForSession(&sess.index, ShareUpdateExclusiveLock);
	PG_TRY(); {
		PG_TRY(drop); {
			PopActiveSnapshot();
			CommitTransactionCommand();
			committed = true;
			StartTransactionCommand();
			MemoryContextSwitchTo(PortalContext);
			EnsurePortalSnapshotExists();
			sift_tbl_utility_run_entry(ps, parse, q, ro, (int) cx, p, e, d, qc);
		} PG_CATCH(drop); {
			if (committed) {
				ErrorData *ed;
				MemoryContextSwitchTo(MessageContext);
				ed = CopyErrorData();
				FlushErrorState();
				HOLD_INTERRUPTS();
				slocked = false;
				AbortCurrentTransaction();
				StartTransactionCommand();
				sift_rs_tbl_drop_restore(sess.heap.relId, sess.index.relId, sess.changed);
				CommitTransactionCommand();
				RESUME_INTERRUPTS();
				sift_error_rethrow(ed);
			}
			PG_RE_THROW();
		} PG_END_TRY(drop);
		foreach_ptr(List, b, sess.changed) {
			Oid oid = linitial_oid(b);
			sift_tbl_wake_oids(&oid, 1);
		}
	} PG_FINALLY(); {
		list_free_deep(sess.changed);
		if (slocked) {
			UnlockRelationIdForSession(&sess.index, ShareUpdateExclusiveLock);
			UnlockRelationIdForSession(&sess.heap, ShareUpdateExclusiveLock);
		}
	} PG_END_TRY();
}
static void tbl_utility(PlannedStmt *ps, const char *q, bool ro, ProcessUtilityContext cx, ParamListInfo p, QueryEnvironment *e, DestReceiver *d, QueryCompletion *qc) {
	if (sift_tbl_leaf_q(34, ps->utilityStmt, NULL, 0) == 0 && sift_vacuum_parallel_workers == 0)
		tbl_utility_next(ps, q, ro, cx, p, e, d, qc);
	else
		tbl_utility_ddl(ps, q, ro, cx, p, e, d, qc);
}
void sift_tbl_utility_init(void) {
	prev_utility = ProcessUtility_hook;
	ProcessUtility_hook = tbl_utility;
}
PG_FUNCTION_INFO_V1(sift_table_handler);
PG_FUNCTION_INFO_V1(sift_table_paths_trg);
PG_FUNCTION_INFO_V1(sift_tbl_rmgr_registered);
PG_FUNCTION_INFO_V1(sift_tblref_in);
PG_FUNCTION_INFO_V1(sift_tblref_out);
PG_FUNCTION_INFO_V1(sift_table_option_values_trg);
PG_FUNCTION_INFO_V1(sift_table_option_names);
PG_FUNCTION_INFO_V1(sift_table_options);
PG_FUNCTION_INFO_V1(sift_table_set_option);
PG_FUNCTION_INFO_V1(sift_table_get_option);
PG_FUNCTION_INFO_V1(sift_table_option_stored);
PG_FUNCTION_INFO_V1(sift_table_reset_option);
PG_FUNCTION_INFO_V1(sift_derived_ddl);
Datum sift_table_handler(PG_FUNCTION_ARGS) { PG_RETURN_POINTER(&sift_tbl_methods); }
Datum sift_table_paths_trg(PG_FUNCTION_ARGS) { return PointerGetDatum(sift_tbl_paths_trg_rs(fcinfo)); }
Datum sift_tbl_rmgr_registered(PG_FUNCTION_ARGS) { PG_RETURN_BOOL(sift_tbl_rmgr_active()); }
Datum sift_tblref_in(PG_FUNCTION_ARGS) {
	bool is_null = false;
	Oid oid = sift_tblref_in_rs(PG_GETARG_CSTRING(0), fcinfo->context, &is_null);
	if (is_null)
		PG_RETURN_NULL();
	PG_RETURN_OID(oid);
}
Datum sift_tblref_out(PG_FUNCTION_ARGS) { return DirectFunctionCall1(regclassout, PG_GETARG_DATUM(0)); }
Datum sift_table_option_values_trg(PG_FUNCTION_ARGS) { return PointerGetDatum(sift_table_option_values_trg_rs(fcinfo)); }
Datum sift_table_option_names(PG_FUNCTION_ARGS) { return sift_tbl_ops_for_new()->option_names(); }
Datum sift_table_options(PG_FUNCTION_ARGS) {
	sift_table_options_rs(fcinfo, PG_GETARG_OID(0));
	return (Datum) 0;
}
Datum sift_table_set_option(PG_FUNCTION_ARGS) {
	if (PG_ARGISNULL(0) || PG_ARGISNULL(1))
		ereport(ERROR, (errcode(ERRCODE_NULL_VALUE_NOT_ALLOWED), errmsg("the table and the name of the option must not be NULL")));
	if (PG_ARGISNULL(2))
		ereport(ERROR, (errcode(ERRCODE_NULL_VALUE_NOT_ALLOWED), errmsg("the value of an option must not be NULL"), errhint("sift.table_reset_option takes the option off the table.")));
	sift_tbl_set_option_rs(PG_GETARG_OID(0), text_to_cstring(PG_GETARG_TEXT_PP(1)), text_to_cstring(PG_GETARG_TEXT_PP(2)));
	PG_RETURN_VOID();
}
Datum sift_table_reset_option(PG_FUNCTION_ARGS) {
	if (PG_ARGISNULL(0))
		ereport(ERROR, (errcode(ERRCODE_NULL_VALUE_NOT_ALLOWED), errmsg("the table must not be NULL")));
	sift_tbl_reset_option_rs(PG_GETARG_OID(0), PG_ARGISNULL(1) ? NULL : text_to_cstring(PG_GETARG_TEXT_PP(1)));
	PG_RETURN_VOID();
}
Datum sift_table_get_option(PG_FUNCTION_ARGS) { PG_RETURN_TEXT_P(sift_tbl_opt_stored_rs(PG_GETARG_OID(0), text_to_cstring(PG_GETARG_TEXT_PP(1)), true)); }
Datum sift_table_option_stored(PG_FUNCTION_ARGS) {
	text *t = sift_tbl_opt_stored_rs(PG_GETARG_OID(0), text_to_cstring(PG_GETARG_TEXT_PP(1)), false);
	if (t == NULL)
		PG_RETURN_NULL();
	PG_RETURN_TEXT_P(t);
}
Datum sift_derived_ddl(PG_FUNCTION_ARGS) {
	sift_tbl_derived_ddl_entry(fcinfo);
	PG_RETURN_NULL();
}
#ifdef SIFT_TESTING
PG_FUNCTION_INFO_V1(sift_test_f2_row_pack_stats);
PG_FUNCTION_INFO_V1(sift_test_f2_row_pack_parts);
PG_FUNCTION_INFO_V1(sift_test_f2_row_pack_policy);
Datum sift_test_f2_row_pack_policy(PG_FUNCTION_ARGS) { PG_RETURN_INT32(sift_rs_row_pack_set_policy(PG_GETARG_INT32(0))); }
Datum sift_test_f2_row_pack_stats(PG_FUNCTION_ARGS) {
	uint64 b = 0, r = 0, e = 0;
	sift_rs_row_pack_get_stats(PG_GETARG_BOOL(0), &b, &r, &e);
	PG_RETURN_TEXT_P(cstring_to_text(psprintf("%llu %llu %llu", (unsigned long long) b, (unsigned long long) r, (unsigned long long) e)));
}
Datum sift_test_f2_row_pack_parts(PG_FUNCTION_ARGS) { PG_RETURN_TEXT_P(cstring_to_text(sift_test_f2_row_pack_parts_rs(PG_GETARG_OID(0)))); }
#endif
static void lock_idx_heap_cb(const RangeVar *rv pg_attribute_unused(), Oid oid, Oid old pg_attribute_unused(), void *arg) {
	IndexHeapLock *h = arg;
	Oid next = OidIsValid(oid) ? IndexGetRelation(oid, true) : InvalidOid;
	if (next == h->oid)
		return;
	if (OidIsValid(h->oid))
		UnlockRelationOid(h->oid, h->lock);
	if (OidIsValid(next))
		LockRelationOid(next, h->lock);
	h->oid = next;
}
static void read_rebuilt_spi(void *arg) {
	RebindEmitArg *ea = arg;
	for (uint64 i = 0; i < SPI_processed; i++) {
		bool nl;
		Oid relid = DatumGetObjectId(SPI_getbinval(SPI_tuptable->vals[i], SPI_tuptable->tupdesc, 1, &nl)), table = IndexGetRelation(relid, true);
		HeapTuple tp = SearchSysCache1(RELOID, ObjectIdGetDatum(relid));
		if (HeapTupleIsValid(tp)) {
			Form_pg_class fc = (Form_pg_class) GETSTRUCT(tp);
			if (fc->relkind == RELKIND_INDEX && OidIsValid(table))
				ea->cb(ea->arg, relid, table, fc->relnamespace, (const uint8 *) NameStr(fc->relname));
			ReleaseSysCache(tp);
		}
	}
}
static void wake_reindexed_tramp(XactEvent ev, void *arg pg_attribute_unused()) { sift_tbl_wake_reindexed_cb((int) ev); }
static void val_forget_cx(void *arg) {
	if (val_builds_cx == arg)
		val_builds_cx = NULL;
}
static void restore_heapam(Datum arg) { ((Relation) DatumGetPointer(arg))->rd_tableam = GetHeapamTableAmRoutine(); }
static const ResourceOwnerDesc validation_resource = {.name = "sift validation heap AM", .release_phase = RESOURCE_RELEASE_BEFORE_LOCKS, .release_priority = RELEASE_PRIO_RELCACHE_REFS - 1, .ReleaseResource = restore_heapam};
uint64 sift_tbl_leaf_q(uint32 op, const void *p0, const void *p1, int64 i0) {
	if (op == 24) {
		if (i0 != 0)
			RegisterXactCallback(wake_reindexed_tramp, NULL);
		else
			UnregisterXactCallback(wake_reindexed_tramp, NULL);
	} else if (op == 34) {
		static const NodeTag ts[] = {
			T_AlterTableStmt, T_AlterObjectSchemaStmt, T_CreateStmt, T_DiscardStmt, T_DropStmt,
			T_IndexStmt, T_ReindexStmt, T_TruncateStmt, T_VacuumStmt,
#if PG_VERSION_NUM >= 190000
			T_RepackStmt,
#else
			T_ClusterStmt,
#endif
			T_RenameStmt,
		};
		for (uint32 k = 0; p0 != NULL && k < lengthof(ts); k++) {
			if (nodeTag((const Node *) p0) == ts[k])
				return k + 1;
		}
	} else if (op == 200) {
		uint32 sub = (uint32) (i0 & 15), arg = (uint32) ((uint64) i0 >> 4);
		return sub == 0	  ? (uint64) (int64) sift_xid_dirty_status(arg)
			   : sub == 1 ? (uint64) (int64) sift_xid_mvcc_status(arg, (Snapshot) p0, p1 != NULL)
			   : sub == 2 ? (uint64) sift_xid_mvcc_visible((SiftXidStatus) (uintptr_t) p1, arg, (Snapshot) p0)
						  : (uint64) sift_xid_self_visible(arg);
	} else if (op == 216)
		SIFT_INVARIANT(false, "%s", (const char *) p0);
	return 0;
}
#define sift_table_verify_rs ((int64 (*)(Oid relid)) sift_vtbl_f1_host_pg[107])
#define sift_table_segments_rs ((void (*)(FunctionCallInfo fc, Oid relid)) sift_vtbl_f1_host_pg[105])
#define sift_table_space_rs ((Datum (*)(FunctionCallInfo fc, Oid relid)) sift_vtbl_f1_host_pg[106])
#define sift_table_layouts_rs ((void (*)(FunctionCallInfo fc, Oid relid)) sift_vtbl_f1_host_pg[102])
#define sift_table_maintain_rs ((Datum (*)(FunctionCallInfo fc, Oid relid)) sift_vtbl_f1_host_pg[103])
#define sift_table_paths_check_rs ((void (*)(FunctionCallInfo fc)) sift_vtbl_f1_host_pg[104])
#define sift_table_ddl_check_rs ((void (*)(FunctionCallInfo fc)) sift_vtbl_f1_host_pg[101])
#define sift_tbl_load_worker_rs ((void (*)(dsm_segment *seg, shm_toc *toc)) sift_vtbl_f1_host_pg[111])
#define sift_tbl_load_ring_worker_rs ((void (*)(dsm_segment *seg, shm_toc *toc)) sift_vtbl_f1_host_pg[110])
PG_FUNCTION_INFO_V1(sift_table_verify);
PG_FUNCTION_INFO_V1(sift_table_segments);
PG_FUNCTION_INFO_V1(sift_table_space);
PG_FUNCTION_INFO_V1(sift_table_layouts);
PG_FUNCTION_INFO_V1(sift_table_maintain);
PG_FUNCTION_INFO_V1(sift_table_paths_check);
PG_FUNCTION_INFO_V1(sift_table_ddl_check);
Datum sift_table_verify(PG_FUNCTION_ARGS) { PG_RETURN_INT64(sift_table_verify_rs(PG_GETARG_OID(0))); }
Datum sift_table_segments(PG_FUNCTION_ARGS) {
	sift_table_segments_rs(fcinfo, PG_GETARG_OID(0));
	return (Datum) 0;
}
Datum sift_table_space(PG_FUNCTION_ARGS) { PG_RETURN_DATUM(sift_table_space_rs(fcinfo, PG_GETARG_OID(0))); }
Datum sift_table_layouts(PG_FUNCTION_ARGS) {
	sift_table_layouts_rs(fcinfo, PG_GETARG_OID(0));
	return (Datum) 0;
}
Datum sift_table_maintain(PG_FUNCTION_ARGS) { PG_RETURN_DATUM(sift_table_maintain_rs(fcinfo, PG_GETARG_OID(0))); }
Datum sift_table_paths_check(PG_FUNCTION_ARGS) {
	sift_table_paths_check_rs(fcinfo);
	PG_RETURN_VOID();
}
Datum sift_table_ddl_check(PG_FUNCTION_ARGS) {
	sift_table_ddl_check_rs(fcinfo);
	PG_RETURN_NULL();
}
PGDLLEXPORT void sift_tbl_load_worker(dsm_segment *seg, shm_toc *toc);
PGDLLEXPORT void sift_tbl_load_ring_worker(dsm_segment *seg, shm_toc *toc);
PGDLLEXPORT void sift_tbl_load_worker(dsm_segment *seg, shm_toc *toc) { sift_tbl_load_worker_rs(seg, toc); }
PGDLLEXPORT void sift_tbl_load_ring_worker(dsm_segment *seg, shm_toc *toc) { sift_tbl_load_ring_worker_rs(seg, toc); }
#ifdef SIFT_TESTING
bool		sift_test_bitmap_no_visible = false;
int			sift_test_bitmap_bulk_rows = 50;
#define sift_test_tbl_sql_dispatch ((void (*)(int w, FunctionCallInfo fc, Oid o, int a0, int a1, int64 *oi, void **op)) sift_vtbl_f1_host_pg_testing[5])
PG_FUNCTION_INFO_V1(sift_test_tbl_bulk_refusal);
PG_FUNCTION_INFO_V1(sift_test_tbl_hold_maint);
PG_FUNCTION_INFO_V1(sift_test_tbl_promote_held);
PG_FUNCTION_INFO_V1(sift_test_tbl_cube_damage);
PG_FUNCTION_INFO_V1(sift_test_tbl_cal_grains);
PG_FUNCTION_INFO_V1(sift_test_tbl_preagg_bytes);
PG_FUNCTION_INFO_V1(sift_test_tbl_tagged);
PG_FUNCTION_INFO_V1(sift_test_tbl_hot_probes);
PG_FUNCTION_INFO_V1(sift_test_tbl_ovf_piece);
static int64 test_sql_i64(int w, FunctionCallInfo fc, Oid o, int a0, int a1) {
	int64 r = 0;
	sift_test_tbl_sql_dispatch(w, fc, o, a0, a1, &r, NULL);
	return r;
}
Datum sift_test_tbl_bulk_refusal(PG_FUNCTION_ARGS) {
	void *why = NULL;
	sift_test_tbl_sql_dispatch(0, fcinfo, PG_GETARG_OID(0), 0, 0, NULL, &why);
	if (!why)
		PG_RETURN_NULL();
	PG_RETURN_TEXT_P(cstring_to_text((const char *) why));
}
Datum sift_test_tbl_hold_maint(PG_FUNCTION_ARGS) {
	(void) test_sql_i64(1, fcinfo, PG_GETARG_OID(0), 0, 0);
	PG_RETURN_VOID();
}
Datum sift_test_tbl_promote_held(PG_FUNCTION_ARGS) {
	(void) test_sql_i64(2, fcinfo, PG_GETARG_OID(0), 0, 0);
	PG_RETURN_VOID();
}
Datum sift_test_tbl_cube_damage(PG_FUNCTION_ARGS) { PG_RETURN_DATUM((Datum) test_sql_i64(3, fcinfo, PG_GETARG_OID(0), PG_GETARG_INT32(1), 0)); }
Datum sift_test_tbl_cal_grains(PG_FUNCTION_ARGS) { PG_RETURN_DATUM((Datum) test_sql_i64(4, fcinfo, PG_GETARG_OID(0), 0, 0)); }
Datum sift_test_tbl_preagg_bytes(PG_FUNCTION_ARGS) { PG_RETURN_INT64(test_sql_i64(5, fcinfo, PG_GETARG_OID(0), 0, 0)); }
Datum sift_test_tbl_tagged(PG_FUNCTION_ARGS) { PG_RETURN_INT64(test_sql_i64(6, fcinfo, PG_GETARG_OID(0), 0, 0)); }
Datum sift_test_tbl_hot_probes(PG_FUNCTION_ARGS) {
	int64 v = sift_tomb_hot_probes;
	if (PG_GETARG_BOOL(0))
		sift_tomb_hot_probes = 0;
	PG_RETURN_INT64(v);
}
Datum sift_test_tbl_ovf_piece(PG_FUNCTION_ARGS) { PG_RETURN_INT32((int32) test_sql_i64(7, fcinfo, InvalidOid, PG_GETARG_INT32(0), PG_GETARG_INT32(1))); }
#endif
void sift_table_pg_record(XLogReaderState *record, uint8 *info, const char **data, uint32 *len) {
	*info = XLogRecGetInfo(record);
	*data = XLogRecGetData(record);
	*len = XLogRecGetDataLen(record);
}
XLogReaderState * sift_table_pg_buffer_record(XLogRecordBuffer *buf) { return buf->record; }
SiftStatus sift_table_pg_lock_index_heap(RangeVar *rangevar, LOCKMODE in_mode, LOCKMODE in_mode2, Oid *out_value, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		IndexHeapLock hl = {.lock = in_mode};
		*out_value = RangeVarGetRelidExtended(rangevar, in_mode2, RVR_MISSING_OK, lock_idx_heap_cb, &hl);
	); }
SiftStatus sift_table_pg_delete_policy(const char *in_str, const char *in_str2, Oid in_oid, SiftErrBuf *err) { SIFT_LEAF_TRY(
		Oid nsp = get_namespace_oid("sift", true),
		    c = OidIsValid(nsp) ? get_relname_relid(in_str, nsp) : InvalidOid;
		if (OidIsValid(c)) {
			Oid tp = OIDOID;
			Datum vl = ObjectIdGetDatum(in_oid);
			sift_owner_sql(
			    c, &(SiftOwnerSql){
			           .sql = psprintf("DELETE FROM sift.%s WHERE %s::pg_catalog.oid = $1", in_str, in_str2),
			           .nargs = 1,
			           .types = &tp,
			           .values = &vl,
			           .expect = SPI_OK_DELETE});
		}
	); }
SiftStatus sift_table_pg_read_policies(const char *in_str, RebindPushCb rebindpushcb, void *in_arg, SiftErrBuf *err) { SIFT_LEAF_TRY(
		Oid nsp = get_namespace_oid("sift", true),
		    c = OidIsValid(nsp) ? get_relname_relid(in_str, nsp) : InvalidOid;
		if (OidIsValid(c)) {
			RebindEmitArg ea = {rebindpushcb, in_arg};
			sift_owner_sql(c, &(SiftOwnerSql){.sql = "SELECT relid::pg_catalog.oid FROM sift.tier_policies",
			                                  .read_only = true,
			                                  .expect = SPI_OK_SELECT,
			                                  .rows = read_rebuilt_spi,
			                                  .out = &ea});
		}
	); }
SiftStatus sift_table_pg_rebind_policy(const char *in_str, Oid in_oid, Oid in_oid2, SiftErrBuf *err) { SIFT_LEAF_TRY(
		Oid nsp = get_namespace_oid("sift", true),
		    c = OidIsValid(nsp) ? get_relname_relid(in_str, nsp) : InvalidOid;
		if (OidIsValid(c)) {
			Oid tp[] = {OIDOID, OIDOID};
			Datum vl[] = {ObjectIdGetDatum(in_oid), ObjectIdGetDatum(in_oid2)};
			sift_owner_sql(
			    c, &(SiftOwnerSql){
			           .sql = "UPDATE sift.tier_policies SET relid = $2 WHERE relid::pg_catalog.oid = $1",
			           .nargs = 2,
			           .types = tp,
			           .values = vl,
			           .expect = SPI_OK_UPDATE});
		}
	); }
SiftStatus sift_table_pg_publication(Relation in_relation, bool *out_ok, bool *out_published, uint64 *out_xid, SiftErrBuf *err) { SIFT_LEAF_TRY(
		Relation rel = in_relation;
		bool lp = XLogLogicalInfoActive() && RelationIsPermanent(rel), pub = false;
		if (lp) {
			PublicationDesc pd;
			RelationBuildPublicationDesc(rel, &pd);
			pub = pd.pubactions.pubinsert || pd.pubactions.pubupdate || pd.pubactions.pubdelete;
		}
		*out_published = pub;
		*out_xid = U64FromFullTransactionId(GetTopFullTransactionIdIfAny());
		*out_ok = lp;
	); }
SiftStatus sift_table_pg_slot_decodes(bool *out_value, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		bool found = false;
		ReplicationSlot *slots = (ReplicationSlot *)((char *)ReplicationSlotCtl +
		                                             offsetof(ReplicationSlotCtlData, replication_slots));
		LWLockAcquire(ReplicationSlotControlLock, LW_SHARED);
		for (int i = 0; i < max_replication_slots && !found; i++) {
			SpinLockAcquire(&slots[i].mutex);
			found = slots[i].in_use && SlotIsLogical(&slots[i]) && slots[i].data.database == MyDatabaseId &&
			        strcmp(NameStr(slots[i].data.plugin), "pgoutput") != 0;
			SpinLockRelease(&slots[i].mutex);
		}
		LWLockRelease(ReplicationSlotControlLock);
		*out_value = found;
	); }
SiftStatus sift_table_pg_log_change(Relation in_relation, MinimalTuple minimaltuple, HeapTuple in_tuple, uint8 in_flags, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		HeapTuple nt = minimaltuple != NULL ? heap_tuple_from_minimal_tuple(minimaltuple) : NULL,
		          key = in_tuple;
		SiftTblChange hdr = {.rlocator = (in_relation)->rd_locator,
		                     .newlen = nt ? nt->t_len : 0,
		                     .oldlen = key ? key->t_len : 0};
		XLogBeginInsert();
		XLogRegisterData((char *)&hdr, sizeof(hdr));
		if (nt)
			XLogRegisterData((char *)nt->t_data, nt->t_len);
		if (key)
			XLogRegisterData((char *)key->t_data, key->t_len);
		XLogSetRecordFlags(XLOG_INCLUDE_ORIGIN);
		XLogInsert(SIFT_TBL_RMGR_ID, in_flags);
		if (nt)
			heap_freetuple(nt);
	); }
SiftStatus sift_table_pg_enqueue_change(LogicalDecodingContext *logicaldecodingcontext, XLogRecordBuffer *xlogrecordbuffer, int in_number, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		LogicalDecodingContext *ctx = logicaldecodingcontext;
		XLogRecordBuffer *buf = xlogrecordbuffer;
		XLogReaderState *r = buf->record;
		TransactionId xid = XLogRecGetXid(r);
		const SiftTblChange *hdr = (const SiftTblChange *)XLogRecGetData(r);
		const char *rows = (const char *)(hdr + 1);
		ReorderBufferProcessXid(ctx->reorder, xid, buf->origptr);
		if (SnapBuildCurrentState(ctx->snapshot_builder) >= SNAPBUILD_FULL_SNAPSHOT &&
		    SnapBuildProcessChange(ctx->snapshot_builder, xid, buf->origptr) && !ctx->fast_forward &&
		    hdr->rlocator.dbOid == ctx->slot->data.database &&
		    !filter_by_origin_cb_wrapper(ctx, XLogRecGetOrigin(r))) {
			ReorderBufferChange *ch = ReorderBufferAllocChange(ctx->reorder);
			ch->action = in_number == 0   ? REORDER_BUFFER_CHANGE_INSERT
			             : in_number == 1 ? REORDER_BUFFER_CHANGE_UPDATE
			                              : REORDER_BUFFER_CHANGE_DELETE;
			ch->origin_id = XLogRecGetOrigin(r);
			ch->data.tp.rlocator = hdr->rlocator;
			ch->data.tp.clear_toast_afterwards = true;
			for (int w = 0; w < 2; w++) {
				uint32 l = w == 0 ? hdr->newlen : hdr->oldlen;
				if (l > 0) {
					HeapTuple t = ReorderBufferAllocTupleBuf(ctx->reorder, l);
					t->t_len = l;
					t->t_tableOid = InvalidOid;
					ItemPointerSetInvalid(&t->t_self);
					memcpy(t->t_data, w == 0 ? rows : rows + hdr->newlen, l);
					*(w == 0 ? &ch->data.tp.newtuple : &ch->data.tp.oldtuple) = t;
				}
			}
			ReorderBufferQueueChange(ctx->reorder, xid, buf->origptr, ch, false);
		}
	); }
SiftStatus sift_table_pg_damaged_change(XLogRecordBuffer *xlogrecordbuffer, uint32 in_number, SiftErrBuf *err) { SIFT_LEAF_TRY(
		SIFT_DAMAGE_OTHER_DATA(
		    errmsg("the sift_table change at %X/%X holds %u bytes, fewer than the rows it names",
			       LSN_FORMAT_ARGS((xlogrecordbuffer)->origptr), in_number));
	); }
SiftStatus sift_table_pg_validation_build(BuildSnapshot **out_build, MemoryContext *out_context, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		MemoryContext cx;
		BuildSnapshot *b;
		if (val_builds_cx == NULL || MemoryContextGetParent(val_builds_cx) != ActivePortal->portalContext) {
			MemoryContextCallback *cl;
			val_builds_cx = AllocSetContextCreate(ActivePortal->portalContext, "sift validation builds",
			                                      ALLOCSET_SMALL_SIZES);
			cl = MemoryContextAlloc(val_builds_cx, sizeof(*cl));
			*cl = (MemoryContextCallback){.func = val_forget_cx, .arg = val_builds_cx};
			MemoryContextRegisterResetCallback(val_builds_cx, cl);
		}
		cx = AllocSetContextCreate(val_builds_cx, "sift validation build", ALLOCSET_SMALL_SIZES);
		b = MemoryContextAllocZero(cx, sizeof(*b));
		b->cx = cx;
		b->cleanup = (MemoryContextCallback){.func = sift_tbl_val_forget_cb, .arg = b};
		MemoryContextRegisterResetCallback(cx, &b->cleanup);
		*out_build = b;
		*out_context = cx;
	); }
SiftStatus sift_table_pg_validation_begin(Relation in_relation, SiftErrBuf *err) { SIFT_LEAF_TRY(
		Relation heap = in_relation;
		RelationIncrementReferenceCount(heap);
		ResourceOwnerEnlarge(CurrentResourceOwner);
		ResourceOwnerRemember(CurrentResourceOwner, PointerGetDatum(heap), &validation_resource);
		validation_am = *heap->rd_tableam;
		validation_am.index_validate_scan = sift_tbl_val_validate_scan;
		heap->rd_tableam = &validation_am;
	); }
SiftStatus sift_table_pg_validation_end(Relation in_relation, BuildSnapshot *buildsnapshot, Snapshot *out_snapshot, SiftErrBuf *err) { SIFT_LEAF_TRY(
		Relation heap = in_relation;
		restore_heapam(PointerGetDatum(heap));
		ResourceOwnerForget(CurrentResourceOwner, PointerGetDatum(heap), &validation_resource);
		RelationDecrementReferenceCount(heap);
		*out_snapshot = (buildsnapshot)->snapshot;
	); }
SiftStatus sift_table_pg_drop_session(Relation in_relation, DropIndexSession *dropindexsession, List *in_list, Oid in_oid, SiftErrBuf *err) { SIFT_LEAF_TRY(
		DropIndexSession *sess = dropindexsession;
		MemoryContext old = MemoryContextSwitchTo(MessageContext);
		sess->changed = copyObject(in_list);
		MemoryContextSwitchTo(old);
		sess->heap = (in_relation)->rd_lockInfo.lockRelId;
		sess->index = (LockRelId){.dbId = sess->heap.dbId, .relId = in_oid};
	); }
SiftStatus sift_table_pg_collect_addresses(const char *in_str, OidPushCb oidpushcb, void *in_arg, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		Oid tp = TEXTOID;
		Datum val = CStringGetTextDatum(in_str);
		OidPushCb cb = oidpushcb;
		SPI_connect();
		SIFT_INVARIANT(
		    SPI_execute_with_args("SELECT objid FROM pg_catalog.pg_event_trigger_ddl_commands() WHERE " "classid = 'pg_catalog.pg_class'::pg_catalog.regclass AND command_tag = $1", 1, &tp, &val, NULL, true, 0) == SPI_OK_SELECT,
		    "collect index DDL addresses");
		for (uint64 i = 0; i < SPI_processed; i++) {
			bool nl;
			cb(in_arg, DatumGetObjectId(SPI_getbinval(SPI_tuptable->vals[i], SPI_tuptable->tupdesc, 1, &nl)));
		}
		SPI_finish();
	); }
SiftStatus sift_table_pg_utility_next(PlannedStmt *plannedstmt, const char *in_str, ParamListInfo paramlistinfo,
                           QueryEnvironment *queryenvironment, DestReceiver *destreceiver,
                           QueryCompletion *querycompletion, bool in_bool,
                           ProcessUtilityContext processutilitycontext, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		tbl_utility_next(plannedstmt, in_str, in_bool != 0, processutilitycontext, paramlistinfo,
		                 queryenvironment, destreceiver, querycompletion);
	); }
SiftStatus sift_pg_f1_segment_error(void *ptr, int64 fmt, SiftErrBuf *err) {
	CF_TRY(err,
		   ereport(ERROR, (errcode(ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE),
						   errmsg("index \"%s\" has a segment of column format 1.%d, this build reads 1.%d to 1.%d", RelationGetRelationName((Relation) ptr), (int) fmt, SIFT_COL_FORMAT_MIN_READ, SIFT_COL_FORMAT_MAX_READ),
						   errhint((int) fmt > SIFT_COL_FORMAT_MAX_READ
									   ? "Use a newer pg_sift, or REINDEX."
									   : "REINDEX; segments of a pre-release column format are not read."))));
}
SiftStatus sift_pg_f1_dir_copy(void *dir, void **out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = (void *) sift_dir_copy(dir)); }
SiftStatus sift_pg_f1_call_tid_cb(void *fn_ptr, void *arg, uint64 tid, SiftErrBuf *err) { CF_TRY(err, ((void (*)(void *, SiftKey)) fn_ptr)(arg, tid)); }
SiftStatus sift_pg_f1_call_freeze_cb(void *fn_ptr, void *arg, uint64 xmin, uint64 cmin, uint64 *out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = ((SiftColFreezeFn) fn_ptr)(arg, (uint32) xmin, (uint32) cmin)); }
SiftStatus sift_pg_f1_key_to_tid(uint64 key, void *fn_ptr, void *arg, uint64 *out_result, SiftErrBuf *err) {
	CF_TRY(err, ItemPointerData tid;
	*out_result = (sift_key_to_tid(key, &tid), ((SiftCsegDead) fn_ptr)(&tid, arg)));
}
SiftStatus sift_pg_f1_call_found_cb(void *fn_ptr, uint64 value, void *rows, void *at, uint64 nl, void *arg, SiftErrBuf *err) { CF_TRY(err, ((SiftCsegFoundFn) fn_ptr)((uint32) value, rows, at, (uint32) nl, arg)); }
void sift_pg_f1_attname(void *ptr, int64 attno, void **out_result) { *out_result = (void *) NameStr(TupleDescAttr(RelationGetDescr((Relation) ptr), (int) attno - 1)->attname); }
void sift_pg_f1_attno(void *ptr, void *ptr2, uint64 *out_result) { *out_result = (uint64) (int64) (((const SiftColDef *) ptr)->path[0] != '\0' ? 0 : ((Relation) ptr2)->rd_index->indkey.values[((const SiftColDef *) ptr)->attno - 1]); }
void sift_pg_f1_atttypid(void *ptr, int64 attno, uint64 *out_result) { *out_result = TupleDescAttr(RelationGetDescr((Relation) ptr), (int) attno - 1)->atttypid; }
void sift_pg_f1_index_options(void *ptr, uint64 *out_result, bool *out_flag, bool *out_flag2, bool *out_flag3, bool *out_flag4, int64 *out_num) {
	Relation	idx = ptr;
	*out_flag = sift_col_options_key_order_auto(idx), *out_flag2 = sift_col_options_key_cut_auto(idx);
	*out_flag3 = sift_col_options(idx)->dict_lookup == SIFT_COL_DICT_AUTO;
	*out_result = (*out_flag4 = sift_col_row_key_on(idx), *out_num = sift_col_options(idx)->array_lengths, sift_scope_specs(idx) != NULL);
}
void sift_pg_f1_index_attribute(void *ptr, int64 position, uint64 *out_result, int64 *out_position, int64 *out_num, bool *out_flag, void **out_ptr, uint64 *out_value, int64 *out_num2, int64 *out_num3) {
	*out_ptr = ptr;
	*out_position = position;
	Relation	idx = *out_ptr;
	Form_pg_attribute a = TupleDescAttr(RelationGetDescr(idx), (int) *out_position);
	*out_result =
		(*out_position = idx->rd_index->indkey.values[*out_position], *out_num = a->attlen, *out_flag = a->attbyval,
		 *out_ptr = (void *) NameStr(a->attname), *out_value = idx->rd_index->indrelid,
		 *out_num2 = idx->rd_index->indnatts, *out_num3 = IndexRelationGetNumberOfKeyAttributes(idx), a->atttypid);
}
void sift_pg_f1_scope_time_leaf(void *ptr, int64 scope, uint64 *out_result, int64 *out_num) {
	*out_result = (*out_num = ((const SiftColRel *) ptr)->scope_leaf[scope],
				   (uint64) (int64) sift_scope_time_leaf(((const SiftColRel *) ptr)->schema->cols,
														 ((const SiftColRel *) ptr)->schema->ncols));
}
void sift_pg_f1_xmin(void *snap, uint64 *out_result) { *out_result = ((Snapshot) snap)->xmin; }
void sift_pg_f1_meta_floor_get(void *ptr, void *meta, int64 scope, void **out_result) {
	*out_result = (void *) memcpy(ptr, &((const SiftMetaPageData *) meta)->scope_floor[scope * SIFT_SCOPE_JOURNALS],
								  SIFT_SCOPE_JOURNALS * sizeof(SiftConnStamp));
}
void sift_pg_f1_meta_floor_set(void *meta, int64 scope, void *stamp) {
	SiftMetaPageData *m = meta;
	if (memcmp(&m->scope_floor[scope * SIFT_SCOPE_JOURNALS], stamp, SIFT_SCOPE_JOURNALS * sizeof(SiftConnStamp)) != 0)
	m->scope_paid[scope] = 0;
	memcpy(&m->scope_floor[scope * SIFT_SCOPE_JOURNALS], stamp, SIFT_SCOPE_JOURNALS * sizeof(SiftConnStamp));
}
void sift_pg_f1_zone_range(void *mn, void *mx, uint64 value, int64 lo, int64 hi, void *ptr) { sift_colk->zone_range(mn, mx, (uint32) value, lo, hi, ptr); }
void sift_pg_f1_zone_notnull(void *nnull, void *nvals, uint64 value, void *keep) { sift_colk->zone_notnull(nnull, nvals, (uint32) value, keep); }
void sift_pg_f1_zone_set(void *set, uint64 value, void *fold, void *keep) { sift_colk->zone_set(set, (uint32) value, fold, keep); }
void sift_pg_f1_rd_locator(void *seg, uint64 *out_result, uint64 *out_value) { *out_result = (*out_value = ((const SiftColSegment *) seg)->index->rd_locator.relNumber, ((const SiftColSegment *) seg)->index->rd_locator.dbOid); }
void sift_pg_f1_unit(void *ptr, uint64 value, void **out_result) {
	const SiftColSegment *seg = ptr;
	const SiftColDvUnit *dv = seg->dv ? seg->dv->unit(seg->dv, seg, (uint32) value) : NULL;
	*out_result = (void *) (dv ? dv->bits : NULL);
}
void sift_pg_f1_pg_prng_seed(void *state, uint64 seed) { pg_prng_seed((pg_prng_state *) state, seed); }
void sift_pg_f1_pg_prng_uint64_range(void *state, uint64 lo, uint64 hi, uint64 *out_result) { *out_result = pg_prng_uint64_range((pg_prng_state *) state, lo, hi); }
