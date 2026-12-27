/*
 * host_pg/table_f1_pg_slots.c - Thin PostgreSQL TableAmRoutine, SiftF1ReaderOps,
 * TupleTableSlotOps, SQL/worker trampolines, and flat SIFT_HOST_TRY PG leaf
 * primitives for Format 1 table orchestration in Rust (`f1_tbl_dml_ffi`).
 */
#include "postgres.h"
#include "access/detoast.h"
#include "access/heapam.h"
#include "access/multixact.h"
#include "access/reloptions.h"
#include "access/table.h"
#include "access/tsmapi.h"
#include "catalog/index.h"
#include "catalog/pg_am_d.h"
#include "catalog/pg_operator_d.h"
#include "catalog/pg_proc.h"
#include "catalog/pg_statistic.h"
#include "catalog/storage.h"
#include "catalog/storage_xlog.h"
#include "commands/vacuum.h"
#include "datatype/timestamp.h"
#include "executor/executor.h"
#include "funcapi.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/optimizer.h"
#include "pgstat.h"
#include "rewrite/rewriteHandler.h"
#include "storage/condition_variable.h"
#include "storage/lmgr.h"
#include "storage/predicate.h"
#include "storage/procarray.h"
#include "storage/read_stream.h"
#include "tcop/utility.h"
#include "utils/acl.h"
#include "utils/builtins.h"
#include "utils/datum.h"
#include "utils/fmgroids.h"
#include "utils/guc.h"
#include "utils/inval.h"
#include "utils/lsyscache.h"
#include "utils/numeric.h"
#include "utils/snapmgr.h"
#include "utils/syscache.h"
#include "utils/tuplesort.h"
#include "utils/typcache.h"
#include "utils/varlena.h"
#include "col/api/rel.h"
#include "col/f1/am.h"
#include "col/pg.h"
#include "core/cachebudget.h"
#include "core/catname.h"
#include "core/f1/lane.h"
#include "core/f1/store/int.h"
#include "core/inspect.h"
#include "core/maint/dir_maint.h"
#include "core/maint/maint.h"
#include "core/maint/vacuum.h"
#include "core/parbuild.h"
#include "core/reads.h"
#include "core/sql/sql.h"
#include "core/test_phase.h"
#include "core/wal_conflict.h"
#include "core/worker.h"
#include "core/xlog.h"
#include "host_pg/ffi_pg.h"
#include "table/f1/cost.h"
#include "table/f1/reader.h"
#include "table/f1/scan_int.h"

static bool
sift_srcwide_type(Oid typid)
{
	return typid == NUMERICOID || typid == INTERVALOID || typid == UUIDOID || typid == BYTEAOID || typid == INETOID || typid == CIDROID ||
		typid == MACADDROID || typid == MACADDR8OID || typid == TIMETZOID || typid == BITOID || typid == VARBITOID || type_is_array(typid) ||
		type_is_range(typid) || type_is_multirange(typid);
}

typedef struct SiftTblLeafArgs {
	void *p[8];
	uint64 u[6];
	int64 i[4];
} SiftTblLeafArgs;
typedef struct SiftTblSlot {
	VirtualTupleTableSlot base;
	void **owned;
	int nowned;
	int capowned;
	Relation rel;
	SiftTblGroupScan *g;
	uint32 token;
	uint32 pos;
} SiftTblSlot;
StaticAssertDecl(sizeof(SiftTblSlot) - offsetof(SiftTblSlot, owned) == 40, "SiftTblSlot tail layout must match Rust");
StaticAssertDecl(sizeof(SiftTblScan) - offsetof(SiftTblScan, ops) == 4400, "SiftTblScan tail layout must match Rust");
static const size_t f1_pg_off[12] = {
	offsetof(TableScanDescData, rs_flags), offsetof(TableScanDescData, rs_parallel), offsetof(SiftTblScan, ops), sizeof(SiftTblScan),
	offsetof(SiftTblParallel, next), offsetof(TupleTableSlot, tts_mcxt), offsetof(TupleTableSlot, tts_tid), offsetof(TupleTableSlot, tts_tableOid),
	offsetof(SiftTblSlot, owned),
#if PG_VERSION_NUM >= 180000
	offsetof(TupleDescData, compact_attrs), sizeof(CompactAttribute),
#else
	offsetof(TupleDescData, attrs), 0,
#endif
	sizeof(FormData_pg_attribute),
};
const size_t *sift_f1_pg_off(void) { return f1_pg_off; }
char *sift_tbl_compression_spec = "";
extern void sift_rs_f1_slot_release(TupleTableSlot *sl);
extern void sift_rs_f1_slot_clear(TupleTableSlot *sl);
extern void sift_rs_f1_slot_getsomeattrs(TupleTableSlot *sl, int natts);
extern Datum sift_rs_f1_slot_getsysattr(TupleTableSlot *sl, int attnum, bool *isnull);
extern bool sift_rs_f1_slot_is_curr(TupleTableSlot *sl);
extern void sift_rs_f1_slot_mat(TupleTableSlot *sl);
extern void sift_rs_f1_slot_cpy(TupleTableSlot *dst, TupleTableSlot *src);
extern HeapTuple sift_rs_f1_slot_htup(TupleTableSlot *sl);
extern MinimalTuple sift_rs_f1_slot_mtup(TupleTableSlot *sl, uint32 extra);
extern void sift_rs_f1_tbl_ins(Relation r, TupleTableSlot *sl, CommandId c, SiftTamOptions o, BulkInsertState b);
extern void sift_rs_f1_tbl_ins_spec(Relation r, TupleTableSlot *sl, CommandId c, SiftTamOptions o, BulkInsertState b, uint32 t);
extern void sift_rs_f1_tbl_multi_ins(Relation r, TupleTableSlot **sl, int n, CommandId c, SiftTamOptions o, BulkInsertState b);
extern void sift_rs_f1_tbl_finish_bulk(Relation r, SiftTamOptions o);
extern void sift_rs_f1_tbl_new_loc(Relation r, const RelFileLocator *n, char p, TransactionId *fx, MultiXactId *mm);
extern void sift_rs_f1_tbl_trunc(Relation r);
extern void sift_rs_f1_tbl_copy_data(Relation r, const RelFileLocator *n);
extern void sift_rs_f1_tbl_est_size(Relation r, int32 *aw, BlockNumber *p, double *t, double *av);
extern IndexFetchTableData *sift_rs_f1_index_fetch_begin(Relation r);
extern bool sift_tbl_scan_analyze_next_tuple_rs(TableScanDesc scan, double *lr, double *dr, TupleTableSlot *sl);
extern void sift_tbl_relation_copy_for_cluster_rs(Relation o, Relation n, Relation oi, TransactionId ox, TransactionId *xc, MultiXactId *mc, double *nt, double *tv, double *trd);
extern uint64 sift_f1_tbl_cache_oldest_cb(void *arg);
extern bool sift_f1_tbl_cache_evict_cb(void *arg);
extern const SiftCacheKind sift_f1_tbl_cache_kind;
extern SiftStatus sift_tbl_leaf_f1_op(uint32 op, SiftTblLeafArgs *a, SiftErrBuf *err);
extern void sift_tbl_f1_complete_spec_rs(Relation r, TupleTableSlot *sl, uint32 st, bool ok);
extern TM_Result sift_tbl_f1_tuple_delete_rs(Relation r, ItemPointer t, CommandId c, Snapshot s, Snapshot cc, bool w, TM_FailureData *f, bool cp);
extern TM_Result sift_tbl_f1_tuple_update_rs(Relation r, ItemPointer t, TupleTableSlot *sl, CommandId c, Snapshot s, Snapshot cc, bool w, TM_FailureData *f, LockTupleMode *lm, TU_UpdateIndexes *ui);
extern TM_Result sift_tbl_f1_tuple_lock_rs(Relation r, ItemPointer t, Snapshot s, TupleTableSlot *sl, CommandId c, LockTupleMode m, LockWaitPolicy wp, uint8 fl, TM_FailureData *f);
SIFT_TAM_DELETE_ADAPTER(sift_tbl_f1_tuple_delete_rs)
SIFT_TAM_UPDATE_ADAPTER(sift_tbl_f1_tuple_update_rs)
extern void *sift_rs_f1_rdr_open(Relation heap, Relation index, Snapshot snapshot, MemoryContext mcxt, const void *view);
extern Size sift_rs_f1_rdr_view_size(void *impl);
extern void sift_rs_f1_rdr_view_export(void *impl, void *buf);
extern void sift_rs_f1_rdr_close(void *impl);
extern void sift_rs_f1_rdr_pruned(void *impl, SiftAggGranCounts *out);
extern const SiftSrcLayout *sift_rs_f1_rdr_source_layout(const void *impl);
extern uint32 sift_rs_f1_rdr_nsb(void *impl);
extern void sift_rs_f1_rdr_begin(void *impl, uint32 lo, uint32 hi, const SiftSrcPrune *p, int np);
extern bool sift_rs_f1_rdr_next(void *impl, SiftSrcUnit *unit);
extern void sift_rs_f1_rdr_select(void *impl, const SiftFilter *keep);
extern void sift_rs_f1_rdr_live(void *impl, const SiftSrcUnit *unit, uint64 *bits);
extern void sift_rs_f1_rdr_vet(void *impl, const SiftSrcUnit *unit, uint64 *bits);
extern bool sift_rs_f1_rdr_vet_needed(void *impl, const SiftSrcUnit *unit);
extern void sift_rs_f1_rdr_tids(void *impl, const SiftSrcUnit *unit, const uint32 *rows, int n, ItemPointerData *tids);
extern bool sift_rs_f1_rdr_filter_types(void *impl, const SiftSrcUnit *unit, int leaf, uint32 types, uint64 *bits, bool *known);
extern int sift_rs_f1_rdr_unit_rows(void *impl, const SiftSrcUnit *unit);
extern bool sift_rs_f1_rdr_unit_head(void *impl, const SiftSrcUnit *unit, int leaf, bool desc, uint32 want, SiftCHeadEnt *out);
extern bool sift_rs_f1_rdr_unit_agg(void *impl, const SiftSrcUnit *unit, int leaf, SiftSrcUnitAgg *agg);
extern bool sift_rs_f1_rdr_unit_hist(void *impl, const SiftSrcUnit *unit, int dim, const SiftSrcRollupNeed *need, SiftSrcHist *h);
extern bool sift_rs_f1_rdr_unit_rollup(void *impl, const SiftSrcUnit *unit, int list, const SiftSrcRollupNeed *need, SiftSrcRollup *r);
extern bool sift_rs_f1_rdr_unit_presence(void *impl, const SiftSrcUnit *unit, int leaf, SiftSrcPresence *p);
extern const void *sift_rs_f1_rdr_unit_seg(void *impl, const SiftSrcUnit *unit);
extern bool sift_rs_f1_rdr_seg_hist(void *impl, const SiftSrcUnit *unit, int dim, SiftSrcHist *h);

static TupleTableSlotOps sift_slot_ops;
const SiftCacheKind sift_f1_tbl_cache_kind = {"table_f1_store", sift_f1_tbl_cache_oldest_cb, sift_f1_tbl_cache_evict_cb, NULL};
const TupleTableSlotOps *sift_tbl_slot_ops(void) { return &sift_slot_ops; }
static MinimalTuple slot_mtup_wrap(TupleTableSlot *sl SIFT_SLOT_COPY_EXTRA_PARAM) {
#if PG_VERSION_NUM >= 180000
	return sift_rs_f1_slot_mtup(sl, extra);
#else
	return sift_rs_f1_slot_mtup(sl, 0);
#endif
}
void sift_tbl_slot_init(void) {
	sift_slot_ops = TTSOpsVirtual;
	sift_slot_ops.base_slot_size = sizeof(SiftTblSlot);
	sift_slot_ops.release = sift_rs_f1_slot_release;
	sift_slot_ops.clear = sift_rs_f1_slot_clear;
	sift_slot_ops.getsomeattrs = sift_rs_f1_slot_getsomeattrs;
	sift_slot_ops.getsysattr = sift_rs_f1_slot_getsysattr;
	sift_slot_ops.is_current_xact_tuple = sift_rs_f1_slot_is_curr;
	sift_slot_ops.materialize = sift_rs_f1_slot_mat;
	sift_slot_ops.copyslot = sift_rs_f1_slot_cpy;
	sift_slot_ops.copy_heap_tuple = sift_rs_f1_slot_htup;
	sift_slot_ops.copy_minimal_tuple = slot_mtup_wrap;
}
static const TupleTableSlotOps *f1_slot_cbs(Relation rel pg_attribute_unused()) { return &sift_slot_ops; }
static IndexFetchTableData *f1_fetch_begin(Relation r SIFT_TAM_FLAGS_PARAM) { return sift_rs_f1_index_fetch_begin(r); }
static bool f1_ana_tup(TableScanDesc scan, SIFT_TAM_ANALYZE_XMIN double *lr, double *dr, TupleTableSlot *sl) { return sift_tbl_scan_analyze_next_tuple_rs(scan, lr, dr, sl); }
static void f1_cluster_wrap(Relation o, Relation n, Relation oi, bool us pg_attribute_unused(), TransactionId ox, SIFT_TAM_CLUSTER_SNAPSHOT TransactionId *xc, MultiXactId *mc, double *nt, double *tv, double *trd) { sift_tbl_relation_copy_for_cluster_rs(o, n, oi, ox, xc, mc, nt, tv, trd); }
void sift_tbl_f1_init(void) {
#ifdef SIFT_TESTING
	DefineCustomIntVariable("sift.table_max_segments", "Test only: the directory entries a sift_table may use.", NULL, &sift_tbl_max_segments, SIFT_DIR_POLICY_MAX, 8, SIFT_DIR_POLICY_MAX, PGC_USERSET, 0, NULL, NULL, NULL);
	DefineCustomIntVariable("sift.table_vblock_floor", "Test only: the first virtual block a new write buffer of a sift_table may take.", NULL, &sift_tbl_vblock_floor, 0, 0, 1 << 30, PGC_USERSET, 0, NULL, NULL, NULL);
	DefineCustomIntVariable("sift.table_init_gate", "Test only: the first write of a sift_table waits for the advisory lock of this number before it creates the tombstone segment (0 = no gate).", NULL, &sift_tbl_init_gate, 0, 0, INT_MAX, PGC_USERSET, 0, NULL, NULL, NULL);
	DefineCustomIntVariable("sift.table_seal_gate", "Test only: the writer that closed a write buffer of a sift_table waits for the advisory lock of this number before it flags the pages sealed (0 = no gate).", NULL, &sift_tbl_seal_gate, 0, 0, INT_MAX, PGC_USERSET, 0, NULL, NULL, NULL);
#endif
	sift_tbl_slot_init();
	sift_tbl_f1_cost_init();
}
const TableAmRoutine sift_tbl_f1_methods = {
	.type = T_TableAmRoutine, .slot_callbacks = f1_slot_cbs, .scan_begin = sift_tbl_scan_begin, .scan_end = sift_tbl_scan_end,
	.scan_rescan = sift_tbl_scan_rescan, .scan_getnextslot = sift_tbl_scan_getnextslot, .scan_set_tidrange = sift_tbl_scan_set_tidrange,
	.scan_getnextslot_tidrange = sift_tbl_scan_getnextslot, .parallelscan_estimate = sift_tbl_parallelscan_estimate,
	.parallelscan_initialize = sift_tbl_parallelscan_initialize, .parallelscan_reinitialize = sift_tbl_parallelscan_reinitialize,
	.index_fetch_begin = f1_fetch_begin, .index_fetch_reset = sift_tbl_index_fetch_reset, .index_fetch_end = sift_tbl_index_fetch_end,
	.index_fetch_tuple = sift_tbl_index_fetch_tuple, .tuple_fetch_row_version = sift_tbl_tuple_fetch_row_version,
	.tuple_tid_valid = sift_tbl_tuple_tid_valid, .tuple_get_latest_tid = sift_tbl_tuple_get_latest_tid,
	.tuple_satisfies_snapshot = sift_tbl_tuple_satisfies_snapshot, .index_delete_tuples = sift_tbl_index_delete_tuples,
	.tuple_insert = sift_rs_f1_tbl_ins, .tuple_insert_speculative = sift_rs_f1_tbl_ins_spec,
	.tuple_complete_speculative = sift_tbl_f1_complete_spec_rs, .multi_insert = sift_rs_f1_tbl_multi_ins,
	.tuple_delete = SIFT_TAM(sift_tbl_f1_tuple_delete_rs), .tuple_update = SIFT_TAM(sift_tbl_f1_tuple_update_rs), .tuple_lock = sift_tbl_f1_tuple_lock_rs,
	.finish_bulk_insert = sift_rs_f1_tbl_finish_bulk, .relation_set_new_filelocator = sift_rs_f1_tbl_new_loc,
	.relation_nontransactional_truncate = sift_rs_f1_tbl_trunc, .relation_copy_data = sift_rs_f1_tbl_copy_data,
	.relation_copy_for_cluster = f1_cluster_wrap, .relation_vacuum = sift_tbl_relation_vacuum,
	.scan_analyze_next_block = sift_tbl_scan_analyze_next_block, .scan_analyze_next_tuple = f1_ana_tup,
	.index_build_range_scan = sift_tbl_index_build_range_scan, .index_validate_scan = sift_tbl_index_validate_scan,
	.relation_estimate_size = sift_rs_f1_tbl_est_size, SIFT_TAM_BITMAP_TUPLE(sift_tbl_scan_bitmap_next_tuple)
	.scan_sample_next_block = sift_tbl_scan_sample_next_block, .scan_sample_next_tuple = sift_tbl_scan_sample_next_tuple,
};
const SiftF1ReaderOps sift_f1_tbl_reader = {
	.layout = sift_f1_tbl_layout, .preagg = sift_f1_tbl_preagg, .stats = sift_f1_tbl_stats,
	.open = sift_rs_f1_rdr_open, .view_size = sift_rs_f1_rdr_view_size, .view_export = sift_rs_f1_rdr_view_export,
	.close = sift_rs_f1_rdr_close, .pruned = sift_rs_f1_rdr_pruned, .source_layout = sift_rs_f1_rdr_source_layout,
	.nsb = sift_rs_f1_rdr_nsb, .begin = sift_rs_f1_rdr_begin, .next = sift_rs_f1_rdr_next,
	.select = sift_rs_f1_rdr_select, .live = sift_rs_f1_rdr_live, .vet = sift_rs_f1_rdr_vet,
	.vet_needed = sift_rs_f1_rdr_vet_needed, .tids = sift_rs_f1_rdr_tids, .read = sift_f1_tbl_read,
	.dict_match = sift_f1_tbl_dict_match, .filter_text = sift_f1_tbl_filter_text, .filter_types = sift_rs_f1_rdr_filter_types,
	.unit_rows = sift_rs_f1_rdr_unit_rows, .unit_head = sift_rs_f1_rdr_unit_head, .unit_agg = sift_rs_f1_rdr_unit_agg,
	.unit_hist = sift_rs_f1_rdr_unit_hist, .unit_rollup = sift_rs_f1_rdr_unit_rollup,
	.unit_presence = sift_rs_f1_rdr_unit_presence, .unit_seg = sift_rs_f1_rdr_unit_seg, .seg_hist = sift_rs_f1_rdr_seg_hist,
};

static bool calls_fn_c(Node *node, void *ctx) {
	bool par = ctx != NULL;
	Oid fid = InvalidOid;
	if (!node)
		return false;
	if (IsA(node, FuncExpr))
		fid = ((FuncExpr *) node)->funcid;
	else if (IsA(node, OpExpr) || IsA(node, DistinctExpr) || IsA(node, NullIfExpr)) {
		set_opfuncid((OpExpr *) node);
		fid = ((OpExpr *) node)->opfuncid;
	} else if (!par && IsA(node, ScalarArrayOpExpr)) {
		set_sa_opfuncid((ScalarArrayOpExpr *) node);
		fid = ((ScalarArrayOpExpr *) node)->opfuncid;
	}
	if (OidIsValid(fid) && (par ? func_parallel(fid) == PROPARALLEL_UNSAFE : fid >= FirstNormalObjectId))
		return true;
	return expression_tree_walker(node, calls_fn_c, ctx);
}

static uint64 leaf_f1_pg_buf(SiftTblLeafArgs *a) {
	int64 s = a->i[0];
	if (s == 4) {
		a->u[1] = BufferGetBlockNumber((Buffer) a->i[1]);
		return (uint64) (uintptr_t) BufferGetPage((Buffer) a->i[1]);
	}
	if (s == 5)
		return (uint64) RelationGetNumberOfBlocks((Relation) a->p[0]);
	if (s == 8)
		sift_page_init((Page) a->p[0], (uint16) a->u[0], a->u[1]);
	else if (s == 9)
		sift_page_edit_begin((SiftPageEdit *) a->p[0], (Buffer) a->i[1], (Size) a->u[0]);
	else if (s == 10)
		sift_page_edit_end((Relation) a->p[0], (SiftPageEdit *) a->p[1], (int) a->i[1]);
	else if (s == 11)
		sift_page_edit_extra((SiftPageEdit *) a->p[0], (Size) a->u[0], (Size) a->u[1]);
	else if (s == 12)
		*(SiftXlog *) a->p[1] = sift_xlog_start((Relation) a->p[0]);
	else if (s == 13)
		return (uint64) (uintptr_t) sift_xlog_register((SiftXlog *) a->p[0], (Buffer) a->i[1], (int) a->u[0]);
	else if (s == 14)
		sift_xlog_finish((SiftXlog *) a->p[0]);
	else if (s == 15)
		sift_xlog_abort((SiftXlog *) a->p[0]);
	else if (s == 18) {
		const RelFileLocator *nl = (const RelFileLocator *) a->p[1];
		char pers = (char) a->u[0];
		SMgrRelation sr = RelationCreateStorage(*nl, pers, true);
		if (pers == RELPERSISTENCE_UNLOGGED) {
			smgrcreate(sr, INIT_FORKNUM, false);
			log_smgrcreate(nl, INIT_FORKNUM);
		}
		smgrclose(sr);
		a->u[1] = GetOldestMultiXactId();
		return RecentXmin;
	} else if (s == 19)
		RelationTruncate((Relation) a->p[0], 0);
	else if (s == 20) {
		Relation rel = (Relation) a->p[0];
		const RelFileLocator *nl = (const RelFileLocator *) a->p[1];
		SMgrRelation d = smgropen(*nl, rel->rd_backend);
		char pers = rel->rd_rel->relpersistence;
		RelationCreateStorage(*nl, pers, true);
		FlushRelationBuffers(rel);
		RelationCopyStorage(RelationGetSmgr(rel), d, MAIN_FORKNUM, pers);
		for (ForkNumber f = MAIN_FORKNUM + 1; f <= MAX_FORKNUM; f++) {
			if (smgrexists(RelationGetSmgr(rel), f)) {
				smgrcreate(d, f, false);
				if (pers == RELPERSISTENCE_PERMANENT || (pers == RELPERSISTENCE_UNLOGGED && f == INIT_FORKNUM))
					log_smgrcreate(nl, f);
				RelationCopyStorage(RelationGetSmgr(rel), d, f, pers);
			}
		}
		RelationDropStorage(rel);
		smgrclose(d);
	} else if (s == 21)
		table_block_relation_estimate_size((Relation) a->p[0], (int32 *) a->p[1], (BlockNumber *) a->p[2], (double *) a->p[3], (double *) a->p[4], MAXALIGN(sizeof(SiftTblRec)) + sizeof(uint16), BLCKSZ - SizeOfPageHeaderData);
	else if (s == 23) {
		Buffer buf = read_stream_next_buffer((ReadStream *) a->p[0], NULL);
		if (BufferIsValid(buf))
			ReleaseBuffer(buf);
		return BufferIsValid(buf);
	}
	return 0;
}

static uint64 leaf_f1_pg_xact(SiftTblLeafArgs *a) {
	int64 s = a->i[0];
	if (s == 0)
		LockPage((Relation) a->p[0], (BlockNumber) a->u[0], (LOCKMODE) a->i[1]);
	else if (s == 1)
		UnlockPage((Relation) a->p[0], (BlockNumber) a->u[0], (LOCKMODE) a->i[1]);
	else if (s == 2)
		return (uint64) ConditionalLockPage((Relation) a->p[0], (BlockNumber) a->u[0], (LOCKMODE) a->i[1]);
	else if (s == 3)
		LockTuple((Relation) a->p[0], (ItemPointer) a->p[1], (LOCKMODE) a->i[1]);
	else if (s == 4)
		UnlockTuple((Relation) a->p[0], (ItemPointer) a->p[1], (LOCKMODE) a->i[1]);
	else if (s == 5)
		XactLockTableWait((TransactionId) a->u[0], (Relation) a->p[0], (ItemPointer) a->p[1], (XLTW_Oper) a->i[1]);
	else if (s == 6)
		return (uint64) ConditionalLockRelationOid((Oid) a->u[0], (LOCKMODE) a->i[1]);
	else if (s == 7)
		PredicateLockRelation((Relation) a->p[0], (Snapshot) a->p[1]);
	else if (s == 8)
		CheckForSerializableConflictIn((Relation) a->p[0], (ItemPointer) a->p[1], (BlockNumber) a->u[0]);
	else if (s == 9)
		return (uint64) GetCurrentTransactionId();
	else if (s == 10)
		return (uint64) GetOldestNonRemovableTransactionId((Relation) a->p[0]);
	else if (s == 12)
		StartTransactionCommand();
	else if (s == 13)
		CommitTransactionCommand();
	else if (s == 14)
		SetConfigOption((const char *) a->p[0], (const char *) a->p[1], PGC_SUSET, PGC_S_OVERRIDE);
	else if (s == 16) {
		if (a->i[1] == 0)
			pgstat_count_heap_insert((Relation) a->p[0], (PgStat_Counter) a->u[0]);
		else if (a->i[1] == 1)
			pgstat_count_heap_delete((Relation) a->p[0]);
		else if (a->i[1] == 2)
			pgstat_count_heap_update((Relation) a->p[0], a->u[0] != 0, a->u[1] != 0);
		else
			pgstat_count_heap_getnext((Relation) a->p[0]);
	} else if (s == 17)
		return (uint64) (uintptr_t) GetTransactionSnapshot();
	else if (s == 18)
		return (uint64) (uintptr_t) RegisterSnapshot((Snapshot) a->p[0]);
	else if (s == 19)
		UnregisterSnapshot((Snapshot) a->p[0]);
	else if (s == 21) {
		ConditionVariable *cv = a->p[0];

		if (a->i[1] == 0)
			ConditionVariableInit(cv);
		else if (a->i[1] == 1)
			ConditionVariablePrepareToSleep(cv);
		else if (a->i[1] == 2)
			ConditionVariableSleep(cv, (uint32) a->u[0]);
		else if (a->i[1] == 3)
			ConditionVariableCancelSleep();
		else
			ConditionVariableBroadcast(cv);
	} else if (s == 22)
		return (uint64) (uintptr_t) (a->i[1] != 0 ? AllocSetContextCreate((MemoryContext) a->p[0], "sift_table f1", ALLOCSET_DEFAULT_SIZES) : AllocSetContextCreate((MemoryContext) a->p[0], "sift_table f1", ALLOCSET_SMALL_SIZES));
	else if (s == 23)
		return (uint64) (uintptr_t) sift_mem_allocset_create((MemoryContext) a->p[0], "sift_table f1 window");
	else if (s == 25)
		sift_vacuum_delay_point();
	else if (s == 27) {
		bool fz = false, mz = false;
		sift_vac_update_relstats((Relation) a->p[0], (BlockNumber) a->u[0], (double) a->u[1], 0, 0, a->i[1] != 0, (TransactionId) a->u[2], (MultiXactId) a->u[3], &fz, &mz, false);
	} else if (s == 28)
		sift_pgstat_report_vacuum((Relation) a->p[0], (double) a->u[0], (double) a->u[1], (TimestampTz) a->u[2]);
	else if (s == 29) {
#ifdef SIFT_TESTING
		sift_test_phase_wait((SiftTestPhase) a->i[1]);
#endif
	} else if (s == 31) {
#ifdef SIFT_TESTING
		sift_tbl_gate((int) a->i[1]);
#endif
	} else if (s == 32) {
		FullTransactionId h = FullTransactionIdFromAllowableAt(ReadNextFullTransactionId(), (TransactionId) a->u[1]);
		a->u[1] = U64FromFullTransactionId(h);
		return sift_maint_lock((Relation) a->p[0], a->u[0] != 0);
	} else if (s == 33) {
		FullTransactionId h = FullTransactionIdFromU64(a->u[0]);
		FullTransactionIdRetreat(&h);
		(void) sift_wal_snapshot_conflict((Relation) a->p[0], InvalidBlockNumber, h);
	} else if (s == 34)
		return (uint64) (uintptr_t) sift_cache_create_context("sift cache table");
	else if (s == 35) {
		PreventCommandIfReadOnly((const char *) a->p[0]);
		PreventCommandDuringRecovery((const char *) a->p[0]);
	} else if (s == 36)
		return (uint64) pg_class_aclcheck((Oid) a->u[0], GetUserId(), (AclMode) a->u[1]);
	else if (s == 37)
		sift_rel_missing((Oid) a->u[0]);
	else if (s == 38)
		ereport((int) a->i[1], (errmsg("%s", (const char *) a->p[0]), a->p[1] ? errdetail("%s", (const char *) a->p[1]) : 0, a->p[2] ? errhint("%s", (const char *) a->p[2]) : 0));
	else if (s == 39)
		VacuumUpdateCosts();
	else if (s == 40)
		sift_worker_nap((int) a->i[1]);
	else if (s == 41)
		sift_log_maint((Relation) a->p[0], (const char *) a->p[1], (TimestampTz) a->u[0], a->i[1], (int64) a->u[1]);
	else if (s == 42) {
		sift_scans_note((Relation) a->p[0], (SiftMetaPageData *) a->p[1]);
		sift_reads_flush((Relation) a->p[0], NULL, NULL, (SiftMetaReads *) a->p[2]);
	} else if (s == 44)
		pgstat_count_heap_scan((Relation) a->p[0]);
	else if (s == 45) {
		PgStat_StatTabEntry *tab = pgstat_fetch_stat_tabentry((Oid) a->u[0]);
		double dead = tab ? Max((double) tab->dead_tuples, 0.0) : 0.0, rt = ((Relation) a->p[0])->rd_rel->reltuples;
		memcpy(&a->u[1], &dead, sizeof(dead));
		memcpy(&a->u[2], &rt, sizeof(rt));
	} else if (s == 46)
		sift_vacuum_say_deferred((int) a->i[1], a->u[0]);
	else if (s == 50)
		return sift_tomb_entries((Relation) a->p[0], (const SiftDirSnapshot *) a->p[1]);
	return 0;
}

static uint64 leaf_f1_pg_tup_ext(SiftTblLeafArgs *a) {
	int64 op = a->i[0], sub = a->i[1];
	if (op == 50) {
#if PG_VERSION_NUM >= 180000
		TableScanDesc sc = (TableScanDesc) a->p[0];
		TBMIterateResult r;
		if (!tbm_iterate(&sc->st.rs_tbmiterator, &r))
			return 0;
		CHECK_FOR_INTERRUPTS();
		a->u[1] = r.blockno;
		a->u[2] = r.lossy;
		a->u[3] = r.recheck;
		a->i[0] = r.lossy ? -1 : tbm_extract_page_tuple(&r, (OffsetNumber *) a->p[1], MaxHeapTuplesPerPage);
		return 1;
#else
		return 0;
#endif
	}
	if (op == 51) {
		if (sub == 4) {
			EState *es = CreateExecutorState();
			ExprContext *ec = GetPerTupleExprContext(es);
			TupleTableSlot *sl = table_slot_create((Relation) a->p[0], NULL);
			ec->ecxt_scantuple = sl;
			((IndexInfo *) a->p[1])->ii_PredicateState = ExecPrepareQual(((IndexInfo *) a->p[1])->ii_Predicate, es);
			a->p[0] = es;
			a->p[1] = ec;
			a->p[2] = sl;
		} else if (sub == 7) {
			IndexInfo *ii = (IndexInfo *) a->p[0];
			Bitmapset *attrs = NULL;
			for (int i = 0; i < ii->ii_NumIndexAttrs; i++) {
				if (ii->ii_IndexAttrNumbers[i] != 0)
					attrs = bms_add_member(attrs, ii->ii_IndexAttrNumbers[i] - FirstLowInvalidHeapAttributeNumber);
			}
			pull_varattnos((Node *) ii->ii_Expressions, 1, &attrs);
			pull_varattnos((Node *) ii->ii_Predicate, 1, &attrs);
			a->p[0] = attrs;
		} else if (sub == 1 || sub == 5 || sub == 6) {
			IndexInfo *ii = (IndexInfo *) (sub == 1 ? a->p[1] : a->p[2]);
			ExprContext *ec = (ExprContext *) (sub == 1 ? a->p[3] : a->p[4]);
			EState *es = (EState *) (sub == 1 ? a->p[2] : a->p[3]);
			TupleTableSlot *sl = (TupleTableSlot *) (sub == 1 ? a->p[4] : a->p[5]);
			ItemPointerData tid, own;
			Datum vals[INDEX_MAX_KEYS];
			bool isn[INDEX_MAX_KEYS];
			if (sub == 5) {
				itemptr_decode(&tid, (int64) a->u[0]);
				itemptr_decode(&own, (int64) a->u[1]);
				if (!table_tuple_fetch_row_version((Relation) a->p[0], &own, (Snapshot) a->p[6], sl))
					return 0;
			} else
				sift_key_to_tid(a->u[0], &tid);
			MemoryContextReset(ec->ecxt_per_tuple_memory);
			if (ii->ii_PredicateState != NULL && !ExecQual(ii->ii_PredicateState, ec))
				return 0;
			FormIndexDatum(ii, sl, es, vals, isn);
			if (sub == 1)
				((IndexBuildCallback) a->p[5])((Relation) a->p[0], &tid, vals, isn, a->u[1] != 0, a->p[6]);
			else {
				index_insert((Relation) a->p[1], vals, isn, &tid, (Relation) a->p[0], ii->ii_Unique ? UNIQUE_CHECK_YES : UNIQUE_CHECK_NO, false, ii);
				((ValidateIndexState *) (sub == 5 ? a->p[7] : a->p[6]))->tups_inserted += 1;
			}
		} else {
			if (a->u[0])
				UnregisterSnapshot((Snapshot) a->p[0]);
			ExecDropSingleTupleTableSlot((TupleTableSlot *) a->p[1]);
			FreeExecutorState((EState *) a->p[2]);
			((IndexInfo *) a->p[3])->ii_ExpressionsState = NIL;
			((IndexInfo *) a->p[3])->ii_PredicateState = NULL;
		}
	} else if (op == 52) {
		if (sub == 0) {
			int ni = 0;
			Relation *ir = NULL;
			vac_open_indexes((Relation) a->p[0], RowExclusiveLock, &ni, &ir);
			a->i[0] = ni;
			a->p[0] = ir;
			a->p[1] = palloc0(Max(ni, 1) * sizeof(IndexBulkDeleteResult *));
		} else if (sub == 1 || sub == 2) {
			Relation rel = (Relation) a->p[0], *ir = (Relation *) a->p[1];
			IndexBulkDeleteResult **is = (IndexBulkDeleteResult **) a->p[2];
			double nt = rel->rd_rel->reltuples;
			if (sub == 2)
				memcpy(&nt, &a->u[0], sizeof(nt));
			for (int i = 0; i < (int) a->i[2]; i++) {
				IndexVacuumInfo iv = {.index = ir[i], .heaprel = rel, .estimated_count = sub == 1, .message_level = DEBUG2, .num_heap_tuples = nt, .strategy = (BufferAccessStrategy) a->p[3]};
				if (sub == 1)
					is[i] = index_bulk_delete(&iv, is[i], (IndexBulkDeleteCallback) a->p[4], a->p[5]);
				else {
					IndexBulkDeleteResult *res = index_vacuum_cleanup(&iv, is[i]);
					if (res)
						pfree(res);
				}
			}
			if (sub == 2)
				vac_close_indexes((int) a->i[2], ir, NoLock);
		} else if (sub == 3) {
			VacuumParams *vp = (VacuumParams *) a->p[1];
			struct VacuumCutoffs c;
			a->u[4] = vacuum_get_cutoffs((Relation) a->p[0], vp, &c);
			a->u[1] = c.OldestMxact;
			a->u[5] = vp->truncate == VACOPTVALUE_ENABLED;
			a->i[0] = (vp->options & VACOPT_VERBOSE) ? INFO : DEBUG2;
			return c.OldestXmin;
		} else if (sub == 6) {
			HeapTuple tup = SearchSysCache1(RELOID, ObjectIdGetDatum((Oid) a->u[0]));
			a->p[0] = NULL;
			if (HeapTupleIsValid(tup)) {
				bool nl;
				Datum opts = SysCacheGetAttr(RELOID, tup, Anum_pg_class_reloptions, &nl);
				if (!nl)
					a->p[0] = untransformRelOptions(opts);
				ReleaseSysCache(tup);
			}
		} else {
			struct VacuumParams vp = {.freeze_min_age = -1, .freeze_table_age = -1, .multixact_freeze_min_age = -1, .multixact_freeze_table_age = -1, .SIFT_VACPARAM_LOG_MIN_DURATION = -1, .index_cleanup = VACOPTVALUE_ENABLED, .truncate = a->u[0] ? VACOPTVALUE_ENABLED : VACOPTVALUE_DISABLED};
			sift_tbl_relation_vacuum((Relation) a->p[0], &vp, NULL);
		}
	} else if (op == 53) {
		int wm = (int) (sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 1) / 1024);
		if (sub == 0)
			a->p[0] = tuplesort_begin_cluster(RelationGetDescr((Relation) a->p[0]), (Relation) a->p[1], wm, NULL, TUPLESORT_NONE);
		else if (sub == 1)
			a->p[0] = sift_table_beginscan((Relation) a->p[0], a->i[2] ? (Snapshot) a->p[1] : SnapshotAny, 0, NULL);
		else if (sub == 2)
			tuplesort_putheaptuple((Tuplesortstate *) a->p[0], (HeapTuple) a->p[1]);
		else if (sub == 3) {
			table_endscan((TableScanDesc) a->p[0]);
			if (a->p[1])
				tuplesort_performsort((Tuplesortstate *) a->p[1]);
		} else if (sub == 4)
			a->p[0] = tuplesort_getheaptuple((Tuplesortstate *) a->p[0], true);
		else if (sub == 5)
			tuplesort_end((Tuplesortstate *) a->p[0]);
		else if (sub == 6) {
			IndexScanDesc is = sift_index_beginscan((Relation) a->p[0], (Relation) a->p[1], SnapshotAny, 0);
			index_rescan(is, NULL, 0, NULL, 0);
			a->p[0] = is;
		} else if (sub == 7) {
			ItemPointer t = index_getnext_tid((IndexScanDesc) a->p[0], ForwardScanDirection);
			a->u[1] = t ? sift_key_from_tid(t) : 0;
			return t != NULL;
		} else if (sub == 8)
			index_endscan((IndexScanDesc) a->p[0]);
		else if (sub == 20) {
			TupleDesc td = (TupleDesc) a->p[0];
			bool nf[SIFT_TBL_KEY_MAX] = {false};
			a->p[0] = tuplesort_begin_heap(td, (int) a->i[2], (AttrNumber *) a->p[1], (Oid *) a->p[2], (Oid *) a->p[3], nf, wm, NULL, TUPLESORT_NONE);
			a->p[1] = MakeSingleTupleTableSlot(td, &TTSOpsHeapTuple);
		} else if (sub == 10) {
			if (a->p[2])
				ExecForceStoreHeapTuple((HeapTuple) a->p[2], (TupleTableSlot *) a->p[1], false);
			tuplesort_puttupleslot((Tuplesortstate *) a->p[0], (TupleTableSlot *) a->p[1]);
		} else if (sub == 21)
			a->p[0] = MakeSingleTupleTableSlot((TupleDesc) a->p[0], &TTSOpsMinimalTuple);
		else if (sub == 12) {
			bool ok = tuplesort_gettupleslot((Tuplesortstate *) a->p[0], true, false, (TupleTableSlot *) a->p[1], NULL), sf = false;
			a->p[0] = ok ? ExecFetchSlotHeapTuple((TupleTableSlot *) a->p[1], false, &sf) : NULL;
			a->u[1] = sf;
			return ok;
		} else if (sub == 14) {
			Datum d = 0;
			bool nl = false, ok = tuplesort_getdatum(((ValidateIndexState *) a->p[0])->tuplesort, true, false, &d, &nl, NULL);
			a->u[1] = (uint64) DatumGetInt64(d);
			return ok;
		} else if (sub == 15) {
			Relation trel = (Relation) a->p[0];
			Snapshot tsnap = (Snapshot) a->p[1];
			TupleDesc d = CreateTemplateTupleDesc(2);
			AttrNumber sc = 1;
			Oid sop = Int8LessOperator, coll = InvalidOid;
			bool nf = false;
			TupleDescInitEntry(d, 1, "root", INT8OID, -1, 0);
			TupleDescInitEntry(d, 2, "own", INT8OID, -1, 0);
			sift_tupdesc_finalize(d);
			a->p[0] = tuplesort_begin_heap(d, 1, &sc, &sop, &coll, &nf, wm, NULL, TUPLESORT_NONE);
			a->p[1] = MakeSingleTupleTableSlot(d, &TTSOpsVirtual);
			a->p[2] = MakeSingleTupleTableSlot(d, &TTSOpsMinimalTuple);
			a->p[3] = sift_table_beginscan(trel, tsnap, 0, NULL);
		} else if (sub == 22) {
			bool ok = table_scan_getnextslot((TableScanDesc) a->p[0], ForwardScanDirection, (TupleTableSlot *) a->p[1]);
			CHECK_FOR_INTERRUPTS();
			return ok;
		} else if (sub == 18) {
			TupleTableSlot *rows = (TupleTableSlot *) a->p[1];
			bool ok = tuplesort_gettupleslot((Tuplesortstate *) a->p[0], true, false, rows, NULL), nl;
			CHECK_FOR_INTERRUPTS();
			if (ok) {
				a->i[0] = DatumGetInt64(slot_getattr(rows, 1, &nl));
				a->i[1] = DatumGetInt64(slot_getattr(rows, 2, &nl));
			}
			return ok;
		}
	} else if (op == 54) {
		if (sub == 0)
			sift_end_bitmap_scan((TableScanDesc) a->p[0]);
		else if (sub == 1) {
			SiftTblParallel *par = (SiftTblParallel *) a->p[0];
			sift_set_phs_rel((ParallelTableScanDesc) a->p[0], (Relation) a->p[1]);
			par->base.phs_syncscan = false;
			par->base.phs_snapshot_any = false;
			par->base.phs_snapshot_off = 0;
		} else if (sub == 2) {
			SampleScanState *ss = (SampleScanState *) a->p[0];
			return ss->tsmroutine->NextSampleBlock ? ss->tsmroutine->NextSampleBlock(ss, (BlockNumber) a->u[0]) : ((uint32) a->u[1] == InvalidBlockNumber ? 0 : (uint32) a->u[1] + 1);
		} else
			return ((SampleScanState *) a->p[0])->tsmroutine->NextSampleTuple((SampleScanState *) a->p[0], (BlockNumber) a->u[0], (OffsetNumber) a->u[1]);
	} else if (op == 55) {
		if (sub == 10)
			return calls_fn_c(stringToNode((const char *) a->p[0]), a->u[0] ? (void *) 1 : NULL);
		Oid ixoid = (Oid) a->u[0];
		if (a->u[1]) {
			Relation ix = index_open(ixoid, NoLock);
			bool bad = ix->rd_rel->relam != BTREE_AM_OID || RelationGetIndexExpressions(ix) || RelationGetIndexPredicate(ix);
			index_close(ix, NoLock);
			return bad;
		}
		{
			HeapTuple tup = SearchSysCache1(INDEXRELID, ObjectIdGetDatum(ixoid));
			uint64 code = HeapTupleIsValid(tup) ? (((Form_pg_index) GETSTRUCT(tup))->indisunique ? 2 : ((Form_pg_index) GETSTRUCT(tup))->indisexclusion ? 3 : 0) : 0;
			if (HeapTupleIsValid(tup))
				ReleaseSysCache(tup);
			if (code)
				return code;
			{
				Relation idx = index_open(ixoid, AccessShareLock);
				bool bad = calls_fn_c((Node *) RelationGetIndexExpressions(idx), NULL) || calls_fn_c((Node *) RelationGetIndexPredicate(idx), NULL);
				index_close(idx, AccessShareLock);
				return bad ? 4 : 0;
			}
		}
	}
	return 0;
}

static uint64 leaf_f1_pg_tup(SiftTblLeafArgs *a) {
	int64 s = a->i[0];
	if (s >= 50)
		return leaf_f1_pg_tup_ext(a);
	if (s == 0)
		ExecClearTuple((TupleTableSlot *) a->p[0]);
	else if (s == 1)
		ExecStoreVirtualTuple((TupleTableSlot *) a->p[0]);
	else if (s == 5)
		ExecDropSingleTupleTableSlot((TupleTableSlot *) a->p[0]);
	else if (s == 6)
		return (uint64) (uintptr_t) heap_copytuple((HeapTuple) a->p[0]);
	else if (s == 7)
		return (uint64) (uintptr_t) heap_tuple_from_minimal_tuple((MinimalTuple) a->p[0]);
	else if (s == 10) {
		TupleDesc d = (TupleDesc) a->p[0];
		Form_pg_attribute att = TupleDescAttr(d, (int) a->i[1] - 1);
		bool isn = false;
		Datum v = getmissingattr(d, (int) a->i[1], &isn);
		if (!isn)
			v = datumCopy(v, att->attbyval, att->attlen);
		a->u[1] = isn;
		return (uint64) v;
	} else if (s == 14)
		return (uint64) PointerGetDatum(detoast_attr((struct varlena *) DatumGetPointer((Datum) a->u[0])));
	else if (s == 15) {
		Datum d = (Datum) a->u[0];
		Form_pg_attribute att = TupleDescAttr((TupleDesc) a->p[0], (int) a->i[1] - 1);
		if (att->attlen > 0) {
			a->u[1] = att->attlen;
			return (uint64) (uintptr_t) DatumGetPointer(d);
		}
		d = PointerGetDatum(PG_DETOAST_DATUM(d));
		a->u[1] = VARSIZE(DatumGetPointer(d));
		return (uint64) (uintptr_t) DatumGetPointer(d);
	} else if (s == 17)
		return (uint64) heap_compute_data_size((TupleDesc) a->p[0], (Datum *) a->p[1], (bool *) a->p[2]);
	else if (s == 18) {
		HeapTupleHeader th = (HeapTupleHeader) a->p[3];
		TupleDesc d = (TupleDesc) a->p[0];
		HeapTupleHeaderSetNatts(th, d->natts);
		th->t_hoff = (uint8) a->u[0];
		heap_fill_tuple(d, (Datum *) a->p[1], (bool *) a->p[2], (char *) th + a->u[0], (Size) a->u[1], &th->t_infomask, a->i[1] != 0 ? th->t_bits : NULL);
	} else if (s == 22)
		return a->i[1] == 0 ? (uint64) get_element_type((Oid) a->u[0]) : a->i[1] == 1 ? (uint64) getBaseType((Oid) a->u[0]) : (uint64) (get_typtype((Oid) a->u[0]) == TYPTYPE_DOMAIN);
	else if (s == 24)
		CacheInvalidateRelcache((Relation) a->p[0]);
	else if (s == 25) {
		ScanKeyData key;
		ScanKeyInit(&key, 1, BTEqualStrategyNumber, F_OIDEQ, ObjectIdGetDatum((Oid) a->u[0]));
		return (uint64) (uintptr_t) systable_beginscan((Relation) a->p[0], InvalidOid, false, (Snapshot) a->p[1], 1, &key);
	} else if (s == 26) {
		HeapTuple tup = systable_getnext((SysScanDesc) a->p[1]);
		TupleDesc d = RelationGetDescr((Relation) a->p[0]);
		a->p[0] = tup;
		if (HeapTupleIsValid(tup)) {
			bool nl;
			a->p[1] = NameStr(*DatumGetName(heap_getattr(tup, 2, d, &nl)));
			a->p[2] = TextDatumGetCString(heap_getattr(tup, 3, d, &nl));
		}
		return HeapTupleIsValid(tup);
	} else if (s == 27)
		systable_endscan((SysScanDesc) a->p[0]);
	else if (s == 28) {
		FunctionCallInfo fcinfo = (FunctionCallInfo) a->p[0];
		SIFT_ARG_REQUIRED(0, "sift.table_paths_check", "tbl");
		SIFT_ARG_REQUIRED(1, "sift.table_paths_check", "col");
		a->p[0] = NameStr(*PG_GETARG_NAME(1));
		a->p[1] = PG_ARGISNULL(2) ? NULL : text_to_cstring(PG_GETARG_TEXT_PP(2));
		return PG_GETARG_OID(0);
	} else if (s == 31)
		sift_tbl_ops((Relation) a->p[0])->paths_check((Relation) a->p[0], (AttrNumber) a->i[1], (const char *) a->p[1]);
	else if (s == 35) {
		Relation rel = (Relation) a->p[0];
		Bitmapset *attrs = RelationGetIndexAttrBitmap(rel, INDEX_ATTR_BITMAP_HOT_BLOCKING);
		a->p[0] = attrs;
		return !bms_is_empty(attrs) && bms_is_empty(RelationGetIndexAttrBitmap(rel, INDEX_ATTR_BITMAP_SUMMARIZED));
	} else if (s == 36) {
		TupleDesc desc = RelationGetDescr((Relation) a->p[0]);
		MinimalTuple mt = (MinimalTuple) a->p[2];
		HeapTupleData nw = {.t_len = mt->t_len + MINIMAL_TUPLE_OFFSET, .t_data = (HeapTupleHeader) ((char *) mt - MINIMAL_TUPLE_OFFSET)};
		AttrNumber an = (AttrNumber) a->i[1];
		bool on, nn;
		Form_pg_attribute att = TupleDescAttr(desc, an - 1);
		Datum ov = heap_getattr((HeapTuple) a->p[1], an, desc, &on), fv = heap_getattr(&nw, an, desc, &nn);
		return on == nn && (on || datumIsEqual(ov, fv, att->attbyval, att->attlen));
	} else if (s == 38)
		InitMaterializedSRF((FunctionCallInfo) a->p[0], 0);
	else if (s == 39) {
		ReturnSetInfo *rsi = (ReturnSetInfo *) ((FunctionCallInfo) a->p[0])->resultinfo;
		tuplestore_putvalues(rsi->setResult, rsi->setDesc, (Datum *) a->p[1], (bool *) a->p[2]);
	} else if (s == 40)
		return (uint64) sift_result_row((FunctionCallInfo) a->p[0], (Datum *) a->p[1], (bool *) a->p[2]);
	else if (s == 42) {
		List *names = NIL;
		bool ok = SplitIdentifierString(pstrdup((const char *) a->p[0]), ',', &names);
		a->p[0] = names;
		return ok;
	} else if (s == 43)
		return (uint64) lookup_type_cache((Oid) a->u[0], TYPECACHE_LT_OPR)->lt_opr;
	else if (s == 44)
		return (uint64) (uintptr_t) quote_identifier((const char *) a->p[0]);
	else if (s == 45) {
		TupleTableSlot *sl = (TupleTableSlot *) a->p[0];
		if (a->i[1] == 0)
			return (uint64) TTSOpsVirtual.getsysattr(sl, (int) a->i[2], (bool *) a->p[1]);
		if (a->i[1] == 1)
			TTSOpsVirtual.materialize(sl);
		else if (a->i[1] == 2)
			TTSOpsVirtual.copyslot(sl, (TupleTableSlot *) a->p[1]);
		else if (a->i[1] == 3)
			return (uint64) (uintptr_t) TTSOpsVirtual.copy_heap_tuple(sl);
		else if (a->i[1] == 4)
#if PG_VERSION_NUM >= 180000
			return (uint64) (uintptr_t) TTSOpsVirtual.copy_minimal_tuple(sl, (uint32) a->u[0]);
#else
			return (uint64) (uintptr_t) TTSOpsVirtual.copy_minimal_tuple(sl);
#endif
		else
			TTSOpsVirtual.clear(sl);
	} else if (s == 46) {
		if (a->i[1] == 0)
			return (uint64) (uintptr_t) sift_relation_get((Oid) a->u[0]);
		RelationClose((Relation) a->p[0]);
	} else if (s == 47)
		return (uint64) (uintptr_t) GetMemoryChunkContext(a->p[0]);
	else if (s == 48) {
		if (a->i[2] == 1)
			return (uint64) sift_srcwide_type((Oid) a->u[0]);
		if (a->i[2] == 2)
			return (uint64) sift_col_numeric_key((int) a->i[1], (Datum) a->u[0], SIFT_COL_ROUND_NEAREST);
		if (a->i[2] == 3 || a->i[2] == 4) {
			struct varlena *tx = PG_DETOAST_DATUM_PACKED((Datum) a->u[0]);
			a->u[1] = a->i[2] == 3 ? VARSIZE_ANY_EXHDR(tx) : VARSIZE_ANY(tx);
			return (uint64) (uintptr_t) (a->i[2] == 3 ? VARDATA_ANY(tx) : (char *) tx);
		}
		if (a->i[2] == 5) {
			Numeric nm = DatumGetNumeric((Datum) a->u[0]);
			if (numeric_is_nan(nm) || numeric_is_inf(nm))
				return 0;
			a->u[1] = (uint64) sift_col_numeric_key((int) a->i[1], (Datum) a->u[0], SIFT_COL_ROUND_NEAREST);
			return 1;
		}
		{
			Relation rel = (Relation) a->p[0];
			Form_pg_attribute att = TupleDescAttr(RelationGetDescr(rel), (int) a->i[1] - 1);
			a->p[1] = att->attisdropped ? NULL : (void *) makeVar(1, (AttrNumber) a->i[1], att->atttypid, att->atttypmod, att->attcollation, 0);
			a->p[2] = att->attgenerated == ATTRIBUTE_GENERATED_STORED ? (void *) expression_planner((Expr *) build_column_default(rel, att->attnum)) : NULL;
		}
	} else if (s == 49) {
		HeapTuple tp = SearchSysCache3(STATRELATTINH, ObjectIdGetDatum((Oid) a->u[0]), Int16GetDatum((int16) a->i[1]), BoolGetDatum(false));
		if (!HeapTupleIsValid(tp))
			return 0;
		{
			double nd = ((Form_pg_statistic) GETSTRUCT(tp))->stadistinct;
			memcpy(&a->u[1], &nd, sizeof(nd));
		}
		ReleaseSysCache(tp);
		return 1;
	}
	return 0;
}

static uint64 leaf_f1_stor_a(SiftTblLeafArgs *a) {
	int64 s = a->i[0];
	if (s == 1)
		return (uint64) (uintptr_t) sift_dir_copy((const SiftDirSnapshot *) a->p[0]);
	if (s == 2)
		sift_dir_update((Relation) a->p[0], (const SiftDirChange *) a->p[1]);
	else if (s == 3) {
		bool cr = false;
		Buffer b = sift_lane_grow((Relation) a->p[0], a->u[1], (BlockNumber) a->u[0], (int) a->i[1], (Buffer) a->i[2], TBL_PAGE_INIT, PG_UINT32_MAX, (void (*)(Page, Page, Page, void *)) a->p[1], a->p[2], &cr);
		a->u[1] = cr;
		return (uint64) b;
	} else if (s == 4) {
		BlockNumber tail = (BlockNumber) a->u[0];
		int lane = 0;
		Buffer b = sift_lane_lock_tail((Relation) a->p[0], a->u[1], &tail, 1, &lane);
		a->i[1] = lane;
		return (uint64) b;
	} else if (s == 5)
		return (uint64) sift_lane_read_locked((Relation) a->p[0], (BlockNumber) a->u[0], (int) a->i[1]);
	else if (s == 6)
		sift_tomb_append((Relation) a->p[0], (SiftTombLog *) a->p[1], a->u[0], (TransactionId) a->u[1], (CommandId) a->u[2], (SiftTombKind) a->i[1], (uint16) a->u[3], a->u[4]);
	else if (s == 7)
		sift_tomb_edit((const SiftTombAppend *) a->p[0], (const SiftTomb *) a->p[1], (SiftPageEdit *) a->p[2]);
	else if (s == 8)
		sift_tomb_init((SiftTombLog *) a->p[0], (MemoryContext) a->p[1], (SiftDirSnapshot **) a->p[2]);
	else if (s == 9)
		*(SiftSegEntry *) a->p[1] = sift_tomb_new_segment((Relation) a->p[0], (SiftSegKind) a->i[1], (uint8) a->u[0]);
	else if (s == 10)
		*(SiftTombAppend *) a->p[2] = sift_tomb_prepare_update((Relation) a->p[0], (SiftTombLog *) a->p[1], (const SiftTomb *) a->p[3]);
	else if (s == 11)
		sift_tomb_release_update((Relation) a->p[0], (const SiftTombAppend *) a->p[1]);
	else if (s == 12)
		return (uint64) sift_maint_lock((Relation) a->p[0], a->i[1] != 0);
	else if (s == 13)
		sift_maint_unlock((Relation) a->p[0]);
	else if (s == 14)
		sift_maint_replace((Relation) a->p[0], (SiftWriteTarget *) a->p[1], (const uint64 *) a->p[2], (int) a->i[1], (const SiftSegEntry *) a->p[3], (SiftExtent *) a->p[4], (int) a->u[0], (const char *) a->p[5], (TimestampTz) a->u[1], a->u[2]);
	else if (s == 15)
		return (uint64) sift_maint_request_worker((Relation) a->p[0], (SiftWorkerKind) a->i[1]);
	else if (s == 16)
		return (uint64) sift_maint_worker_connect((Datum) a->u[0], (ErrorContextCallback *) a->p[0]);
	else if (s == 17)
		*(SiftFreeStats *) a->p[1] = sift_store_free_stats((Relation) a->p[0]);
	else if (s == 18)
		sift_store_init_meta((SiftWriteTarget *) a->p[0], (const SiftOptions *) a->p[1], (uint32) a->u[0], (const char *) a->p[2]);
	else if (s == 20)
		sift_tbl_net_refresh((Relation) a->p[0], (SiftTblRel *) a->p[1]);
	else if (s == 21)
		return (uint64) (uintptr_t) sift_par_enter(a->i[1] != 0);
	else if (s == 22)
		return (uint64) sift_par_setup((SiftParLeader *) a->p[0], (const char *) a->p[1], (int) a->i[1], (Size) a->u[0], (Size) a->u[1], NULL);
	else if (s == 23)
		return (uint64) sift_par_launch((SiftParLeader *) a->p[0], (const char *) a->p[1], (Relation) a->p[2], (int) a->i[1], NULL);
	else if (s == 24)
		return (uint64) sift_par_launch_workers((SiftParLeader *) a->p[0]);
	else if (s == 25)
		sift_par_wait((SiftParLeader *) a->p[0]);
	else if (s == 26)
		sift_par_end((SiftParLeader *) a->p[0]);
	else if (s == 27)
		sift_par_worker_begin((SiftParWorker *) a->p[0], (shm_toc *) a->p[1]);
	else if (s == 28)
		sift_par_worker_end((SiftParWorker *) a->p[0]);
	else if (s == 30)
		sift_errctx_segment((SiftErrCtx *) a->p[0], a->u[0]);
	else if (s == 32) {
		int next = 0;
		SiftExtent *ext = sift_lane_extents((Relation) a->p[0], (const SiftSegEntry *) a->p[1], &next);
		a->i[1] = next;
		return (uint64) (uintptr_t) ext;
	} else if (s == 33)
		sift_check_inspect((Oid) a->u[0]);
	else if (s == 34)
		(void) sift_tomb_rewrite((Relation) a->p[0], (SiftTombLog *) a->p[1], (SiftTombKeep) a->p[2], a->p[3]);
	else if (s == 35) {
		(void) sift_recycle((Relation) a->p[0]);
		(void) sift_maint_orphan_sweep((Relation) a->p[0]);
		if (a->u[0])
			sift_maint_space_budget((Relation) a->p[0], (SiftRelocatePage) a->p[1], (int) a->i[1], a->u[1]);
	} else if (s == 36)
		return (uint64) (int64) sift_vis_filter_mask((BlockNumber) a->u[0], (uint64 *) a->p[0], (SiftTidTest) a->p[1], a->p[2]);
	else if (s == 37) {
		uint64 gen = 0;
		bool held = false, ok = sift_tbl_load_vblock_in((Relation) a->p[0], (SiftTblSeg *) a->p[1], (int) a->i[1], (BlockNumber) a->u[0], (Page) a->p[2], &gen, &held);
		a->u[1] = gen;
		return ok;
	} else if (s == 38)
		return (uint64) sift_tbl_lock_page((Relation) a->p[0], (const SiftTblSeg *) a->p[1], (uint32) a->u[0]);
	return 0;
}

static uint64 leaf_f1_stor_b(SiftTblLeafArgs *a) {
	int64 s = a->i[0];
	if (s == 0)
		return (uint64) (uintptr_t) sift_cschema_create((MemoryContext) a->p[0], (const SiftColDef *) a->p[1], (int) a->i[1]);
	if (s == 1)
		sift_cbatch_add((SiftColBatch *) a->p[0], (const SiftColRow *) a->p[1]);
	else if (s == 2)
		sift_cbatch_add_ver((SiftColBatch *) a->p[0], (const SiftColRow *) a->p[1], (TransactionId) a->u[0], (CommandId) a->u[1]);
	else if (s == 7)
		return (uint64) (uintptr_t) sift_wt_begin((Relation) a->p[0], (SiftWriteMode) a->i[1]);
	else if (s == 8)
		sift_wt_expect((SiftWriteTarget *) a->p[0], a->u[0]);
	else if (s == 9)
		sift_wt_finish((SiftWriteTarget *) a->p[0]);
	else if (s == 45)
		return (uint64) sift_cseg_dirty((SiftColSegment *) a->p[0], (uint32) a->u[0]);
	else if (s == 48)
		return (uint64) sift_cseg_unit_sb((SiftColSegment *) a->p[0], (uint32) a->u[0]);
	else if (s == 49)
		sift_col_merge_segments((Relation) a->p[0], (const SiftColSchema *) a->p[1], (const SiftCcPolicy *) a->p[2], (const SiftCPaggSpec *) a->p[3], (const SiftSegEntry *) a->p[4], (int) a->i[1], (int) a->i[2], (bool (*)(void *, TransactionId, CommandId)) a->p[5], a->p[6]);
	else if (s == 50)
		return (uint64) (uintptr_t) sift_col_shred_create_for((MemoryContext) a->p[0], (TupleDesc) a->p[1], (int) a->i[1], (const char *) a->p[2]);
	else if (s == 55) {
#ifdef SIFT_TESTING
		sift_test_cube_damage((const SiftColSchema *) a->p[0], NULL, (const uint8 *) a->p[1], (uint32) a->u[0], NULL, 0, (MemoryContext) a->p[2], (SiftTestDamage *) a->p[3]);
#endif
	} else if (s == 58)
		return (uint64) (uintptr_t) sift_cbatch_create((MemoryContext) a->p[0], (const SiftColSchema *) a->p[1]);
	else if (s == 68)
		return (uint64) sift_srczone_preds((SiftSrcZoneTests *) a->p[0], (MemoryContext) a->p[1], (const int *) a->p[2], (const SiftSrcConst *) a->p[3], (const SiftSrcPrune *) a->p[4], (int) a->i[1], (SiftColPred *) a->p[5]);
	else if (s == 76)
		sift_col_shred_row((SiftColShredAdapter *) a->p[0], (const Datum *) a->p[1], (const bool *) a->p[2], (SiftColRow *) a->p[3], (const int *) a->p[4], CurrentMemoryContext);
	return 0;
}

SiftStatus sift_tbl_leaf_f1_op(uint32 op, SiftTblLeafArgs *a, SiftErrBuf *err) {
	SiftStatus st;
	SIFT_HOST_TRY(err, st) {
		if (op == 300)
			a->u[0] = leaf_f1_pg_buf(a);
		else if (op == 301)
			a->u[0] = leaf_f1_pg_xact(a);
		else if (op == 302)
			a->u[0] = leaf_f1_pg_tup(a);
		else if (op == 303)
			a->u[0] = leaf_f1_stor_a(a);
		else if (op == 304)
			a->u[0] = leaf_f1_stor_b(a);
	}
	SIFT_HOST_CATCH();
	return st;
}
