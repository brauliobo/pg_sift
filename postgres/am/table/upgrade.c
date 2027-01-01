#include "postgres.h"
#include "optimizer/pathnode.h"
#include "storage/lock.h"
#include "storage/proc.h"
#include "access/table.h"
#include "access/twophase.h"
#include "access/xlogutils.h"
#include "catalog/pg_am.h"
#include "executor/executor.h"
#include "optimizer/plancat.h"
#include "parser/parsetree.h"
#include "utils/syscache.h"
#include "agg/engine.h"
#include "col/granule/filter.h"
#include "col/f2/scan/int.h"
#include "core/cachebudget.h"
#include "core/runtime.h"
#include "core/f2/ffi.h"
#include "core/pg.h"
#include "core/store/ops.h"
#include "postgres/ffi.h"
#include "table/f2/ffi.h"
#include "postgres/callbacks/am.h"
extern const struct {
	void (*sift_rs_cd_touched_foreign_install)(void);
	void (*sift_rs_cdxl_apply)(Page page, Page dpage, const SiftColDeltaBatch *b);
	void (*sift_rs_cddir_apply_tail)(Page tpage, BlockNumber dblk, uint32 ntot, const SiftXlCddirAppend *rec);
	void (*sift_rs_cddir_apply_both)(Page dpage, BlockNumber dblk, Page tpage, const SiftXlCddirAppend *rec, const SiftXlCddirNewHdr *nh, const SiftColDeltaDirEntry *ents, const SiftCdCoverage *cov, uint32 ncov);
	const SiftTblF2Prune * (*sift_rs_f2_pr_build_prune)(Relation rel, SiftF2Store *st, const SiftColPred *preds, int npreds, uint64 bloom);
} sift_fn_tbl_18_cd_helpers;
#define sift_rs_cd_touched_foreign_install (sift_fn_tbl_18_cd_helpers.sift_rs_cd_touched_foreign_install)
#define sift_rs_cdxl_apply (sift_fn_tbl_18_cd_helpers.sift_rs_cdxl_apply)
#define sift_rs_cddir_apply_tail (sift_fn_tbl_18_cd_helpers.sift_rs_cddir_apply_tail)
#define sift_rs_cddir_apply_both (sift_fn_tbl_18_cd_helpers.sift_rs_cddir_apply_both)
#define sift_rs_f2_pr_build_prune (sift_fn_tbl_18_cd_helpers.sift_rs_f2_pr_build_prune)
extern const struct {
	void (*sift_rs_f2_par_reg_add)(void *ps, const void *prune, const void *orig, bool is_real);
	bool (*sift_rs_f2_par_reg_take)(void *ps, const void **prune_out, const void **orig_out, bool *is_real_out);
	bool (*sift_rs_epq_reg_has)(int kind, void *ps);
	void (*sift_rs_epq_reg_add)(void *mt_ps, const void *mt_orig, void *left_ps, const void *left_orig, uint64 scope_id);
	void (*sift_rs_epq_reg_mt_enter)(void *ps, const void **orig_out, uint64 *scope_out, uint64 *prev_out);
	const void * (*sift_rs_epq_reg_left_clear)(void *ps);
} sift_fn_tbl_11_scan_prune;
#define sift_rs_f2_par_reg_add (sift_fn_tbl_11_scan_prune.sift_rs_f2_par_reg_add)
#define sift_rs_f2_par_reg_take (sift_fn_tbl_11_scan_prune.sift_rs_f2_par_reg_take)
#define sift_rs_epq_reg_has (sift_fn_tbl_11_scan_prune.sift_rs_epq_reg_has)
#define sift_rs_epq_reg_add (sift_fn_tbl_11_scan_prune.sift_rs_epq_reg_add)
#define sift_rs_epq_reg_mt_enter (sift_fn_tbl_11_scan_prune.sift_rs_epq_reg_mt_enter)
#define sift_rs_epq_reg_left_clear (sift_fn_tbl_11_scan_prune.sift_rs_epq_reg_left_clear)
#define F2_LEAF(ret, name, params) extern ret name params; ret name params
typedef struct F2SlotShell {
	VirtualTupleTableSlot base;
	void *rs;
} F2SlotShell;
static const size_t f2_pg_off[] = {
	sizeof(SiftTblScanHeader) + sizeof(void *),
	offsetof(TableScanDescData, rs_flags),
	offsetof(TableScanDescData, rs_parallel),
	offsetof(SiftTblScanHeader, ops),
	sizeof(SiftTblScanHeader),
	offsetof(TupleTableSlot, tts_mcxt),
	offsetof(TupleTableSlot, tts_tid),
	offsetof(TupleTableSlot, tts_tableOid),
	offsetof(F2SlotShell, rs),
	offsetof(FormData_pg_attribute, atttypmod),
	offsetof(FormData_pg_attribute, attbyval),
	offsetof(FormData_pg_attribute, attalign),
	offsetof(FormData_pg_attribute, attidentity),
	offsetof(FormData_pg_attribute, attgenerated),
	offsetof(FormData_pg_attribute, attisdropped),
	offsetof(FormData_pg_attribute, attcollation),
	offsetof(FormData_pg_class, relhastriggers),
	offsetof(FormData_pg_class, relreplident),
	sizeof(SnapshotData),
	offsetof(SnapshotData, snapXactCompletionCount),
	offsetof(FormData_pg_class, relkind),
	offsetof(FormData_pg_class, relpersistence),
	offsetof(IndexScanDescData, xs_itup),
	offsetof(IndexScanDescData, xs_itupdesc),
	offsetof(IndexScanDescData, xs_hitup),
	offsetof(IndexScanDescData, xs_hitupdesc),
	offsetof(IndexScanDescData, xs_heaptid),
	offsetof(IndexScanDescData, xs_recheck),
	(size_t) AMOID,
	(size_t) NAMESPACEOID,
	(size_t) PROCOID,
	(size_t) OPEROID,
	(size_t) RELOID,
	(size_t) INDEXRELID,
	offsetof(TupleDescData, constr),
	(size_t) OBJECT_TABLE,
};
F2_LEAF(const size_t *, sift_f2_pg_off, (void)) {
	return f2_pg_off;
}
typedef struct CSiftXlCdAppend {
	uint32 nbytes;
	uint16 nentries, page_flags, dir_flags, pad;
	uint32 granule_lo, granule_hi, pad2;
	uint64 part_gen;
	FullTransactionId min_xid, max_xid;
	uint64 part_gen_bloom, attnum_bloom, tid_bloom;
} CSiftXlCdAppend;
#ifdef SIFT_TESTING
bool sift_test_col_delta = true;
bool sift_test_headered_strings = false;
int sift_test_esc_buckets = 0;
uint64 sift_test_cddir_v2_neg_hits = 0;
uint64 sift_test_cddir_dsm_hits = 0;
#endif
#define sift_tbl_f2_fetch_cost_eval ((double (*)(bool is_index_only, double rows, int attrs, bool follows_storage)) sift_vtbl_table_host_pg[27])
extern bool sift_tbl_f2_options_unapplied_c(Relation rel);
extern bool sift_tbl_f2_row_ends_c(Relation rel, uint64 tid, TransactionId *xmin, CommandId *cmin, TransactionId *xmax, CommandId *cmax);
#define sift_tbl_f2_upgrade_run ((bool (*)(Oid relid)) sift_vtbl_table_host_pg[52])
#define sift_tbl_f2_copy_for_cluster_rs ((void (*)(Relation o, Relation n, TransactionId ox, TransactionId *xc, MultiXactId *mc, double *nt, double *tv, double *td)) sift_vtbl_table_host_pg[26])
#define sift_tbl_f2_scan_analyze_next_tuple_rs ((bool (*)(TableScanDesc sc, double *lv, double *dd, TupleTableSlot *sl)) sift_vtbl_table_host_pg[37])
extern void sift_rs_f2_sl_init(TupleTableSlot *s);
extern void sift_rs_f2_sl_release(TupleTableSlot *s);
extern void sift_rs_f2_sl_clear(TupleTableSlot *s);
extern void sift_rs_f2_sl_getsome(TupleTableSlot *s, int n);
extern Datum sift_rs_f2_sl_getsys(TupleTableSlot *s, int a, bool *isn);
extern bool sift_rs_f2_sl_is_cur(TupleTableSlot *s);
extern void sift_rs_f2_sl_mat(TupleTableSlot *s);
extern void sift_rs_f2_sl_fill_all(TupleTableSlot *s);
#define sift_tbl_f2_index_fetch_begin_rs ((struct IndexFetchTableData *(*)(Relation r)) sift_vtbl_table_host_pg[32])
extern void sift_rs_f2_vacuum_entry(Relation r, const struct VacuumParams *params, BufferAccessStrategy bs, bool em);
#define sift_rs_mx_lower_filter ((bool (*)(const SiftMxMembers *s, TransactionId xid, int keep_mode, MultiXactMember *dst, int *out_n)) sift_vtbl_table_host_pg[16])
#define sift_rs_epq_reset_xact ((void (*)(void)) sift_vtbl_table_host_pg[12])
#define sift_rs_epq_scope_leave ((void (*)(uint64 scope_id, uint64 prev_scope_id)) sift_vtbl_table_host_pg[14])
#define sift_rs_epq_scope_alloc ((uint64 (*)(void)) sift_vtbl_table_host_pg[13])
#define sift_rs_f2_par_reg_gone ((void (*)(void *ps)) sift_vtbl_table_host_pg[15])
#define sift_rs_epq_reg_gone ((void (*)(void *ps)) sift_vtbl_table_host_pg[11])
void sift_tbl_v2_check_diagnostic_c(struct SiftCheck *ck, Relation rel) {
	SiftErrCtx ctx;
	sift_errctx_push_diagnostic(&ctx, RelationGetRelid(rel));
	sift_f2_check_relation(ck, rel);
	sift_errctx_pop(&ctx);
}
#define SIFT_TBL_F2_SCOPED(type, fn, params, rel, args) \
	type fn##_in_scope params { SiftErrCtx ctx; type ret; sift_errctx_push(&ctx, RelationGetRelid(rel)); ret = fn args; sift_errctx_pop(&ctx); return ret; }
#define SIFT_TBL_F2_SCOPED_VOID(fn, params, rel, args) \
	static void fn##_in_scope params { SiftErrCtx ctx; sift_errctx_push(&ctx, RelationGetRelid(rel)); fn args; sift_errctx_pop(&ctx); }
SIFT_TBL_F2_SCOPED(TableScanDesc, sift_tbl_f2_scan_begin, (Relation rel, Snapshot snap, int nkeys, struct ScanKeyData *key, ParallelTableScanDesc pscan, uint32 flags), rel, (rel, snap, nkeys, key, pscan, flags))
SIFT_TBL_F2_SCOPED_VOID(sift_tbl_f2_scan_rescan,
						(TableScanDesc scan, struct ScanKeyData *key, bool set_params, bool allow_strat, bool allow_sync, bool allow_pagemode),
						scan->rs_rd, (scan, key, set_params, allow_strat, allow_sync, allow_pagemode))
SIFT_TBL_F2_SCOPED(bool, sift_tbl_f2_scan_getnextslot, (TableScanDesc scan, ScanDirection dir, TupleTableSlot *slot), scan->rs_rd, (scan, dir, slot))
SIFT_TBL_F2_SCOPED_VOID(sift_tbl_f2_scan_set_tidrange, (TableScanDesc scan, ItemPointer mintid, ItemPointer maxtid), scan->rs_rd, (scan, mintid, maxtid))
SIFT_TBL_F2_SCOPED(bool, sift_tbl_f2_scan_getnextslot_tidrange, (TableScanDesc scan, ScanDirection dir, TupleTableSlot *slot), scan->rs_rd, (scan, dir, slot))
SIFT_TBL_F2_SCOPED(Size, sift_tbl_f2_parallelscan_estimate, (Relation rel), rel, (rel))
SIFT_TBL_F2_SCOPED(bool, sift_tbl_f2_index_fetch_tuple, (IndexFetchTableData *scan, ItemPointer tid, Snapshot snap, TupleTableSlot *slot, bool *again, bool *dead), scan->rel, (scan, tid, snap, slot, again, dead))
SIFT_TBL_F2_SCOPED(bool, sift_tbl_f2_fetch_row_scoped, (Relation rel, ItemPointer tid, Snapshot snap, TupleTableSlot *slot), rel, (rel, tid, snap, slot))
SIFT_TBL_F2_SCOPED_VOID(sift_tbl_f2_tuple_get_latest_tid, (TableScanDesc scan, ItemPointer tid), scan->rs_rd, (scan, tid))
SIFT_TBL_F2_SCOPED(bool, sift_tbl_f2_tuple_satisfies_snapshot, (Relation rel, TupleTableSlot *slot, Snapshot snap), rel, (rel, slot, snap))
SIFT_TBL_F2_SCOPED(TM_Result, sift_tbl_f2_tuple_delete,
				   (Relation rel, ItemPointer tid, CommandId cid, Snapshot snap, Snapshot crosscheck, bool wait, TM_FailureData *tmfd, bool moving),
				   rel, (rel, tid, cid, snap, crosscheck, wait, tmfd, moving))
SIFT_TBL_F2_SCOPED(TM_Result, sift_tbl_f2_tuple_update,
				   (Relation rel, ItemPointer otid, TupleTableSlot *slot, CommandId cid, Snapshot snap, Snapshot crosscheck, bool wait, TM_FailureData *tmfd, LockTupleMode *lockmode, TU_UpdateIndexes *update_indexes),
				   rel, (rel, otid, slot, cid, snap, crosscheck, wait, tmfd, lockmode, update_indexes))
SIFT_TBL_F2_SCOPED(TM_Result, sift_tbl_f2_tuple_lock,
				   (Relation rel, ItemPointer tid, Snapshot snap, TupleTableSlot *slot, CommandId cid, LockTupleMode mode, LockWaitPolicy wait_policy, uint8 flags, TM_FailureData *tmfd),
				   rel, (rel, tid, snap, slot, cid, mode, wait_policy, flags, tmfd))
SIFT_TBL_F2_SCOPED(TransactionId, sift_tbl_f2_index_delete_tuples, (Relation rel, TM_IndexDeleteOp *delstate), rel, (rel, delstate))
SIFT_TBL_F2_SCOPED(bool, sift_tbl_f2_scan_analyze_next_block, (TableScanDesc scan, ReadStream *stream), scan->rs_rd, (scan, stream))
SIFT_TBL_F2_SCOPED(bool, sift_tbl_f2_scan_analyze_next_tuple, (TableScanDesc scan, SIFT_TAM_ANALYZE_XMIN double *live, double *dead, TupleTableSlot *slot), scan->rs_rd, (scan, SIFT_TAM_ANALYZE_XMIN_ARG live, dead, slot))
SIFT_TBL_F2_SCOPED(bool, sift_tbl_f2_scan_sample_next_block, (TableScanDesc scan, struct SampleScanState *state), scan->rs_rd, (scan, state))
SIFT_TBL_F2_SCOPED(bool, sift_tbl_f2_scan_sample_next_tuple, (TableScanDesc scan, struct SampleScanState *state, TupleTableSlot *slot), scan->rs_rd, (scan, state, slot))
#if PG_VERSION_NUM >= 180000
SIFT_TBL_F2_SCOPED(bool, sift_tbl_f2_scan_bitmap_next_tuple, (TableScanDesc scan, TupleTableSlot *slot, bool *recheck, uint64 *lossy, uint64 *exact), scan->rs_rd, (scan, slot, recheck, lossy, exact))
#endif
SIFT_TBL_F2_SCOPED(int, sift_tbl_f2_fetch_filter_page, (IndexFetchTableData *fetch, Snapshot snap, BlockNumber vblock, uint64 *offmask), fetch->rel, (fetch, snap, vblock, offmask))
SIFT_TBL_F2_SCOPED(uint64, sift_tbl_f2_fetch_order, (IndexFetchTableData *fetch, const ItemPointerData *tid), fetch->rel, (fetch, tid))
SIFT_TAM_DELETE_ADAPTER(sift_tbl_f2_tuple_delete_in_scope)
SIFT_TAM_UPDATE_ADAPTER(sift_tbl_f2_tuple_update_in_scope)
const TupleTableSlotOps *sift_tbl_f2_slot_callbacks(Relation r pg_attribute_unused()) { return sift_f2_slot_ops(); }
bool sift_tbl_f2_relation_needs_toast_table(Relation r pg_attribute_unused()) { return false; }
void sift_tbl_f2_relation_copy_for_cluster(Relation o, Relation n, Relation oi pg_attribute_unused(),
									  bool us pg_attribute_unused(), TransactionId ox,
									  SIFT_TAM_CLUSTER_SNAPSHOT TransactionId *xc, MultiXactId *mc, double *nt,
									  double *tv, double *td)
{
	sift_tbl_f2_copy_for_cluster_rs(o, n, ox, xc, mc, nt, tv, td);
}
bool sift_tbl_f2_scan_analyze_next_tuple(TableScanDesc sc, SIFT_TAM_ANALYZE_XMIN double *lv, double *dd, TupleTableSlot *sl) { return sift_tbl_f2_scan_analyze_next_tuple_rs(sc, lv, dd, sl); }
struct IndexFetchTableData *sift_tbl_f2_index_fetch_begin(Relation r SIFT_TAM_FLAGS_PARAM) { return sift_tbl_f2_index_fetch_begin_rs(r); }
void sift_tbl_f2_relation_vacuum(Relation r, SIFT_TAM_VACUUM_PARAMS, BufferAccessStrategy bs) {
	sift_phase_visit(sift_resource_id(core_maint_partition, relation_vacuum_visits, count));
	sift_rs_f2_vacuum_entry(r, params, bs, false);
}
void sift_tbl_f2_vacuum(Relation r, SIFT_TAM_VACUUM_PARAMS, BufferAccessStrategy bs, bool em) { sift_rs_f2_vacuum_entry(r, params, bs, em); }
static TupleTableSlotOps f2_slot_ops;
static void f2_sl_copy(TupleTableSlot *d, TupleTableSlot *s) {
	sift_rs_f2_sl_clear(d);
	TTSOpsVirtual.copyslot(d, s);
	d->tts_tid = s->tts_tid;
	d->tts_tableOid = s->tts_tableOid;
}
static HeapTuple f2_sl_copy_heap(TupleTableSlot *s) {
	HeapTuple t;
	sift_rs_f2_sl_fill_all(s);
	t = TTSOpsVirtual.copy_heap_tuple(s);
	t->t_self = s->tts_tid;
	t->t_tableOid = s->tts_tableOid;
	return t;
}
static MinimalTuple f2_sl_copy_min(TupleTableSlot *s SIFT_SLOT_COPY_EXTRA_PARAM) {
	sift_rs_f2_sl_fill_all(s);
	return TTSOpsVirtual.copy_minimal_tuple(s SIFT_SLOT_COPY_EXTRA_ARG);
}
const TupleTableSlotOps *sift_f2_slot_ops(void) {
	if (f2_slot_ops.init == NULL) {
		TupleTableSlotOps *ops = &f2_slot_ops;
		*ops = TTSOpsVirtual;
		ops->base_slot_size = sizeof(F2SlotShell);
		ops->init = sift_rs_f2_sl_init;
		ops->release = sift_rs_f2_sl_release;
		ops->clear = sift_rs_f2_sl_clear;
		ops->getsomeattrs = sift_rs_f2_sl_getsome;
		ops->getsysattr = sift_rs_f2_sl_getsys;
		ops->is_current_xact_tuple = sift_rs_f2_sl_is_cur;
		ops->materialize = sift_rs_f2_sl_mat;
		ops->copyslot = f2_sl_copy;
		ops->copy_heap_tuple = f2_sl_copy_heap;
		ops->copy_minimal_tuple = f2_sl_copy_min;
	}
	return &f2_slot_ops;
}
const TableAmRoutine sift_tbl_v2_methods = {
	.type = T_TableAmRoutine, .slot_callbacks = sift_tbl_f2_slot_callbacks,
	.scan_begin = sift_tbl_f2_scan_begin_in_scope, .scan_end = sift_tbl_f2_scan_end,
	.scan_rescan = sift_tbl_f2_scan_rescan_in_scope, .scan_getnextslot = sift_tbl_f2_scan_getnextslot_in_scope,
	.scan_set_tidrange = sift_tbl_f2_scan_set_tidrange_in_scope, .scan_getnextslot_tidrange = sift_tbl_f2_scan_getnextslot_tidrange_in_scope,
	.parallelscan_estimate = sift_tbl_f2_parallelscan_estimate_in_scope, .parallelscan_initialize = sift_tbl_f2_parallelscan_initialize,
	.parallelscan_reinitialize = sift_tbl_f2_parallelscan_reinitialize, .index_fetch_begin = sift_tbl_f2_index_fetch_begin,
	.index_fetch_reset = sift_tbl_f2_index_fetch_reset, .index_fetch_end = sift_tbl_f2_index_fetch_end,
	.index_fetch_tuple = sift_tbl_f2_index_fetch_tuple_in_scope, .tuple_fetch_row_version = sift_tbl_f2_fetch_row_scoped_in_scope,
	.tuple_tid_valid = sift_tbl_f2_tuple_tid_valid, .tuple_get_latest_tid = sift_tbl_f2_tuple_get_latest_tid_in_scope,
	.tuple_satisfies_snapshot = sift_tbl_f2_tuple_satisfies_snapshot_in_scope, .index_delete_tuples = sift_tbl_f2_index_delete_tuples_in_scope,
	.tuple_insert = sift_tbl_f2_tuple_insert, .tuple_insert_speculative = sift_tbl_f2_tuple_insert_speculative,
	.tuple_complete_speculative = sift_tbl_f2_tuple_complete_speculative, .multi_insert = sift_tbl_f2_multi_insert,
	.tuple_delete = SIFT_TAM(sift_tbl_f2_tuple_delete_in_scope), .tuple_update = SIFT_TAM(sift_tbl_f2_tuple_update_in_scope),
	.tuple_lock = sift_tbl_f2_tuple_lock_in_scope, .finish_bulk_insert = sift_tbl_f2_finish_bulk_insert,
	.relation_set_new_filelocator = sift_tbl_f2_relation_set_new_filelocator, .relation_nontransactional_truncate = sift_tbl_f2_relation_nontransactional_truncate,
	.relation_copy_data = sift_tbl_f2_relation_copy_data, .relation_copy_for_cluster = sift_tbl_f2_relation_copy_for_cluster,
	.relation_vacuum = sift_tbl_f2_relation_vacuum, .scan_analyze_next_block = sift_tbl_f2_scan_analyze_next_block_in_scope,
	.scan_analyze_next_tuple = sift_tbl_f2_scan_analyze_next_tuple_in_scope, .index_build_range_scan = sift_tbl_f2_index_build_range_scan,
	.index_validate_scan = sift_tbl_f2_index_validate_scan, .relation_size = table_block_relation_size,
	.relation_needs_toast_table = sift_tbl_f2_relation_needs_toast_table, .relation_estimate_size = sift_tbl_f2_relation_estimate_size,
	SIFT_TAM_BITMAP_TUPLE(sift_tbl_f2_scan_bitmap_next_tuple_in_scope)
	.scan_sample_next_block = sift_tbl_f2_scan_sample_next_block_in_scope, .scan_sample_next_tuple = sift_tbl_f2_scan_sample_next_tuple_in_scope,
};
PG_FUNCTION_INFO_V1(sift_upgrade_table);
Datum sift_upgrade_table(PG_FUNCTION_ARGS) { PG_RETURN_BOOL(sift_tbl_f2_upgrade_run(PG_GETARG_OID(0))); }
static bool f2_cost_bounded_follows_storage(PlannerInfo *root, const IndexPath *path) {
	const IndexOptInfo *index = path->indexinfo;
	bool lower = false, upper = false, matches;
	Relation rel;
	const SiftF2Store *store;
	AttrNumber key;
	if (index->relam != BTREE_AM_OID || index->indexkeys[0] <= 0 || index->indpred != NIL || path->path.param_info != NULL)
		return false;
	foreach_node(IndexClause, clause, path->indexclauses) {
		if (clause->indexcol != 0 || clause->lossy)
			return false;
		foreach_node(RestrictInfo, qual, clause->indexquals) {
			int st;
			if (!IsA(qual->clause, OpExpr))
				return false;
			st = get_op_opfamily_strategy(castNode(OpExpr, qual->clause)->opno, index->opfamily[0]);
			lower |= st >= BTEqualStrategyNumber && st <= BTGreaterStrategyNumber;
			upper |= st >= BTLessStrategyNumber && st <= BTEqualStrategyNumber;
		}
	}
	if (!lower || !upper)
		return false;
	rel = table_open(planner_rt_fetch(index->rel->relid, root)->relid, NoLock);
	store = sift_f2_store_open(rel);
	key = store->nkey > 0 ? store->leaf_attno[store->key_cols[0]] : InvalidAttrNumber;
	matches = key == index->indexkeys[0] && store->opfamily[key] == index->opfamily[0];
	table_close(rel, NoLock);
	return matches;
}
static Cost f2_fetch_cost_cb(PlannerInfo *root, const IndexPath *path, double rows, double corr pg_attribute_unused()) {
	bool is_io = path->path.pathtype == T_IndexOnlyScan;
	return sift_tbl_f2_fetch_cost_eval(is_io, rows, Max(1, list_length(path->path.pathtarget->exprs)), !is_io && rows > 1 && f2_cost_bounded_follows_storage(root, path));
}
static void f2_index_costestimate(PlannerInfo *root, IndexPath *path, double lc, Cost *st, Cost *tot, Selectivity *sel, double *corr, double *pgs) { sift_tbl_priced_index_cost(root, path, lc, st, tot, sel, corr, pgs, f2_fetch_cost_cb); }
static void f2_price_fetches(PlannerInfo *root pg_attribute_unused(), Oid relid, RelOptInfo *rel) {
	ListCell *lc;
	bool is_f2;
	if (!sift_relid_is_sift_table(relid))
		return;
	is_f2 = sift_tbl_is_f2_oid(relid);
	foreach(lc, rel->indexlist) {
		IndexOptInfo *index = lfirst_node(IndexOptInfo, lc);
		if (index->relam == BRIN_AM_OID)
			rel->indexlist = foreach_delete_current(rel->indexlist, lc);
		else if (is_f2)
			index->amcostestimate = f2_index_costestimate;
	}
}
SIFT_REL_INFO_HOOK(f2_cost, f2_price_fetches) void sift_tbl_f2_cost_hook_init(void) { f2_cost_install(); }
static ExecutorStart_hook_type f2_pr_prev_exec_start, prev_epq_executor_start;
static bool epq_xact_cb_armed;
static ExecProcNodeMtd f2_swap_proc(PlanState *ps, ExecProcNodeMtd shim, bool *is_real_out) {
	bool real = ps->ExecProcNodeReal != NULL;
	ExecProcNodeMtd orig = real ? ps->ExecProcNodeReal : ps->ExecProcNode;
	if (is_real_out)
		*is_real_out = real;
	if (real)
		ps->ExecProcNodeReal = shim;
	else
		ps->ExecProcNode = shim;
	return orig;
}
static void f2_exec_start_run(QueryDesc *qd, int ef, ExecutorStart_hook_type prev, bool (*walk) (PlanState *, void *), bool subplans) {
	if (prev)
		prev(qd, ef);
	else
		standard_ExecutorStart(qd, ef);
	if (!(ef & EXEC_FLAG_EXPLAIN_ONLY) && sift_db_has_extension()) {
		MemoryContext old = MemoryContextSwitchTo(qd->estate->es_query_cxt);
		(void) walk(qd->planstate, qd->estate);
		if (subplans) {
			ListCell *lc;
			foreach(lc, qd->estate->es_subplanstates)
				(void) walk((PlanState *) lfirst(lc), qd->estate);
		}
		MemoryContextSwitchTo(old);
	}
}
static TupleTableSlot *f2_pr_par_first(PlanState *ps) {
	SeqScanState *nd = (SeqScanState *) ps;
	const void *prune = NULL, *orig_p = NULL;
	bool is_real = false;
	ExecProcNodeMtd orig;
	(void) sift_rs_f2_par_reg_take(ps, &prune, &orig_p, &is_real);
	orig = (ExecProcNodeMtd) orig_p;
	if (is_real && ps->ExecProcNodeReal == f2_pr_par_first)
		ps->ExecProcNodeReal = orig;
	if (ps->ExecProcNode == f2_pr_par_first)
		ps->ExecProcNode = orig;
	if (!nd->ss.ss_currentScanDesc)
		nd->ss.ss_currentScanDesc = sift_table_beginscan(nd->ss.ss_currentRelation, ps->state->es_snapshot, 0, NULL);
	sift_tbl_f2_scan_set_prune(nd->ss.ss_currentScanDesc, (const SiftTblF2Prune *) prune);
	return orig(ps);
}
static bool f2_pr_walk_ps(PlanState *ps, void *est) {
	if (!ps)
		return false;
	if (IsA(ps, SeqScanState)) {
		SeqScanState *nd = (SeqScanState *) ps;
		Relation rel = nd->ss.ss_currentRelation;
		if (nd->ss.ps.plan->qual != NIL && !nd->ss.ss_currentScanDesc && sift_tbl_is_table(rel) && sift_meta_resolve_major(rel) == SIFT_FORMAT2_MAJOR) {
			const SiftStoreOps *ops = sift_store_ops_for_oid(RelationGetRelid(rel), true);
			SiftStoreSchema t;
			List *qs = NIL;
			SiftStoreQuals q;
			if (ops && ops->schema(RelationGetRelid(rel), true, &t)) {
				foreach_ptr(Expr, cl, nd->ss.ps.plan->qual) {
					Expr *e;
					if (!agg_node_alone((Node *) cl) || agg_node_may_raise((Node *) cl))
						break;
					e = sift_store_table_qual(&t, cl);
					if (!e && IsA(cl, OpExpr) && list_length(((OpExpr *) cl)->args) == 2) {
						OpExpr *op = copyObject((OpExpr *) cl);
						Node *l = linitial(op->args), *r = lsecond(op->args);
						if (sift_store_commute_opexpr(op, &l, &r) && (l = sift_strip_relabel(l)) && IsA(l, Var) && ((Var *) l)->varlevelsup == 0 && IsA(r, Const) && !((Const *) r)->constisnull) {
							AttrNumber at = ((Var *) l)->varattno;
							Oid lt = exprType(l), rt = ((Const *) r)->consttype;
							if (at > 0 && at <= t.natts && t.att_first[at] >= 0 && (lt == TEXTOID || lt == VARCHAROID) && (rt == TEXTOID || rt == VARCHAROID) && get_op_opfamily_strategy(op->opno, t.att_opfamily[at]) == BTEqualStrategyNumber) {
								linitial(op->args) = l;
								e = (Expr *) op;
							}
						}
					}
					if (e)
						qs = lappend(qs, e);
				}
				if (qs != NIL) {
					SiftF2Store *st = sift_f2_store_open(rel);
					sift_f2_store_compile_quals(rel, st, qs, NIL, CurrentMemoryContext, &q);
					if (q.possible && q.npreds > 0) {
						uint64 bloom = sift_cd_att_bit(SIFT_CD_ATT_TID_REMAP);
						const SiftTblF2Prune *p;
						for (int i = 0; i < q.nkeys; i++)
							bloom |= sift_cd_att_bit(q.keys[i].sk_attno);
						p = sift_rs_f2_pr_build_prune(rel, st, q.preds, q.npreds, bloom);
						if (nd->ss.ps.plan->parallel_aware) {
							bool is_real = false;
							ExecProcNodeMtd orig = f2_swap_proc(&nd->ss.ps, f2_pr_par_first, &is_real);
							sift_rs_f2_par_reg_add(&nd->ss.ps, p, (const void *) orig, is_real);
							sift_on_reset(CurrentMemoryContext, sift_rs_f2_par_reg_gone, &nd->ss.ps);
						} else {
							nd->ss.ss_currentScanDesc = sift_table_beginscan(rel, ((EState *) est)->es_snapshot, 0, NULL);
							sift_tbl_f2_scan_set_prune(nd->ss.ss_currentScanDesc, p);
						}
					}
				}
			}
		}
	} else if (IsA(ps, IndexOnlyScanState) && IsolationIsSerializable()) {
		Relation rel = ((IndexOnlyScanState *) ps)->ss.ss_currentRelation;
		Snapshot sn = ((EState *) est)->es_snapshot;
		if (sn && sift_tbl_is_table(rel) && sift_meta_resolve_major(rel) == SIFT_FORMAT2_MAJOR)
			PredicateLockRelation(rel, sn);
	}
	return planstate_tree_walker(ps, f2_pr_walk_ps, est);
}
static void f2_pr_exec_start(QueryDesc *qd, int ef) {
	PlanState *ps;
	if (f2_pr_prev_exec_start)
		f2_pr_prev_exec_start(qd, ef);
	else
		standard_ExecutorStart(qd, ef);
	ps = qd->planstate;
	if ((ef & EXEC_FLAG_EXPLAIN_ONLY) || !ps ||
		(IsA(ps, IndexScanState) && ps->initPlan == NIL && ps->subPlan == NIL) ||
		!sift_db_has_extension())
		return;
	{
		MemoryContext old = MemoryContextSwitchTo(qd->estate->es_query_cxt);
		(void) f2_pr_walk_ps(ps, qd->estate);
		MemoryContextSwitchTo(old);
	}
}
F2_LEAF(void, sift_f2_pg_pr_init_hook, (void)) {
	f2_pr_prev_exec_start = ExecutorStart_hook;
	ExecutorStart_hook = f2_pr_exec_start;
}
static void epq_xact_reset(void *arg pg_attribute_unused()) {
	epq_xact_cb_armed = false;
	sift_rs_epq_reset_xact();
}
F2_LEAF(void, sift_f2_pg_epq_arm_xact, (void)) {
	if (!epq_xact_cb_armed) {
		sift_on_reset(TopTransactionContext, epq_xact_reset, NULL);
		epq_xact_cb_armed = true;
	}
}
static TupleTableSlot *epq_mt_shim(PlanState *ps) {
	const void *orig_p = NULL;
	uint64 sid = 0, prev = 0;
	TupleTableSlot *slot = NULL;
	sift_rs_epq_reg_mt_enter(ps, &orig_p, &sid, &prev);
	PG_TRY();
	{
		slot = ((ExecProcNodeMtd) orig_p)(ps);
	}
	PG_FINALLY();
	{
		sift_rs_epq_scope_leave(sid, prev);
	}
	PG_END_TRY();
	return slot;
}
static TupleTableSlot *epq_left_shim(PlanState *ps) { return ((ExecProcNodeMtd) sift_rs_epq_reg_left_clear(ps))(ps); }
static bool epq_walk_plan(PlanState *ps, void *arg pg_attribute_unused()) {
	if (!ps)
		return false;
	if (IsA(ps, ModifyTableState)) {
		ModifyTableState *mt = (ModifyTableState *) ps;
		bool targets = mt->rootResultRelInfo && mt->rootResultRelInfo->ri_RelationDesc->rd_rel->relkind == RELKIND_PARTITIONED_TABLE;
		for (int i = 0; !targets && i < mt->mt_nrels; i++)
			targets = sift_tbl_is_table(mt->resultRelInfo[i].ri_RelationDesc);
		if (targets && !sift_rs_epq_reg_has(0, ps)) {
			PlanState *left = ps->lefttree;
			ExecProcNodeMtd mt_orig = f2_swap_proc(ps, epq_mt_shim, NULL), left_orig = NULL;
			if (left && !sift_rs_epq_reg_has(1, left))
				left_orig = f2_swap_proc(left, epq_left_shim, NULL);
			else
				left = NULL;
			sift_rs_epq_reg_add(ps, (const void *) mt_orig, left, (const void *) left_orig, sift_rs_epq_scope_alloc());
			sift_on_reset(CurrentMemoryContext, sift_rs_epq_reg_gone, ps);
		}
	}
	return planstate_tree_walker(ps, epq_walk_plan, arg);
}
static void epq_executor_start(QueryDesc *qd, int eflags) {
	if (qd->operation == CMD_SELECT && !qd->plannedstmt->hasModifyingCTE) {
		if (prev_epq_executor_start)
			prev_epq_executor_start(qd, eflags);
		else
			standard_ExecutorStart(qd, eflags);
		return;
	}
	f2_exec_start_run(qd, eflags, prev_epq_executor_start, epq_walk_plan, true);
}
void sift_epq_init(void) {
	prev_epq_executor_start = ExecutorStart_hook;
	ExecutorStart_hook = epq_executor_start;
	sift_rs_cd_touched_foreign_install();
}
static ResourceOwner spill_resowner = NULL;
static MemoryContext spill_cx = NULL, ovf_area_cx = NULL;
static bool spill_exit_hooked = false;
static uint32 esc_buckets_cfg = 0;
static shmem_request_hook_type prev_shmem_request_hook = NULL;
F2_LEAF(int, sift_f2_pg_tranche, (int tr, const char *name)) {
	if (tr < 0)
		return sift_tranche_new(name);
	sift_tranche_register(tr, name);
	return tr;
}
F2_LEAF(void, sift_tbl_f2_pg_log, (int elevel, const char *msg)) { ereport(elevel, (errmsg("%s", msg))); }
static void spill_exit_cb(int c pg_attribute_unused(), Datum a pg_attribute_unused()) { sift_rowlock_spill_reset(); }
static void esc_shmem_request(void) {
	if (prev_shmem_request_hook)
		prev_shmem_request_hook();
	esc_buckets_cfg = (uint32) Max(SIFT_ESC_BUCKETS, MaxBackends + max_prepared_xacts);
}
void sift_esc_init(void) {
	if (process_shared_preload_libraries_in_progress) {
		prev_shmem_request_hook = shmem_request_hook;
		shmem_request_hook = esc_shmem_request;
	}
}
MultiXactId sift_mx_lowered(const SiftMxMembers *s, TransactionId xid, int keep_mode) {
	MultiXactMember *m = palloc(mul_size((Size) s->n + 1, sizeof(MultiXactMember)));
	MultiXactId out = s->mx;
	int n = 0;
	if (sift_rs_mx_lower_filter(s, xid, keep_mode, m, &n)) {
		MultiXactIdSetOldestMember();
		out = n == 0 ? InvalidMultiXactId : MultiXactIdCreateFromMembers(n, m);
	}
	pfree(m);
	return out;
}
SiftStatus sift_mx_lowered_try(const SiftMxMembers *s, TransactionId xid, int keep_mode, MultiXactId *out, SiftErrBuf *err) {
	SiftStatus st;
	SIFT_HOST_TRY(err, st) {
		*out = sift_mx_lowered(s, xid, keep_mode);
	} SIFT_HOST_CATCH();
	return st;
}
static dsa_area *ovf_area_try(pg_atomic_uint32 *handle, int tranche, bool make, bool allow_shortage) {
	MemoryContext cx = CurrentMemoryContext;
	ResourceOwner res = CurrentResourceOwner;
	ResourceOwner volatile attempt = ResourceOwnerCreate(res, "sift row lock area");
	dsa_area *volatile a = NULL;
	volatile dsm_handle pinned = DSM_HANDLE_INVALID;
	uint32 holdoff = InterruptHoldoffCount;
	if (!ovf_area_cx)
		ovf_area_cx = sift_cache_create_context("sift cache row lock area");
	MemoryContextSwitchTo(ovf_area_cx);
	CurrentResourceOwner = attempt;
	PG_TRY();
	{
		dsm_segment *seg;
		if (make) {
			seg = dsm_create(DSA_DEFAULT_INIT_SEGMENT_SIZE, 0);
			dsm_pin_segment(seg);
			pinned = dsm_segment_handle(seg);
#ifdef SIFT_TESTING
			if (sift_test_dsm_fail && strstr(sift_test_dsm_fail, "sift_rowlock_area"))
				ereport(ERROR, (errcode(ERRCODE_INSUFFICIENT_RESOURCES), errmsg("could not create the area of the row lock chunks (test)")));
#endif
			a = dsa_create_in_place(dsm_segment_address(seg), DSA_DEFAULT_INIT_SEGMENT_SIZE, tranche, seg);
			dsa_pin(a);
		} else {
#ifdef SIFT_TESTING
			if (sift_test_dsm_fail && strstr(sift_test_dsm_fail, "sift_rowlock_attach"))
				ereport(ERROR, (errcode(ERRCODE_INSUFFICIENT_RESOURCES), errmsg("could not attach the area of the row lock chunks (test)")));
#endif
			seg = dsm_attach(pg_atomic_read_membarrier_u32(handle));
			if (!seg)
				ereport(ERROR, (errcode(ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE), errmsg("could not attach to dynamic shared area"), errhint("Retry the statement after the shared row-lock area is reinitialized.")));
			a = dsa_attach_in_place(dsm_segment_address(seg), seg);
		}
		dsa_pin_mapping(a);
		dsm_pin_mapping(seg);
		if (make)
			pg_atomic_write_membarrier_u32(handle, pinned);
	}
	PG_CATCH();
	{
		bool shortage = ERRCODE_TO_CATEGORY(geterrcode()) == ERRCODE_INSUFFICIENT_RESOURCES;
		MemoryContextSwitchTo(cx);
		InterruptHoldoffCount = holdoff;
		CurrentResourceOwner = res;
		if (pinned != DSM_HANDLE_INVALID)
			dsm_unpin_segment(pinned);
		ResourceOwnerRelease(attempt, RESOURCE_RELEASE_BEFORE_LOCKS, false, false);
		ResourceOwnerDelete(attempt);
		attempt = NULL;
		if (!allow_shortage || !shortage)
			PG_RE_THROW();
		FlushErrorState();
		a = NULL;
	}
	PG_END_TRY();
	MemoryContextSwitchTo(cx);
	if (attempt) {
		CurrentResourceOwner = res;
		ResourceOwnerDelete(attempt);
	}
	return a;
}
static void spill_host_enter(ResourceOwner *oo, MemoryContext *oc) {
	if (!spill_exit_hooked) {
		sift_shm_register_before_exit(spill_exit_cb, (Datum) 0);
		spill_exit_hooked = true;
	}
	if (!spill_cx)
		spill_cx = sift_shm_create_context("sift rowlock spill");
	if (!spill_resowner)
		spill_resowner = ResourceOwnerCreate(NULL, "sift rowlock spill");
	*oc = MemoryContextSwitchTo(spill_cx);
	*oo = CurrentResourceOwner;
	CurrentResourceOwner = spill_resowner;
}
F2_LEAF(SiftStatus, sift_table_pg_spill_create, (const void *in_rows, uint64 in_bytes, BufFile **out_value, SiftErrBuf *err)) {
	SiftStatus st;
	BufFile *volatile bf = NULL;
	ResourceOwner volatile oo = CurrentResourceOwner;
	MemoryContext volatile oc = CurrentMemoryContext;
	SIFT_HOST_TRY(err, st) {
		spill_host_enter((ResourceOwner *) &oo, (MemoryContext *) &oc);
		*out_value = bf = BufFileCreateTemp(false);
		BufFileWrite(bf, in_rows, (Size) in_bytes);
	}
	SIFT_HOST_CATCH();
	if (st != SIFT_STATUS_OK && bf) {
		CurrentResourceOwner = spill_resowner;
		BufFileClose(bf);
		*out_value = NULL;
	}
	CurrentResourceOwner = oo;
	MemoryContextSwitchTo(oc);
	return st;
}
F2_LEAF(SiftStatus, sift_table_pg_spill_append, (BufFile **in_slot, const void *in_rows, uint64 in_bytes, SiftErrBuf *err)) {
	SiftStatus st;
	ResourceOwner volatile oo = CurrentResourceOwner;
	MemoryContext volatile oc = CurrentMemoryContext;
	SIFT_HOST_TRY(err, st) {
		spill_host_enter((ResourceOwner *) &oo, (MemoryContext *) &oc);
		if (!*in_slot)
			*in_slot = BufFileCreateTemp(false);
		BufFileWrite(*in_slot, in_rows, (Size) in_bytes);
	}
	SIFT_HOST_CATCH();
	CurrentResourceOwner = oo;
	MemoryContextSwitchTo(oc);
	return st;
}
F2_LEAF(SiftStatus, sift_table_pg_spill_rewind, (BufFile *in_file, bool in_aborting, bool *out_value, SiftErrBuf *err)) {
	SiftStatus st;
	*out_value = true;
	SIFT_HOST_TRY(err, st) {
		if (BufFileSeek(in_file, 0, 0, SEEK_SET) != 0) {
			if (in_aborting) {
				elog(LOG, "sift: could not rewind rowlock spill run during abort; falling back to stripe sweep");
				*out_value = false;
			} else
				ereport(ERROR, (errcode(ERRCODE_IO_ERROR), errmsg("could not rewind rowlock spill run")));
		}
	}
	SIFT_HOST_CATCH();
	if (st != SIFT_STATUS_OK && in_aborting) {
		elog(LOG, "sift: rowlock spill read failed during abort; falling back to stripe sweep");
		*out_value = false;
		return SIFT_STATUS_OK;
	}
	return st;
}
F2_LEAF(SiftStatus, sift_table_pg_spill_read, (BufFile *in_file, void *in_dst, uint64 in_bytes, bool in_aborting, uint64 *out_value, SiftErrBuf *err)) {
	SiftStatus st;
	*out_value = 0;
	SIFT_HOST_TRY(err, st) {
		*out_value = BufFileReadMaybeEOF(in_file, in_dst, (Size) in_bytes, true);
	}
	SIFT_HOST_CATCH();
	if (st != SIFT_STATUS_OK && in_aborting) {
		elog(LOG, "sift: rowlock spill read failed during abort; falling back to stripe sweep");
		*out_value = 0;
		return SIFT_STATUS_OK;
	}
	return st;
}
F2_LEAF(SiftStatus, sift_table_pg_spill_close, (BufFile *in_file, SiftErrBuf *err)) { SIFT_LEAF_TRY(
		ResourceOwner volatile oo = CurrentResourceOwner;
		PG_TRY();
		{
			if (spill_resowner)
				CurrentResourceOwner = spill_resowner;
			BufFileClose(in_file);
		}
		PG_FINALLY();
		{
			CurrentResourceOwner = oo;
		}
		PG_END_TRY();
	); }
F2_LEAF(SiftStatus, sift_table_pg_spill_reset, (SiftErrBuf *err)) { SIFT_LEAF_TRY(
		if (spill_resowner) {
			ResourceOwnerRelease(spill_resowner, RESOURCE_RELEASE_BEFORE_LOCKS, false, true);
			ResourceOwnerRelease(spill_resowner, RESOURCE_RELEASE_LOCKS, false, true);
			ResourceOwnerRelease(spill_resowner, RESOURCE_RELEASE_AFTER_LOCKS, false, true);
			ResourceOwnerDelete(spill_resowner);
			spill_resowner = NULL;
		}
		sift_shm_drop_context(&spill_cx);
	); }
F2_LEAF(SiftStatus, sift_table_pg_cur_fxid, (uint64 *out_value, SiftErrBuf *err)) { SIFT_LEAF_TRY(*out_value = U64FromFullTransactionId(GetCurrentFullTransactionId())); }
F2_LEAF(SiftStatus, sift_table_pg_top_fxid, (uint64 *out_value, SiftErrBuf *err)) { SIFT_LEAF_TRY(*out_value = U64FromFullTransactionId(GetTopFullTransactionId())); }
F2_LEAF(SiftStatus, sift_table_pg_top_fxid_if_assigned, (uint64 *out_value, SiftErrBuf *err)) { SIFT_LEAF_TRY(*out_value = U64FromFullTransactionId(GetTopFullTransactionIdIfAny())); }
F2_LEAF(SiftStatus, sift_table_pg_xact_xmin, (uint32 *out_value, SiftErrBuf *err)) { SIFT_LEAF_TRY(*out_value = TransactionXmin); }
F2_LEAF(SiftStatus, sift_table_pg_isolation_xact_snap, (bool *out_value, SiftErrBuf *err)) { SIFT_LEAF_TRY(*out_value = IsolationUsesXactSnapshot()); }
F2_LEAF(SiftStatus, sift_table_pg_latest_snap, (Snapshot *out_value, SiftErrBuf *err)) { SIFT_LEAF_TRY(*out_value = GetLatestSnapshot()); }
F2_LEAF(SiftStatus, sift_table_pg_lock_2pc_acquire, (uint32 in_dbid, uint32 in_relid, uint64 in_tid, int in_mode, bool in_first, SiftErrBuf *err)) { SIFT_LEAF_TRY(
		LOCKTAG tag;
		SET_LOCKTAG_TUPLE(tag, in_dbid, in_relid, (BlockNumber) (in_tid >> 16), (OffsetNumber) (in_tid & 0xFFFF));
		(void) LockAcquire(&tag, (LOCKMODE) in_mode, false, false);
		if (in_first) {
			SET_LOCKTAG_PAGE(tag, in_dbid, in_relid, SIFT_F2_ROW_2PC_LOCK_BLKNO);
			(void) LockAcquire(&tag, RowShareLock, false, false);
		}
	); }
F2_LEAF(SiftStatus, sift_table_pg_lock_2pc_present, (uint32 in_dbid, uint32 in_relid, bool *out_value, SiftErrBuf *err)) { SIFT_LEAF_TRY(
		LOCKTAG tag;
		int n = 0;
		SET_LOCKTAG_PAGE(tag, in_dbid, in_relid, SIFT_F2_ROW_2PC_LOCK_BLKNO);
		pfree(GetLockConflicts(&tag, ExclusiveLock, &n));
		*out_value = n > 0;
	); }
F2_LEAF(SiftStatus, sift_table_pg_lock_2pc_probe, (uint32 in_dbid, uint32 in_relid, uint64 in_tid, int in_mode, TM_FailureData *in_tmfd, bool *out_value, SiftErrBuf *err)) { SIFT_LEAF_TRY(
		LOCKTAG tag;
		int n = 0;
		TransactionId prep = InvalidTransactionId;
		VirtualTransactionId *h;
		SET_LOCKTAG_TUPLE(tag, in_dbid, in_relid, (BlockNumber) (in_tid >> 16), (OffsetNumber) (in_tid & 0xFFFF));
		h = GetLockConflicts(&tag, (LOCKMODE) in_mode, &n);
		for (int i = 0; i < n && !TransactionIdIsValid(prep); i++) {
			bool more;
			prep = TwoPhaseGetXidByVirtualXID(h[i], &more);
		}
		in_tmfd->xmax = prep;
		pfree(h);
		*out_value = prep != InvalidTransactionId;
	); }
F2_LEAF(SiftStatus, sift_table_pg_lock_page_acquire, (uint32 in_dbid, uint32 in_relid, uint32 in_blk, int in_mode, bool in_dontwait, bool in_top, bool *out_value, SiftErrBuf *err)) { SIFT_LEAF_TRY(
		LOCKTAG tag;
		ResourceOwner cur = CurrentResourceOwner;
		SET_LOCKTAG_PAGE(tag, in_dbid, in_relid, (BlockNumber) in_blk);
		if (in_top)
			CurrentResourceOwner = TopTransactionResourceOwner;
		*out_value = LockAcquire(&tag, (LOCKMODE) in_mode, false, in_dontwait) != LOCKACQUIRE_NOT_AVAIL;
		CurrentResourceOwner = cur;
	); }
F2_LEAF(SiftStatus, sift_table_pg_lock_page_release, (uint32 in_dbid, uint32 in_relid, uint32 in_blk, int in_mode, SiftErrBuf *err)) { SIFT_LEAF_TRY(
		LOCKTAG tag;
		SET_LOCKTAG_PAGE(tag, in_dbid, in_relid, (BlockNumber) in_blk);
		(void) LockRelease(&tag, (LOCKMODE) in_mode, false);
	); }
F2_LEAF(SiftStatus, sift_table_pg_mx_read, (uint32 in_mx, MultiXactMember **in_members, int *out_value, SiftErrBuf *err)) { SIFT_LEAF_TRY(*out_value = GetMultiXactIdMembers(in_mx, in_members, false, false)); }
F2_LEAF(SiftStatus, sift_table_pg_mx_grow, (uint32 in_base, uint32 in_first, uint32 in_first_st, uint32 in_st, uint32 *out_value, SiftErrBuf *err)) { SIFT_LEAF_TRY(
		MultiXactIdSetOldestMember();
		*out_value = MultiXactIdIsValid(in_base)
			? MultiXactIdExpand(in_base, GetCurrentTransactionId(), (MultiXactStatus) in_st)
			: MultiXactIdCreate(in_first, (MultiXactStatus) in_first_st, GetCurrentTransactionId(), (MultiXactStatus) in_st);
	); }
F2_LEAF(SiftStatus, sift_table_pg_xact_wait, (uint32 in_xid, SiftErrBuf *err)) { SIFT_LEAF_TRY(XactLockTableWait(in_xid, NULL, NULL, XLTW_None)); }
F2_LEAF(SiftStatus, sift_table_pg_xact_wait_tuple, (Relation in_rel, uint32 in_xmax, uint64 in_tid, SiftErrBuf *err)) { SIFT_LEAF_TRY(
		ItemPointerData wf;
		sift_tbl_tid_unpack(&wf, in_tid);
		XactLockTableWait(in_xmax, in_rel, &wf, XLTW_Lock);
	); }
F2_LEAF(SiftStatus, sift_table_pg_rowlock_gucs, (uint64 *out_buckets, uint64 *out_backends, uint32 *out_proc, uint64 *out_prepared, int64 *out_cache, SiftErrBuf *err)) { SIFT_LEAF_TRY(
		if (esc_buckets_cfg == 0)
			esc_buckets_cfg = (uint32) Max(SIFT_ESC_BUCKETS, MaxBackends + max_prepared_xacts);
#ifdef SIFT_TESTING
		*out_buckets = (uint64) esc_buckets_cfg | ((uint64) (uint32) sift_test_esc_buckets << 32);
#else
		*out_buckets = (uint64) esc_buckets_cfg;
#endif
		*out_backends = (uint64) (uint32) (MaxBackends + NUM_AUXILIARY_PROCS);
		*out_proc = (uint32) MyProcNumber;
		*out_prepared = (uint64) (uint32) max_prepared_xacts | ((uint64) (uint32) max_locks_per_xact << 32);
		*out_cache = (int64) ((uint64) (uint32) sift_backend_cache_kb | ((uint64) (uint32) temp_file_limit << 32));
	); }
F2_LEAF(SiftStatus, sift_table_pg_ovf_dsa_area,
	(pg_atomic_uint32 *in_handle,
	int in_tranche, bool in_init, bool in_create, dsa_area **out_value,
	SiftErrBuf *err)) {
	SIFT_LEAF_TRY(*out_value = ovf_area_try(in_handle, in_tranche, in_init, in_create));
}
F2_LEAF(SiftStatus, sift_table_pg_cd_read_page,
	(const char *(*in_read) (void *, BlockNumber, char *),
	void *in_ctx, uint32 in_blk, char *in_dst, const char **out_value,
	SiftErrBuf *err)) {
	SIFT_LEAF_TRY(*out_value = in_read(in_ctx, in_blk, in_dst));
}
F2_LEAF(SiftStatus, sift_table_pg_cd_visible,
	(bool (*in_visible) (void *, TransactionId, CommandId),
	void *in_ctx, uint32 in_xmin, uint32 in_cid, bool *out_value,
	SiftErrBuf *err)) {
	SIFT_LEAF_TRY(*out_value = in_visible(in_ctx, in_xmin, in_cid));
}
F2_LEAF(SiftStatus, sift_table_pg_cd_watch,
	(bool (*in_call) (void *, BlockNumber, const char *, uint32),
	void *in_state, uint32 in_blk, const char *in_page, uint32 in_from, bool *out_value,
	SiftErrBuf *err)) {
	SIFT_LEAF_TRY(*out_value = in_call(in_state, in_blk, in_page, in_from));
}
F2_LEAF(SiftStatus, sift_table_pg_cd_reverse, (void (*in_call) (void *, const char *, int), void *in_state, const char *in_page, int in_depth, SiftErrBuf *err)) { SIFT_LEAF_TRY(in_call(in_state, in_page, in_depth)); }
F2_LEAF(SiftStatus, sift_table_pg_cd_trail_page,
	(const char *(*in_call) (void *, int, uint32 *, uint32 *),
	void *in_trail, int in_i, uint32 *out_first, uint32 *out_nrec, const char **out_value,
	SiftErrBuf *err)) {
	SIFT_LEAF_TRY(*out_value = in_call(in_trail, in_i, out_first, out_nrec));
}
F2_LEAF(SiftStatus, sift_table_pg_cd_page_src,
	(const char *(*in_page) (void *, int, uint32 *),
	void *in_ctx, int in_idx, uint32 *out_nrec, const char **out_value,
	SiftErrBuf *err)) {
	SIFT_LEAF_TRY(*out_value = in_page(in_ctx, in_idx, out_nrec));
}
F2_LEAF(SiftStatus, sift_table_pg_cd_chain_out, (void (*in_call) (void *, void *), void *in_state, void *in_batch, SiftErrBuf *err)) { SIFT_LEAF_TRY(in_call(in_state, in_batch)); }
static void f2_cdxl_wal_finish(Buffer b0, uint8 f0, Buffer b1, uint8 info) {
	XLogRecPtr lsn;
	XLogRegisterBuffer(0, b0, f0);
	if (b1 != InvalidBuffer)
		XLogRegisterBuffer(1, b1, REGBUF_STANDARD);
	lsn = XLogInsert(SIFT_RMGR_ID, info);
	PageSetLSN(BufferGetPage(b0), lsn);
	if (b1 != InvalidBuffer)
		PageSetLSN(BufferGetPage(b1), lsn);
}
static void f2_cdxl_mark_dirty(Buffer b0, Buffer b1) {
	MarkBufferDirty(b0);
	if (b1 != InvalidBuffer)
		MarkBufferDirty(b1);
	sift_xlog_pages_written += b1 == InvalidBuffer ? 1 : 2;
}
/* What can fail changes a copy, so that a critical section only puts the finished page in place. */
static Page f2_cdxl_edit(PGAlignedBlock *copy, Buffer b) {
	memcpy(copy->data, BufferGetPage(b), BLCKSZ);
	return (Page) copy->data;
}
static void f2_cdxl_put(Buffer b, const PGAlignedBlock *copy) { memcpy(BufferGetPage(b), copy->data, BLCKSZ); }
F2_LEAF(SiftStatus, sift_r3_cdxl_append_try, (Relation rel, Buffer buf, Buffer dbuf, const SiftColDeltaBatch *b, const CSiftXlCdAppend *rec, SiftErrBuf *err)) { SIFT_LEAF_TRY(
		Page page = BufferGetPage(buf);
		PGAlignedBlock edited, dedited;
		SIFT_INVARIANT((sift_col_delta_page_hdr(page)->flags & SIFT_CDPG_SEALED) == 0 && SiftPageGetUsed(page) + b->nbytes <= SIFT_PAGE_PAYLOAD, "a column delta batch the caller fitted does not fit its page");
		sift_rs_cdxl_apply(f2_cdxl_edit(&edited, buf), dbuf != InvalidBuffer ? f2_cdxl_edit(&dedited, dbuf) : NULL, b);
		START_CRIT_SECTION();
		f2_cdxl_put(buf, &edited);
		if (dbuf != InvalidBuffer)
			f2_cdxl_put(dbuf, &dedited);
		f2_cdxl_mark_dirty(buf, dbuf);
		if (RelationNeedsWAL(rel)) {
			uint8 info = b->nentries == 1 ? SIFT_XLOG_CD_APPEND_ONE : SIFT_XLOG_CD_APPEND;
			FullTransactionId xid = b->min_xid;
			XLogBeginInsert();
			XLogRegisterData(info == SIFT_XLOG_CD_APPEND_ONE ? (char *) &xid : (char *) rec, info == SIFT_XLOG_CD_APPEND_ONE ? sizeof(xid) : sizeof(*rec));
			XLogRegisterData((char *) b->bytes, b->nbytes);
			f2_cdxl_wal_finish(buf, REGBUF_STANDARD, dbuf, info);
		}
		END_CRIT_SECTION();
	); }
F2_LEAF(SiftStatus, sift_r3_cdxl_cddir_append_try,
		(Relation rel, Buffer dbuf, Buffer tbuf, const SiftXlCddirAppend *rec, const SiftXlCddirNewHdr *nh,
		 const SiftColDeltaDirEntry *ents, const SiftCdCoverage *cov, uint32 ncov,
		 uint32 *part_id_out pg_attribute_unused(), SiftErrBuf *err))
{
	SIFT_LEAF_TRY(
		bool is_new = (rec->flags & SIFT_XL_CDDIR_NEW_PAGE) != 0, has_tail = (rec->flags & SIFT_XL_CDDIR_HAS_TAIL) != 0, v2 = (rec->flags & SIFT_XL_CDDIR_V2_COV) != 0;
		PGAlignedBlock edited, tedited;
		sift_rs_cddir_apply_both(f2_cdxl_edit(&edited, dbuf), BufferGetBlockNumber(dbuf), has_tail ? f2_cdxl_edit(&tedited, tbuf) : NULL, rec, nh, ents, cov, ncov);
		START_CRIT_SECTION();
		f2_cdxl_put(dbuf, &edited);
		if (has_tail)
			f2_cdxl_put(tbuf, &tedited);
		f2_cdxl_mark_dirty(dbuf, has_tail ? tbuf : InvalidBuffer);
		if (RelationNeedsWAL(rel)) {
			XLogBeginInsert();
			XLogRegisterData((char *) rec, sizeof(*rec));
			if (is_new)
				XLogRegisterData((char *) nh, sizeof(*nh));
			XLogRegisterData((char *) ents, (Size) rec->nentries * sizeof(*ents));
			if (v2) {
				XLogRegisterData((char *) &ncov, sizeof(ncov));
				if (ncov > 0)
					XLogRegisterData((char *) cov, (Size) ncov * sizeof(*cov));
			}
			f2_cdxl_wal_finish(dbuf, is_new ? REGBUF_WILL_INIT : REGBUF_STANDARD, has_tail ? tbuf : InvalidBuffer, SIFT_XLOG_CDDIR_APPEND);
		}
		END_CRIT_SECTION();
	); }

