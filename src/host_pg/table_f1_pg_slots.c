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
#include "col/f1/src_wide.h"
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

extern void sift_table_pg_buffer_page(Buffer in_buffer, Page *out_page, BlockNumber *out_block);

void
sift_table_pg_buffer_page(Buffer in_buffer, Page *out_page, BlockNumber *out_block)
{
	*out_block = BufferGetBlockNumber(in_buffer);
	*out_page = BufferGetPage(in_buffer);
}

extern SiftStatus sift_table_pg_blocks(Relation in_relation, BlockNumber *out_value, SiftErrBuf *err);

SiftStatus
sift_table_pg_blocks(Relation in_relation, BlockNumber *out_value, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		*out_value = RelationGetNumberOfBlocks(in_relation);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern void sift_table_pg_page_init(Page in_page, uint16 in_uint16, uint64 in_amount);

void
sift_table_pg_page_init(Page in_page, uint16 in_uint16, uint64 in_amount)
{
	sift_page_init(in_page, in_uint16, in_amount);
}

extern SiftStatus sift_table_pg_edit_begin(SiftPageEdit *pageedit, Size in_size, Buffer in_buffer,
                                           SiftErrBuf *err);

SiftStatus
sift_table_pg_edit_begin(SiftPageEdit *pageedit, Size in_size, Buffer in_buffer, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		sift_page_edit_begin(pageedit, in_buffer, in_size);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_edit_end(Relation in_relation, SiftPageEdit *pageedit, int in_number,
                                         SiftErrBuf *err);

SiftStatus
sift_table_pg_edit_end(Relation in_relation, SiftPageEdit *pageedit, int in_number, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		sift_page_edit_end(in_relation, pageedit, in_number);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_edit_extra(SiftPageEdit *pageedit, Size in_size, Size in_size2,
                                           SiftErrBuf *err);

SiftStatus
sift_table_pg_edit_extra(SiftPageEdit *pageedit, Size in_size, Size in_size2, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		sift_page_edit_extra(pageedit, in_size, in_size2);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_xlog_start(Relation in_relation, SiftXlog *in_xlog, SiftErrBuf *err);

SiftStatus
sift_table_pg_xlog_start(Relation in_relation, SiftXlog *in_xlog, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		*in_xlog = sift_xlog_start(in_relation);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_xlog_register(SiftXlog *in_xlog, int in_number, Buffer in_buffer,
                                              Page *out_value, SiftErrBuf *err);

SiftStatus
sift_table_pg_xlog_register(SiftXlog *in_xlog, int in_number, Buffer in_buffer, Page *out_value,
                            SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		*out_value = sift_xlog_register(in_xlog, in_buffer, in_number);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_xlog_finish(SiftXlog *in_xlog, SiftErrBuf *err);

SiftStatus
sift_table_pg_xlog_finish(SiftXlog *in_xlog, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		sift_xlog_finish(in_xlog);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern void sift_table_pg_xlog_abort(SiftXlog *in_xlog);

void
sift_table_pg_xlog_abort(SiftXlog *in_xlog)
{
	sift_xlog_abort(in_xlog);
}

extern SiftStatus sift_table_pg_create_storage(const RelFileLocator *relfilelocator, char in_kind,
                                               TransactionId *out_xmin, MultiXactId *out_oldest,
                                               SiftErrBuf *err);

SiftStatus
sift_table_pg_create_storage(const RelFileLocator *relfilelocator, char in_kind, TransactionId *out_xmin,
                             MultiXactId *out_oldest, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		const RelFileLocator *nl = relfilelocator;
		char pers = in_kind;
		SMgrRelation sr = RelationCreateStorage(*nl, pers, true);
		if (pers == RELPERSISTENCE_UNLOGGED)
		{
			smgrcreate(sr, INIT_FORKNUM, false);
			log_smgrcreate(nl, INIT_FORKNUM);
		}
		smgrclose(sr);
		*out_oldest = GetOldestMultiXactId();
		*out_xmin = RecentXmin;
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_truncate(Relation in_relation, SiftErrBuf *err);

SiftStatus
sift_table_pg_truncate(Relation in_relation, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		RelationTruncate(in_relation, 0);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_copy_storage(Relation in_relation, const RelFileLocator *relfilelocator,
                                             SiftErrBuf *err);

SiftStatus
sift_table_pg_copy_storage(Relation in_relation, const RelFileLocator *relfilelocator, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		Relation rel = in_relation;
		const RelFileLocator *nl = relfilelocator;
		SMgrRelation d = smgropen(*nl, rel->rd_backend);
		char pers = rel->rd_rel->relpersistence;
		RelationCreateStorage(*nl, pers, true);
		FlushRelationBuffers(rel);
		RelationCopyStorage(RelationGetSmgr(rel), d, MAIN_FORKNUM, pers);
		for (ForkNumber f = MAIN_FORKNUM + 1; f <= MAX_FORKNUM; f++)
		{
			if (smgrexists(RelationGetSmgr(rel), f))
			{
				smgrcreate(d, f, false);
				if (pers == RELPERSISTENCE_PERMANENT ||
				    (pers == RELPERSISTENCE_UNLOGGED && f == INIT_FORKNUM))
					log_smgrcreate(nl, f);
				RelationCopyStorage(RelationGetSmgr(rel), d, f, pers);
			}
		}
		RelationDropStorage(rel);
		smgrclose(d);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_estimate_size(Relation in_relation, int32 *in_int32, BlockNumber *blocknumber,
                                              double *in_double, double *in_double2, SiftErrBuf *err);

SiftStatus
sift_table_pg_estimate_size(Relation in_relation, int32 *in_int32, BlockNumber *blocknumber,
                            double *in_double, double *in_double2, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		table_block_relation_estimate_size(in_relation, in_int32, blocknumber, in_double, in_double2,
		                                   MAXALIGN(sizeof(SiftTblRec)) + sizeof(uint16),
		                                   BLCKSZ - SizeOfPageHeaderData);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_read_next(ReadStream *readstream, bool *out_value, SiftErrBuf *err);

SiftStatus
sift_table_pg_read_next(ReadStream *readstream, bool *out_value, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		Buffer buf = read_stream_next_buffer(readstream, NULL);
		if (BufferIsValid(buf))
			ReleaseBuffer(buf);
		*out_value = BufferIsValid(buf);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_calls_function(const char *in_str, bool in_bool, bool *out_value,
                                               SiftErrBuf *err);

SiftStatus
sift_table_pg_calls_function(const char *in_str, bool in_bool, bool *out_value, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		*out_value = calls_fn_c(stringToNode(in_str), in_bool ? (void *)1 : NULL);
	}
	SIFT_HOST_CATCH();
	return status;
}

extern SiftStatus sift_table_pg_index_restrictions(Oid in_oid, bool in_bool, int *out_value, SiftErrBuf *err);

SiftStatus
sift_table_pg_index_restrictions(Oid in_oid, bool in_bool, int *out_value, SiftErrBuf *err)
{
	SiftStatus status;

	SIFT_HOST_TRY(err, status)
	{
		Oid ixoid = in_oid;
		if (in_bool)
		{
			Relation ix = index_open(ixoid, NoLock);
			bool bad = ix->rd_rel->relam != BTREE_AM_OID || RelationGetIndexExpressions(ix) ||
			           RelationGetIndexPredicate(ix);
			index_close(ix, NoLock);
			{
				*out_value = bad;
				goto done;
			}
		}
		{
			HeapTuple tup = SearchSysCache1(INDEXRELID, ObjectIdGetDatum(ixoid));
			uint64 code = HeapTupleIsValid(tup) ? (((Form_pg_index)GETSTRUCT(tup))->indisunique      ? 2
			                                       : ((Form_pg_index)GETSTRUCT(tup))->indisexclusion ? 3
			                                                                                         : 0)
			                                    : 0;
			if (HeapTupleIsValid(tup))
				ReleaseSysCache(tup);
			if (code)
			{
				*out_value = code;
				goto done;
			}
			{
				Relation idx = index_open(ixoid, AccessShareLock);
				bool bad = calls_fn_c((Node *)RelationGetIndexExpressions(idx), NULL) ||
				           calls_fn_c((Node *)RelationGetIndexPredicate(idx), NULL);
				index_close(idx, AccessShareLock);
				{
					*out_value = bad ? 4 : 0;
					goto done;
				}
			}
		}
	done:
		(void)0;
	}
	SIFT_HOST_CATCH();
	return status;
}
