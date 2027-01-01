#include "postgres/pg_storage.h"
#include "postgres/pg_exec_group.h"
#include "utils/timestamp.h"
#include "datatype/timestamp.h"
#include "utils/wait_event.h"
#include "storage/proc.h"
#include "postgres/callbacks/buf.h"

static inline uint32
sift_l0_shard_of(int procno, uint32 nshards)
{
	return (uint32) procno & (nshards - 1);
}

void
sift_f2_progress_row(SiftF2RowTicker *t)
{
	if (++t->pending >= Min(sift_f2_granule_rows(), SIFT_PROGRESS_UNITS))
		sift_f2_progress_rows_flush(t);
}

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

/* ---- C callback trampolines ---- */
static void bl_build_cb(Relation idx pg_attribute_unused(), ItemPointer tid, Datum *v, bool *nl, bool alive, void *arg) { SIFT_RS_CALL(NULL, sift_r3_build_cb(arg, tid, v, nl, alive, &_sift_eb)); }
static void bl_hot_exit_cb(int c pg_attribute_unused(), Datum a pg_attribute_unused()) { sift_r3_l0_hot_release_held_on_exit(); }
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

/* ---- What the row buffer asks of C ---- */
/* Counts one of `SiftL0Event`. */
void sift_l0_note(int event) { SIFT_L0_NOTE(event); }

/* Counts a step that a test looks for: of the deletes and updates a stage holds back, of its flush, or of derived data. */
void
sift_l0_phase_visit(int group, int which)
{
	if (group == 1)
		sift_phase_visit(which == 0	  ? sift_resource_id(col_stage_delete, index_deletes_visits, count)
						 : which == 1 ? sift_resource_id(col_stage_delete, stage_del_index_reset_visits, count)
						 : which == 2 ? sift_resource_id(col_stage_delete, stage_del_stream_visits, count)
						 : which == 3 ? sift_resource_id(col_stage_update, queue_update_visits, count)
						 : which == 4 ? sift_resource_id(col_stage_update, take_update_visits, count)
						 : which == 5 ? sift_resource_id(col_stage_update, drain_updates_visits, count)
								  : sift_resource_id(col_stage_update, updates_end_sub_visits, count));
	else if (group == 2)
		sift_phase_visit(which == 0	  ? sift_resource_id(col_stage_flush, flush_parts_visits, count)
						 : which == 1 ? sift_resource_id(col_stage_flush, delete_run_visits, count)
						 : which == 2 ? sift_resource_id(col_stage_flush, write_stage_visits, count)
						 : which == 3 ? sift_resource_id(col_stage_flush, drop_done_deletes_visits, count)
						 : which == 4 ? sift_resource_id(col_stage_flush, reroute_visits, count)
								  : sift_resource_id(col_stage_flush, write_deletes_visits, count));
	else
		sift_phase_visit(sift_resource_id(col_derived_demand, flushed_rows_visits, count));
}

/* The shard of a slab that this backend writes to. */
uint32 sift_l0_my_shard(void) { return sift_l0_shard_of(sift_shm_my_procno(), SIFT_L0_SHARD_ABS_MAX); }

void
sift_stage_note_flush(void)
{
#ifdef SIFT_TESTING
	sift_stage_flushes++;
#endif
}

void
sift_stage_note_sub_scan(void)
{
#ifdef SIFT_TESTING
	sift_stage_sub_scans++;
#endif
}

/* The shared table of slabs that several writers fill, or NULL without shared memory. */
static SiftL0Table *
bl_attach_hot_table(void)
{
	if (!bl_hot_table) {
		void	   *raw = sift_dsm_try(TABLE_NAME, sizeof(SiftL0Table) + PG_CACHE_LINE_SIZE, bl_table_init);

		if (raw) {
			sift_shm_register_before_exit(bl_hot_exit_cb, 0);
			bl_hot_table = (SiftL0Table *) TYPEALIGN(PG_CACHE_LINE_SIZE, raw);
			sift_tranche_register(bl_hot_table->hot.claim_lock.tranche, TRANCHE_NAME);
		}
	}
	return bl_hot_table;
}
SiftStatus sift_l0_hot_table(SiftL0Table **out, SiftErrBuf *err) { SIFT_REPORT(*out = bl_attach_hot_table()); }

/* How busy the writers of a partition are. */
SiftStatus sift_l0_part_queue(Relation rel, uint64 part_id, pg_atomic_uint32 **streak, pg_atomic_uint32 **epochs, SiftErrBuf *err)
{
	SiftCombQueue *queue;
	SIFT_REPORT(queue = &sift_part_stripes()[sift_part_shard_stripe(&rel->rd_locator, part_id, 0)];
				*streak = &queue->contend_streak;
				*epochs = &queue->hot_epoch);
}

/* Whether a test wants the step `tag` to fail. */
bool
sift_test_dsm_fails(const char *tag)
{
#ifdef SIFT_TESTING
	return sift_test_dsm_fail != NULL && strstr(sift_test_dsm_fail, tag) != NULL;
#else
	return false;
#endif
}

/* ---- Typed infallible build helpers ---- */
Oid sift_bl_set_col_building(Oid oid) {
	Oid			prev = sift_col_building;

	sift_col_building = oid;
	return prev;
}
static void bl_set_worker_abort(SiftF2Build *bs) {
	if (bs)
		sift_shm_register_before_exit(bl_worker_abort, 0);
	bl_active_worker_build = bs;
}
SiftStatus sift_bl_worker_abort_set(SiftF2Build *bs, SiftErrBuf *err) { SIFT_REPORT(bl_set_worker_abort(bs)); }
SiftStatus sift_bl_tuplesort_est(int np, Size *out, SiftErrBuf *err) { SIFT_REPORT(*out = tuplesort_estimate_shared(np)); }
Size sift_bl_dsa_min_size(void) { return dsa_minimum_size(); }
int sift_bl_max_safe_fds(void) { return max_safe_fds; }
void sift_bl_spin_init(void *lock) { SpinLockInit((slock_t *) lock); }
void sift_bl_spin_acquire(void *lock) { SpinLockAcquire((slock_t *) lock); }
void sift_bl_spin_release(void *lock) { SpinLockRelease((slock_t *) lock); }
static void bl_close_slot(void **slot, bool unwind) {
	BufFile *volatile f = (BufFile *) *slot;
	unwind ? sift_buffile_close_unwind(&f) : sift_buffile_close(&f);
	*slot = (void *) f;
}
SiftStatus sift_bl_buffile_close_slot(void **slot, bool unwind, SiftErrBuf *err) { SIFT_REPORT(bl_close_slot(slot, unwind)); }
void sift_bl_phase_visit(int32 w) {
	if (w >= 0 && w <= 8)
		sift_phase_visit(w == 0	  ? sift_resource_id(col_build_stage, part_weights_visits, count)
						 : w == 1 ? sift_resource_id(col_build_stage, reserve_pool_visits, count)
						 : w == 2 ? sift_resource_id(col_build_stage, f2_stage_scan_done_visits, count)
						 : w == 3 ? sift_resource_id(col_build_stage, stage_spilled_visits, count)
						 : w == 4 ? sift_resource_id(col_build_stage, store_slice_visits, count)
						 : w == 5 ? sift_resource_id(col_build_stage, write_to_spill_visits, count)
						 : w == 6 ? sift_resource_id(col_build_stage, stage_next_visits, count)
						 : w == 7 ? sift_resource_id(col_build_stage, f2_build_stage_begin_visits, count)
								  : sift_resource_id(col_build_stage, f2_stage_begin_visits, count));
}
static uint64 bl_heap_blocks(Relation heap) {
#ifdef SIFT_TESTING
	return pgstat_should_count_relation(heap) ? heap->pgstat_info->counts.blocks_fetched : 0;
#else
	(void) heap;
	return 0;
#endif
}
SiftStatus sift_bl_val_heap_blocks(Relation heap, uint64 *out, SiftErrBuf *err) { SIFT_REPORT(*out = bl_heap_blocks(heap)); }
SiftStatus sift_bl_file_close(int fd, SiftErrBuf *err) { SIFT_REPORT(FileClose((File) fd)); }
SiftStatus sift_bl_table_endscan(void *scan, SiftErrBuf *err) { SIFT_REPORT(table_endscan((TableScanDesc) scan)); }
Size sift_bl_debug_query_len(void) { return debug_query_string ? strlen(debug_query_string) + 1 : 0; }
static void bl_end_insert(void *ins_p, IndexInfo *info) {
	BlValInsert *ins = (BlValInsert *) ins_p;
	ExecDropSingleTupleTableSlot(ins->slot);
	FreeExecutorState(ins->estate);
	info->ii_ExpressionsState = NIL;
	info->ii_PredicateState = NULL;
	pfree(ins);
	sift_progress_build_end();
}
SiftStatus sift_bl_val_ins_end(void *ins, IndexInfo *info, SiftErrBuf *err) { SIFT_REPORT(bl_end_insert(ins, info)); }
SiftStatus sift_bl_log_debug1(const char *msg, SiftErrBuf *err) { SIFT_REPORT(elog(DEBUG1, "%s", msg)); }
void sift_bl_stats_monotonic(void) {
#ifdef SIFT_TESTING
	sift_f2_build_stats_monotonic();
#endif
}
void sift_bl_stats_set(const struct SiftF2StageStats *stats, int32 ranges, int32 parts_written, int32 workers) {
#ifdef SIFT_TESTING
	sift_f2_build_set_stats(stats, ranges, parts_written, workers);
#else
	(void) stats;
	(void) ranges;
	(void) parts_written;
	(void) workers;
#endif
}
void sift_bl_stats_on_error(void) {
#ifdef SIFT_TESTING
	if (sift_f2_stage_stats_cur)
		sift_f2_build_unique_stats_error(sift_f2_stage_stats_cur);
#endif
}
void sift_bl_par_add_worker_batches(int *slot) {
#ifdef SIFT_TESTING
	*slot = Max(*slot, sift_test_derived_entity_batches);
#else
	(void) slot;
#endif
}
void sift_bl_par_merge_worker_batches(int val) {
#ifdef SIFT_TESTING
	sift_test_derived_entity_batches = Max(sift_test_derived_entity_batches, val);
#else
	(void) val;
#endif
}
void sift_bl_par_set_col_workers(int n) {
#ifdef SIFT_TESTING
	sift_test_col_workers = n;
#else
	(void) n;
#endif
}
void sift_bl_stage_stats_set_cur(struct SiftF2StageStats *stats) {
#ifdef SIFT_TESTING
	sift_f2_stage_stats_cur = stats;
#else
	(void) stats;
#endif
}
static void bl_count_stage(int32 field_id, uint64 count) {
#ifdef SIFT_TESTING
	if (field_id == 8)
		SIFT_STAGE_COUNT(chunks_encoded);
	else if (field_id == 9)
		SIFT_STAGE_COUNT(stream_parts_written);
	else if (sift_f2_stage_stats_cur) {
		if (field_id == 1)
			SIFT_STAGE_ADD(buf_file_seeks, count);
		else if (field_id == 2)
			SIFT_STAGE_ADD(chunks_decoded, count);
		else if (field_id == 3)
			SIFT_STAGE_ADD(evictions, count);
		else if (field_id == 4)
			SIFT_STAGE_ADD(reduce_passes, count);
		else if (field_id == 5)
			SIFT_STAGE_ADD(validation_payload_bytes_decoded, count);
		else if (field_id == 6)
			SIFT_STAGE_ADD(validation_temp_bytes, count);
		else if (field_id == 7)
			SIFT_STAGE_ADD(write_payload_rows, count);
	}
#else
	(void) field_id;
	(void) count;
#endif
}
SiftStatus sift_bl_stage_stats_add(int32 field_id, uint64 count, SiftErrBuf *err) { SIFT_REPORT(bl_count_stage(field_id, count)); }
bool sift_bl_stage_in_validation(void) {
#ifdef SIFT_TESTING
	return sift_f2_stage_in_validation;
#else
	return false;
#endif
}
static void bl_workers_info(Relation heap, const IndexInfo *info, int *req_out, BlockNumber *blocks_out, double *tuples_out) {
	BlockNumber pg = 0;
	double av = 0;
	*req_out = info->ii_ParallelWorkers;
	*blocks_out = RelationGetNumberOfBlocks(heap);
	if (*req_out >= 1 && *blocks_out > 0)
		table_relation_estimate_size(heap, NULL, &pg, tuples_out, &av);
}
SiftStatus sift_bl_par_workers_info(Relation heap, const IndexInfo *info, int *req_out, BlockNumber *blocks_out, double *tuples_out, SiftErrBuf *err) { SIFT_REPORT(bl_workers_info(heap, info, req_out, blocks_out, tuples_out)); }
SiftStatus sift_bl_par_scan_est(Relation heap, Snapshot snap, Size *out, SiftErrBuf *err) { SIFT_REPORT(*out = table_parallelscan_estimate(heap, snap)); }
static void bl_init_scan(Relation heap, void *pscan, Snapshot snap) {
	int nest = NewGUCNestLevel();
	set_config_option("synchronize_seqscans", "off", PGC_USERSET, PGC_S_SESSION, GUC_ACTION_SAVE, true, 0, false);
	table_parallelscan_initialize(heap, (ParallelTableScanDesc) pscan, snap);
	AtEOXact_GUC(false, nest);
}
SiftStatus sift_bl_par_init_scan(Relation heap, void *pscan, Snapshot snap, SiftErrBuf *err) { SIFT_REPORT(bl_init_scan(heap, pscan, snap)); }
SiftStatus sift_bl_par_beginscan(Relation heap, void *pscan, void **out, SiftErrBuf *err) { SIFT_REPORT(*out = sift_table_beginscan_parallel(heap, (ParallelTableScanDesc) pscan)); }
uint32 sift_bl_wait_event_par_build(void) { return WAIT_EVENT_PARALLEL_CREATE_INDEX_SCAN; }
SiftStatus
sift_bl_par_dsa_create_in_place(void *place, Size sz, int tranche, void *seg, Size init_seg, Size max_seg,
								SiftErrBuf *err)
{
	SIFT_REPORT(dsa_detach(dsa_create_in_place_ext(place, sz, tranche, (dsm_segment *) seg, init_seg, max_seg)));
}
SiftStatus sift_bl_par_dsa_attach_in_place(void *place, void *seg, void **out, SiftErrBuf *err) { SIFT_REPORT(*out = dsa_attach_in_place(place, (dsm_segment *) seg)); }
SiftStatus sift_bl_par_tuplesort_init(void *ss, int np, void *seg, SiftErrBuf *err) { SIFT_REPORT(tuplesort_initialize_shared((Sharedsort *) ss, np, (dsm_segment *) seg)); }
SiftStatus sift_bl_par_tuplesort_attach(void *ss, void *seg, SiftErrBuf *err) { SIFT_REPORT(tuplesort_attach_shared((Sharedsort *) ss, (dsm_segment *) seg)); }
void *sift_bl_shared_fileset_fs(void *sfs) { return &((SharedFileSet *) sfs)->fs; }
void sift_bl_shred_reset_keys(Relation rel) { sift_col_shred_reset_keys(sift_col_rel(rel)->shred); }
static void bl_export_close(BufFile *bf) {
	BufFileExportFileSet(bf);
	BufFileClose(bf);
}
SiftStatus sift_bl_buffile_export_close(void *bf, SiftErrBuf *err) { SIFT_REPORT(bl_export_close((BufFile *) bf)); }
SiftStatus sift_bl_buffile_delete_fileset(void *sfs, const char *name, SiftErrBuf *err) { SIFT_REPORT(BufFileDeleteFileSet(&((SharedFileSet *) sfs)->fs, name, true)); }
SiftStatus sift_bl_buffile_open_fileset(void *sfs, const char *name, void **out, SiftErrBuf *err) { SIFT_REPORT(*out = BufFileOpenFileSet(&((SharedFileSet *) sfs)->fs, name, O_RDONLY, false)); }

/* ---- Fallible SIFT_HOST_TRY-guarded leaf dispatcher ---- */
static pg_attribute_always_inline void
bl_op_build_par_val(uint32 op, BuildIndex *r) {
	int32		k = r->kind, s = r->mode;
	Relation	rel = (Relation) r->heap;
	if (op == 1) {
		if (k == 0) {
			ItemPointer tid = (ItemPointer) r->index;
			if (sift_tbl_is_table(rel))
				r->result_code = sift_heap_probe_ended(rel, sift_f2_tid(tid), &r->oid, &r->block, BL_M(SiftPendDelRec, r->info));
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
					r->oid = HeapTupleHeaderGetXmin(first);
					r->block = TransactionIdIsCurrentTransactionId(r->oid) ? HeapTupleHeaderGetCmin(first) : 0;
					*BL_M(SiftPendDelRec, r->info) = (SiftPendDelRec) {.tid = sift_f2_tid(tid), .xmax = HeapTupleHeaderGetUpdateXid(last)};
					held = TransactionIdIsValid(BL_M(SiftPendDelRec, r->info)->xmax) && !TransactionIdDidAbort(BL_M(SiftPendDelRec, r->info)->xmax);
					BL_M(SiftPendDelRec, r->info)->cmax = TransactionIdIsCurrentTransactionId(BL_M(SiftPendDelRec, r->info)->xmax) ? HeapTupleHeaderGetCmax(last) : 0;
				}
				UnlockReleaseBuffer(buf);
				r->result_code = held;
			}
		}
		else if (k == 1)
			s == 0	 ? (r->value = sift_f2_tid((ItemPointer) r->state),
						sift_f2_row(rel, BL_M(SiftF2Rel, r->index), (MemoryContext) r->info, (ItemPointer) r->state,
									BL_C(Datum, r->slot), BL_C(bool, r->fetch), BL_M(SiftCell, r->context),
									(SiftCell **) r->snapshot, BL_M(uint8, r->worker)))
			: s == 1 ? sift_f2_key_of(sift_col_rel(rel), BL_M(SiftF2Rel, r->index), BL_M(SiftCell, r->info),
									  (ItemPointer) r->state, BL_C(Datum, r->slot), BL_C(bool, r->fetch),
									  BL_M(uint8, r->context))
					 : sift_f2_write_row(rel, BL_M(SiftF2Rel, r->index), (MemoryContext) r->info,
										 (ItemPointer) r->state, BL_C(Datum, r->slot), BL_C(bool, r->fetch),
										 BL_M(SiftCell, r->context), (SiftCell **) r->snapshot, NULL);
		else if (k == 2) {
			if (s == 1) {
				BlockNumber pg = 0, tp = 0;
				double		av = 0;
				table_relation_estimate_size(rel, NULL, &pg, &r->rows_estimate, &av);
				r->oid = RelationGetNumberOfBlocks(rel);
				if (OidIsValid(rel->rd_rel->reltoastrelid)) {
					Relation	t = table_open(rel->rd_rel->reltoastrelid, AccessShareLock);
					tp = RelationGetNumberOfBlocks(t);
					table_close(t, AccessShareLock);
				}
				r->block = tp;
			}
			else if (s == 2) {
				IndexInfo  *ii = BL_M(IndexInfo, r->index);
				BlSampleWrap w = {r->state, ii, CreateExecutorState(), NULL, NULL};
				w.econtext = GetPerTupleExprContext(w.estate);
				w.qual = ExecPrepareQual(ii->ii_Predicate, w.estate);
				sift_col_sample_visit(rel, BL_C(SiftColSample, r->info), bl_sample_slot, &w);
				FreeExecutorState(w.estate);
				ii->ii_ExpressionsState = NIL;
#ifdef SIFT_TESTING
				bl_last_sample_bytes = MemoryContextMemAllocated((MemoryContext) r->slot, true);
#endif
			}
			else
				s == 0
					? (void) (r->rows_estimate = table_index_build_scan(rel, (Relation) r->index, BL_M(IndexInfo, r->info),
																  true, r->result_code != 0, bl_build_cb, r->state,
																  (TableScanDesc) r->slot))
				: (sift_plan_cache_forget(&rel->rd_locator), sift_shm_manifest_invalidate(&rel->rd_locator),
				   sift_f2_invalidate_now(rel), sift_agg_colstat_forget(&rel->rd_locator),
				   sift_tier_refs_forget(&rel->rd_locator), sift_scope_hot_cache_forget(&rel->rd_locator));
		}
		else if (k == 3) {
			Relation	idx = (Relation) r->index;
			IndexInfo  *ii = BL_M(IndexInfo, r->info);
			if (s == 0) {
				SiftF2Choices ch;
#ifdef SIFT_TESTING
				sift_f2_build_stats_reset();
				bl_last_sample_bytes = 0;
#endif
				if (rel->rd_tableam != GetHeapamTableAmRoutine() && !sift_tbl_is_table(rel))
					ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("sift_col indexes require a heap table"), errhint("Index a heap table, or copy the rows into one with CREATE TABLE ... AS SELECT.")));
				ii->ii_ParallelWorkers = r->result_code;
				sift_col_warn_f2_build_relopts(rel, idx);
				sift_xact_touch();
				sift_f2_schema_hash_forget(idx);
				sift_f2_connect_resolve(rel, idx);
				sift_scope_resolve(rel, idx, false, ii->ii_Concurrent ? SIFT_JOURNAL_DEFER : SIFT_JOURNAL_PLAIN);
				ch = sift_f2_choices(idx);
				memcpy(r->state, &ch, sizeof(ch));
				if (!ii->ii_Concurrent && sift_f2_scoped(idx))
					sift_scope_start(rel, idx, true);
				sift_progress_build(rel, idx, "setup");
			}
			else if (s == 1) {
				SiftListLookupSource lk;
				if (r->result_code)
					sift_col_sample_collect(rel, BL_M(SiftColSample, r->state), (Size) r->value);
				r->oid = sift_f2_resolve_auto(rel, idx, BL_M(SiftColSample, r->state));
				lk = sift_list_lookup_source(idx);
				sift_list_lookup_ddl(&lk);
			}
			else if (s == 3) {
				sift_mem_delete_release((MemoryContext) r->index);
#ifdef SIFT_TESTING
				bl_last_build_init_lsn = GetXLogInsertRecPtr();
#endif
				sift_progress_build_phase("scan", 0);
				sift_f2_progress_heap((Relation) r->info);
				sift_f2_progress_phase(SIFT_F2_PHASE_SCAN);
			}
			else if (s == 4) {
				if (sift_f2_scoped(idx) && !IsBinaryUpgrade && sift_f2_scope_pending(idx, r->oid) && (!ii->ii_Concurrent || sift_f2_scope_prebuildable(idx)))
					(sift_f2_progress_scopes(rel, idx), ii->ii_Concurrent ? sift_f2_scope_prebuild(rel, idx, r->oid) : sift_f2_scope_build(rel, idx, r->oid), sift_f2_progress_scopes_done(rel, idx));
				r->count = sift_f2_scoped(idx);
				r->detail = sift_maint_standby_blocks_tail();
			}
			else if (s == 5) {
				SiftF2Choices ch;
				memcpy(&ch, r->slot, sizeof(ch));
				sift_col_plan_synopsis_refresh(idx, false, false);
#ifdef SIFT_TESTING
				if (ii->ii_Concurrent)
					bl_last_cic_tail_held_sre = CheckRelationLockedByMe(rel, ShareRowExclusiveLock, true);
#endif
				sift_f2_say_build(rel, idx, (TimestampTz) r->position, BL_C(IndexBuildResult, r->state)->index_tuples, ch);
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
				r->result_code == 0 ? sift_col_meta_init(rel, SIFT_AM_COL, r->oid, r->block, r->part_id) : sift_col_meta_init_fork(rel, SIFT_AM_COL, r->oid, r->block, r->part_id);
			else
				*r = (BuildIndex) {.oid = sift_col_rel(rel)->schema->hash, .kind = k, .mode = s, .result_code = sift_col_key_order_auto_pending(rel), .count = sift_col_track_on(rel), .detail = sift_col_rel(rel)->paths_pending};
		}
		return;
	}
	if (k == 0) {
		if (s == 0) {
			TableScanDesc sc = (TableScanDesc) r->info;
			if (!sc) {
				sc = sift_table_beginscan(rel, RegisterSnapshot(GetTransactionSnapshot()), 0, NULL);
				sc->rs_flags |= SO_TEMP_SNAPSHOT;
			}
			sift_concurrent_validation_remember(rel, (Relation) r->index, sc);
			r->state = sc;
		}
		else if (s == 1) {
			Snapshot	sn = ((TableScanDesc) r->heap)->rs_snapshot;
			Size		sz = EstimateSnapshotSpace(sn);
			MemoryContext old = MemoryContextSwitchTo((MemoryContext) r->index);
			SiftF2BuildSnapshot *b = palloc(offsetof(SiftF2BuildSnapshot, snapshot) + sz);
			b->bytes = sz;
			SerializeSnapshot(sn, b->snapshot);
			MemoryContextSwitchTo(old);
			r->info = b;
		}
		else
			s == 2 ? (void) (r->index = RestoreSnapshot(BL_M(char, r->heap))) : ConditionVariableSleep(BL_M(ConditionVariable, r->heap), PG_WAIT_EXTENSION);
	}
	else if (k == 1) {
		if (s == 0)
			(PrepareTempTablespaces(), (void) (r->result_code = (int) OpenTemporaryFile(false)));
		else if ((s == 1 ? FileWrite((File) r->result_code, r->heap, (Size) r->value, (off_t) r->position,
									 WAIT_EVENT_BUFFILE_WRITE)
						 : FileRead((File) r->result_code, r->heap, (Size) r->value, (off_t) r->position,
									WAIT_EVENT_BUFFILE_READ)) != (ssize_t) r->value)
			ereport(ERROR, (errcode(ERRCODE_IO_ERROR), errmsg(s == 1 ? "could not write validation plan: %m" : "could not read validation plan: %m")));
	}
	else if (k == 2) {
		if (s == 0)
			*r = (BuildIndex) {.heap = rel, .index = r->index, .info = table_slot_create(rel, NULL), .state = sift_cdi_validation_begin((Snapshot) r->index)};
		else if (s == 1) {
			ItemPointerData lo, hi;
			ItemPointerSet(&lo, r->oid, FirstOffsetNumber);
			ItemPointerSet(&hi, r->block, MaxOffsetNumber);
			r->info = r->info ? (table_rescan_tidrange((TableScanDesc) r->info, &lo, &hi), r->info) : sift_table_beginscan_tidrange(rel, (Snapshot) r->index, &lo, &hi);
		}
		else if (s == 2) {
			TableScanDesc sc = (TableScanDesc) r->heap;
			TupleTableSlot *sl = BL_M(TupleTableSlot, r->index);
			Snapshot	bld = (Snapshot) r->info;
			if ((r->result_code = table_scan_getnextslot_tidrange(sc, ForwardScanDirection, sl))) {
				HeapTuple	tup = ExecFetchSlotHeapTuple(sl, false, NULL);
				ItemPointerData root = tup->t_self;
				TransactionId xmin = HeapTupleHeaderGetRawXmin(tup->t_data);
				r->slot = tup;
				r->count = xmin == FrozenTransactionId || (!HeapTupleHeaderXminFrozen(tup->t_data) && (bld->suboverflowed ? !TransactionIdPrecedes(xmin, bld->xmin) : XidInMVCCSnapshot(xmin, bld)));
				if (r->count && HeapTupleIsHeapOnly(tup)) {
					BlockNumber blk = ItemPointerGetBlockNumber(&root);
					OffsetNumber off = ItemPointerGetOffsetNumber(&root), *roots = BL_M(OffsetNumber, r->state);
					if (r->oid != blk) {
						Buffer		buf = ((BufferHeapTupleTableSlot *) sl)->buffer;
						LockBuffer(buf, BUFFER_LOCK_SHARE);
						heap_get_root_tuples(BufferGetPage(buf), roots);
						LockBuffer(buf, BUFFER_LOCK_UNLOCK);
						r->oid = blk;
					}
					if (!OffsetNumberIsValid(roots[off - 1]))
						SIFT_DAMAGE_OTHER_DATA(errmsg("heap-only tuple (%u,%u) has no root in table \"%s\"", blk, off, RelationGetRelationName(sc->rs_rd)));
					ItemPointerSetOffsetNumber(&root, roots[off - 1]);
				}
				r->value = sift_f2_tid(&root);
			}
		}
		else if (s == 3) {
			ItemPointerData root;
			sift_f2_tid_set(&root, (int64) r->value);
			bl_val_insert((HeapTuple) r->index, &root, BL_M(BlValInsert, r->heap));
		}
		else if (s == 6) {
			BlCandRows *c = BL_M(BlCandRows, r->heap);
			Datum		val = Int64GetDatum(r->position);
			bool		nl = false;
			tuplestore_putvalues(c->rows, c->desc, &val, &nl);
			c->peak = Max(c->peak, MemoryContextMemAllocated(c->cx, true));
		}
		else
			s == 4 ? (void) (r->result_code = sift_cdi_validation_holds(rel, BL_M(SiftCdiValidation, r->index), r->value)) : (void) (r->result_code = shm_mq_send((shm_mq_handle *) r->heap, sizeof(int64), &r->position, false, false) == SHM_MQ_SUCCESS);
	}
	else if (k == 3) {
		if (s == 0) {
			RelOptInfo *ri = makeNode(RelOptInfo);
			BlockNumber pg = 0;
			double		av = 0;
			ri->reloptkind = RELOPT_BASEREL;
			ri->rel_parallel_workers = RelationGetParallelWorkers(rel, -1);
			r->result_code = compute_parallel_worker(ri, r->oid, -1, Min(2, max_parallel_maintenance_workers));
			r->count = ri->rel_parallel_workers;
			pfree(ri);
			if (r->result_code > 0 && r->count == -1) {
				estimate_rel_size(rel, NULL, &pg, &r->rows_estimate, &av);
				r->detail = (int32) ((pg > 0 ? r->rows_estimate / pg : 0) * r->oid * cpu_tuple_cost * (1.0 - 1.0 / sift_par_divisor(r->result_code)) > parallel_setup_cost);
			}
		}
		else if (s == 2) {
			shm_mq	   *q = (shm_mq *) ((char *) r->heap + (Size) r->result_code * BL_VQ_BYTES);
			shm_mq_set_sender(q, MyProc);
			r->info = shm_mq_attach(q, (dsm_segment *) r->index, NULL);
		}
		else if (s == 4) {
			Size		nb = 0;
			void	   *dt = NULL;
			if ((r->result_code = shm_mq_receive((shm_mq_handle *) r->heap, &nb, &dt, false) == SHM_MQ_SUCCESS))
				r->position = *BL_C(int64, dt);
		}
		else
			s == 1 ? shm_mq_set_receiver(
						 shm_mq_create((char *) r->heap + (Size) r->result_code * BL_VQ_BYTES, BL_VQ_BYTES), MyProc)
				   : (void) (r->index =
								 shm_mq_attach((shm_mq *) ((char *) BL_M(SiftParLeader, r->heap)->parts +
														   (Size) r->result_code * BL_VQ_BYTES),
											   BL_M(SiftParLeader, r->heap)->pcxt->seg,
											   BL_M(SiftParLeader, r->heap)->pcxt->worker[r->result_code].bgwhandle));
	}
	else if (k == 4) {
		if (s == 0) {
			TupleDesc	td = CreateTemplateTupleDesc(1);
			TupleDescInitEntry(td, 1, NULL, INT8OID, -1, 0);
			sift_tupdesc_finalize(td);
			r->index = td;
			r->info = tuplestore_begin_heap(false, false, r->result_code);
		}
		else if (s == 1)
			*r = (BuildIndex){
				.heap = r->heap,
				.index = r->index,
				.info = MakeSingleTupleTableSlot(BL_M(BlCandRows, r->index)->desc, &TTSOpsMinimalTuple),
				.state = table_slot_create(BL_M(BlValInsert, r->heap)->heap, NULL),
				.slot = sift_table_index_fetch_begin(BL_M(BlValInsert, r->heap)->heap)
			};
		else if (s == 2) {
			BlValInsert *ins = BL_M(BlValInsert, r->heap);
			TupleTableSlot *sl = BL_M(TupleTableSlot, r->state), *hsl = BL_M(TupleTableSlot, r->slot);
			bool		nl = false, ag = false;
			ItemPointerData root, tid;
			if ((r->result_code = tuplestore_gettupleslot(BL_M(BlCandRows, r->info)->rows, true, false, sl))) {
				sift_f2_tid_set(&root, DatumGetInt64(slot_getattr(sl, 1, &nl)));
				tid = root;
				if (!table_index_fetch_tuple((IndexFetchTableData *) r->fetch, &tid, (Snapshot) r->index, hsl, &ag, NULL))
					SIFT_DAMAGE_OTHER_DATA(errmsg("validation tuple (%u,%u) is missing in table \"%s\"", ItemPointerGetBlockNumber(&root), ItemPointerGetOffsetNumber(&root), RelationGetRelationName(ins->heap)));
				bl_val_insert(ExecFetchSlotHeapTuple(hsl, false, NULL), &root, ins);
				ExecClearTuple(sl);
			}
		}
		else if (s == 3) {
			BlCandRows *c = BL_M(BlCandRows, r->heap);
			table_index_fetch_end((IndexFetchTableData *) r->state);
			ExecDropSingleTupleTableSlot(BL_M(TupleTableSlot, r->info));
			ExecDropSingleTupleTableSlot(BL_M(TupleTableSlot, r->index));
			elog(DEBUG1, "sift validation store: peak=%zu spill=%d", Max(c->peak, MemoryContextMemAllocated(c->cx, true)), !tuplestore_in_memory(c->rows));
			tuplestore_end(c->rows);
		}
		else if (s == 4) {
			BlValInsert *ins = palloc0(sizeof(*ins));
			IndexInfo  *ii = BL_M(IndexInfo, r->info);
			*ins = (BlValInsert) {.heap = rel, .index = (Relation) r->index, .info = ii, .state = BL_M(ValidateIndexState, r->state), .estate = CreateExecutorState()};
			ins->slot = MakeSingleTupleTableSlot(RelationGetDescr(rel), &TTSOpsHeapTuple);
			ins->expr = GetPerTupleExprContext(ins->estate);
			ins->expr->ecxt_scantuple = ins->slot;
			ins->predicate = ExecPrepareQual(ii->ii_Predicate, ins->estate);
			r->slot = ins;
		}
		else if (s == 5) {
			sift_progress_build(rel, rel, "validate");
			sift_progress_build_count(0, r->oid);
			pgstat_progress_update_param(PROGRESS_SCAN_BLOCKS_TOTAL, r->oid);
			pgstat_progress_update_param(PROGRESS_SCAN_BLOCKS_DONE, 0);
			SIFT_F2_GATE(SIFT_F2_GATE_VALIDATE_PLAN);
		}
		else {
			pgstat_progress_update_param(PROGRESS_SCAN_BLOCKS_DONE, r->oid);
			SIFT_F2_GATE(SIFT_F2_GATE_VALIDATE_DONE);
		}
	}
}

BL_OP_WRAP(sift_pg_f2_bl_op1, BuildIndex, bl_op_build_par_val(1, r))
BL_OP_WRAP(sift_pg_f2_bl_op3, BuildIndex, bl_op_build_par_val(3, r))
