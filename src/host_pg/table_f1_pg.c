/*
 * host_pg/table_f1_pg.c - Thin PostgreSQL TableAmRoutine, ProcessUtility_hook,
 * RMGR 152/128, SQL trampolines, and flat SIFT_HOST_TRY PG leaf primitives for
 * common table AM/opts/row/utility orchestration in Rust (`r3_tbl2_ffi`).
 */
#include "postgres.h"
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
#include "col/api/rel.h"
#include "col/pg.h"
#include "core/catalog.h"
#include "core/catname.h"
#include "core/damage.h"
#include "core/derived.h"
#include "core/inspect.h"
#include "core/maint/vacuum.h"
#include "core/meta_peek.h"
#include "core/owner_sql.h"
#include "core/restrict.h"
#include "core/xid_cache.h"
#include "host_pg/ffi_pg.h"
#include "table/dispatch.h"
#include "table/f1/table.h"
#include "table/fetch_price.h"
#include "table/options_int.h"
#include "table/rmgr_id.h"
#include "table/utility/build.h"
#include "nodes/pg_list.h"
#include "table/utility/validate.h"
#include "table/wal.h"

typedef struct SiftTblLeafArgs {
	void *p[8];
	uint64 u[6];
	int64 i[4];
} SiftTblLeafArgs;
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
extern SiftStatus sift_tbl_leaf_f1_op(uint32 op, SiftTblLeafArgs *a, SiftErrBuf *err);
extern const SiftTableFormatOps *sift_tbl_new_file_ops(Relation rel);
extern void sift_tbl_wal_set_active(bool active);
extern const char *sift_tbl_wal_rm_identify(uint8 info);
extern void sift_tbl_wal_rm_desc(StringInfo buf, XLogReaderState *record);
extern void sift_tbl_wal_rm_decode(LogicalDecodingContext *ctx, XLogRecordBuffer *buf);
extern HeapTuple sift_tbl_paths_trg_rs(FunctionCallInfo fcinfo);
extern void sift_tbl_set_option_rs(Oid relid, const char *name, const char *val);
extern void sift_tbl_reset_option_rs(Oid relid, const char *name);
extern text *sift_tbl_opt_stored_rs(Oid relid, const char *name, bool effective);
extern Oid sift_tblref_in_rs(const char *input, Node *context, bool *is_null);
extern HeapTuple sift_table_option_values_trg_rs(FunctionCallInfo fcinfo);
extern void sift_table_options_rs(FunctionCallInfo fcinfo, Oid relid);
extern double sift_rs_tbl_clamp_row_est(double nrows);
extern int sift_rs_row_pack_set_policy(int pct);
extern void sift_rs_row_pack_get_stats(bool reset, uint64_t *blocks, uint64_t *rows, uint64_t *ext);
extern void sift_tbl_derived_ddl_entry(FunctionCallInfo fcinfo);
extern void sift_tbl_utility_run_entry(PlannedStmt *ps, Node *parse, const char *q, bool ro, int cx, ParamListInfo p, QueryEnvironment *e, DestReceiver *d, QueryCompletion *qc);
extern void sift_tbl_prepare_drop_indexes_rs(const DropStmt *stmt, void *sess);
extern void sift_tbl_wake_oids(const Oid *oids, int n);
extern void sift_tbl_wake_reindexed_cb(int event);
extern void sift_tbl_val_forget_cb(void *handle);
extern void sift_tbl_val_validate_scan(Relation heap, Relation index, IndexInfo *info, Snapshot snapshot, ValidateIndexState *state);
#ifdef SIFT_TESTING
extern char *sift_test_f2_row_pack_parts_rs(Oid relid);
#endif
extern SiftStatus sift_tbl_leaf_op(uint32 op, SiftTblLeafArgs *a, SiftErrBuf *err);
extern uint64 sift_tbl_leaf_q(uint32 op, const void *p0, const void *p1, int64 i0);
extern const char *sift_pg_tbl_rel_name(Relation rel);
extern Datum *sift_rs_tbl_slot_values(TupleDesc desc, TupleTableSlot *slot);
extern void sift_rs_tbl_slot_values_free(TupleDesc desc, TupleTableSlot *slot, Datum *values);
extern void sift_rs_tbl_drop_restore(Oid heap_oid, Oid idx_oid, List *changed);

static const TableAmRoutine sift_tbl_methods;
static ProcessUtility_hook_type prev_utility;
static MemoryContext val_builds_cx;
static TableAmRoutine validation_am;

const SiftTableFormatOps *sift_tbl_ops(Relation rel) { return rel->rd_amcache != NULL ? ((SiftTblRelHeader *) rel->rd_amcache)->ops : sift_tbl_ops_of_major(sift_meta_resolve_major(rel)); }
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
static TM_Result t_upd(Relation r, ItemPointer t, TupleTableSlot *sl, CommandId c, uint32 o, Snapshot s, Snapshot cc, bool w, TM_FailureData *f, LockTupleMode *lm, TU_UpdateIndexes *ui) { return R_TAM(r)->tuple_update(r, t, sl, c, o, s, cc, w, f, lm, ui); }
#else
static TM_Result t_del(Relation r, ItemPointer t, CommandId c, Snapshot s, Snapshot cc, bool w, TM_FailureData *f, bool cp) { return R_TAM(r)->tuple_delete(r, t, c, s, cc, w, f, cp); }
static TM_Result t_upd(Relation r, ItemPointer t, TupleTableSlot *sl, CommandId c, Snapshot s, Snapshot cc, bool w, TM_FailureData *f, LockTupleMode *lm, TU_UpdateIndexes *ui) { return R_TAM(r)->tuple_update(r, t, sl, c, s, cc, w, f, lm, ui); }
#endif
static TM_Result t_lock(Relation r, ItemPointer t, Snapshot s, TupleTableSlot *sl, CommandId c, LockTupleMode m, LockWaitPolicy wp, uint8 fl, TM_FailureData *f) { return R_TAM(r)->tuple_lock(r, t, s, sl, c, m, wp, fl, f); }
static void t_fin_bulk(Relation r, SiftTamOptions o) { R_TAM(r)->finish_bulk_insert(r, o); }
static void t_set_new_fl(Relation r, const RelFileLocator *n, char p, TransactionId *fx, MultiXactId *mm) { sift_tbl_new_file_ops(r)->tam->relation_set_new_filelocator(r, n, p, fx, mm); }
static void t_trunc(Relation r) { R_TAM(r)->relation_nontransactional_truncate(r); }
static void t_copy(Relation r, const RelFileLocator *n) { R_TAM(r)->relation_copy_data(r, n); }
static void t_cluster(Relation o, Relation n, Relation oi, bool us, TransactionId ox, SIFT_TAM_CLUSTER_SNAPSHOT TransactionId *xc, MultiXactId *mc, double *nt, double *tv, double *trd) { R_TAM(n)->relation_copy_for_cluster(o, n, oi, us, ox, SIFT_TAM_CLUSTER_SNAPSHOT_ARG xc, mc, nt, tv, trd); }
static void t_vac(Relation r, SIFT_TAM_VACUUM_PARAMS, BufferAccessStrategy bs) { R_TAM(r)->relation_vacuum(r, params, bs); }
static bool t_ana_blk(TableScanDesc s, ReadStream *rs) { return S_TAM(s)->scan_analyze_next_block(s, rs); }
static bool t_ana_tup(TableScanDesc s, SIFT_TAM_ANALYZE_XMIN double *lr, double *dr, TupleTableSlot *sl) { return S_TAM(s)->scan_analyze_next_tuple(s, SIFT_TAM_ANALYZE_XMIN_ARG lr, dr, sl); }
static double t_idx_build(Relation t, Relation i, struct IndexInfo *ii, bool as, bool av, bool pr, BlockNumber sb, BlockNumber nb, IndexBuildCallback cb, void *cs, TableScanDesc s) { return R_TAM(t)->index_build_range_scan(t, i, ii, as, av, pr, sb, nb, cb, cs, s); }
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
	if (op == 7 || op == 8) {
		XLogReaderState *r = op == 7 ? (XLogReaderState *) p0 : ((XLogRecordBuffer *) p0)->record;
		SiftTblLeafArgs *a = (SiftTblLeafArgs *) p1;
		a->u[0] = XLogRecGetInfo(r);
		a->p[0] = (void *) XLogRecGetData(r);
		a->u[1] = XLogRecGetDataLen(r);
	} else if (op == 24) {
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
		return sub == 0 ? (uint64) (int64) sift_xid_dirty_status(arg) : sub == 1 ? (uint64) (int64) sift_xid_mvcc_status(arg, (Snapshot) p0, p1 != NULL) : sub == 2 ? (uint64) sift_xid_mvcc_visible((SiftXidStatus) (uintptr_t) p1, arg, (Snapshot) p0) : (uint64) sift_xid_self_visible(arg);
	} else if (op == 216)
		SIFT_INVARIANT(false, "%s", (const char *) p0);
	return 0;
}

static uint64 leaf_pg_syscat(SiftTblLeafArgs *a) {
	Oid u0 = (Oid) a->u[0];
	switch (a->i[0]) {
		case 0: return (uint64) get_rel_namespace(u0);
		case 1: return (uint64) (uint8) get_rel_relkind(u0);
		case 2: return (uint64) get_rel_relam(u0);
		case 3: return (uint64) IndexGetRelation(u0, true);
		case 4: return (uint64) IndexGetRelation(u0, false);
		case 5: return (uint64) has_subclass(u0);
		case 6: return (uint64) sift_relid_is_sift_table(u0);
		case 7: return (uint64) sift_relid_relam(u0);
		case 8: return (uint64) get_namespace_oid((const char *) a->p[0], true);
		case 9: return (uint64) get_relname_relid((const char *) a->p[0], u0);
		case 10: return (uint64) get_table_am_oid((const char *) a->p[0], true);
		case 11: return (uint64) get_index_am_oid((const char *) a->p[0], true);
		case 12: return (uint64) SearchSysCacheExists1(RELOID, ObjectIdGetDatum(u0));
		case 13: return (uint64) sift_catalog()->col_am;
		case 14: return (uint64) sift_catalog()->scope_am;
		case 15: return (uint64) object_ownercheck((Oid) a->u[1], u0, a->u[2] ? (Oid) a->u[2] : GetUserId());
		case 16: return (uint64) (int64) get_attnum(u0, (const char *) a->p[0]);
		case 17: return (uint64) (uintptr_t) RelationGetIndexList((Relation) a->p[0]);
		case 18: return (uint64) sift_rel_must_exist(u0);
		case 20: return (uint64) sift_meta_peek_format((Relation) a->p[0]).status;
		case 21: return (uint64) pg_class_aclmask(u0, GetUserId(), (AclMode) a->u[1], ACLMASK_ANY);
		case 22: return (uint64) (uintptr_t) sift_tbl_ops((Relation) a->p[0]);
		case 24: return (uint64) (uintptr_t) find_all_inheritors(u0, (LOCKMODE) a->i[1], NULL);
		case 25: return (uint64) (uintptr_t) find_inheritance_children(u0, (LOCKMODE) a->i[1]);
		case 26: return (uint64) (uintptr_t) lappend((List *) a->p[0], a->p[1]);
		case 27: return (uint64) (uintptr_t) lappend_oid((List *) a->p[0], u0);
		case 29: return (uint64) RangeVarGetRelid((RangeVar *) a->p[0], NoLock, true);
		case 30: return (uint64) RangeVarGetRelidExtended((RangeVar *) a->p[0], (LOCKMODE) a->i[1], RVR_MISSING_OK, RangeVarCallbackOwnsRelation, NULL);
		case 31: {
			IndexHeapLock hl = {.lock = (LOCKMODE) a->i[1]};
			return (uint64) RangeVarGetRelidExtended((RangeVar *) a->p[0], (LOCKMODE) a->i[2], RVR_MISSING_OK, lock_idx_heap_cb, &hl);
		}
		case 32: return (uint64) (uintptr_t) makeRangeVarFromNameList((List *) a->p[0]);
		case 33: return (uint64) (uintptr_t) stringToQualifiedNameList((const char *) a->p[0], (Node *) a->p[1]);
		case 34: return (uint64) (uintptr_t) sift_tbl_open_verifiable(u0);
		case 35: return (uint64) (uintptr_t) relation_open(u0, (LOCKMODE) a->i[1]);
		case 36: return (uint64) (uintptr_t) table_open(u0, (LOCKMODE) a->i[1]);
		case 37: return (uint64) (uintptr_t) index_open(u0, (LOCKMODE) a->i[1]);
		case 38: return (uint64) (uintptr_t) try_table_open(u0, (LOCKMODE) a->i[1]);
		case 39: return (uint64) (uintptr_t) try_index_open(u0, (LOCKMODE) a->i[1]);
		default:
			if (a->i[0] == 23)
				LockRelationOid(u0, (LOCKMODE) a->i[1]);
			else if (a->i[0] == 28)
				CommandCounterIncrement();
			else if (a->i[0] == 40)
				relation_close((Relation) a->p[0], (LOCKMODE) a->i[1]);
			else if (a->i[0] == 41)
				table_close((Relation) a->p[0], (LOCKMODE) a->i[1]);
			else if (a->i[0] == 42)
				index_close((Relation) a->p[0], (LOCKMODE) a->i[1]);
			else if (a->i[0] == 43)
				return (uint64) sift_db_has_extension();
			return 0;
	}
}

static uint64 leaf_pg_derived(SiftTblLeafArgs *a) {
	int64 s = a->i[0];
	if (s == 0)
		return (uint64) (uintptr_t) sift_derived_drop_bases((Relation) a->p[0], (List *) a->p[1], a->u[0] != 0 && ((Relation) a->p[0])->rd_rel->relpersistence != RELPERSISTENCE_TEMP);
	if (s == 1)
		sift_derived_request_for_base_part((Relation) a->p[0], SIFT_BASE_COMPRESSED | SIFT_BASE_REBUILT, 0);
	else if (s == 2)
		return (uint64) (((Relation) a->p[0])->rd_index->indisvalid && sift_derived_wants_restart((Relation) a->p[0]));
	else if (s == 3)
		sift_derived_request((Relation) a->p[0]);
	else if (s == 4 && ((Relation) a->p[0])->rd_index->indisvalid && sift_am_oid_is_derived(((Relation) a->p[0])->rd_rel->relam))
		sift_derived_refresh_now((Relation) a->p[1], (Relation) a->p[0]);
	else if (s == 5)
		sift_derived_alter_options((Relation) a->p[0], (Relation) a->p[1], (a->u[0] & 1) != 0, (a->u[0] & 2) != 0);
	else if (s == 6)
		sift_derived_localize_base((Relation) a->p[0]);
	else if (s == 7) {
		check_stack_depth();
		EventTriggerAlterTableStart((Node *) a->p[0]);
		EventTriggerAlterTableRelid((Oid) a->u[0]);
		sift_derived_set_options((Relation) a->p[1], (List *) a->p[2]);
		foreach_node(AlterTableCmd, c, (List *) a->p[2])
			EventTriggerCollectAlterTableSubcmd((Node *) c, InvalidObjectAddress);
		EventTriggerAlterTableEnd();
		return (uint64) (((Relation) a->p[1])->rd_rel->relkind == RELKIND_PARTITIONED_INDEX);
	} else if (s == 8)
		sift_derived_sync_parent_depend((Relation) a->p[0]);
	else if (s == 9)
		sift_derived_renamed_base((Relation) a->p[0], (Oid) a->u[0]);
	else if (s == 10)
		sift_derived_sync_index_partitions((Oid) a->u[0]);
	else if (s == 11)
		sift_derived_partition_ddl((Node *) a->p[0]);
	else if (s == 13)
		sift_list_lookup_check_type((Oid) a->u[0], (const char *) a->p[0]);
	else if (s == 18) {
		sift_col_validate_compression((const char *) a->p[0]);
		return 1;
	}
	return 0;
}

static uint64 leaf_pg_ast(SiftTblLeafArgs *a) {
	Node *n = (Node *) a->p[0];
	int64 s = a->i[0];
	if (s == 3) {
		DefElem *o = (DefElem *) n;
		a->p[0] = o->defname;
		a->p[1] = o->arg ? defGetString(o) : NULL;
		return sift_maintenance_option(o->defname);
	}
	if (s == 11) {
		AlterTableStmt *as = makeNode(AlterTableStmt);
		*as = *castNode(AlterTableStmt, n);
		as->cmds = (List *) a->p[1];
		return (uint64) (uintptr_t) as;
	}
	if (s == 13)
		return (uint64) defGetBoolean((DefElem *) n);
	if (s == 14)
		return (uint64) (int64) defGetInt32((DefElem *) n);
	if (s == 16) {
		EventTriggerData *ev = CALLED_AS_EVENT_TRIGGER((FunctionCallInfo) a->p[0]) ? (EventTriggerData *) ((FunctionCallInfo) a->p[0])->context : NULL;
		a->p[0] = ev ? ev->parsetree : NULL;
		a->p[1] = ev ? (void *) ev->event : NULL;
		return ev != NULL;
	}
	if (s == 17)
		return (uint64) AlterTableGetLockLevel(((AlterTableStmt *) n)->cmds);
	return 0;
}

static uint64 leaf_op_common(uint32 op, SiftTblLeafArgs *a) {
	if (op == 4)
		return leaf_pg_syscat(a);
	if (op == 5)
		return leaf_pg_derived(a);
	if (op == 6)
		return leaf_pg_ast(a);
	if (op == 1) {
		Oid nsp = get_namespace_oid("sift", true), c = OidIsValid(nsp) ? get_relname_relid((const char *) a->p[0], nsp) : InvalidOid;
		if (!OidIsValid(c))
			return 0;
		if (a->i[0] == 1) {
			RebindEmitArg ea = {(RebindPushCb) a->p[1], a->p[2]};
			sift_owner_sql(c, &(SiftOwnerSql) {.sql = "SELECT relid::pg_catalog.oid FROM sift.tier_policies", .read_only = true, .expect = SPI_OK_SELECT, .rows = read_rebuilt_spi, .out = &ea});
		} else {
			Oid tp[] = {OIDOID, OIDOID};
			Datum vl[] = {ObjectIdGetDatum((Oid) a->u[0]), ObjectIdGetDatum((Oid) a->u[1])};
			sift_owner_sql(c, &(SiftOwnerSql) {.sql = a->i[0] == 0 ? psprintf("DELETE FROM sift.%s WHERE %s::pg_catalog.oid = $1", (const char *) a->p[0], (const char *) a->p[1]) : "UPDATE sift.tier_policies SET relid = $2 WHERE relid::pg_catalog.oid = $1", .nargs = a->i[0] == 0 ? 1 : 2, .types = tp, .values = vl, .expect = a->i[0] == 0 ? SPI_OK_DELETE : SPI_OK_UPDATE});
		}
	} else if (op == 7) {
		const SiftTableFormatOps *ops = (const SiftTableFormatOps *) a->p[0];
		int64 s = a->i[0];
		if (s == 0)
			return ops->option_check_set((Relation) a->p[1], (const char *) a->p[2], (const char *) a->p[3], (const char **) a->p[4]);
		if (s == 1)
			return ops->option_known((const char *) a->p[1]);
		if (s == 2)
			return (uint64) (uintptr_t) ops->option_default((const char *) a->p[1], (const char **) a->p[2]);
		if (s == 3)
			return (uint64) ops->option_names();
		if (s == 4 && ops->paths_changed)
			ops->paths_changed((Relation) a->p[1]);
		else if (s == 5 && ops->dropping)
			ops->dropping((Oid) a->u[0]);
		else if (s == 6)
			ops->check((SiftCheck *) a->p[1], (Relation) a->p[2]);
		else if (s == 7 && ops->ddl_before)
			ops->ddl_before((Relation) a->p[1], castNode(AlterTableStmt, (Node *) a->p[2]));
		else if (s == 8 && ops->ddl_after)
			ops->ddl_after((Relation) a->p[1], (Node *) a->p[2]);
		else if (s == 9)
			return (uint64) (ops->option_known != NULL) | ((uint64) (ops->option_check_set != NULL) << 1);
	} else if (op == 8) {
		if (a->i[0] == 0)
			sift_require_acl((Oid) a->u[0], (AclMode) a->u[1]);
		else if (a->i[0] == 1)
			sift_require_writable((const char *) a->p[0]);
		else if (a->i[0] == 2)
			sift_tbl_require((Relation) a->p[0]);
		else if (a->i[0] == 3)
			sift_tbl_check_publication((Relation) a->p[0]);
		else if (a->i[0] == 4)
			aclcheck_error((AclResult) a->i[1], get_relkind_objtype((char) a->u[1]), a->p[0] ? (const char *) a->p[0] : sift_rel_name((Oid) a->u[0]));
		else if (a->i[0] == 8) {
			Relation cr = table_open(RelationRelationId, AccessShareLock);
			HeapTuple t = SearchSysCache1(RELOID, ObjectIdGetDatum((Oid) a->u[0]));
			if (HeapTupleIsValid(t)) {
				CacheInvalidateHeapTuple(cr, t, NULL);
				ReleaseSysCache(t);
			}
			table_close(cr, AccessShareLock);
		}
	} else if (op == 9) {
		Relation cfg = (Relation) a->p[0];
		List *ix = RelationGetIndexList(cfg);
		Oid idx = ix != NIL ? linitial_oid(ix) : InvalidOid;
		ScanKeyData k;
		list_free(ix);
		SIFT_INVARIANT(a->u[1] != 0 || OidIsValid(idx), "sift.table_option_values has no index");
		ScanKeyInit(&k, 1, BTEqualStrategyNumber, F_OIDEQ, ObjectIdGetDatum((Oid) a->u[0]));
		return (uint64) (uintptr_t) systable_beginscan(cfg, idx, OidIsValid(idx), NULL, 1, &k);
	} else if (op == 10) {
		HeapTuple tup = systable_getnext((SysScanDesc) a->p[1]);
		TupleDesc d = RelationGetDescr((Relation) a->p[0]);
		a->p[0] = tup;
		if (HeapTupleIsValid(tup)) {
			bool nl;
			a->p[1] = TextDatumGetCString(heap_getattr(tup, 2, d, &nl));
			a->p[2] = TextDatumGetCString(heap_getattr(tup, 3, d, &nl));
		}
	} else if (op == 11)
		systable_endscan((SysScanDesc) a->p[0]);
	else if (op == 13)
		sift_cat_delete((Relation) a->p[0], &((HeapTuple) a->p[1])->t_self);
	else if (op == 14) {
		Datum v[3] = {ObjectIdGetDatum((Oid) a->u[0]), CStringGetTextDatum((const char *) a->p[1]), CStringGetTextDatum((const char *) a->p[2])};
		bool nl[3] = {false, false, false};
		sift_cat_insert((Relation) a->p[0], heap_form_tuple(RelationGetDescr((Relation) a->p[0]), v, nl));
	} else if (op == 15) {
		if (a->i[0] == 0) {
			TupleTableSlot *sl = (TupleTableSlot *) a->p[0];
			slot_getallattrs(sl);
			a->p[0] = sl->tts_values;
			a->p[1] = sl->tts_isnull;
			a->p[2] = sl->tts_tupleDescriptor;
			return sl->tts_tupleDescriptor->natts;
		}
		if (a->i[0] == 1)
			return (uint64) PointerGetDatum(detoast_external_attr((struct varlena *) DatumGetPointer((Datum) a->u[0])));
		if (a->i[0] == 3) {
			bool sf = false;
			TupleTableSlot *sl = (TupleTableSlot *) a->p[1];
			if (a->p[2] != NULL) {
				TupleDesc d = RelationGetDescr((Relation) a->p[0]);
				TupleTableSlot *ex = MakeSingleTupleTableSlot(d, &TTSOpsVirtual);
				memcpy(ex->tts_values, a->p[2], d->natts * sizeof(Datum));
				memcpy(ex->tts_isnull, sl->tts_isnull, d->natts * sizeof(bool));
				ExecStoreVirtualTuple(ex);
				a->p[0] = ExecFetchSlotMinimalTuple(ex, &sf);
				ExecDropSingleTupleTableSlot(ex);
			} else
				a->p[0] = ExecFetchSlotMinimalTuple(sl, &sf);
			return sf;
		}
		if (a->i[0] == 4)
			return (uint64) (uintptr_t) heap_form_tuple(a->i[1] ? (TupleDesc) a->p[0] : RelationGetDescr((Relation) a->p[0]), (Datum *) a->p[1], (bool *) a->p[2]);
		if (a->i[0] == 5)
			heap_deform_tuple((HeapTuple) a->p[1], a->i[1] ? (TupleDesc) a->p[0] : RelationGetDescr((Relation) a->p[0]), (Datum *) a->p[2], (bool *) a->p[3]);
		else if (a->i[0] == 9)
			a->p[0] = RelationGetIndexAttrBitmap((Relation) a->p[0], INDEX_ATTR_BITMAP_IDENTITY_KEY);
	} else if (op == 18) {
		TriggerData *td = (TriggerData *) ((FunctionCallInfo) a->p[0])->context;
		TupleDesc d = td->tg_relation->rd_att;
		bool nl, is_upd = TRIGGER_FIRED_BY_UPDATE(td->tg_event);
		Oid old_id, new_id = InvalidOid;
		sift_check_catalog_trigger((FunctionCallInfo) a->p[0], a->i[0] == 0 ? "sift.table_paths_trg" : "sift.table_option_values_trg", a->i[0] == 0 ? "sift.table_paths" : "sift.table_option_values");
		old_id = DatumGetObjectId(heap_getattr(td->tg_trigtuple, 1, d, &nl));
		if (nl)
			old_id = InvalidOid;
		if (is_upd) {
			new_id = DatumGetObjectId(heap_getattr(td->tg_newtuple, 1, d, &nl));
			if (nl)
				new_id = InvalidOid;
		}
		a->u[1] = new_id;
		a->u[2] = is_upd;
		a->p[0] = is_upd ? td->tg_newtuple : td->tg_trigtuple;
		return old_id;
	} else if (op == 19) {
		Relation rel = (Relation) a->p[0];
		bool lp = XLogLogicalInfoActive() && RelationIsPermanent(rel), pub = false;
		if (lp) {
			PublicationDesc pd;
			RelationBuildPublicationDesc(rel, &pd);
			pub = pd.pubactions.pubinsert || pd.pubactions.pubupdate || pd.pubactions.pubdelete;
		}
		a->u[1] = pub;
		a->u[2] = U64FromFullTransactionId(GetTopFullTransactionIdIfAny());
		return lp;
	} else if (op == 20) {
		bool found = false;
		ReplicationSlot *slots = (ReplicationSlot *) ((char *) ReplicationSlotCtl + offsetof(ReplicationSlotCtlData, replication_slots));
		LWLockAcquire(ReplicationSlotControlLock, LW_SHARED);
		for (int i = 0; i < max_replication_slots && !found; i++) {
			SpinLockAcquire(&slots[i].mutex);
			found = slots[i].in_use && SlotIsLogical(&slots[i]) && slots[i].data.database == MyDatabaseId && strcmp(NameStr(slots[i].data.plugin), "pgoutput") != 0;
			SpinLockRelease(&slots[i].mutex);
		}
		LWLockRelease(ReplicationSlotControlLock);
		return found;
	} else if (op == 21) {
		HeapTuple nt = a->p[1] != NULL ? heap_tuple_from_minimal_tuple((MinimalTuple) a->p[1]) : NULL, key = (HeapTuple) a->p[2];
		SiftTblChange hdr = {.rlocator = ((Relation) a->p[0])->rd_locator, .newlen = nt ? nt->t_len : 0, .oldlen = key ? key->t_len : 0};
		XLogBeginInsert();
		XLogRegisterData((char *) &hdr, sizeof(hdr));
		if (nt)
			XLogRegisterData((char *) nt->t_data, nt->t_len);
		if (key)
			XLogRegisterData((char *) key->t_data, key->t_len);
		XLogSetRecordFlags(XLOG_INCLUDE_ORIGIN);
		XLogInsert(SIFT_TBL_RMGR_ID, (uint8) a->u[0]);
		if (nt)
			heap_freetuple(nt);
	} else if (op == 22) {
		LogicalDecodingContext *ctx = (LogicalDecodingContext *) a->p[0];
		XLogRecordBuffer *buf = (XLogRecordBuffer *) a->p[1];
		XLogReaderState *r = buf->record;
		TransactionId xid = XLogRecGetXid(r);
		const SiftTblChange *hdr = (const SiftTblChange *) XLogRecGetData(r);
		const char *rows = (const char *) (hdr + 1);
		ReorderBufferProcessXid(ctx->reorder, xid, buf->origptr);
		if (SnapBuildCurrentState(ctx->snapshot_builder) >= SNAPBUILD_FULL_SNAPSHOT && SnapBuildProcessChange(ctx->snapshot_builder, xid, buf->origptr) && !ctx->fast_forward && hdr->rlocator.dbOid == ctx->slot->data.database && !filter_by_origin_cb_wrapper(ctx, XLogRecGetOrigin(r))) {
			ReorderBufferChange *ch = ReorderBufferAllocChange(ctx->reorder);
			ch->action = a->i[0] == 0 ? REORDER_BUFFER_CHANGE_INSERT : a->i[0] == 1 ? REORDER_BUFFER_CHANGE_UPDATE : REORDER_BUFFER_CHANGE_DELETE;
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
	} else if (op == 23)
		SIFT_DAMAGE_OTHER_DATA(errmsg("the sift_table change at %X/%X holds %u bytes, fewer than the rows it names", LSN_FORMAT_ARGS(((XLogRecordBuffer *) a->p[0])->origptr), (uint32) a->u[0]));
	else if (op == 30) {
		int x = 0;
		const char *hm = NULL;
		int fl = a->i[1] == 1 ? GUC_UNIT_KB : a->i[1] == 2 ? GUC_UNIT_MB : 0;
		bool ok = parse_int((const char *) a->p[0], &x, fl, &hm);
		a->i[0] = x;
		a->p[1] = (void *) hm;
		return ok;
	} else if (op == 31)
		return (uint64) PointerGetDatum(construct_array_builtin((Datum *) a->p[0], (int) a->i[0], TEXTOID));
	else if (op == 32)
		return (uint64) CStringGetTextDatum((const char *) a->p[0]);
	else if (op == 33) {
		Relation rel = (Relation) a->p[0];
		list_free(RelationGetIndexList(rel));
		a->i[0] = 0;
		if (OidIsValid(rel->rd_pkindex)) {
			Relation idx = index_open(rel->rd_pkindex, AccessShareLock);
			a->i[0] = idx->rd_index->indkey.values[0];
			index_close(idx, AccessShareLock);
		}
		a->i[1] = RelationGetDescr(rel)->natts;
	} else if (op == 36) {
		if (a->i[0] == 0) {
			Datum *ns;
			int n;
			InitMaterializedSRF((FunctionCallInfo) a->p[0], 0);
			deconstruct_array_builtin(DatumGetArrayTypeP(sift_tbl_ops((Relation) a->p[1])->option_names()), TEXTOID, &ns, NULL, &n);
			a->p[0] = ns;
			a->i[0] = n;
		} else if (a->i[0] == 1) {
			Datum d = ((Datum *) a->p[0])[a->i[1]];
			a->p[0] = TextDatumGetCString(d);
			return (uint64) d;
		} else
			return (uint64) (uintptr_t) cstring_to_text((const char *) a->p[0]);
	} else if (op == 57) {
		if (a->i[0] == 0) {
			TransactionId xm = (TransactionId) a->u[0];
			return !TransactionIdIsInProgress(xm) && (!TransactionIdIsNormal(xm) || TransactionIdDidCommit(xm)) && sift_vis_removable_xid((GlobalVisState *) a->p[0], xm);
		}
		return (uint64) (uintptr_t) sift_mem_allocset_create(CurrentMemoryContext, "sift row pack parts");
	} else if (op == 58) {
		a->p[2] = GlobalVisTestFor((Relation) a->p[0]);
		a->i[0] = ((TM_IndexDeleteOp *) a->p[1])->ndeltids;
	} else if (op == 72) {
		HeapTuple t = SearchSysCache1(INDEXRELID, ObjectIdGetDatum((Oid) a->u[0]));
		bool ok = HeapTupleIsValid(t) && ((Form_pg_index) GETSTRUCT(t))->indisvalid && ((Form_pg_index) GETSTRUCT(t))->indisready && TransactionIdEquals(HeapTupleHeaderGetXmin(t->t_data), (TransactionId) a->u[1]);
		if (HeapTupleIsValid(t))
			ReleaseSysCache(t);
		return ok;
	} else if (op == 77) {
		if (a->i[0] == 0) {
			MemoryContext cx;
			BuildSnapshot *b;
			if (val_builds_cx == NULL || MemoryContextGetParent(val_builds_cx) != ActivePortal->portalContext) {
				MemoryContextCallback *cl;
				val_builds_cx = AllocSetContextCreate(ActivePortal->portalContext, "sift validation builds", ALLOCSET_SMALL_SIZES);
				cl = MemoryContextAlloc(val_builds_cx, sizeof(*cl));
				*cl = (MemoryContextCallback) {.func = val_forget_cx, .arg = val_builds_cx};
				MemoryContextRegisterResetCallback(val_builds_cx, cl);
			}
			cx = AllocSetContextCreate(val_builds_cx, "sift validation build", ALLOCSET_SMALL_SIZES);
			b = MemoryContextAllocZero(cx, sizeof(*b));
			b->cx = cx;
			b->cleanup = (MemoryContextCallback) {.func = sift_tbl_val_forget_cb, .arg = b};
			MemoryContextRegisterResetCallback(cx, &b->cleanup);
			a->p[0] = b;
			a->p[1] = cx;
		} else if (a->i[0] == 1) {
			Relation heap = (Relation) a->p[0];
			RelationIncrementReferenceCount(heap);
			ResourceOwnerEnlarge(CurrentResourceOwner);
			ResourceOwnerRemember(CurrentResourceOwner, PointerGetDatum(heap), &validation_resource);
			validation_am = *heap->rd_tableam;
			validation_am.index_validate_scan = sift_tbl_val_validate_scan;
			heap->rd_tableam = &validation_am;
		} else {
			Relation heap = (Relation) a->p[0];
			restore_heapam(PointerGetDatum(heap));
			ResourceOwnerForget(CurrentResourceOwner, PointerGetDatum(heap), &validation_resource);
			RelationDecrementReferenceCount(heap);
			a->p[0] = ((BuildSnapshot *) a->p[1])->snapshot;
		}
	} else if (op == 81) {
		DropIndexSession *sess = (DropIndexSession *) a->p[1];
		MemoryContext old = MemoryContextSwitchTo(MessageContext);
		sess->changed = copyObject((List *) a->p[2]);
		MemoryContextSwitchTo(old);
		sess->heap = ((Relation) a->p[0])->rd_lockInfo.lockRelId;
		sess->index = (LockRelId) {.dbId = sess->heap.dbId, .relId = (Oid) a->u[0]};
	} else if (op == 82) {
		Oid tp = TEXTOID;
		Datum val = CStringGetTextDatum((const char *) a->p[0]);
		OidPushCb cb = (OidPushCb) a->p[1];
		SPI_connect();
		SIFT_INVARIANT(SPI_execute_with_args("SELECT objid FROM pg_catalog.pg_event_trigger_ddl_commands() WHERE classid = 'pg_catalog.pg_class'::pg_catalog.regclass AND command_tag = $1", 1, &tp, &val, NULL, true, 0) == SPI_OK_SELECT, "collect index DDL addresses");
		for (uint64 i = 0; i < SPI_processed; i++) {
			bool nl;
			cb(a->p[2], DatumGetObjectId(SPI_getbinval(SPI_tuptable->vals[i], SPI_tuptable->tupdesc, 1, &nl)));
		}
		SPI_finish();
	} else if (op == 83)
		tbl_utility_next((PlannedStmt *) a->p[0], (const char *) a->p[1], a->u[0] != 0, (ProcessUtilityContext) a->i[0], (ParamListInfo) a->p[2], (QueryEnvironment *) a->p[3], (DestReceiver *) a->p[4], (QueryCompletion *) a->p[5]);
	else if (op == 84) {
		AttrNumber att = InvalidAttrNumber;
#ifdef CONSTRAINT_NOTNULL
		Oid co = get_relation_constraint_oid((Oid) a->u[0], (const char *) a->p[0], true);
		HeapTuple tp = OidIsValid(co) ? SearchSysCache1(CONSTROID, ObjectIdGetDatum(co)) : NULL;
		if (HeapTupleIsValid(tp)) {
			if (((Form_pg_constraint) GETSTRUCT(tp))->contype == CONSTRAINT_NOTNULL) {
				bool nl;
				Datum v = SysCacheGetAttr(CONSTROID, tp, Anum_pg_constraint_conkey, &nl);
				if (!nl && ARR_NDIM(DatumGetArrayTypeP(v)) == 1 && ARR_DIMS(DatumGetArrayTypeP(v))[0] == 1)
					att = ((int16 *) ARR_DATA_PTR(DatumGetArrayTypeP(v)))[0];
			}
			ReleaseSysCache(tp);
		}
#endif
		return (uint64) (int64) att;
	}
	return 0;
}

SiftStatus sift_tbl_leaf_op(uint32 op, SiftTblLeafArgs *a, SiftErrBuf *err) {
	SiftStatus st;
	if (op >= 200)
		return sift_tbl_leaf_f1_op(op, a, err);
	SIFT_HOST_TRY(err, st) { a->u[0] = leaf_op_common(op, a); }
	SIFT_HOST_CATCH();
	return st;
}

extern int64 sift_table_verify_rs(Oid relid);
extern void sift_table_segments_rs(FunctionCallInfo fc, Oid relid);
extern Datum sift_table_space_rs(FunctionCallInfo fc, Oid relid);
extern void sift_table_layouts_rs(FunctionCallInfo fc, Oid relid);
extern Datum sift_table_maintain_rs(FunctionCallInfo fc, Oid relid);
extern void sift_table_paths_check_rs(FunctionCallInfo fc);
extern void sift_table_ddl_check_rs(FunctionCallInfo fc);
extern void sift_tbl_load_worker_rs(dsm_segment *seg, shm_toc *toc);
extern void sift_tbl_load_ring_worker_rs(dsm_segment *seg, shm_toc *toc);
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
extern void sift_test_tbl_sql_dispatch(int w, FunctionCallInfo fc, Oid o, int a0, int a1, int64 *oi, void **op);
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
