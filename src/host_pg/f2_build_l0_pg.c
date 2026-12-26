/*
 * host_pg/f2_build_l0_pg.c - Thin SIFT_HOST_TRY-guarded PostgreSQL C-API leaf
 * primitives and PGDLLEXPORT worker wrappers for Format 2 build, validate,
 * parallel build, L0 slab/href/hot/shard_dir, and txn staging.
 *
 * Replaces all 8 src/host_pg/f2_{build,l0}_pg*.c files.
 */
/* check-memory: allow-allocs leaf allocations mirror PG runtime contexts */
#include "postgres.h"
#include "datatype/timestamp.h"
#include "executor/instrument.h"
#include "storage/proc.h"
#include "utils/timestamp.h"
#include "utils/tuplesort.h"
#include "utils/wait_event.h"
#include "access/heapam.h"
#include "access/xlogutils.h"
#include "catalog/pg_am_d.h"
#include "commands/progress.h"
#include "commands/tablespace.h"
#include "optimizer/optimizer.h"
#include "optimizer/paths.h"
#include "optimizer/plancat.h"
#include "pgstat.h"
#include "tcop/tcopprot.h"
#include "utils/pg_lsn.h"
#include "utils/relfilenumbermap.h"
#include "col/api/validate.h"
#include "col/f2/agg/synopsis.h"
#include "col/f2/build/int.h"
#include "col/f2/build/stream_int.h"
#include "col/f2/col_delta/idx.h"
#include "col/f2/connect.h"
#include "col/f2/heap_probe.h"
#include "col/f2/l0/hot/int.h"
#include "col/f2/l0/stage_int.h"
#include "col/f2/rel_ops.h"
#include "col/f2/scope/hot_cache.h"
#include "col/f2/scope/scope.h"
#include "col/f2/tier/host.h"
#include "core/dispatch.h"
#include "core/horizon.h"
#include "core/parbuild.h"
#include "core/quarantine/quarantine.h"
#include "core/shm/lease.h"
#include "core/tempfile.h"
#include "core/wal_conflict.h"
#include "host_pg/ffi_pg.h"
#include "table/utility/validate.h"

#define BL_C(T, x) ((const T *) (x))
#define BL_M(T, x) ((T *) (x))
#define BL_DSA_TR "sift_f2_build_dsa"
#define BL_CMT_TR "sift_f2_build_commit"
#define BL_VQ_BYTES (16 * 1024)
#define BL_RMGR_ID 142
#define BL_XLOG_L0_APPEND 0x50

typedef struct SiftF2BlReq {
	uint64		u64s[6];
	int64		i64s[2];
	double		f64s[2];
	void	   *p[10];
	uint32		u32s[8];
	int32		i32s[8];
} SiftF2BlReq;
struct SiftF2BuildSnapshot {
	Size		bytes;
	char		snapshot[FLEXIBLE_ARRAY_MEMBER];
};
typedef struct BlSampleWrap {
	void	   *sample;
	IndexInfo  *info;
	EState	   *estate;
	ExprContext *econtext;
	ExprState  *qual;
} BlSampleWrap;
typedef struct BlValInsert {
	Relation	heap, index;
	IndexInfo  *info;
	ValidateIndexState *state;
	EState	   *estate;
	ExprContext *expr;
	ExprState  *predicate;
	TupleTableSlot *slot;
} BlValInsert;
typedef struct BlCandRows {
	MemoryContext cx;
	Size		peak;
	Tuplestorestate *rows;
	TupleDesc	desc;
} BlCandRows;
typedef struct BlHrefCur {
	Relation	heap;
	Snapshot	snap;
	SnapshotData nonvac;
	IndexFetchTableData *fetch;
	TupleTableSlot *slot;
	IndexInfo  *iinfo;
	EState	   *estate;
	Datum	   *values;
	bool	   *isnull, is_heap, pruned, want_att[INDEX_MAX_KEYS];
	BlockNumber *blks;
	uint32		nblks, bpos;
	ReadStream *stream;
	Buffer		held;
	HeapTupleData htup;
} BlHrefCur;

extern void sift_rs_f2_build_worker(dsm_segment *seg, shm_toc *toc);
extern void sift_rs_f2_validate_worker(dsm_segment *seg, shm_toc *toc);
extern SiftStatus sift_r3_build_cb(void *arg, ItemPointer tid, Datum *values, bool *isnull, bool tupleIsAlive, SiftErrBuf *err);
extern SiftStatus sift_r3_build_sample_row(void *sample, ItemPointer tid, Datum *values, bool *isnull, int range, SiftErrBuf *err);
extern void sift_r3_l0_hot_release_held_on_exit(void);
extern SiftStatus sift_r3_stage_xact_cb(int kind, SiftErrBuf *err);
extern SiftStatus sift_r3_stage_subxact_cb(bool is_commit, SubTransactionId mySubid, SubTransactionId parentSubid, SiftErrBuf *err);
extern void sift_r3_sf_layout_on_xact_end(void);
extern void sift_r3_sf_layout_on_subxact(bool is_commit, SubTransactionId mySubid, SubTransactionId parentSubid);
extern void sift_rs_l0_apply_page(char *page, const void *rec, const char *batch);
extern void sift_f2_scope_fuse_par_leader(SiftF2ScopeFuse *fz, SharedFileSet *sfs, dsa_area *dsa, const SiftF2BuildRange *ranges, const SiftF2BuildRangeOut *range_out, int nranges, bool concurrent);
extern void sift_f2_scope_fuse_par_worker(void *fuse_shm, SharedFileSet *sfs, dsa_area *dsa);
extern void sift_f2_scope_fuse_par_cleanup(void *fuse_shm, dsa_area *dsa);
extern void sift_pg_f2_bl_fast1(SiftF2BlReq *r);
extern void sift_pg_f2_bl_fast2(SiftF2BlReq *r);
extern SiftStatus sift_pg_f2_bl_op1(SiftF2BlReq *r, SiftErrBuf *err);
extern SiftStatus sift_pg_f2_bl_op2(SiftF2BlReq *r, SiftErrBuf *err);
extern SiftStatus sift_pg_f2_bl_op3(SiftF2BlReq *r, SiftErrBuf *err);
extern SiftStatus sift_pg_f2_bl_op4(SiftF2BlReq *r, SiftErrBuf *err);
extern SiftStatus sift_pg_f2_bl_op5(SiftF2BlReq *r, SiftErrBuf *err);

PGDLLEXPORT void sift_f2_build_worker(dsm_segment *seg, shm_toc *toc);
PGDLLEXPORT void sift_f2_validate_worker(dsm_segment *seg, shm_toc *toc);
void sift_f2_build_worker(dsm_segment *seg, shm_toc *toc) { sift_rs_f2_build_worker(seg, toc); }
void sift_f2_validate_worker(dsm_segment *seg, shm_toc *toc) { sift_rs_f2_validate_worker(seg, toc); }

#ifdef SIFT_TESTING
static Size bl_last_sample_bytes;
static XLogRecPtr bl_last_build_init_lsn;
static bool bl_last_cic_tail_held_sre;
uint64		sift_stage_sub_scans = 0;
uint64		sift_stage_flushes = 0;
PG_FUNCTION_INFO_V1(sift_test_build_sample_bytes);
PG_FUNCTION_INFO_V1(sift_test_build_init_lsn);
PG_FUNCTION_INFO_V1(sift_test_f2_build_tail_held_sre);
PG_FUNCTION_INFO_V1(sift_test_col_building);
Datum sift_test_build_sample_bytes(PG_FUNCTION_ARGS) { PG_RETURN_INT64(bl_last_sample_bytes); }
Datum sift_test_build_init_lsn(PG_FUNCTION_ARGS) { PG_RETURN_LSN(bl_last_build_init_lsn); }
Datum sift_test_f2_build_tail_held_sre(PG_FUNCTION_ARGS) { PG_RETURN_BOOL(bl_last_cic_tail_held_sre); }
Datum sift_test_col_building(PG_FUNCTION_ARGS) { PG_RETURN_OID(sift_col_building); }
#endif

static SiftF2Build *bl_active_worker_build;
static SiftL0Table *bl_hot_table;
static SiftSpoolPool bl_update_pool;
static bool bl_stage_cbs_reg, bl_layout_cbs_reg;

/* ---- C callback trampolines ---- */
static SiftRowBuf *bl_new_rb(void *ctx pg_attribute_unused(), const SiftPartSpec *spec) { return sift_rowbuf_new(spec); }
static void bl_build_cb(Relation idx pg_attribute_unused(), ItemPointer tid, Datum *v, bool *nl, bool alive, void *arg) { SIFT_RS_CALL(NULL, sift_r3_build_cb(arg, tid, v, nl, alive, &_sift_eb)); }
static void bl_cdict_free(void *arg) { if (arg) sift_colz_zstd_free_cdict(arg); }
static void bl_hot_exit_cb(int c pg_attribute_unused(), Datum a pg_attribute_unused()) { sift_r3_l0_hot_release_held_on_exit(); }
static BlockNumber bl_next_blk(ReadStream *s pg_attribute_unused(), void *arg, void *pb pg_attribute_unused()) { return ((BlHrefCur *) arg)->bpos < ((BlHrefCur *) arg)->nblks ? ((BlHrefCur *) arg)->blks[((BlHrefCur *) arg)->bpos++] : InvalidBlockNumber; }
static void bl_stage_subxact_fn(SubXactEvent ev, SubTransactionId m, SubTransactionId p, void *a pg_attribute_unused()) { if (ev == SUBXACT_EVENT_ABORT_SUB || ev == SUBXACT_EVENT_COMMIT_SUB) SIFT_RS_CALL(NULL, sift_r3_stage_subxact_cb(ev == SUBXACT_EVENT_COMMIT_SUB, m, p, &_sift_eb)); }
static void bl_layout_xact_fn(XactEvent ev, void *a pg_attribute_unused()) { if (sift_xact_is_end(ev)) sift_r3_sf_layout_on_xact_end(); }
static void bl_layout_subxact_fn(SubXactEvent ev, SubTransactionId m, SubTransactionId p, void *a pg_attribute_unused()) { if (ev == SUBXACT_EVENT_ABORT_SUB || ev == SUBXACT_EVENT_COMMIT_SUB) sift_r3_sf_layout_on_subxact(ev == SUBXACT_EVENT_COMMIT_SUB, m, p); }
static void
bl_table_init(SIFT_DSM_INIT_ARGS) {
	SiftL0Table *t = (SiftL0Table *) TYPEALIGN(PG_CACHE_LINE_SIZE, ptr);
	memset(t, 0, sizeof(*t));
	sift_l0_gc_init(&t->gc);
	sift_l0_hot_init(&t->hot, sift_tranche_new(TRANCHE_NAME));
}
static void
bl_worker_abort(int c pg_attribute_unused(), Datum a pg_attribute_unused()) {
	SiftF2Build *bs = bl_active_worker_build;
	if (!bs)
		return;
	bl_active_worker_build = NULL;
	MemoryContextSwitchTo(bs->cx);
	sift_f2_build_drop(bs, true);
}
static bool
bl_sample_slot(TupleTableSlot *slot, int range, void *arg) {
	BlSampleWrap *w = arg;
	Datum		v[INDEX_MAX_KEYS];
	bool		nl[INDEX_MAX_KEYS];
	w->econtext->ecxt_scantuple = slot;
	ResetExprContext(w->econtext);
	if (!ExecQual(w->qual, w->econtext))
		return false;
	FormIndexDatum(w->info, slot, w->estate, v, nl);
	SIFT_RS_CALL(NULL, sift_r3_build_sample_row(w->sample, &slot->tts_tid, v, nl, range, &_sift_eb));
	return true;
}
static void
bl_stage_xact_fn(XactEvent ev, void *a pg_attribute_unused()) {
	int			k = ev == XACT_EVENT_PRE_COMMIT || ev == XACT_EVENT_PRE_PREPARE ? 1 : (ev == XACT_EVENT_ABORT || ev == XACT_EVENT_PARALLEL_ABORT ? 2 : (ev == XACT_EVENT_COMMIT || ev == XACT_EVENT_PREPARE || ev == XACT_EVENT_PARALLEL_COMMIT ? 3 : 0));
	if (k > 0)
		SIFT_RS_CALL(NULL, sift_r3_stage_xact_cb(k, &_sift_eb));
}
static void
bl_val_insert(HeapTuple tup, ItemPointer root, BlValInsert *ins) {
	Datum		v[INDEX_MAX_KEYS];
	bool		nl[INDEX_MAX_KEYS];
	MemoryContext old = (ResetExprContext(ins->expr), MemoryContextSwitchTo(ins->expr->ecxt_per_tuple_memory));
	ExecStoreHeapTuple(tup, ins->slot, false);
	if (!ins->predicate || ExecQual(ins->predicate, ins->expr)) {
		FormIndexDatum(ins->info, ins->slot, ins->estate, v, nl);
		index_insert(ins->index, v, nl, root, ins->heap, ins->info->ii_Unique ? UNIQUE_CHECK_YES : UNIQUE_CHECK_NO, false, ins->info);
		ins->state->tups_inserted++;
	}
	ExecClearTuple(ins->slot);
	MemoryContextSwitchTo(old);
}

/* ---- Infallible fast leaf dispatchers ---- */
void
sift_pg_f2_bl_fast1(SiftF2BlReq *r) {
	int32		k = r->i32s[0], s = r->i32s[1];
	{
		if (k == 0)
			s == 0 ? sift_f2_progress_phase(r->i32s[2]) : s == 1 ? sift_f2_progress_row(BL_M(SiftF2RowTicker, r->p[0])) : s == 2 ? sift_f2_progress_rows_flush(BL_M(SiftF2RowTicker, r->p[0])) : s == 3 ? sift_f2_progress_heap((Relation) r->p[0]) : s == 4 ? sift_derived_list_view_end(BL_M(SiftDerivedListBuildView, r->p[0])) : pgstat_progress_parallel_incr_param(PROGRESS_SCAN_BLOCKS_DONE, r->u32s[0]);
		else if (k == 1) {
			if (s == 1)
				*r = (SiftF2BlReq) {.i32s = {k, s, BL_C(IndexInfo, r->p[0])->ii_Unique, BL_C(IndexInfo, r->p[0])->ii_Concurrent, BL_C(IndexInfo, r->p[0])->ii_ParallelWorkers}};
			else if (s == 6)
				*r = (SiftF2BlReq) {.p = {r->p[0], BL_C(ParallelContext, r->p[0])->seg}, .i32s = {k, s, BL_C(ParallelContext, r->p[0])->nworkers_launched}};
			else if (s == 17) {
				r->u32s[0] = (uint32) sift_col_building;
				sift_col_building = RelationGetRelid((Relation) r->p[0]);
				r->u32s[1] = (uint32) sift_bulk_run_set_building(r->i32s[2] ? RelationGetRelid((Relation) r->p[0]) : InvalidOid);
			}
			else
				s == 0 ? (void) (sift_col_building = (Oid) r->u32s[0]) : s == 5 ? (void) (r->i32s[2] = ParallelWorkerNumber) : s == 10 ? (void) (r->u64s[0] = tuplesort_estimate_shared(r->i32s[2])) : s == 11 ? (void) (r->u64s[0] = dsa_minimum_size()) : s == 12 ? (void) (r->i32s[2] = sift_bulk_run_file_private((Relation) r->p[0])) : s == 13 ? (void) (*BL_M(SiftParCommon, r->p[0]) = (SiftParCommon) {RelationGetRelid((Relation) r->p[1]), RelationGetRelid((Relation) r->p[2]), r->i32s[2] != 0}) : s == 14 ? sift_par_barrier_init(BL_M(SiftParBarrier, r->p[0])) : s == 15 ? sift_tranche_register(r->i32s[2], r->i32s[3] ? BL_DSA_TR : BL_CMT_TR) : s == 16 ? dsa_detach((dsa_area *) r->p[0]) : s == 18 ? (sift_bulk_run_set_building((Oid) r->u32s[1]), (void) (sift_col_building = (Oid) r->u32s[0])) : s == 19 ? (sift_shm_register_before_exit(bl_worker_abort, 0), (void) (bl_active_worker_build = BL_M(SiftF2Build, r->p[0]))) : s == 20 ? (void) (bl_active_worker_build = NULL) : (void) (r->i64s[0] = (int64) GetCurrentTimestamp());
#ifdef SIFT_TESTING
			s == 2 ? sift_f2_build_stats_monotonic() : s == 3 ? sift_f2_build_set_stats(BL_C(SiftF2StageStats, r->p[0]), r->i32s[2], r->i32s[3], r->i32s[4]) : s == 4 && sift_f2_stage_stats_cur ? sift_f2_build_unique_stats_error(sift_f2_stage_stats_cur) : s == 7 ? (void) (*BL_M(int, r->p[0]) = Max(*BL_M(int, r->p[0]), sift_test_derived_entity_batches)) : s == 8 ? (void) (sift_test_derived_entity_batches = Max(sift_test_derived_entity_batches, r->i32s[2])) : s == 9 ? (void) (sift_test_col_workers = r->i32s[2]) : (void) 0;
#endif
		}
		else if (k == 2) {
			if (s == 0)
				SpinLockInit(BL_M(slock_t, r->p[0]));
			else if (s == 1)
				SpinLockAcquire(BL_M(slock_t, r->p[0]));
			else if (s == 2)
				SpinLockRelease(BL_M(slock_t, r->p[0]));
			else if (s == 6) {
				BufFile *volatile f = (BufFile *) *BL_M(void *, r->p[0]);
				r->i32s[2] ? sift_buffile_close_unwind(&f) : sift_buffile_close(&f);
				*BL_M(void *, r->p[0]) = (void *) f;
			}
			else if (s == 14)
				SIFT_STAGE_COUNT(chunks_encoded);
			else if (s == 15)
				SIFT_STAGE_COUNT(stream_parts_written);
			else if (s == 16) {
				uint32		ho = InterruptHoldoffCount;
				sift_bulk_abort(BL_M(SiftPartBulkWriter, r->p[0]), ho);
				InterruptHoldoffCount = ho;
			}
			else
				s == 3 ? ConditionVariableInit(BL_M(ConditionVariable, r->p[0])) : s == 4 ? ConditionVariableBroadcast(BL_M(ConditionVariable, r->p[0])) : s == 5 ? (void) (r->i32s[2] = max_safe_fds) : s == 13 ? (r->p[0] ? (void) (BL_M(MemoryContextCallback, r->p[0])->arg = NULL) : (void) 0, r->p[1] ? sift_colz_zstd_free_cdict(r->p[1]) : (void) 0) : (void) 0;
#ifdef SIFT_TESTING
			if (s == 7)
				sift_f2_stage_stats_cur = BL_M(SiftF2StageStats, r->p[0]);
			else if (s == 10 && sift_f2_stage_stats_cur) {
				if (r->i32s[2] == 1)
					SIFT_STAGE_ADD(buf_file_seeks, r->u64s[0]);
				else if (r->i32s[2] == 2)
					SIFT_STAGE_ADD(chunks_decoded, r->u64s[0]);
				else if (r->i32s[2] == 3)
					SIFT_STAGE_ADD(evictions, r->u64s[0]);
				else if (r->i32s[2] == 4)
					SIFT_STAGE_ADD(reduce_passes, r->u64s[0]);
				else if (r->i32s[2] == 5)
					SIFT_STAGE_ADD(validation_payload_bytes_decoded, r->u64s[0]);
				else if (r->i32s[2] == 6)
					SIFT_STAGE_ADD(validation_temp_bytes, r->u64s[0]);
				else if (r->i32s[2] == 7)
					SIFT_STAGE_ADD(write_payload_rows, r->u64s[0]);
			}
			else if (s == 12)
				r->i32s[2] = sift_f2_stage_in_validation;
#else
			if (s == 12)
				r->i32s[2] = 0;
#endif
		}
		else if (k == 3) {
			int32		w = r->i32s[2];
			if (s == 0 && w >= 0 && w <= 7)
				sift_phase_visit(w == 0 ? sift_resource_id(col_build_stage, part_weights_visits, count) : w == 1 ? sift_resource_id(col_build_stage, reserve_pool_visits, count) : w == 2 ? sift_resource_id(col_build_stage, f2_stage_scan_done_visits, count) : w == 3 ? sift_resource_id(col_build_stage, stage_spilled_visits, count) : w == 4 ? sift_resource_id(col_build_stage, store_slice_visits, count) : w == 5 ? sift_resource_id(col_build_stage, write_to_spill_visits, count) : w == 6 ? sift_resource_id(col_build_stage, stage_next_visits, count) : sift_resource_id(col_build_stage, f2_build_stage_begin_visits, count));
			else if (s == 1 && w >= 0 && w <= 6)
				sift_phase_visit(w == 0 ? sift_resource_id(col_stage_delete, index_deletes_visits, count) : w == 1 ? sift_resource_id(col_stage_delete, stage_del_index_reset_visits, count) : w == 2 ? sift_resource_id(col_stage_delete, stage_del_stream_visits, count) : w == 3 ? sift_resource_id(col_stage_update, queue_update_visits, count) : w == 4 ? sift_resource_id(col_stage_update, take_update_visits, count) : w == 5 ? sift_resource_id(col_stage_update, drain_updates_visits, count) : sift_resource_id(col_stage_update, updates_end_sub_visits, count));
			else if (s == 2 && w >= 0 && w <= 5)
				sift_phase_visit(w == 0 ? sift_resource_id(col_stage_flush, flush_parts_visits, count) : w == 1 ? sift_resource_id(col_stage_flush, delete_run_visits, count) : w == 2 ? sift_resource_id(col_stage_flush, write_stage_visits, count) : w == 3 ? sift_resource_id(col_stage_flush, drop_done_deletes_visits, count) : w == 4 ? sift_resource_id(col_stage_flush, reroute_visits, count) : sift_resource_id(col_stage_flush, write_deletes_visits, count));
		}
		else if (k == 4) {
			if (s == 7) {
				BlValInsert *ins = BL_M(BlValInsert, r->p[0]);
				ExecDropSingleTupleTableSlot(ins->slot);
				FreeExecutorState(ins->estate);
				BL_M(IndexInfo, r->p[1])->ii_ExpressionsState = NIL;
				BL_M(IndexInfo, r->p[1])->ii_PredicateState = NULL;
				pfree(ins);
				sift_progress_build_end();
			}
			else if (s == 8)
				(memcpy(r->p[0], &pgBufferUsage, sizeof(BufferUsage)), memcpy(r->p[1], &pgWalUsage, sizeof(WalUsage)));
			else if (s == 9)
				elog(DEBUG1, "%s", BL_C(char, r->p[0]));
			else
				s == 0 ? (void) (r->u64s[0] =
#ifdef SIFT_TESTING
					pgstat_should_count_relation((Relation) r->p[0]) ? ((Relation) r->p[0])->pgstat_info->counts.blocks_fetched : 0
#else
					0
#endif
					) : s == 1 ? FileClose((File) r->i32s[2]) : s == 2 ? (BufferIsValid((Buffer) r->i32s[2]) ? ReleaseBuffer((Buffer) r->i32s[2]) : (void) 0) : s == 3 ? (r->p[1] ? sift_cdi_validation_end(BL_M(SiftCdiValidation, r->p[1])) : (void) 0, r->p[0] ? ExecDropSingleTupleTableSlot(BL_M(TupleTableSlot, r->p[0])) : (void) 0, r->p[2] ? table_endscan((TableScanDesc) r->p[2]) : (void) 0) : s == 4 ? (void) (r->u64s[0] = EstimateSnapshotSpace((Snapshot) r->p[0])) : s == 5 ? (void) (r->u64s[0] = debug_query_string ? strlen(debug_query_string) + 1 : 0) : shm_mq_detach((shm_mq_handle *) r->p[0]);
		}
	}
}

void
sift_pg_f2_bl_fast2(SiftF2BlReq *r) {
	int32		k = r->i32s[0], s = r->i32s[1];
	if (k == 0)
		s == 0 ? (void) (r->i32s[2] = bms_is_member(r->i32s[2], BL_C(Bitmapset, r->p[0]))) : s == 1 ? (void) (r->p[1] = bms_del_member(BL_M(Bitmapset, r->p[0]), r->i32s[2])) : s == 2 ? bms_free(BL_M(Bitmapset, r->p[0])) : s == 3 ? (void) (r->u64s[0] = U64FromFullTransactionId(ReadNextFullTransactionId())) : s == 4 ? (void) (r->u64s[0] = U64FromFullTransactionId(sift_xid_fxid_at(FullTransactionIdFromU64(r->u64s[0]), r->u32s[0]))) : (void) (r->u64s[0] = U64FromFullTransactionId(sift_xid_fxid_at(ReadNextFullTransactionId(), GetOldestNonRemovableTransactionId(NULL))));
	else if (k == 1) {
		if (s == 0) {
			if (!bl_hot_table) {
				void	   *raw = sift_dsm_try(TABLE_NAME, sizeof(SiftL0Table) + PG_CACHE_LINE_SIZE, bl_table_init);
				if (raw) {
					sift_shm_register_before_exit(bl_hot_exit_cb, 0);
					bl_hot_table = (SiftL0Table *) TYPEALIGN(PG_CACHE_LINE_SIZE, raw);
					sift_tranche_register(bl_hot_table->hot.claim_lock.tranche, TRANCHE_NAME);
				}
			}
			r->p[0] = bl_hot_table;
		}
		else if (s == 3)
			(SIFT_L0_NOTE(SIFT_L0_EV_SLAB_FLUSH), (void) SIFT_L0_NOTE_IF(r->i32s[2], SIFT_L0_EV_HREF_FLUSH));
		else
			s == 1 ? (void) (r->u32s[0] = sift_l0_shard_of(sift_shm_my_procno(), SIFT_L0_SHARD_ABS_MAX)) : s == 2 ? (void) (r->p[1] = &sift_part_stripes()[sift_part_shard_stripe(&((Relation) r->p[0])->rd_locator, r->u64s[0], r->u32s[0])]) : s == 4 ? (void) SIFT_L0_NOTE(SIFT_L0_EV_COLD_HREF_FLUSH) : s == 5 ? (void) SIFT_L0_NOTE(SIFT_L0_EV_DIRECT_L1) : s == 6 ? (void) (r->i32s[2] = sift_maint_here_available()) : s == 7 ? (void)
#ifdef SIFT_TESTING
				(sift_stage_flushes += (r->i32s[2] != 0))
#else
				0
#endif
				: s == 8 ? (void)
#ifdef SIFT_TESTING
				(sift_stage_sub_scans++)
#else
				0
#endif
				: s == 9 ? (void) (r->u64s[0] = (uint64) work_mem * 1024) : s == 10 ? relation_close((Relation) r->p[0], NoLock) : s == 11 ? (void) (r->i32s[2] = sift_quarantine_skips((Relation) r->p[0], SIFT_SKIP_WRITE)) : s == 12 ? (void) (r->i32s[2] = !BL_C(SiftTxnStage, r->p[0])->host_holds_in || BL_C(SiftTxnStage, r->p[0])->host_holds_in(BL_C(SiftTxnStage, r->p[0])->host_stage, r->u64s[0], r->u64s[1])) : s == 13 ? PopActiveSnapshot() : s == 14 ? (void) (r->i32s[2] =
#ifdef SIFT_TESTING
				(sift_test_dsm_fail != NULL && strstr(sift_test_dsm_fail, BL_C(char, r->p[0])) != NULL)
#else
				0
#endif
				) : s == 15 ? (void) (r->i32s[2] = ((Relation) r->p[0])->rd_index != NULL) : DefineCustomIntVariable("sift.dead_rewrite_pct", "The share of dead rows (percent) at which a part is rewritten without them.", NULL, &sift_dead_rewrite_pct, 10, 1, 100, PGC_SUSET, 0, NULL, NULL, NULL);
	}
	else if (k == 2)
		s == 0 ? (void) (r->p[0] = &bl_update_pool) : s == 1 ? (void) (bl_update_pool = (SiftSpoolPool) {0}) : s == 2 ? (void) (bl_update_pool.budget = (Size) r->u64s[0]) : s == 4 ? BL_C(SiftL0PageIO, r->p[0])->read_unlock(BL_C(SiftL0PageIO, r->p[0])->ctx, r->u32s[0]) : s == 5 ? (void) (r->i32s[2] = ActiveSnapshotSet(), r->i32s[3] = IsInParallelMode(), r->i32s[4] = FirstSnapshotSet) : s == 7 ? sift_xlog_catch_release(BL_M(SiftXlog, r->p[0]), r->u32s[0], (Buffer) r->i32s[2]) : s == 8 ? sift_xlog_abort_release(BL_M(SiftXlog, r->p[0])) : s == 9 ? (r->i32s[2] == 0 ? sift_uncommitted_guard_init(BL_M(SiftUncommittedGuard, r->p[0]), (Relation) r->p[1]) : r->i32s[2] == 1 ? sift_uncommitted_guard_disarm(BL_M(SiftUncommittedGuard, r->p[0])) : sift_uncommitted_guard_finish(BL_M(SiftUncommittedGuard, r->p[0]), r->i32s[3] != 0)) : s == 10 ? sift_part_lock_release((Relation) r->p[0], r->u64s[0], r->i32s[2] == 0 ? SIFT_PART_CHANGE : SIFT_PART_FLUSH, ExclusiveLock) : s == 11 ? (void) (r->i32s[2] = sift_comb_queue_hot(BL_M(SiftCombQueue, r->p[0]))) : s == 12 ? sift_comb_queue_cool(BL_M(SiftCombQueue, r->p[0])) : s == 13 ? (void) SIFT_L0_NOTE_IF(r->i32s[2], SIFT_L0_EV_STORM_DEFER) : s == 14 ? (void) (r->i32s[2] = sift_partentry_is_tail_backed(BL_C(SiftPartitionEntry, r->p[0]))) : s == 15 ? sift_fsm_release_unpublished_blocks_quiet((Relation) r->p[0], BL_C(BlockNumber, r->p[1]), BL_M(int, r->p[2])) : s == 16 ? (void) (r->u32s[0] = (uint32) BufferGetBlockNumber((Buffer) r->i32s[2])) : (void) (r->i32s[2] = (int) InvalidBuffer);
}

/* ---- Fallible SIFT_HOST_TRY-guarded leaf dispatcher ---- */
static pg_attribute_always_inline void
bl_op_build_par_val(uint32 op, SiftF2BlReq *r) {
	int32		k = r->i32s[0], s = r->i32s[1];
	Relation	rel = (Relation) r->p[0];
	if (op == 1) {
		if (k == 0) {
			ItemPointer tid = (ItemPointer) r->p[1];
			if (sift_tbl_is_table(rel))
				r->i32s[2] = sift_heap_probe_ended(rel, sift_f2_tid(tid), &r->u32s[0], &r->u32s[1], BL_M(SiftPendDelRec, r->p[2]));
			else {
				Buffer		buf = ReadBuffer(rel, ItemPointerGetBlockNumber(tid));
				SiftHotWalk w;
				HeapTupleHeader first, last, next;
				bool		held;
				LockBuffer(buf, BUFFER_LOCK_SHARE);
				sift_hot_walk_begin(&w, BufferGetPage(buf), ItemPointerGetOffsetNumber(tid));
				first = sift_hot_walk_next(&w);
				for (last = first; first && (next = sift_hot_walk_next(&w));)
					last = next;
				held = first && !(last->t_infomask & HEAP_XMAX_INVALID) && !HEAP_XMAX_IS_LOCKED_ONLY(last->t_infomask);
				if (held) {
					r->u32s[0] = HeapTupleHeaderGetXmin(first);
					r->u32s[1] = TransactionIdIsCurrentTransactionId(r->u32s[0]) ? HeapTupleHeaderGetCmin(first) : 0;
					*BL_M(SiftPendDelRec, r->p[2]) = (SiftPendDelRec) {.tid = sift_f2_tid(tid), .xmax = HeapTupleHeaderGetUpdateXid(last)};
					held = TransactionIdIsValid(BL_M(SiftPendDelRec, r->p[2])->xmax) && !TransactionIdDidAbort(BL_M(SiftPendDelRec, r->p[2])->xmax);
					BL_M(SiftPendDelRec, r->p[2])->cmax = TransactionIdIsCurrentTransactionId(BL_M(SiftPendDelRec, r->p[2])->xmax) ? HeapTupleHeaderGetCmax(last) : 0;
				}
				UnlockReleaseBuffer(buf);
				r->i32s[2] = held;
			}
		}
		else if (k == 1)
			s == 0 ? (r->u64s[0] = sift_f2_tid((ItemPointer) r->p[3]), sift_f2_row(rel, BL_M(SiftF2Rel, r->p[1]), (MemoryContext) r->p[2], (ItemPointer) r->p[3], BL_C(Datum, r->p[4]), BL_C(bool, r->p[5]), BL_M(SiftCell, r->p[6]), (SiftCell **) r->p[7], BL_M(uint8, r->p[8]))) : s == 1 ? sift_f2_key_of(sift_col_rel(rel), BL_M(SiftF2Rel, r->p[1]), BL_M(SiftCell, r->p[2]), (ItemPointer) r->p[3], BL_C(Datum, r->p[4]), BL_C(bool, r->p[5]), BL_M(uint8, r->p[6])) : sift_f2_write_row(rel, BL_M(SiftF2Rel, r->p[1]), (MemoryContext) r->p[2], (ItemPointer) r->p[3], BL_C(Datum, r->p[4]), BL_C(bool, r->p[5]), BL_M(SiftCell, r->p[6]), (SiftCell **) r->p[7], NULL);
		else if (k == 2) {
			if (s == 1) {
				BlockNumber pg = 0, tp = 0;
				double		av = 0;
				table_relation_estimate_size(rel, NULL, &pg, &r->f64s[0], &av);
				r->u32s[0] = RelationGetNumberOfBlocks(rel);
				if (OidIsValid(rel->rd_rel->reltoastrelid)) {
					Relation	t = table_open(rel->rd_rel->reltoastrelid, AccessShareLock);
					tp = RelationGetNumberOfBlocks(t);
					table_close(t, AccessShareLock);
				}
				r->u32s[1] = tp;
			}
			else if (s == 2) {
				IndexInfo  *ii = BL_M(IndexInfo, r->p[1]);
				BlSampleWrap w = {r->p[3], ii, CreateExecutorState(), NULL, NULL};
				w.econtext = GetPerTupleExprContext(w.estate);
				w.qual = ExecPrepareQual(ii->ii_Predicate, w.estate);
				sift_col_sample_visit(rel, BL_C(SiftColSample, r->p[2]), bl_sample_slot, &w);
				FreeExecutorState(w.estate);
				ii->ii_ExpressionsState = NIL;
#ifdef SIFT_TESTING
				bl_last_sample_bytes = MemoryContextMemAllocated((MemoryContext) r->p[4], true);
#endif
			}
			else
				s == 0 ? (void) (r->f64s[0] = table_index_build_scan(rel, (Relation) r->p[1], BL_M(IndexInfo, r->p[2]), true, r->i32s[2] != 0, bl_build_cb, r->p[3], (TableScanDesc) r->p[4])) : s == 3 ? (sift_epoch_sink_init(BL_M(SiftEpochSink, r->p[3]), (MemoryContext) r->p[4], 0), (void) (r->i32s[2] = sift_epoch_split_rb(BL_C(SiftCompactCut, r->p[0]), BL_C(SiftPartSpec, r->p[1]), BL_M(SiftRowBuf, r->p[2]), BL_M(SiftEpochSink, r->p[3]), bl_new_rb, NULL, &r->i64s[0]))) : (sift_plan_cache_forget(&rel->rd_locator), sift_shm_manifest_invalidate(&rel->rd_locator), sift_f2_invalidate_now(rel), sift_agg_colstat_forget(&rel->rd_locator), sift_tier_refs_forget(&rel->rd_locator), sift_scope_hot_cache_forget(&rel->rd_locator));
		}
		else if (k == 3) {
			Relation	idx = (Relation) r->p[1];
			IndexInfo  *ii = BL_M(IndexInfo, r->p[2]);
			if (s == 0) {
				SiftF2Choices ch;
#ifdef SIFT_TESTING
				sift_f2_build_stats_reset();
				bl_last_sample_bytes = 0;
#endif
				if (rel->rd_tableam != GetHeapamTableAmRoutine() && !sift_tbl_is_table(rel))
					ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("sift_col indexes require a heap table"), errhint("Index a heap table, or copy the rows into one with CREATE TABLE ... AS SELECT.")));
				ii->ii_ParallelWorkers = r->i32s[2];
				sift_col_warn_f2_build_relopts(rel, idx);
				sift_xact_touch();
				sift_f2_schema_hash_forget(idx);
				sift_f2_connect_resolve(rel, idx);
				sift_scope_resolve(rel, idx, false, ii->ii_Concurrent ? SIFT_JOURNAL_DEFER : SIFT_JOURNAL_PLAIN);
				ch = sift_f2_choices(idx);
				memcpy(r->p[3], &ch, sizeof(ch));
				if (!ii->ii_Concurrent && sift_f2_scoped(idx))
					sift_scope_start(rel, idx, true);
				sift_progress_build(rel, idx, "setup");
			}
			else if (s == 1) {
				SiftListLookupSource lk;
				if (r->i32s[2])
					sift_col_sample_collect(rel, BL_M(SiftColSample, r->p[3]), (Size) r->u64s[0]);
				r->u32s[0] = sift_f2_resolve_auto(rel, idx, BL_M(SiftColSample, r->p[3]));
				lk = sift_list_lookup_source(idx);
				sift_list_lookup_ddl(&lk);
			}
			else if (s == 3) {
				sift_mem_delete_release((MemoryContext) r->p[1]);
#ifdef SIFT_TESTING
				bl_last_build_init_lsn = GetXLogInsertRecPtr();
#endif
				sift_progress_build_phase("scan", 0);
				sift_f2_progress_heap((Relation) r->p[2]);
				sift_f2_progress_phase(SIFT_F2_PHASE_SCAN);
			}
			else if (s == 4) {
				if (sift_f2_scoped(idx) && !IsBinaryUpgrade && sift_f2_scope_pending(idx, r->u32s[0]) && (!ii->ii_Concurrent || sift_f2_scope_prebuildable(idx)))
					(sift_f2_progress_scopes(rel, idx), ii->ii_Concurrent ? sift_f2_scope_prebuild(rel, idx, r->u32s[0]) : sift_f2_scope_build(rel, idx, r->u32s[0]), sift_f2_progress_scopes_done(rel, idx));
				r->i32s[3] = sift_f2_scoped(idx);
				r->i32s[4] = sift_maint_standby_blocks_tail();
			}
			else if (s == 5) {
				SiftF2Choices ch;
				memcpy(&ch, r->p[4], sizeof(ch));
				sift_col_plan_synopsis_refresh(idx, false, false);
#ifdef SIFT_TESTING
				if (ii->ii_Concurrent)
					bl_last_cic_tail_held_sre = CheckRelationLockedByMe(rel, ShareRowExclusiveLock, true);
#endif
				sift_f2_say_build(rel, idx, (TimestampTz) r->i64s[0], BL_C(IndexBuildResult, r->p[3])->index_tuples, ch);
				SIFT_TEST_GATE(sift_test_build_gate, 8);
				SIFT_F2_GATE(SIFT_TEST_PHASE_COL_TAIL);
				if (ii->ii_Concurrent && sift_f2_scoped(idx))
					sift_scope_resolve(rel, idx, true, SIFT_JOURNAL_EMPTY);
				sift_scope_start(rel, idx, ii->ii_Concurrent);
				if (sift_col_track_on(idx) && !sift_col_track_awaits_update()) {
					sift_progress_build_phase("track", 0);
					sift_f2_progress_phase(SIFT_F2_PHASE_TRACK);
					sift_f2_track_install(rel, idx, ii->ii_Concurrent);
					if (!ii->ii_Concurrent)
						sift_f2_track_seal(rel, idx);
				}
				sift_f2_connect_build(rel, idx);
				sift_maint_record_build(RelationGetRelid(idx));
				sift_progress_build_end();
			}
			else if (s == 6)
				r->i32s[2] == 0 ? sift_col_meta_init(rel, SIFT_AM_COL, r->u32s[0], r->u32s[1], r->u32s[2]) : sift_col_meta_init_fork(rel, SIFT_AM_COL, r->u32s[0], r->u32s[1], r->u32s[2]);
			else
				*r = (SiftF2BlReq) {.u32s = {sift_col_rel(rel)->schema->hash}, .i32s = {k, s, sift_col_key_order_auto_pending(rel), sift_col_track_on(rel), sift_col_rel(rel)->paths_pending}};
		}
		else if (k == 4) {
			if (s == 7) {
				Page		pg = r->p[0] ? sift_bulk_run_page(BL_M(SiftBulkRun, r->p[0])) : sift_bulk_page(BL_M(SiftPartBulkWriter, r->p[1]), r->u32s[0]);
				sift_page_init_part(pg, SIFT_PT_DATA, r->u64s[0], r->u32s[1]);
				memcpy(SiftPageGetData(pg), r->p[2], r->u32s[2]);
				if (r->u32s[2] < SIFT_PAGE_PAYLOAD)
					memset(SiftPageGetData(pg) + r->u32s[2], 0, SIFT_PAGE_PAYLOAD - r->u32s[2]);
				SiftPageSetUsed(pg, r->u32s[2]);
				if (r->p[0])
					sift_bulk_run_write(BL_M(SiftBulkRun, r->p[0]), r->u32s[0], pg);
			}
			else
				s == 0 ? (void) (SIFT_F2_GATE(SIFT_F2_GATE_BUILD_SCAN), 0) : s == 1 ? (void) (SIFT_F2_GATE(SIFT_F2_GATE_BUILD_WRITE), 0) : s == 2 ? (void) (r->i32s[2] = sift_f2_build_needs_unique_sort(BL_C(SiftF2Build, r->p[0]))) : s == 3 ? (void) (r->u64s[0] = sift_alloc_grow((Size) r->u64s[0], (Size) r->u64s[1], "staged build output")) : s == 4 ? sift_col_shred_reset_keys(sift_col_rel(rel)->shred) : s == 5 ? sift_fsm_alloc_bulk_extent(rel, r->u32s[0], BL_M(SiftExtent, r->p[1]), (SiftBulkRun **) &r->p[2]) : s == 6 ? (void) (r->i32s[2] = sift_col_meta_preagg_extrema(rel)) : s == 8 ? (void) (r->p[5] = sift_derived_list_begin(rel, r->i32s[2], BL_C(SiftPreaggDecl, r->p[1]), BL_M(SiftDerivedListBuildView, r->p[2]), BL_C(uint8, r->p[3]), NULL)) : s == 9 ? sift_derived_list_add(BL_M(SiftDerivedListBuild, r->p[0]), r->u32s[0], BL_C(SiftColIn, r->p[1]), r->i32s[2], (const SiftDictEnc *const *) r->p[2], r->u64s[0], NULL) : s == 10 ? (void) (r->p[1] = sift_derived_list_finish(BL_M(SiftDerivedListBuild, r->p[0]), r->u32s[0], NULL, &r->u64s[0])) : s == 11 ? sift_bulk_begin(BL_M(SiftPartBulkWriter, r->p[1]), rel) : s == 12 ? sift_bulk_extend(rel, BL_C(SiftExtent, r->p[1]), r->i32s[2]) : s == 13 ? sift_bulk_end(BL_M(SiftPartBulkWriter, r->p[0])) : sift_bulk_run_end(BL_M(SiftBulkRun, r->p[0]));
		}
		else if (k == 5)
			s == 0 ? (void) (r->i32s[2] = (rel->rd_index && !rel->rd_index->indisvalid && !sift_f2_scope_prebuildable(rel)) ? 0 : (sift_f2_scoped(rel) && !IsBinaryUpgrade)) : s == 1 ? (void) (r->p[2] = sift_f2_scope_fuse_begin(rel, (Relation) r->p[1], r->i32s[2], r->i32s[3])) : s == 2 ? sift_f2_scope_fuse_part(BL_M(SiftF2ScopeFuse, r->p[0]), r->i32s[2], r->u64s[0], BL_C(SiftPartDesc, r->p[1])) : s == 3 ? sift_f2_scope_fuse_flush(BL_M(SiftF2ScopeFuse, r->p[0])) : s == 4 ? (void) (r->i32s[3] = sift_f2_scope_fuse_decide(BL_M(SiftF2ScopeFuse, r->p[0]), BL_C(SiftBuildSharedCodecs, r->p[1]), r->i32s[2])) : s == 5 ? (void) (r->p[4] = sift_f2_scope_fuse_attach(rel, (Relation) r->p[1], r->p[2], BL_M(FileSet, r->p[3]), r->i32s[2])) : s == 6 ? (void) (r->u32s[0] = sift_f2_scope_fuse_finish(BL_M(SiftF2ScopeFuse, r->p[0]), (uint8) r->i32s[2])) : r->i32s[2] ? sift_f2_scope_fuse_abort(BL_M(SiftF2ScopeFuse, r->p[0])) : sift_f2_scope_fuse_end(BL_M(SiftF2ScopeFuse, r->p[0]));
		else if (k == 6) {
			if (s <= 4)
				s == 0 ? (void) (r->u64s[0] = (uint64) dsa_allocate((dsa_area *) r->p[0], (Size) r->u64s[0])) : s == 1 ? (void) (r->u64s[0] = (uint64) dsa_allocate0((dsa_area *) r->p[0], (Size) r->u64s[0])) : s == 2 ? (void) (r->u64s[0] = (uint64) dsa_allocate_extended((dsa_area *) r->p[0], (Size) r->u64s[0], DSA_ALLOC_NO_OOM)) : s == 3 ? dsa_free((dsa_area *) r->p[0], (dsa_pointer) r->u64s[0]) : (void) (r->p[1] = dsa_get_address((dsa_area *) r->p[0], (dsa_pointer) r->u64s[0]));
			else {
				MemoryContextCallback *cb = MemoryContextAllocZero((MemoryContext) r->p[0], sizeof(*cb));
				void	   *cd = sift_colz_zstd_create_cdict(r->p[1], (size_t) r->u64s[0]);
				if (cd) {
					*cb = (MemoryContextCallback) {.func = bl_cdict_free, .arg = cd};
					MemoryContextRegisterResetCallback((MemoryContext) r->p[0], cb);
					r->p[2] = cb;
					r->p[3] = cd;
				}
			}
		}
		return;
	}
	if (op == 2) {
		if (k == 0) {
			if (s == 0) {
				BlockNumber pg = 0;
				double		av = 0;
				r->i32s[2] = BL_C(IndexInfo, r->p[1])->ii_ParallelWorkers;
				r->u32s[0] = RelationGetNumberOfBlocks(rel);
				if (r->i32s[2] >= 1 && r->u32s[0] > 0)
					table_relation_estimate_size(rel, NULL, &pg, &r->f64s[0], &av);
			}
			else if (s == 2) {
				int			nest = NewGUCNestLevel();
				set_config_option("synchronize_seqscans", "off", PGC_USERSET, PGC_S_SESSION, GUC_ACTION_SAVE, true, 0, false);
				table_parallelscan_initialize(rel, (ParallelTableScanDesc) r->p[1], (Snapshot) r->p[2]);
				AtEOXact_GUC(false, nest);
			}
			else
				s == 1 ? (void) (r->u64s[0] = table_parallelscan_estimate(rel, (Snapshot) r->p[1])) : (void) (r->p[2] = sift_table_beginscan_parallel(rel, (ParallelTableScanDesc) r->p[1]));
		}
		else if (k == 1) {
			static int	dsa_tr, cmt_tr;
			s == 0 ? sift_par_barrier_await(BL_M(SiftParMember, r->p[0]), r->i32s[2], WAIT_EVENT_PARALLEL_CREATE_INDEX_SCAN) : s == 1 ? sift_par_barrier_lead(BL_M(SiftParMember, r->p[0]), WAIT_EVENT_PARALLEL_CREATE_INDEX_SCAN) : s == 2 ? (void) (r->i32s[2] = sift_par_barrier_arrive(BL_M(SiftParMember, r->p[0]), WAIT_EVENT_PARALLEL_CREATE_INDEX_SCAN)) : s == 3 ? (void) (r->i32s[2] = dsa_tr > 0 ? dsa_tr : (dsa_tr = sift_tranche_shared(BL_DSA_TR))) : (void) (r->i32s[2] = cmt_tr > 0 ? cmt_tr : (cmt_tr = sift_tranche_shared(BL_CMT_TR)));
		}
		else if (k == 2)
			s == 0 ? SharedFileSetInit(BL_M(SharedFileSet, r->p[0]), (dsm_segment *) r->p[1]) : s == 1 ? SharedFileSetAttach(BL_M(SharedFileSet, r->p[0]), (dsm_segment *) r->p[1]) : s == 2 ? dsa_detach(dsa_create_in_place_ext(r->p[0], (Size) r->u64s[0], r->i32s[2], (dsm_segment *) r->p[1], (Size) r->u64s[1], (Size) r->u64s[2])) : s == 3 ? (void) (r->p[2] = dsa_attach_in_place(r->p[0], (dsm_segment *) r->p[1])) : s == 4 ? tuplesort_initialize_shared(BL_M(Sharedsort, r->p[0]), r->i32s[2], (dsm_segment *) r->p[1]) : tuplesort_attach_shared(BL_M(Sharedsort, r->p[0]), (dsm_segment *) r->p[1]);
		else if (k == 3)
			s == 0 ? (void) (r->p[0] = sift_par_enter(r->i32s[2] != 0)) : s == 1 ? (void) (r->i32s[3] = sift_par_setup(BL_M(SiftParLeader, r->p[0]), r->i32s[4] ? "sift_f2_validate_worker" : "sift_f2_build_worker", r->i32s[2], (Size) r->u64s[0], (Size) r->u64s[1], (Snapshot) r->p[1])) : s == 2 ? (void) (r->i32s[3] = sift_par_launch(BL_M(SiftParLeader, r->p[0]), "sift_col", (Relation) r->p[1], r->i32s[2], BL_M(SiftParMember, r->p[2]))) : s == 3 ? sift_par_wait(BL_M(SiftParLeader, r->p[0])) : s == 4 ? sift_par_worker_begin(BL_M(SiftParWorker, r->p[0]), (shm_toc *) r->p[1]) : (void) (r->i32s[2] = sift_par_launch_workers(BL_M(SiftParLeader, r->p[0])));
		else if (k == 4)
			s == 0 ? sift_f2_scope_fuse_share(BL_M(SiftF2ScopeFuse, r->p[0]), r->p[1], &BL_M(SharedFileSet, r->p[2])->fs, BL_M(ParallelContext, r->p[3])) : s == 1 ? sift_f2_scope_fuse_par_leader(BL_M(SiftF2ScopeFuse, r->p[0]), BL_M(SharedFileSet, r->p[1]), (dsa_area *) r->p[2], BL_C(SiftF2BuildRange, r->p[3]), BL_C(SiftF2BuildRangeOut, r->p[4]), r->i32s[2], r->i32s[3] != 0) : s == 2 ? sift_f2_scope_fuse_par_worker(r->p[0], BL_M(SharedFileSet, r->p[1]), (dsa_area *) r->p[2]) : sift_f2_scope_fuse_par_cleanup(r->p[0], (dsa_area *) r->p[1]);
		else if (k == 5)
			s == 3 ? (BufFileExportFileSet((BufFile *) r->p[0]), BufFileClose((BufFile *) r->p[0])) : s == 0 ? (void) (r->p[2] = BufFileCreateFileSet(&BL_M(SharedFileSet, r->p[0])->fs, BL_C(char, r->p[1]))) : s == 1 ? (void) (r->p[2] = BufFileOpenFileSet(&BL_M(SharedFileSet, r->p[0])->fs, BL_C(char, r->p[1]), O_RDONLY, false)) : s == 2 ? BufFileDeleteFileSet(&BL_M(SharedFileSet, r->p[0])->fs, BL_C(char, r->p[1]), true) : s == 4 ? BufFileClose((BufFile *) r->p[0]) : s == 5 ? (void) (r->u64s[1] = BufFileRead((BufFile *) r->p[0], r->p[1], (Size) r->u64s[0])) : enlargeStringInfo(BL_M(StringInfoData, r->p[0]), r->i32s[2]);
		return;
	}
	if (k == 0) {
		if (s == 0) {
			TableScanDesc sc = (TableScanDesc) r->p[2];
			if (!sc) {
				sc = sift_table_beginscan(rel, RegisterSnapshot(GetTransactionSnapshot()), 0, NULL);
				sc->rs_flags |= SO_TEMP_SNAPSHOT;
			}
			sift_concurrent_validation_remember(rel, (Relation) r->p[1], sc);
			r->p[3] = sc;
		}
		else if (s == 1) {
			Snapshot	sn = ((TableScanDesc) r->p[0])->rs_snapshot;
			Size		sz = EstimateSnapshotSpace(sn);
			MemoryContext old = MemoryContextSwitchTo((MemoryContext) r->p[1]);
			SiftF2BuildSnapshot *b = palloc(offsetof(SiftF2BuildSnapshot, snapshot) + sz);
			b->bytes = sz;
			SerializeSnapshot(sn, b->snapshot);
			MemoryContextSwitchTo(old);
			r->p[2] = b;
		}
		else
			s == 2 ? (void) (r->p[1] = RestoreSnapshot(BL_M(char, r->p[0]))) : ConditionVariableSleep(BL_M(ConditionVariable, r->p[0]), PG_WAIT_EXTENSION);
	}
	else if (k == 1) {
		if (s == 0)
			(PrepareTempTablespaces(), (void) (r->i32s[2] = (int) OpenTemporaryFile(false)));
		else if ((s == 1 ? FileWrite((File) r->i32s[2], r->p[0], (Size) r->u64s[0], (off_t) r->i64s[0], WAIT_EVENT_BUFFILE_WRITE) : FileRead((File) r->i32s[2], r->p[0], (Size) r->u64s[0], (off_t) r->i64s[0], WAIT_EVENT_BUFFILE_READ)) != (ssize_t) r->u64s[0])
			ereport(ERROR, (errcode(ERRCODE_IO_ERROR), errmsg(s == 1 ? "could not write validation plan: %m" : "could not read validation plan: %m")));
	}
	else if (k == 2) {
		if (s == 0)
			*r = (SiftF2BlReq) {.p = {rel, r->p[1], table_slot_create(rel, NULL), sift_cdi_validation_begin((Snapshot) r->p[1])}};
		else if (s == 1) {
			ItemPointerData lo, hi;
			ItemPointerSet(&lo, r->u32s[0], FirstOffsetNumber);
			ItemPointerSet(&hi, r->u32s[1], MaxOffsetNumber);
			r->p[2] = r->p[2] ? (table_rescan_tidrange((TableScanDesc) r->p[2], &lo, &hi), r->p[2]) : sift_table_beginscan_tidrange(rel, (Snapshot) r->p[1], &lo, &hi);
		}
		else if (s == 2) {
			TableScanDesc sc = (TableScanDesc) r->p[0];
			TupleTableSlot *sl = BL_M(TupleTableSlot, r->p[1]);
			Snapshot	bld = (Snapshot) r->p[2];
			if ((r->i32s[2] = table_scan_getnextslot_tidrange(sc, ForwardScanDirection, sl))) {
				HeapTuple	tup = ExecFetchSlotHeapTuple(sl, false, NULL);
				ItemPointerData root = tup->t_self;
				TransactionId xmin = HeapTupleHeaderGetRawXmin(tup->t_data);
				r->p[4] = tup;
				r->i32s[3] = xmin == FrozenTransactionId || (!HeapTupleHeaderXminFrozen(tup->t_data) && (bld->suboverflowed ? !TransactionIdPrecedes(xmin, bld->xmin) : XidInMVCCSnapshot(xmin, bld)));
				if (r->i32s[3] && HeapTupleIsHeapOnly(tup)) {
					BlockNumber blk = ItemPointerGetBlockNumber(&root);
					OffsetNumber off = ItemPointerGetOffsetNumber(&root), *roots = BL_M(OffsetNumber, r->p[3]);
					if (r->u32s[0] != blk) {
						Buffer		buf = ((BufferHeapTupleTableSlot *) sl)->buffer;
						LockBuffer(buf, BUFFER_LOCK_SHARE);
						heap_get_root_tuples(BufferGetPage(buf), roots);
						LockBuffer(buf, BUFFER_LOCK_UNLOCK);
						r->u32s[0] = blk;
					}
					if (!OffsetNumberIsValid(roots[off - 1]))
						SIFT_DAMAGE_OTHER_DATA(errmsg("heap-only tuple (%u,%u) has no root in table \"%s\"", blk, off, RelationGetRelationName(sc->rs_rd)));
					ItemPointerSetOffsetNumber(&root, roots[off - 1]);
				}
				r->u64s[0] = sift_f2_tid(&root);
			}
		}
		else if (s == 3) {
			ItemPointerData root;
			sift_f2_tid_set(&root, (int64) r->u64s[0]);
			bl_val_insert((HeapTuple) r->p[1], &root, BL_M(BlValInsert, r->p[0]));
		}
		else if (s == 6) {
			BlCandRows *c = BL_M(BlCandRows, r->p[0]);
			Datum		val = Int64GetDatum(r->i64s[0]);
			bool		nl = false;
			tuplestore_putvalues(c->rows, c->desc, &val, &nl);
			c->peak = Max(c->peak, MemoryContextMemAllocated(c->cx, true));
		}
		else
			s == 4 ? (void) (r->i32s[2] = sift_cdi_validation_holds(rel, BL_M(SiftCdiValidation, r->p[1]), r->u64s[0])) : (void) (r->i32s[2] = shm_mq_send((shm_mq_handle *) r->p[0], sizeof(int64), &r->i64s[0], false, false) == SHM_MQ_SUCCESS);
	}
	else if (k == 3) {
		if (s == 0) {
			RelOptInfo *ri = makeNode(RelOptInfo);
			BlockNumber pg = 0;
			double		av = 0;
			ri->reloptkind = RELOPT_BASEREL;
			ri->rel_parallel_workers = RelationGetParallelWorkers(rel, -1);
			r->i32s[2] = compute_parallel_worker(ri, r->u32s[0], -1, Min(2, max_parallel_maintenance_workers));
			r->i32s[3] = ri->rel_parallel_workers;
			pfree(ri);
			if (r->i32s[2] > 0 && r->i32s[3] == -1) {
				estimate_rel_size(rel, NULL, &pg, &r->f64s[0], &av);
				r->i32s[4] = (int32) ((pg > 0 ? r->f64s[0] / pg : 0) * r->u32s[0] * cpu_tuple_cost * (1.0 - 1.0 / sift_par_divisor(r->i32s[2])) > parallel_setup_cost);
			}
		}
		else if (s == 2) {
			shm_mq	   *q = (shm_mq *) ((char *) r->p[0] + (Size) r->i32s[2] * BL_VQ_BYTES);
			shm_mq_set_sender(q, MyProc);
			r->p[2] = shm_mq_attach(q, (dsm_segment *) r->p[1], NULL);
		}
		else if (s == 4) {
			Size		nb = 0;
			void	   *dt = NULL;
			if ((r->i32s[2] = shm_mq_receive((shm_mq_handle *) r->p[0], &nb, &dt, false) == SHM_MQ_SUCCESS))
				r->i64s[0] = *BL_C(int64, dt);
		}
		else
			s == 1 ? shm_mq_set_receiver(shm_mq_create((char *) r->p[0] + (Size) r->i32s[2] * BL_VQ_BYTES, BL_VQ_BYTES), MyProc) : (void) (r->p[1] = shm_mq_attach((shm_mq *) ((char *) BL_M(SiftParLeader, r->p[0])->parts + (Size) r->i32s[2] * BL_VQ_BYTES), BL_M(SiftParLeader, r->p[0])->pcxt->seg, BL_M(SiftParLeader, r->p[0])->pcxt->worker[r->i32s[2]].bgwhandle));
	}
	else if (k == 4) {
		if (s == 0) {
			TupleDesc	td = CreateTemplateTupleDesc(1);
			TupleDescInitEntry(td, 1, NULL, INT8OID, -1, 0);
			sift_tupdesc_finalize(td);
			r->p[1] = td;
			r->p[2] = tuplestore_begin_heap(false, false, r->i32s[2]);
		}
		else if (s == 1)
			*r = (SiftF2BlReq) {.p = {r->p[0], r->p[1], MakeSingleTupleTableSlot(BL_M(BlCandRows, r->p[1])->desc, &TTSOpsMinimalTuple), table_slot_create(BL_M(BlValInsert, r->p[0])->heap, NULL), sift_table_index_fetch_begin(BL_M(BlValInsert, r->p[0])->heap)}};
		else if (s == 2) {
			BlValInsert *ins = BL_M(BlValInsert, r->p[0]);
			TupleTableSlot *sl = BL_M(TupleTableSlot, r->p[3]), *hsl = BL_M(TupleTableSlot, r->p[4]);
			bool		nl = false, ag = false;
			ItemPointerData root, tid;
			if ((r->i32s[2] = tuplestore_gettupleslot(BL_M(BlCandRows, r->p[2])->rows, true, false, sl))) {
				sift_f2_tid_set(&root, DatumGetInt64(slot_getattr(sl, 1, &nl)));
				tid = root;
				if (!table_index_fetch_tuple((IndexFetchTableData *) r->p[5], &tid, (Snapshot) r->p[1], hsl, &ag, NULL))
					SIFT_DAMAGE_OTHER_DATA(errmsg("validation tuple (%u,%u) is missing in table \"%s\"", ItemPointerGetBlockNumber(&root), ItemPointerGetOffsetNumber(&root), RelationGetRelationName(ins->heap)));
				bl_val_insert(ExecFetchSlotHeapTuple(hsl, false, NULL), &root, ins);
				ExecClearTuple(sl);
			}
		}
		else if (s == 3) {
			BlCandRows *c = BL_M(BlCandRows, r->p[0]);
			table_index_fetch_end((IndexFetchTableData *) r->p[3]);
			ExecDropSingleTupleTableSlot(BL_M(TupleTableSlot, r->p[2]));
			ExecDropSingleTupleTableSlot(BL_M(TupleTableSlot, r->p[1]));
			elog(DEBUG1, "sift validation store: peak=%zu spill=%d", Max(c->peak, MemoryContextMemAllocated(c->cx, true)), !tuplestore_in_memory(c->rows));
			tuplestore_end(c->rows);
		}
		else if (s == 4) {
			BlValInsert *ins = palloc0(sizeof(*ins));
			IndexInfo  *ii = BL_M(IndexInfo, r->p[2]);
			*ins = (BlValInsert) {.heap = rel, .index = (Relation) r->p[1], .info = ii, .state = BL_M(ValidateIndexState, r->p[3]), .estate = CreateExecutorState()};
			ins->slot = MakeSingleTupleTableSlot(RelationGetDescr(rel), &TTSOpsHeapTuple);
			ins->expr = GetPerTupleExprContext(ins->estate);
			ins->expr->ecxt_scantuple = ins->slot;
			ins->predicate = ExecPrepareQual(ii->ii_Predicate, ins->estate);
			r->p[4] = ins;
		}
		else if (s == 5) {
			sift_progress_build(rel, rel, "validate");
			sift_progress_build_count(0, r->u32s[0]);
			pgstat_progress_update_param(PROGRESS_SCAN_BLOCKS_TOTAL, r->u32s[0]);
			pgstat_progress_update_param(PROGRESS_SCAN_BLOCKS_DONE, 0);
			SIFT_F2_GATE(SIFT_F2_GATE_VALIDATE_PLAN);
		}
		else {
			pgstat_progress_update_param(PROGRESS_SCAN_BLOCKS_DONE, r->u32s[0]);
			SIFT_F2_GATE(SIFT_F2_GATE_VALIDATE_DONE);
		}
	}
}

static void
bl_op_l0_stage(uint32 op, SiftF2BlReq *r) {
	int32		k = r->i32s[0], s = r->i32s[1];
	Relation	rel = (Relation) r->p[0];
	if (op == 4) {
		if (k == 0) {
			if (s == 0) {
				Buffer		buf = (Buffer) r->i32s[2];
				Page		pg = BufferGetPage(buf);
				START_CRIT_SECTION();
				sift_rs_l0_apply_page(pg, r->p[1], BL_C(char, r->p[2]));
				MarkBufferDirty(buf);
				if (RelationNeedsWAL(rel)) {
					XLogBeginInsert();
					XLogRegisterData(BL_M(char, r->p[1]), (uint32) r->u32s[0]);
					XLogRegisterBuffer(0, buf, r->i32s[3] ? REGBUF_WILL_INIT : REGBUF_STANDARD);
					XLogRegisterBufData(0, BL_M(char, r->p[2]), r->u32s[1]);
					PageSetLSN(pg, XLogInsert(BL_RMGR_ID, BL_XLOG_L0_APPEND));
				}
				END_CRIT_SECTION();
			}
			else if (s == 2) {
				XLogReaderState *xr = BL_M(XLogReaderState, r->p[0]);
				Buffer		buf = InvalidBuffer;
				Size		bl = 0;
				r->i32s[3] = (r->i32s[2] ? XLogReadBufferForRedoExtended(xr, 0, RBM_ZERO_AND_LOCK, false, &buf) : XLogReadBufferForRedo(xr, 0, &buf)) == BLK_NEEDS_REDO;
				r->i32s[4] = (int) buf;
				r->p[1] = BufferIsValid(buf) ? BufferGetPage(buf) : NULL;
				r->p[2] = r->i32s[3] && !r->i32s[5] ? XLogRecGetBlockData(xr, 0, &bl) : NULL;
				r->u64s[0] = bl;
			}
			else
				s == 1 ? (void) (*r = (SiftF2BlReq) {.u64s = {BL_M(XLogReaderState, r->p[0])->EndRecPtr}, .p = {r->p[0], XLogRecGetData(BL_M(XLogReaderState, r->p[0]))}, .u32s = {XLogRecGetDataLen(BL_M(XLogReaderState, r->p[0]))}, .i32s = {k, s, XLogRecHasBlockRef(BL_M(XLogReaderState, r->p[0]), 0)}}) : s == 3 ? (PageSetLSN(BufferGetPage((Buffer) r->i32s[2]), r->u64s[0]), MarkBufferDirty((Buffer) r->i32s[2])) : appendStringInfoString(BL_M(StringInfoData, r->p[0]), BL_C(char, r->p[1]));
		}
		else if (k == 1) {
			if (s == 6) {
				ResourceOwner sv = CurrentResourceOwner;
				PG_TRY();
				{
					CurrentResourceOwner = TopTransactionResourceOwner;
					sift_spool_write(BL_M(SiftSpool, r->p[0]), r->p[1], (Size) r->u64s[0]);
				}
				PG_FINALLY();
				{
					CurrentResourceOwner = sv;
				}
				PG_END_TRY();
			}
			else
				s == 0 ? (void) (r->i32s[2] = rel->rd_rel->relkind != RELKIND_INDEX || get_rel_relam(rel->rd_index->indrelid) != HEAP_TABLE_AM_OID ? SIFT_STAGE_VALUES : (!rel->rd_index->indisvalid ? SIFT_STAGE_HEAP_VALUES : SIFT_STAGE_HEAP_REFS)) : s == 1 ? (void) (r->p[2] = (void *) sift_manifest_route(rel, r->p[1], BL_C(uint8, r->p[2]))) : s == 2 ? (void) (r->i32s[2] = sift_manifest_route_check(rel, r->u64s[0], BL_C(uint8, r->p[1]), BL_C(uint8, r->p[2]), BL_M(SiftPartitionEntry, r->p[3]))) : s == 3 ? sift_cdi_restore_updates(rel, BL_M(SiftTxnStage, r->p[1])) : s == 4 ? (void) (r->p[1] = bms_add_member(BL_M(Bitmapset, r->p[0]), r->i32s[2])) : s == 5 ? (void) (r->p[1] = sift_spool_pool(BL_M(SiftSpoolPool, r->p[0]))) : s == 7 ? sift_manifest_lock_part(rel, &r->u64s[0], (const uint8 **) &r->p[1], BL_M(SiftPartitionEntry, r->p[2])) : sift_part_tail_widen_l0_bounds(rel, BL_C(SiftPartitionEntry, r->p[1]), BL_M(SiftPartTailView, r->p[2]), BL_C(SiftL0Bounds, r->p[3]));
		}
		else if (k == 2) {
			if (s == 0) {
				SIFT_INVARIANT(!RecoveryInProgress(), "sift: a micro-slab is flushed on a primary, a standby reads it in memory (col/f2/f2_slab_view.h)");
				SIFT_F2_GATE(SIFT_F2_GATE_SLAB_FLUSH);
				sift_col_meta_maybe_upgrade_24(rel);
				r->u64s[1] = sift_maint_step_bytes();
				r->i32s[3] = sift_maint_step_active();
				r->i32s[2] = sift_part_lock_mode_held(rel, r->u64s[0], SIFT_PART_CHANGE, ExclusiveLock) || sift_maint_step_spent(sift_f2_step_budget());
			}
			else if (s == 3) {
#ifdef SIFT_TESTING
				SiftCombQueue *q = &sift_part_stripes()[sift_part_shard_stripe(&rel->rd_locator, r->u64s[0], r->u32s[0] & SIFT_L0_GC_SHARD_MASK)];
				for (int i = 0; i < 5000; i++) {
					if (pg_atomic_read_u32(&q->test_gathering) != 0 && (!r->i32s[2] || pg_atomic_read_u32(&q->wait_head) != SIFT_COMB_NONE))
						break;
					CHECK_FOR_INTERRUPTS();
					pg_usleep(1000);
				}
#endif
			}
			else if (s == 5)
				ereport(FATAL, (errcode(ERRCODE_ADMIN_SHUTDOWN), errmsg("sift: the backend exits holding the entry of partition %llu (test)", (unsigned long long) r->u64s[0])));
			else
				s == 1 ? sift_f2_pace_pay() : s == 2 ? (sift_pend_del_request_ready(rel, BL_C(SiftPartitionEntry, r->p[1])->part_id, BL_C(SiftPartitionEntry, r->p[1])->key_lo), sift_f2_maint_note_flushes(rel, BL_C(SiftPartitionEntry, r->p[1]), 1)) : s == 4 ? sift_derived_request_for_base_part(rel, r->i32s[2] == 2 ? (SIFT_BASE_COMPRESSED | SIFT_BASE_REBUILT) : (r->i32s[2] > 0 ? SIFT_BASE_COMPRESSED : SIFT_BASE_L0_PUBLISHED), 0) : s == 6 ? sift_f2_maint_request_settle(rel, r->u64s[0], BL_C(uint8, r->p[1])) : (void) (r->i32s[2] == 0 ? (SIFT_F2_GATE(SIFT_F2_GATE_HOT_FLUSH), 0) : r->i32s[2] == 1 ? (SIFT_F2_GATE(SIFT_F2_GATE_HOT_FLUSH_PREPARE), 0) : r->i32s[2] == 2 ? (SIFT_F2_GATE(SIFT_F2_GATE_L0_SHARD), 0) : (SIFT_F2_GATE(SIFT_F2_GATE_HOT_SEAL), 0));
		}
		else if (k == 4) {
			const SiftL0PageIO *io = BL_C(SiftL0PageIO, r->p[0]);
			const SiftL0ScanVisitor *v = BL_C(SiftL0ScanVisitor, r->p[0]);
			if (s <= 5)
				s == 0 ? ((void (*) (void *, uint64 *, int)) r->p[0])(r->p[1], BL_M(uint64, r->p[2]), r->i32s[2]) : s == 1 ? (void) (r->i32s[2] = (int) BL_C(SiftHrefVis, r->p[0])->xid_status(BL_C(SiftHrefVis, r->p[0])->ctx, r->u32s[0])) : s == 2 ? (void) (r->i32s[2] = BL_C(SiftHrefVis, r->p[0])->pend_deleted(BL_C(SiftHrefVis, r->p[0])->ctx, BL_C(SiftL0HeapRef, r->p[1]))) : s == 3 ? (void) (r->i32s[2] = BL_C(SiftHrefHeap, r->p[0])->fetch(BL_C(SiftHrefHeap, r->p[0])->ctx, BL_C(SiftL0HeapRef, r->p[1]), BL_M(SiftHrefTuple, r->p[2]))) : s == 4 ? BL_C(SiftHrefHeap, r->p[0])->hit(BL_C(SiftHrefHeap, r->p[0])->ctx, BL_C(SiftL0HeapRef, r->p[1]), r->u32s[0], r->u32s[1]) : ((SiftL0AnchorFn) r->p[0])(r->p[1], r->u32s[0], (SiftL0Totals) {.pages = r->u32s[1], .rows = r->u64s[0]});
			else if (s <= 12)
				s == 6 ? (void) (r->u32s[0] = io->alloc(io->ctx)) : s == 7 ? (void) (r->i32s[3] = io->alloc_pooled(io->ctx, BL_M(BlockNumber, r->p[1]), r->i32s[2])) : s == 8 ? io->record_begin(io->ctx) : s == 9 ? (void) (r->p[1] = io->record_page(io->ctx, r->u32s[0], (SiftPageType) r->u32s[1], r->i32s[2] != 0)) : s == 10 ? io->record_done(io->ctx) : s == 11 ? io->record_abort(io->ctx) : (void) (r->p[1] = (void *) io->read_lock(io->ctx, r->u32s[0], (SiftPageType) r->u32s[1]));
			else if (s <= 19)
				s == 13 ? v->page(v->ctx, r->u32s[0], BL_C(char, r->p[1])) : s == 14 ? v->after_page(v->ctx, r->u32s[0]) : s == 15 ? v->slab(v->ctx, r->u32s[0]) : s == 16 ? v->refs(v->ctx, BL_C(SiftL0HeapRef, r->p[1]), r->u32s[0]) : s == 17 ? v->batch(v->ctx, BL_C(SiftL0BatchHeader, r->p[1])) : s == 18 ? v->dels(v->ctx, BL_C(SiftPendDelRec, r->p[1]), (uint16) r->u32s[0]) : (void) (r->i32s[2] = v->stop(v->ctx));
			else
				BL_M(SiftTxnStage, r->p[1])->host_event(rel, BL_M(SiftTxnStage, r->p[1]), (SiftStageEvent) r->i32s[2], r->u32s[0], r->u32s[1]);
		}
		return;
	}
	if (k == 0) {
		if (s == 0) {
			BlHrefCur  *c = palloc0(sizeof(*c));
			Snapshot	sn = (Snapshot) r->p[1];
			*c = (BlHrefCur) {.heap = table_open(rel->rd_index->indrelid, AccessShareLock), .iinfo = BuildIndexInfo(rel), .estate = CreateExecutorState(), .values = palloc(rel->rd_index->indnatts * sizeof(Datum)), .isnull = palloc(rel->rd_index->indnatts * sizeof(bool)), .held = InvalidBuffer, .pruned = r->i32s[3] != 0};
			c->snap = r->i32s[2] ? SnapshotAny : (sn ? sn : (InitNonVacuumableSnapshot(c->nonvac, GlobalVisTestFor(c->heap)), &c->nonvac));
			c->slot = table_slot_create(c->heap, NULL);
			c->is_heap = c->heap->rd_rel->relam == HEAP_TABLE_AM_OID;
			if (r->p[2])
				memcpy(c->want_att, r->p[2], sizeof(c->want_att));
			if (r->p[3])
				c->is_heap ? (c->blks = BL_M(BlockNumber, r->p[3]), c->nblks = r->u32s[0], (void) (c->stream = c->nblks >= 4 ? read_stream_begin_relation(READ_STREAM_DEFAULT, NULL, c->heap, MAIN_FORKNUM, bl_next_blk, c, 0) : NULL)) : (void) (c->fetch = sift_table_index_fetch_begin(c->heap));
			r->p[4] = c;
			r->p[5] = c->values;
			r->p[6] = c->isnull;
		}
		else if (s == 1) {
			BlHrefCur  *c = BL_M(BlHrefCur, r->p[0]);
			ExecDropSingleTupleTableSlot(c->slot);
			if (BufferIsValid(c->held))
				ReleaseBuffer(c->held);
			if (c->stream)
				read_stream_end(c->stream);
			if (c->fetch)
				table_index_fetch_end(c->fetch);
			FreeExecutorState(c->estate);
			table_close(c->heap, AccessShareLock);
			pfree(c);
		}
		else if (s == 2) {
			BlHrefCur  *c = BL_M(BlHrefCur, r->p[0]);
			ItemPointerData tid = *BL_C(ItemPointerData, r->p[1]);
			bool		ag = false, ad = false, sf;
			if (r->i32s[2]) {
				r->i32s[3] = 0;
				if (table_tuple_fetch_row_version(c->heap, &tid, SnapshotAny, c->slot)) {
					HeapTuple	t = ExecFetchSlotHeapTuple(c->slot, false, &sf);
					r->i32s[3] = !HeapTupleHeaderXminInvalid(t->t_data) && TransactionIdIsCurrentTransactionId(HeapTupleHeaderGetRawXmin(t->t_data));
					if (sf)
						heap_freetuple(t);
				}
			}
			else if (c->is_heap) {
				bool		found;
				TransactionId xmin = InvalidTransactionId;
				if (!BufferIsValid(c->held) || BufferGetBlockNumber(c->held) != ItemPointerGetBlockNumber(&tid)) {
					if (c->stream)
						while (!BufferIsValid(c->held) || BufferGetBlockNumber(c->held) != ItemPointerGetBlockNumber(&tid)) {
							if (BufferIsValid(c->held))
								ReleaseBuffer(c->held);
							c->held = read_stream_next_buffer(c->stream, NULL);
							SIFT_INVARIANT(BufferIsValid(c->held), "the read stream of the heap blocks ended before the references did");
						}
					else
						c->held = ReleaseAndReadBuffer(c->held, c->heap, ItemPointerGetBlockNumber(&tid));
				}
				LockBuffer(c->held, BUFFER_LOCK_SHARE);
				found = heap_hot_search_buffer(&tid, c->heap, c->held, c->snap, &c->htup, &ad, true);
				if (found) {
					r->i32s[4] = HeapTupleHeaderXminFrozen(c->htup.t_data);
					r->u32s[0] = TransactionIdIsCurrentTransactionId(HeapTupleHeaderGetRawXmin(c->htup.t_data)) ? HeapTupleHeaderGetCmin(c->htup.t_data) : 0;
					xmin = HeapTupleHeaderGetXmin(c->htup.t_data);
				}
				LockBuffer(c->held, BUFFER_LOCK_UNLOCK);
				if (found) {
					if (IsMVCCSnapshot(c->snap))
						PredicateLockTID(c->heap, &c->htup.t_self, c->snap, xmin);
					ExecStoreBufferHeapTuple(&c->htup, c->slot, c->held);
				}
				r->i32s[3] = found;
			}
			else if ((r->i32s[3] = table_index_fetch_tuple(c->fetch, &tid, c->snap, c->slot, &ag, &ad))) {
				HeapTuple	h = ExecFetchSlotHeapTuple(c->slot, false, &sf);
				r->i32s[4] = HeapTupleHeaderXminFrozen(h->t_data);
				r->u32s[0] = TransactionIdIsCurrentTransactionId(HeapTupleHeaderGetRawXmin(h->t_data)) ? HeapTupleHeaderGetCmin(h->t_data) : 0;
				if (sf)
					heap_freetuple(h);
			}
		}
		else if (s == 3) {
			BlHrefCur  *c = BL_M(BlHrefCur, r->p[0]);
			ExprContext *ec = GetPerTupleExprContext(c->estate);
			ec->ecxt_scantuple = c->slot;
			if (!c->pruned)
				FormIndexDatum(c->iinfo, c->slot, c->estate, c->values, c->isnull);
			else {
				IndexInfo  *ii = c->iinfo;
				ListCell   *lc;
				if (ii->ii_Expressions != NIL && ii->ii_ExpressionsState == NIL)
					ii->ii_ExpressionsState = ExecPrepareExprList(ii->ii_Expressions, c->estate);
				lc = list_head(ii->ii_ExpressionsState);
				for (int i = 0; i < ii->ii_NumIndexAttrs; i++) {
					int			kc = ii->ii_IndexAttrNumbers[i];
					if (kc == 0) {
						ExprState  *es = (ExprState *) lfirst(lc);
						lc = lnext(ii->ii_ExpressionsState, lc);
						c->values[i] = c->want_att[i] ? ExecEvalExpr(es, ec, &c->isnull[i]) : (c->isnull[i] = true, (Datum) 0);
					}
					else
						c->values[i] = c->want_att[i] ? slot_getattr(c->slot, kc, &c->isnull[i]) : (c->isnull[i] = true, (Datum) 0);
				}
			}
		}
		else
			s == 4 ? ResetExprContext(GetPerTupleExprContext(BL_M(BlHrefCur, r->p[0])->estate)) : s == 5 ? (void) (r->i32s[2] ? sift_f2_maint_wake : sift_f2_maint_request)(rel, SIFT_MK_SLAB_FLUSH, r->u64s[0], BL_C(uint8, r->p[1])) : s == 6 ? sift_blk_cover(rel, BL_C(BlockNumber, r->p[1]), r->i32s[2]) : s == 8 ? sift_fsm_release_unpublished_blocks(rel, BL_C(BlockNumber, r->p[1]), BL_M(int, r->p[2])) : s == 9 ? ((void) sift_fsm_track_alloc(rel), (void) (r->i32s[3] = sift_lease_page_take(&rel->rd_locator, BL_M(BlockNumber, r->p[1]), r->i32s[2]))) : (void) (r->i32s[3] = sift_blk_covered(rel, BL_C(BlockNumber, r->p[1]), r->i32s[2]) && sift_lease_take_try(SIFT_LEASE_GEN, &rel->rd_locator, r->i32s[2], &r->u64s[0]));
	}
	else if (k == 1) {
		if (s == 0) {
			FullTransactionId h = sift_horizon(rel);
			FullTransactionIdRetreat(&h);
			(void) sift_wal_snapshot_conflict(rel, InvalidBlockNumber, h);
		}
		else if (s == 2) {
			Buffer		b = r->i32s[2] == 0 ? sift_blk_new(rel, r->u32s[0]) : sift_blk_read(rel, r->u32s[0], r->i32s[2] == 1 ? SIFT_BUF_LOCK_SHARE : SIFT_BUF_LOCK_EXCLUSIVE);
			if (r->i32s[3] != 0)
				sift_page_expect(rel, BufferGetPage(b), r->u32s[0], (SiftPageType) r->u32s[2], 0, r->u32s[1]);
			r->i32s[4] = (int) b;
			r->p[1] = BufferGetPage(b);
		}
		else if (s == 3)
			r->i32s[2] == 0 ? (void) (*BL_M(SiftXlog, r->p[1]) = sift_xlog_start(rel)) : r->i32s[2] == 1 ? (void) (r->p[2] = sift_xlog_register(BL_M(SiftXlog, r->p[1]), (Buffer) r->i32s[3], r->i32s[4] ? GENERIC_XLOG_FULL_IMAGE : 0)) : r->i32s[2] == 2 ? sift_xlog_done(BL_M(SiftXlog, r->p[1])) : r->i32s[2] == 3 ? sift_xlog_finish(BL_M(SiftXlog, r->p[1])) : r->i32s[2] == 4 ? sift_xlog_release(BL_M(SiftXlog, r->p[1])) : sift_xlog_abort(BL_M(SiftXlog, r->p[1]));
		else
			s == 4 ? sift_pacer_note_rel_write(RelationGetRelid(rel), r->u64s[0]) : s == 9 ? (void) (r->u32s[0] = sift_pend_del_wait_reason(rel, false)) : s == 10 ? sift_pend_del_request_ready(rel, r->u64s[0], BL_C(uint8, r->p[1])) : sift_pend_del_request_ready_at(rel, BL_C(SiftPartitionEntry, r->p[1]), BL_C(SiftPartTailView, r->p[2]), r->i32s[3] != 0);
	}
	else if (k == 2) {
		if (s == 4 || s == 5) {
			sift_xact_touch();
			if (s == 4 && !bl_stage_cbs_reg)
				(sift_xact_callback(bl_stage_xact_fn, NULL), sift_subxact_callback(bl_stage_subxact_fn, NULL), (void) (bl_stage_cbs_reg = true));
			else if (s == 5 && !bl_layout_cbs_reg)
				(sift_xact_callback(bl_layout_xact_fn, NULL), sift_subxact_callback(bl_layout_subxact_fn, NULL), (void) (bl_layout_cbs_reg = true));
			r->p[1] = (void *) &sift_route_stats;
		}
		else
			s == 0 ? CheckForSerializableConflictIn(rel, NULL, r->u32s[0]) : s == 1 ? (void) (r->p[1] = relation_open(r->u32s[0], RowExclusiveLock)) : s == 2 ? PushActiveSnapshot(GetTransactionSnapshot()) : s == 3 ? (void) (r->p[1] = try_relation_open(r->u32s[0], RowExclusiveLock)) : s == 6 ? (void) (r->u32s[0] = RelidByRelfilenumber(r->u32s[1], r->u32s[2])) : s == 7 ? relation_close(rel, RowExclusiveLock) : (void) (r->u32s[0] = GetTopTransactionId());
	}
	else if (k == 3) {
		if (s == 1) {
			const SiftF2Store *st = BL_C(SiftF2Store, r->p[2]);
			const SiftF2HostOps *h = st->host;
			r->i32s[2] == 0 ? (h->spill_wide_blobs ? h->spill_wide_blobs(rel, BL_M(SiftRowBuf, r->p[1])) : (void) 0) : r->i32s[2] == 1 ? (h->reset_shred_keys ? h->reset_shred_keys(rel, st) : (void) 0) : r->i32s[2] == 2 ? (h->on_stage_written ? h->on_stage_written(rel) : (void) 0) : (void) (r->i32s[3] = h->host_kind);
		}
		else if (s == 2) {
			sift_phase_visit(sift_resource_id(col_derived_demand, flushed_rows_visits, count));
			for (int i = 0; i < r->i32s[3]; i++)
				sift_derived_queue_change(rel, r->i32s[2] ? SIFT_BASE_COMPRESSED : SIFT_BASE_L0_ROWS, BL_C(uint32, r->p[1])[i], BL_C(int, r->p[2])[i], false);
		}
		else
			s == 0 ? sift_manifest_route_reset(&BL_M(SiftTxnStage, r->p[0])->routing) : s == 3 ? sift_f2_maint_note_flushes(rel, BL_C(SiftPartitionEntry, r->p[1]), r->i32s[2]) : s == 4 ? (void) (*BL_M(SiftPartSpec, r->p[2]) = sift_part_spec_clone_options(BL_C(SiftPartSpec, r->p[1]), (MemoryContext) r->p[0])) : s == 6 ? (void) (sift_route_stats.deletes += r->u64s[0]) : r->i32s[2] ? LockPage(rel, SIFT_F2_SPLIT_LOCK_BLKNO, ShareLock) : UnlockPage(rel, SIFT_F2_SPLIT_LOCK_BLKNO, ShareLock);
	}
}

#define BL_OP_WRAP(fn, call) \
SiftStatus fn(SiftF2BlReq *r, SiftErrBuf *err) { \
	SiftStatus st; \
	SIFT_HOST_TRY(err, st) { call; } \
	SIFT_HOST_CATCH(); \
	return st; \
}
BL_OP_WRAP(sift_pg_f2_bl_op1, bl_op_build_par_val(1, r))
BL_OP_WRAP(sift_pg_f2_bl_op2, bl_op_build_par_val(2, r))
BL_OP_WRAP(sift_pg_f2_bl_op3, bl_op_build_par_val(3, r))
BL_OP_WRAP(sift_pg_f2_bl_op4, bl_op_l0_stage(4, r))
BL_OP_WRAP(sift_pg_f2_bl_op5, bl_op_l0_stage(5, r))
