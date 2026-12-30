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

static inline void
sift_f2_progress_row(SiftF2RowTicker *t)
{
	if (++t->pending >= Min(sift_f2_granule_rows(), SIFT_PROGRESS_UNITS))
		sift_f2_progress_rows_flush(t);
}

static inline Size
sift_alloc_grow(Size cap, Size need, const char *what)
{
	if (need > MaxAllocSize)
		ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED),
						errmsg("%s needs %zu kB, more than one allocation holds (%zu kB)", what, (size_t) (need / 1024), (size_t) (MaxAllocSize / 1024)),
						errhint("Use shorter or fewer key and value columns.")));
	return Min(Max(need, cap > MaxAllocSize / 2 ? MaxAllocSize : cap * 2), MaxAllocSize);
}

static inline bool
sift_comb_queue_hot(SiftCombQueue *q)
{
	return pg_atomic_read_u32(&q->contend_streak) >= SIFT_COMB_HOT_STREAK || pg_atomic_read_u32(&q->hot_epoch) > 0;
}

static inline void
sift_comb_queue_cool(SiftCombQueue *q)
{
	uint32		epoch = pg_atomic_read_u32(&q->hot_epoch);

	if (pg_atomic_read_u32(&q->contend_streak) < SIFT_COMB_HOT_STREAK && epoch > 0)
		pg_atomic_write_u32(&q->hot_epoch, epoch - 1);
}

static inline bool
sift_f2_build_needs_unique_sort(const SiftF2Build *bs)
{
	return bs->index->rd_index->indisunique && !sift_f2_unique_order_matches(bs->index, bs->f);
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
static SiftSpoolPool bl_update_pool;

/* ---- C callback trampolines ---- */
static SiftRowBuf *bl_new_rb(void *ctx pg_attribute_unused(), const SiftPartSpec *spec) { return sift_rowbuf_new(spec); }
static void bl_build_cb(Relation idx pg_attribute_unused(), ItemPointer tid, Datum *v, bool *nl, bool alive, void *arg) { SIFT_RS_CALL(NULL, sift_r3_build_cb(arg, tid, v, nl, alive, &_sift_eb)); }
static void bl_cdict_free(void *arg) { if (arg) sift_colz_zstd_free_cdict(arg); }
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

/* ---- Infallible fast leaf dispatchers ---- */
void
sift_pg_f2_bl_fast1(BuildMetadata *r) {
	int32		k = r->kind, s = r->mode;
	{
		if (k == 0)
			s == 0	 ? sift_f2_progress_phase(r->result_code)
			: s == 1 ? sift_f2_progress_row(BL_M(SiftF2RowTicker, r->index))
			: s == 2 ? sift_f2_progress_rows_flush(BL_M(SiftF2RowTicker, r->index))
			: s == 3 ? sift_f2_progress_heap((Relation) r->index)
			: s == 4 ? sift_derived_list_view_end(BL_M(SiftDerivedListBuildView, r->index))
					 : pgstat_progress_parallel_incr_param(PROGRESS_SCAN_BLOCKS_DONE, r->oid);
		else if (k == 1) {
			if (s == 1)
				*r = (BuildMetadata) {.kind = k, .mode = s, .result_code = BL_C(IndexInfo, r->index)->ii_Unique, .count = BL_C(IndexInfo, r->index)->ii_Concurrent, .detail = BL_C(IndexInfo, r->index)->ii_ParallelWorkers};
			else if (s == 6)
				*r = (BuildMetadata) {.index = r->index, .info = BL_C(ParallelContext, r->index)->seg, .kind = k, .mode = s, .result_code = BL_C(ParallelContext, r->index)->nworkers_launched};
			else if (s == 17) {
				r->oid = (uint32) sift_col_building;
				sift_col_building = RelationGetRelid((Relation) r->index);
				r->block = (uint32) sift_bulk_run_set_building(r->result_code ? RelationGetRelid((Relation) r->index) : InvalidOid);
			}
			else
				s == 0	  ? (void) (sift_col_building = (Oid) r->oid)
				: s == 5  ? (void) (r->result_code = ParallelWorkerNumber)
				: s == 10 ? (void) (r->value = tuplesort_estimate_shared(r->result_code))
				: s == 11 ? (void) (r->value = dsa_minimum_size())
				: s == 12 ? (void) (r->result_code = sift_bulk_run_file_private((Relation) r->index))
				: s == 13 ? (void) (*BL_M(SiftParCommon, r->index) =
										(SiftParCommon){RelationGetRelid((Relation) r->info),
														RelationGetRelid((Relation) r->descriptor), r->result_code != 0})
				: s == 14 ? sift_par_barrier_init(BL_M(SiftParBarrier, r->index))
				: s == 15 ? sift_tranche_register(r->result_code, r->count ? BL_DSA_TR : BL_CMT_TR)
				: s == 16 ? dsa_detach((dsa_area *) r->index)
				: s == 18
					? (sift_bulk_run_set_building((Oid) r->block), (void) (sift_col_building = (Oid) r->oid))
				: s == 19 ? (sift_shm_register_before_exit(bl_worker_abort, 0),
							 (void) (bl_active_worker_build = BL_M(SiftF2Build, r->index)))
				: s == 20 ? (void) (bl_active_worker_build = NULL)
						  : (void) (r->position = (int64) GetCurrentTimestamp());
#ifdef SIFT_TESTING
			s == 2	 ? sift_f2_build_stats_monotonic()
			: s == 3 ? sift_f2_build_set_stats(BL_C(SiftF2StageStats, r->index), r->result_code, r->count, r->detail)
			: s == 4 && sift_f2_stage_stats_cur ? sift_f2_build_unique_stats_error(sift_f2_stage_stats_cur)
			: s == 7 ? (void) (*BL_M(int, r->index) = Max(*BL_M(int, r->index), sift_test_derived_entity_batches))
			: s == 8 ? (void) (sift_test_derived_entity_batches = Max(sift_test_derived_entity_batches, r->result_code))
			: s == 9 ? (void) (sift_test_col_workers = r->result_code)
					 : (void) 0;
#endif
		}
		else if (k == 2) {
			if (s == 0)
				SpinLockInit(BL_M(slock_t, r->index));
			else if (s == 1)
				SpinLockAcquire(BL_M(slock_t, r->index));
			else if (s == 2)
				SpinLockRelease(BL_M(slock_t, r->index));
			else if (s == 6) {
				BufFile *volatile f = (BufFile *) *BL_M(void *, r->index);
				r->result_code ? sift_buffile_close_unwind(&f) : sift_buffile_close(&f);
				*BL_M(void *, r->index) = (void *) f;
			}
			else if (s == 14)
				SIFT_STAGE_COUNT(chunks_encoded);
			else if (s == 15)
				SIFT_STAGE_COUNT(stream_parts_written);
			else if (s == 16) {
				uint32		ho = InterruptHoldoffCount;
				sift_bulk_abort(BL_M(SiftPartBulkWriter, r->index), ho);
				InterruptHoldoffCount = ho;
			}
			else
				s == 3	  ? ConditionVariableInit(BL_M(ConditionVariable, r->index))
				: s == 4  ? ConditionVariableBroadcast(BL_M(ConditionVariable, r->index))
				: s == 5  ? (void) (r->result_code = max_safe_fds)
				: s == 13 ? (r->index ? (void) (BL_M(MemoryContextCallback, r->index)->arg = NULL) : (void) 0,
							 r->info ? sift_colz_zstd_free_cdict(r->info) : (void) 0)
						  : (void) 0;
#ifdef SIFT_TESTING
			if (s == 7)
				sift_f2_stage_stats_cur = BL_M(SiftF2StageStats, r->index);
			else if (s == 10 && sift_f2_stage_stats_cur) {
				if (r->result_code == 1)
					SIFT_STAGE_ADD(buf_file_seeks, r->value);
				else if (r->result_code == 2)
					SIFT_STAGE_ADD(chunks_decoded, r->value);
				else if (r->result_code == 3)
					SIFT_STAGE_ADD(evictions, r->value);
				else if (r->result_code == 4)
					SIFT_STAGE_ADD(reduce_passes, r->value);
				else if (r->result_code == 5)
					SIFT_STAGE_ADD(validation_payload_bytes_decoded, r->value);
				else if (r->result_code == 6)
					SIFT_STAGE_ADD(validation_temp_bytes, r->value);
				else if (r->result_code == 7)
					SIFT_STAGE_ADD(write_payload_rows, r->value);
			}
			else if (s == 12)
				r->result_code = sift_f2_stage_in_validation;
#else
			if (s == 12)
				r->result_code = 0;
#endif
		}
		else if (k == 3) {
			int32		w = r->result_code;
			if (s == 0 && w >= 0 && w <= 8)
				sift_phase_visit(w == 0	  ? sift_resource_id(col_build_stage, part_weights_visits, count)
								 : w == 1 ? sift_resource_id(col_build_stage, reserve_pool_visits, count)
								 : w == 2 ? sift_resource_id(col_build_stage, f2_stage_scan_done_visits, count)
								 : w == 3 ? sift_resource_id(col_build_stage, stage_spilled_visits, count)
								 : w == 4 ? sift_resource_id(col_build_stage, store_slice_visits, count)
								 : w == 5 ? sift_resource_id(col_build_stage, write_to_spill_visits, count)
								 : w == 6 ? sift_resource_id(col_build_stage, stage_next_visits, count)
								 : w == 7 ? sift_resource_id(col_build_stage, f2_build_stage_begin_visits, count)
										  : sift_resource_id(col_build_stage, f2_stage_begin_visits, count));
			else if (s == 1 && w >= 0 && w <= 6)
				sift_phase_visit(w == 0	  ? sift_resource_id(col_stage_delete, index_deletes_visits, count)
								 : w == 1 ? sift_resource_id(col_stage_delete, stage_del_index_reset_visits, count)
								 : w == 2 ? sift_resource_id(col_stage_delete, stage_del_stream_visits, count)
								 : w == 3 ? sift_resource_id(col_stage_update, queue_update_visits, count)
								 : w == 4 ? sift_resource_id(col_stage_update, take_update_visits, count)
								 : w == 5 ? sift_resource_id(col_stage_update, drain_updates_visits, count)
										  : sift_resource_id(col_stage_update, updates_end_sub_visits, count));
			else if (s == 2 && w >= 0 && w <= 5)
				sift_phase_visit(w == 0	  ? sift_resource_id(col_stage_flush, flush_parts_visits, count)
								 : w == 1 ? sift_resource_id(col_stage_flush, delete_run_visits, count)
								 : w == 2 ? sift_resource_id(col_stage_flush, write_stage_visits, count)
								 : w == 3 ? sift_resource_id(col_stage_flush, drop_done_deletes_visits, count)
								 : w == 4 ? sift_resource_id(col_stage_flush, reroute_visits, count)
										  : sift_resource_id(col_stage_flush, write_deletes_visits, count));
		}
		else if (k == 4) {
			if (s == 7) {
				BlValInsert *ins = BL_M(BlValInsert, r->index);
				ExecDropSingleTupleTableSlot(ins->slot);
				FreeExecutorState(ins->estate);
				BL_M(IndexInfo, r->info)->ii_ExpressionsState = NIL;
				BL_M(IndexInfo, r->info)->ii_PredicateState = NULL;
				pfree(ins);
				sift_progress_build_end();
			}
			else if (s == 8)
				(memcpy(r->index, &pgBufferUsage, sizeof(BufferUsage)), memcpy(r->info, &pgWalUsage, sizeof(WalUsage)));
			else if (s == 9)
				elog(DEBUG1, "%s", BL_C(char, r->index));
			else
				s == 0 ? (void) (r->value =
#ifdef SIFT_TESTING
									 pgstat_should_count_relation((Relation) r->index)
										 ? ((Relation) r->index)->pgstat_info->counts.blocks_fetched
										 : 0
#else
									 0
#endif
								 )
				: s == 1 ? FileClose((File) r->result_code)
				: s == 2 ? (BufferIsValid((Buffer) r->result_code) ? ReleaseBuffer((Buffer) r->result_code) : (void) 0)
				: s == 3 ? (r->info ? sift_cdi_validation_end(BL_M(SiftCdiValidation, r->info)) : (void) 0,
							r->index ? ExecDropSingleTupleTableSlot(BL_M(TupleTableSlot, r->index)) : (void) 0,
							r->descriptor ? table_endscan((TableScanDesc) r->descriptor) : (void) 0)
				: s == 4 ? (void) (r->value = EstimateSnapshotSpace((Snapshot) r->index))
				: s == 5 ? (void) (r->value = debug_query_string ? strlen(debug_query_string) + 1 : 0)
						 : shm_mq_detach((shm_mq_handle *) r->index);
		}
	}
}

void
sift_pg_f2_bl_fast2(BuildRuntime *r) {
	int32		k = r->kind, s = r->mode;
	if (k == 0)
		s == 0	 ? (void) (r->result_code = bms_is_member(r->result_code, BL_C(Bitmapset, r->state)))
		: s == 1 ? (void) (r->relation = bms_del_member(BL_M(Bitmapset, r->state), r->result_code))
		: s == 2 ? bms_free(BL_M(Bitmapset, r->state))
		: s == 3 ? (void) (r->value = U64FromFullTransactionId(ReadNextFullTransactionId()))
		: s == 4 ? (void) (r->value = U64FromFullTransactionId(
							   sift_xid_fxid_at(FullTransactionIdFromU64(r->value), r->oid)))
				 : (void) (r->value = U64FromFullTransactionId(sift_xid_fxid_at(
							   ReadNextFullTransactionId(), GetOldestNonRemovableTransactionId(NULL))));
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
			r->state = bl_hot_table;
		}
		else if (s == 3)
			(SIFT_L0_NOTE(SIFT_L0_EV_SLAB_FLUSH), (void) SIFT_L0_NOTE_IF(r->result_code, SIFT_L0_EV_HREF_FLUSH));
		else
			s == 1	 ? (void) (r->oid = sift_l0_shard_of(sift_shm_my_procno(), SIFT_L0_SHARD_ABS_MAX))
			: s == 2 ? (void) (r->relation = &sift_part_stripes()[sift_part_shard_stripe(
								   &((Relation) r->state)->rd_locator, r->value, r->oid)])
			: s == 4 ? (void) SIFT_L0_NOTE(SIFT_L0_EV_COLD_HREF_FLUSH)
			: s == 5 ? (void) SIFT_L0_NOTE(SIFT_L0_EV_DIRECT_L1)
			: s == 6 ? (void) (r->result_code = sift_maint_here_available())
			: s == 7 ? (void)
#ifdef SIFT_TESTING
						   (sift_stage_flushes += (r->result_code != 0))
#else
						   0
#endif
			: s == 8 ? (void)
#ifdef SIFT_TESTING
						   (sift_stage_sub_scans++)
#else
						   0
#endif
			: s == 9  ? (void) (r->value = (uint64) work_mem * 1024)
			: s == 10 ? relation_close((Relation) r->state, NoLock)
			: s == 11 ? (void) (r->result_code = sift_quarantine_skips((Relation) r->state, SIFT_SKIP_WRITE))
			: s == 12 ? (void) (r->result_code = !BL_C(SiftTxnStage, r->state)->host_holds_in ||
											 BL_C(SiftTxnStage, r->state)
												 ->host_holds_in(BL_C(SiftTxnStage, r->state)->host_stage,
																 r->value, r->size))
			: s == 13 ? PopActiveSnapshot()
			: s == 14 ? (void) (r->result_code =
#ifdef SIFT_TESTING
									(sift_test_dsm_fail != NULL &&
									 strstr(sift_test_dsm_fail, BL_C(char, r->state)) != NULL)
#else
									0
#endif
									)
			: s == 15 ? (void) (r->result_code = ((Relation) r->state)->rd_index != NULL)
					  : DefineCustomIntVariable(
							"sift.dead_rewrite_pct",
							"The share of dead rows (percent) at which a part is rewritten without them.", NULL,
							&sift_dead_rewrite_pct, 10, 1, 100, PGC_SUSET, 0, NULL, NULL, NULL);
	}
	else if (k == 2)
		s == 0	  ? (void) (r->state = &bl_update_pool)
		: s == 1  ? (void) (bl_update_pool = (SiftSpoolPool){0})
		: s == 2  ? (void) (bl_update_pool.budget = (Size) r->value)
		: s == 4  ? BL_C(SiftL0PageIO, r->state)->read_unlock(BL_C(SiftL0PageIO, r->state)->ctx, r->oid)
		: s == 5  ? (void) (r->result_code = ActiveSnapshotSet(), r->count = IsInParallelMode(),
							r->detail = FirstSnapshotSet)
		: s == 7  ? sift_xlog_catch_release(BL_M(SiftXlog, r->state), r->oid, (Buffer) r->result_code)
		: s == 8  ? sift_xlog_abort_release(BL_M(SiftXlog, r->state))
		: s == 9  ? (r->result_code == 0
						 ? sift_uncommitted_guard_init(BL_M(SiftUncommittedGuard, r->state), (Relation) r->relation)
					 : r->result_code == 1
						 ? sift_uncommitted_guard_disarm(BL_M(SiftUncommittedGuard, r->state))
						 : sift_uncommitted_guard_finish(BL_M(SiftUncommittedGuard, r->state), r->count != 0))
		: s == 10 ? sift_part_lock_release((Relation) r->state, r->value,
										   r->result_code == 0 ? SIFT_PART_CHANGE : SIFT_PART_FLUSH, ExclusiveLock)
		: s == 11 ? (void) (r->result_code = sift_comb_queue_hot(BL_M(SiftCombQueue, r->state)))
		: s == 12 ? sift_comb_queue_cool(BL_M(SiftCombQueue, r->state))
		: s == 13 ? (void) SIFT_L0_NOTE_IF(r->result_code, SIFT_L0_EV_STORM_DEFER)
		: s == 14 ? (void) (r->result_code = sift_partentry_is_tail_backed(BL_C(SiftPartitionEntry, r->state)))
		: s == 15 ? sift_fsm_release_unpublished_blocks_quiet((Relation) r->state, BL_C(BlockNumber, r->relation),
															  BL_M(int, r->page))
		: s == 16 ? (void) (r->oid = (uint32) BufferGetBlockNumber((Buffer) r->result_code))
				  : (void) (r->result_code = (int) InvalidBuffer);
}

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
				: s == 3
					? (sift_epoch_sink_init(BL_M(SiftEpochSink, r->state), (MemoryContext) r->slot, 0),
					   (void) (r->result_code =
								   sift_epoch_split_rb(BL_C(SiftCompactCut, r->heap), BL_C(SiftPartSpec, r->index),
													   BL_M(SiftRowBuf, r->info), BL_M(SiftEpochSink, r->state),
													   bl_new_rb, NULL, &r->position)))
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
		else if (k == 4) {
			if (s == 7) {
				Page		pg = r->heap ? sift_bulk_run_page(BL_M(SiftBulkRun, r->heap)) : sift_bulk_page(BL_M(SiftPartBulkWriter, r->index), r->oid);
				sift_page_init_part(pg, SIFT_PT_DATA, r->value, r->block);
				if (r->part_id > 0)
					memcpy(SiftPageGetData(pg), r->info, r->part_id);
				if (r->part_id < SIFT_PAGE_PAYLOAD)
					memset(SiftPageGetData(pg) + r->part_id, 0, SIFT_PAGE_PAYLOAD - r->part_id);
				SiftPageSetUsed(pg, r->part_id);
				if (r->heap)
					sift_bulk_run_write(BL_M(SiftBulkRun, r->heap), r->oid, pg);
			}
			else
				s == 0	 ? (void) (SIFT_F2_GATE(SIFT_F2_GATE_BUILD_SCAN), 0)
				: s == 1 ? (void) (SIFT_F2_GATE(SIFT_F2_GATE_BUILD_WRITE), 0)
				: s == 2 ? (void) (r->result_code = sift_f2_build_needs_unique_sort(BL_C(SiftF2Build, r->heap)))
				: s == 3 ? (void) (r->value =
									   sift_alloc_grow((Size) r->value, (Size) r->size, "staged build output"))
				: s == 4 ? sift_col_shred_reset_keys(sift_col_rel(rel)->shred)
				: s == 5 ? sift_fsm_alloc_bulk_extent(rel, r->oid, BL_M(SiftExtent, r->index),
													  (SiftBulkRun **) &r->info)
				: s == 6 ? (void) (r->result_code = sift_col_meta_preagg_extrema(rel))
				: s == 8 ? (void) (r->fetch = sift_derived_list_begin(rel, r->result_code, BL_C(SiftPreaggDecl, r->index),
																	 BL_M(SiftDerivedListBuildView, r->info),
																	 BL_C(uint8, r->state), NULL))
				: s == 9 ? sift_derived_list_add(BL_M(SiftDerivedListBuild, r->heap), r->oid,
												 BL_C(SiftColIn, r->index), r->result_code,
												 (const SiftDictEnc *const *) r->info, r->value, NULL)
				: s == 10 ? (void) (r->index = sift_derived_list_finish(BL_M(SiftDerivedListBuild, r->heap),
																	   r->oid, NULL, &r->value))
				: s == 11 ? sift_bulk_begin(BL_M(SiftPartBulkWriter, r->index), rel)
				: s == 12 ? sift_bulk_extend(rel, BL_C(SiftExtent, r->index), r->result_code)
				: s == 13 ? sift_bulk_end(BL_M(SiftPartBulkWriter, r->heap))
						  : sift_bulk_run_end(BL_M(SiftBulkRun, r->heap));
		}
		else if (k == 5)
			s == 0	 ? (void) (r->result_code =
								   (rel->rd_index && !rel->rd_index->indisvalid && !sift_f2_scope_prebuildable(rel))
									   ? 0
									   : (sift_f2_scoped(rel) && !IsBinaryUpgrade))
			: s == 1 ? (void) (r->info = sift_f2_scope_fuse_begin(rel, (Relation) r->index, r->result_code, r->count))
			: s == 2 ? sift_f2_scope_fuse_part(BL_M(SiftF2ScopeFuse, r->heap), r->result_code, r->value,
											   BL_C(SiftPartDesc, r->index))
			: s == 3 ? sift_f2_scope_fuse_flush(BL_M(SiftF2ScopeFuse, r->heap))
			: s == 4
				? (void) (r->count = sift_f2_scope_fuse_decide(BL_M(SiftF2ScopeFuse, r->heap),
																 BL_C(SiftBuildSharedCodecs, r->index), r->result_code))
			: s == 5 ? (void) (r->slot = sift_f2_scope_fuse_attach(rel, (Relation) r->index, r->info,
																   BL_M(FileSet, r->state), r->result_code))
			: s == 6 ? (void) (r->oid =
								   sift_f2_scope_fuse_finish(BL_M(SiftF2ScopeFuse, r->heap), (uint8) r->result_code))
			: r->result_code ? sift_f2_scope_fuse_abort(BL_M(SiftF2ScopeFuse, r->heap))
						 : sift_f2_scope_fuse_end(BL_M(SiftF2ScopeFuse, r->heap));
		else if (k == 6) {
			if (s <= 4)
				s == 0	 ? (void) (r->value = (uint64) dsa_allocate((dsa_area *) r->heap, (Size) r->value))
				: s == 1 ? (void) (r->value = (uint64) dsa_allocate0((dsa_area *) r->heap, (Size) r->value))
				: s == 2 ? (void) (r->value = (uint64) dsa_allocate_extended((dsa_area *) r->heap,
																			   (Size) r->value, DSA_ALLOC_NO_OOM))
				: s == 3 ? dsa_free((dsa_area *) r->heap, (dsa_pointer) r->value)
						 : (void) (r->index = dsa_get_address((dsa_area *) r->heap, (dsa_pointer) r->value));
			else {
				MemoryContextCallback *cb = MemoryContextAllocZero((MemoryContext) r->heap, sizeof(*cb));
				void	   *cd = sift_colz_zstd_create_cdict(r->index, (size_t) r->value);
				if (cd) {
					*cb = (MemoryContextCallback) {.func = bl_cdict_free, .arg = cd};
					MemoryContextRegisterResetCallback((MemoryContext) r->heap, cb);
					r->info = cb;
					r->state = cd;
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
				r->result_code = BL_C(IndexInfo, r->index)->ii_ParallelWorkers;
				r->oid = RelationGetNumberOfBlocks(rel);
				if (r->result_code >= 1 && r->oid > 0)
					table_relation_estimate_size(rel, NULL, &pg, &r->rows_estimate, &av);
			}
			else if (s == 2) {
				int			nest = NewGUCNestLevel();
				set_config_option("synchronize_seqscans", "off", PGC_USERSET, PGC_S_SESSION, GUC_ACTION_SAVE, true, 0, false);
				table_parallelscan_initialize(rel, (ParallelTableScanDesc) r->index, (Snapshot) r->info);
				AtEOXact_GUC(false, nest);
			}
			else
				s == 1 ? (void) (r->value = table_parallelscan_estimate(rel, (Snapshot) r->index)) : (void) (r->info = sift_table_beginscan_parallel(rel, (ParallelTableScanDesc) r->index));
		}
		else if (k == 1) {
			static int	dsa_tr, cmt_tr;
			s == 0	 ? sift_par_barrier_await(BL_M(SiftParMember, r->heap), r->result_code,
											  WAIT_EVENT_PARALLEL_CREATE_INDEX_SCAN)
			: s == 1 ? sift_par_barrier_lead(BL_M(SiftParMember, r->heap), WAIT_EVENT_PARALLEL_CREATE_INDEX_SCAN)
			: s == 2 ? (void) (r->result_code = sift_par_barrier_arrive(BL_M(SiftParMember, r->heap),
																	WAIT_EVENT_PARALLEL_CREATE_INDEX_SCAN))
			: s == 3 ? (void) (r->result_code = dsa_tr > 0 ? dsa_tr : (dsa_tr = sift_tranche_shared(BL_DSA_TR)))
					 : (void) (r->result_code = cmt_tr > 0 ? cmt_tr : (cmt_tr = sift_tranche_shared(BL_CMT_TR)));
		}
		else if (k == 2)
			s == 0	 ? SharedFileSetInit(BL_M(SharedFileSet, r->heap), (dsm_segment *) r->index)
			: s == 1 ? SharedFileSetAttach(BL_M(SharedFileSet, r->heap), (dsm_segment *) r->index)
			: s == 2
				? dsa_detach(dsa_create_in_place_ext(r->heap, (Size) r->value, r->result_code,
													 (dsm_segment *) r->index, (Size) r->size, (Size) r->offset))
			: s == 3 ? (void) (r->info = dsa_attach_in_place(r->heap, (dsm_segment *) r->index))
			: s == 4 ? tuplesort_initialize_shared(BL_M(Sharedsort, r->heap), r->result_code, (dsm_segment *) r->index)
					 : tuplesort_attach_shared(BL_M(Sharedsort, r->heap), (dsm_segment *) r->index);
		else if (k == 3)
			s == 0 ? (void) (r->heap = sift_par_enter(r->result_code != 0))
			: s == 1
				? (void) (r->count =
							  sift_par_setup(BL_M(SiftParLeader, r->heap),
											 r->detail ? "sift_f2_validate_worker" : "sift_f2_build_worker",
											 r->result_code, (Size) r->value, (Size) r->size, (Snapshot) r->index))
			: s == 2
				? (void) (r->count = sift_par_launch(BL_M(SiftParLeader, r->heap), "sift_col", (Relation) r->index,
													   r->result_code, BL_M(SiftParMember, r->info)))
			: s == 3 ? sift_par_wait(BL_M(SiftParLeader, r->heap))
			: s == 4 ? sift_par_worker_begin(BL_M(SiftParWorker, r->heap), (shm_toc *) r->index)
					 : (void) (r->result_code = sift_par_launch_workers(BL_M(SiftParLeader, r->heap)));
		else if (k == 4)
			s == 0 ? sift_f2_scope_fuse_share(BL_M(SiftF2ScopeFuse, r->heap), r->index,
											  &BL_M(SharedFileSet, r->info)->fs, BL_M(ParallelContext, r->state))
			: s == 1
				? sift_f2_scope_fuse_par_leader(BL_M(SiftF2ScopeFuse, r->heap), BL_M(SharedFileSet, r->index),
												(dsa_area *) r->info, BL_C(SiftF2BuildRange, r->state),
												BL_C(SiftF2BuildRangeOut, r->slot), r->result_code, r->count != 0)
			: s == 2 ? sift_f2_scope_fuse_par_worker(r->heap, BL_M(SharedFileSet, r->index), (dsa_area *) r->info)
					 : sift_f2_scope_fuse_par_cleanup(r->heap, (dsa_area *) r->index);
		else if (k == 5)
			s == 3 ? (BufFileExportFileSet((BufFile *) r->heap), BufFileClose((BufFile *) r->heap))
			: s == 0
				? (void) (r->info = BufFileCreateFileSet(&BL_M(SharedFileSet, r->heap)->fs, BL_C(char, r->index)))
			: s == 1 ? (void) (r->info = BufFileOpenFileSet(&BL_M(SharedFileSet, r->heap)->fs, BL_C(char, r->index),
															O_RDONLY, false))
			: s == 2 ? BufFileDeleteFileSet(&BL_M(SharedFileSet, r->heap)->fs, BL_C(char, r->index), true)
			: s == 4 ? BufFileClose((BufFile *) r->heap)
			: s == 5 ? (void) (r->size = BufFileRead((BufFile *) r->heap, r->index, (Size) r->value))
					 : enlargeStringInfo(BL_M(StringInfoData, r->heap), r->result_code);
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
BL_OP_WRAP(sift_pg_f2_bl_op2, BuildIndex, bl_op_build_par_val(2, r))
BL_OP_WRAP(sift_pg_f2_bl_op3, BuildIndex, bl_op_build_par_val(3, r))
