#pragma GCC diagnostic ignored "-Wmissing-prototypes"
#include "host_pg/f2_root_pg_storage.h"
#include "datatype/timestamp.h"
#include "utils/timestamp.h"

#define CIC_SNAPSHOT_LOG_MS 5000
#define SIFT_TID_BATCH_GRANULES 1024
#ifdef SIFT_TESTING
#define PROBE_IO_STREAM_ON sift_test_io_read_stream
#else
#define PROBE_IO_STREAM_ON true
#endif
typedef struct HpStreamState
{
	const SiftProbeEntry *entries;
	int n, pos;
} HpStreamState;

extern uint32 sift_f2s3_hp_stream_next_rs(const SiftProbeEntry *e, int n, int *pos, int *s,
										  int *cnt);
extern int sift_f2s3_hp_same_tid_end_rs(const SiftProbeEntry *e, int i, int end);
void
sift_hot_walk_begin(SiftHotWalk *w, Page page, OffsetNumber root)
{
	*w = (SiftHotWalk){.page = page, .next = root, .prior = InvalidTransactionId};
}

HeapTupleHeader
sift_hot_walk_next(SiftHotWalk *w)
{
	ItemId lp = NULL;
	HeapTupleHeader tuple;
	if (w->next && w->next <= PageGetMaxOffsetNumber(w->page))
		lp = PageGetItemId(w->page, w->next);
	if (lp && !w->hops && ItemIdIsRedirected(lp))
	{
		w->next = ItemIdGetRedirect(lp);
		lp = NULL;
		if (w->next && w->next <= PageGetMaxOffsetNumber(w->page))
			lp = PageGetItemId(w->page, w->next);
	}

	w->off = w->next;
	w->next = InvalidOffsetNumber;
	if (!lp || !ItemIdIsNormal(lp) || w->hops++ >= MaxHeapTuplesPerPage)
		return NULL;
	tuple = (HeapTupleHeader) PageGetItem(w->page, lp);
	if (TransactionIdIsValid(w->prior) &&
		!TransactionIdEquals(HeapTupleHeaderGetRawXmin(tuple), w->prior))
		return NULL;
	if (HeapTupleHeaderIsHotUpdated(tuple))
	{
		w->next = ItemPointerGetOffsetNumber(&tuple->t_ctid);
		w->prior = HeapTupleHeaderGetUpdateXid(tuple);
	}

	return tuple;
}

static BlockNumber
hp_stream_next(ReadStream *s pg_attribute_unused(), void *cd, void *pbd)
{
	return sift_f2s3_hp_stream_next_rs(((HpStreamState *) cd)->entries, ((HpStreamState *) cd)->n,
									   &((HpStreamState *) cd)->pos, pbd ? &((int *) pbd)[0] : NULL,
									   pbd ? &((int *) pbd)[1] : NULL);
}

static bool
hp_probe_gone(Relation heap, TransactionId oldest, Buffer buf, uint64 tid, SiftPendDelRec *rec)
{
	SiftHotWalk w;
	HeapTupleHeader t;
	TransactionId xmax = InvalidTransactionId;
	bool gone = true;
	sift_hot_walk_begin(&w, BufferGetPage(buf), (OffsetNumber) (tid & 0xFFFF));
	while (gone && (t = sift_hot_walk_next(&w)))
	{
		HeapTupleData ht = {.t_data = t,
							.t_len = ItemIdGetLength(PageGetItemId(w.page, w.off)),
							.t_tableOid = RelationGetRelid(heap)};
		HTSV_Result res;
		if (HeapTupleHeaderXminCommitted(t) && (t->t_infomask & HEAP_XMAX_INVALID))
			return false;
		ItemPointerSet(&ht.t_self, (BlockNumber) (tid >> 16), w.off);
		res = HeapTupleSatisfiesVacuum(&ht, oldest, buf);
		if (res == HEAPTUPLE_DEAD)
			xmax = InvalidTransactionId;
		else if (res == HEAPTUPLE_RECENTLY_DEAD)
			xmax = HeapTupleHeaderGetUpdateXid(ht.t_data);
		else
			gone = false;
	}

	if (gone)
		*rec = (SiftPendDelRec){.tid = tid, .xmax = xmax};
	return gone;
}

static void
wr_log_older_snaps(const char *phase)
{
	TransactionId lx = ActiveSnapshotSet() ? GetActiveSnapshot()->xmin : TransactionXmin;
	VirtualTransactionId *vx;
	int nv = 0;
	TimestampTz now;
	if (!TransactionIdIsNormal(lx))
		return;
	vx = GetCurrentVirtualXIDs(lx, true, false,
							   PROC_IS_AUTOVACUUM | PROC_IN_VACUUM | PROC_IN_SAFE_IC, &nv);
	now = nv ? GetCurrentTimestamp() : 0;
	for (int i = 0; i < nv; i++)
	{
		const PgBackendStatus *s = vx[i].procNumber != INVALID_PROC_NUMBER
									   ? pgstat_get_beentry_by_proc_number(vx[i].procNumber)
									   : NULL;
		if (s && s->st_procpid > 0 && s->st_xact_start_timestamp &&
			TimestampDifferenceExceeds(s->st_xact_start_timestamp, now, CIC_SNAPSHOT_LOG_MS))
			ereport(LOG, (errmsg("CIC %s WaitForOlderSnapshots may block on PID %d (vxid %d/%u, "
								 "app=%s, age=%lds)",
								 phase, s->st_procpid, vx[i].procNumber, vx[i].localTransactionId,
								 (s->st_appname && s->st_appname[0]) ? s->st_appname : "-",
								 (long) ((now - s->st_xact_start_timestamp) / USECS_PER_SEC))));
	}
	pfree(vx);
}

SiftStatus
sift_f2s3_hp_begin_try(Relation heap, bool skip_visible, bool *sift_table_out,
					   TransactionId *oldest_out, SiftVmDirtySet **vm_ptr_out,
					   BlockNumber *vm_heap_blocks_out, BlockNumber *vm_nheap_blocks_out,
					   Tuplesortstate **ordered_out, Size *max_entries_out, Size *max_packed_out,
					   Size *hit_max_out, uint64 *vm_pages_start_out, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		Size budget = Min(sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 4, 1), (Size) MaxAllocSize);
		Size batch = sift_limit_or(probe_batch_bytes, budget);
		Size probe = sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 8, 1);
		SiftVmDirtySet *vm = palloc0(sizeof(*vm));
		vm->all_dirty = true;
		*vm_ptr_out = vm;
		*sift_table_out = sift_tbl_is_table(heap);
		*oldest_out = GetOldestNonRemovableTransactionId(heap);
		*max_entries_out = Max(1, batch / sizeof(SiftProbeEntry));
		*hit_max_out =
			Max(64, Min(probe / sizeof(SiftProbeDeadHit), MaxAllocSize / sizeof(SiftProbeDeadHit)));
#ifdef SIFT_TESTING
		*vm_pages_start_out = sift_vm_page_reads;
#else
		*vm_pages_start_out = 0;
#endif
		*vm_heap_blocks_out = 0;
		*ordered_out = NULL;
		*max_packed_out = 0;
		if (skip_visible)
		{
			if (!*sift_table_out)
			{
				uint64 bytes = sift_limit_or(probe_vm_bytes, Min(probe, MaxAllocSize));
				*vm_heap_blocks_out = sift_vm_dirty_capture(vm, heap, SIFT_VALIDATION_VM_FLAG,
															Min(bytes * 8, MaxBlockNumber));
			}
			*max_packed_out = Max(budget / 4, Min(budget, (Size) 256 * 1024)) / sizeof(uint64);
		}
		else
			*ordered_out =
				tuplesort_begin_datum(INT8OID, Int8LessOperator, InvalidOid, false,
									  Max(64, (int) (budget / 1024)), NULL, TUPLESORT_NONE);
		*vm_nheap_blocks_out = vm->nheap_blocks;
	}
	SIFT_HOST_CATCH();
	return status;
}

void
sift_f2s3_hp_end(SiftVmDirtySet *vm_ptr, Tuplesortstate *ordered, uint64 vm_pages_start,
				 uint64 heap_pages, uint64 batches, Size freed_extra, uint64 *vm_pages_out)
{
#ifdef SIFT_TESTING
	*vm_pages_out = sift_vm_page_reads - vm_pages_start;
	if (sift_test_build_gate)
		elog(DEBUG1,
			 "sift validation probe: " UINT64_FORMAT " VM pages, " UINT64_FORMAT
			 " heap pages, " UINT64_FORMAT " batches",
			 *vm_pages_out, heap_pages, batches);
#else
	*vm_pages_out = 0;
#endif
	if (vm_ptr)
	{
		freed_extra += ((Size) vm_ptr->nheap_blocks + 7) / 8;
		sift_vm_dirty_free(vm_ptr);
		pfree(vm_ptr);
	}
	if (ordered)
		tuplesort_end(ordered);
	sift_mem_release_os(freed_extra);
}

SiftStatus
sift_f2s3_hp_tuplesort_put_try(Tuplesortstate *ordered, int64 val, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		tuplesort_putdatum(ordered, Int64GetDatum(val), false);
	}
	SIFT_HOST_CATCH();
	return status;
}

SiftStatus
sift_f2s3_hp_tuplesort_sort_try(Tuplesortstate *ordered, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		tuplesort_performsort(ordered);
	}
	SIFT_HOST_CATCH();
	return status;
}

SiftStatus
sift_f2s3_hp_tuplesort_reset_try(Tuplesortstate *ordered, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		tuplesort_reset(ordered);
	}
	SIFT_HOST_CATCH();
	return status;
}

SiftStatus
sift_f2s3_hp_tuplesort_next_try(Tuplesortstate *ordered, bool *has_out, int64 *val_out,
								SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		Datum value;
		bool isnull;
		*has_out = tuplesort_getdatum(ordered, true, false, &value, &isnull, NULL);
		*val_out = *has_out ? DatumGetInt64(value) : 0;
	}
	SIFT_HOST_CATCH();
	return status;
}

SiftStatus
sift_f2s3_hp_vm_check_try(Relation heap, BlockNumber blk, Buffer *vm_buf_inout, bool *visible_out,
						  SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		*visible_out =
			(visibilitymap_get_status(heap, blk, vm_buf_inout) & SIFT_VALIDATION_VM_FLAG) != 0;
	}
	SIFT_HOST_CATCH();
	return status;
}

void
sift_f2s3_hp_release_buf(Buffer buf)
{
	if (BufferIsValid(buf))
		ReleaseBuffer(buf);
}

typedef struct RowEnds
{
	TransactionId xmin;
	TransactionId xmax;
	CommandId cmin;
	CommandId cmax;
} RowEnds;
static bool
probe_row_ends(Relation heap, uint64 tid, RowEnds *ends)
{
	return sift_tbl_ops(heap)->row_ends(heap, tid, &ends->xmin, &ends->cmin, &ends->xmax,
										&ends->cmax);
}

SiftStatus
sift_f2s3_hp_ended_try(Relation heap, uint64 tid, TransactionId *xmin_out, CommandId *cmin_out,
					   SiftPendDelRec *del_out, bool *ended_out, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		RowEnds ends = {0};
		bool found = probe_row_ends(heap, tid, &ends);

		*ended_out = found && TransactionIdIsNormal(ends.xmax) && !TransactionIdDidAbort(ends.xmax);
		if (*ended_out)
		{
			*xmin_out = ends.xmin;
			*cmin_out = TransactionIdIsCurrentTransactionId(ends.xmin) ? ends.cmin : 0;
			*del_out = (SiftPendDelRec){
				tid, ends.xmax, TransactionIdIsCurrentTransactionId(ends.xmax) ? ends.cmax : 0};
		}
	}
	SIFT_HOST_CATCH();
	return status;
}

SiftStatus
sift_f2s3_hp_row_gone_try(Relation heap, TransactionId oldest, uint64 tid, SiftPendDelRec *rec_out,
						  bool *gone_out, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		RowEnds ends = {0};
		bool found = probe_row_ends(heap, tid, &ends);

		*gone_out = found && TransactionIdIsValid(ends.xmax) &&
					!TransactionIdIsInProgress(ends.xmax) && !TransactionIdDidAbort(ends.xmax) &&
					!(TransactionIdIsCurrentTransactionId(ends.xmax) &&
					  ends.cmax >= GetCurrentCommandId(false));
		if (*gone_out)
		{
			bool keep = TransactionIdIsNormal(ends.xmax) &&
						!TransactionIdIsCurrentTransactionId(ends.xmax) &&
						!TransactionIdPrecedes(ends.xmax, oldest);
			*rec_out = (SiftPendDelRec){tid, keep ? ends.xmax : InvalidTransactionId, 0};
		}
	}
	SIFT_HOST_CATCH();
	return status;
}

SiftStatus
sift_f2s3_hp_build_gate_21_try(SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		SIFT_TEST_GATE(sift_test_build_gate, 21);
	}
	SIFT_HOST_CATCH();
	return status;
}

SiftStatus
sift_f2s3_hp_apply_batch_try(SiftHeapProbeDeadBatch apply, void *arg, const SiftProbeDeadHit *hits,
							 int nhits, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		apply(arg, hits, nhits);
	}
	SIFT_HOST_CATCH();
	return status;
}

SiftStatus
sift_f2s3_wr_aminsert_try(Relation index, Datum *values, bool *isnull, ItemPointer heap_tid,
						  Relation heap, IndexUniqueCheck check_unique, bool index_unchanged,
						  IndexInfo *index_info, bool *ret_out, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		SiftStageBy by = sift_stage_by(GetCurrentTransactionId(), GetCurrentCommandId(true));
		if (check_unique != UNIQUE_CHECK_EXISTING)
			sift_f2_journal_added(index, heap, values, isnull, heap_tid);
		by.unchanged = index_unchanged &&
					   !(heap->trigdesc && heap->trigdesc->trig_update_before_row) &&
					   index_info->ii_Predicate == NIL;
		if (check_unique != UNIQUE_CHECK_NO)
		{
			if (by.unchanged)
				sift_f2_track_note_unchanged(index, heap_tid);
			*ret_out = sift_f2_unique_insert(index, heap, values, isnull, heap_tid, check_unique,
											 index_info);
		}
		else
		{
			by.provisional = index_info->ii_CheckedUnchanged && sift_col_track_on(index);
			sift_f2_stage_row(index, values, isnull, heap_tid, by);
			*ret_out = false;
		}
	}
	SIFT_HOST_CATCH();
	return status;
}

uint64
sift_f2s3_wr_overlay_rows(uint64 part_rows)
{
	return sift_f2s_overlay_rows(part_rows);
}

SiftStatus
sift_f2s3_wr_amvacuumcleanup_try(IndexVacuumInfo *info, IndexBulkDeleteResult *stats,
								 IndexBulkDeleteResult **res_out, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		*res_out = sift_f2_vacuum_run(info, stats, SIFT_F2_VACUUM_CLEANUP);
	}
	SIFT_HOST_CATCH();
	return status;
}

typedef void (*ProbeRecord)(void *, uint32, uint32, SiftPendDelRec);
SiftStatus
f2e_probe_open(Relation heap, HpStreamState *state, Buffer boundary, ReadStream **stream,
			   BufferAccessStrategy *strategy, int *carried, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		if (BufferIsValid(boundary))
		{
			hp_stream_next(NULL, state, NULL);
			*carried = state->pos;
		}
		if (state->pos < state->n)
		{
			*strategy = GetAccessStrategy(BAS_BULKREAD);
			if (*strategy && PROBE_IO_STREAM_ON)
				*stream = read_stream_begin_relation(
					READ_STREAM_MAINTENANCE | SIFT_READ_STREAM_BATCHING, *strategy, heap,
					MAIN_FORKNUM, hp_stream_next, state, 2 * sizeof(int));
		}
	}
	SIFT_HOST_CATCH();
	return status;
}

void
f2e_probe_close(ReadStream *stream, BufferAccessStrategy strategy)
{
	if (stream)
		read_stream_end(stream);
	if (strategy)
		FreeAccessStrategy(strategy);
}

SiftStatus
f2e_probe_next(Relation heap, HpStreamState *state, ReadStream *stream,
			   BufferAccessStrategy strategy, void *arg, ProbeRecord record, Buffer boundary,
			   int carried, TransactionId oldest, BlockNumber next, Buffer *retained,
			   int *remaining, uint64 *pages, uint64 *probed, bool *found, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		Buffer buf = InvalidBuffer;
		int span[2] = {0};
		CHECK_FOR_INTERRUPTS();
		*retained = boundary;
		*remaining = 0;
		if (carried)
		{
			buf = boundary;
			span[1] = carried;
			*retained = InvalidBuffer;
		}
		else if (stream)
		{
			void *data = NULL;
			buf = read_stream_next_buffer(stream, &data);
			if (BufferIsValid(buf))
				memcpy(span, data, sizeof(span));
		}
		else
		{
			BlockNumber blk = hp_stream_next(NULL, state, span);
			if (BlockNumberIsValid(blk))
				buf = ReadBufferExtended(heap, MAIN_FORKNUM, blk, RBM_NORMAL, strategy);
		}
		*found = BufferIsValid(buf);
		if (*found)
		{
			int end = span[0] + span[1];
			*pages = !carried;
			LockBuffer(buf, BUFFER_LOCK_SHARE);
			for (int i = span[0], nx; i < end; i = nx)
			{
				SiftPendDelRec rec;
				nx = sift_f2s3_hp_same_tid_end_rs(state->entries, i, end);
				(*probed)++;
				if (hp_probe_gone(heap, oldest, buf, state->entries[i].tid, &rec))
					record(arg, i, nx, rec);
			}
			LockBuffer(buf, BUFFER_LOCK_UNLOCK);
			if (BufferGetBlockNumber(buf) == next)
				*retained = buf;
			else
				ReleaseBuffer(buf);
		}
	}
	SIFT_HOST_CATCH();
	return status;
}

SiftStatus
f2e_vac_prepare(Relation rel, Relation heap, IndexBulkDeleteCallback callback, void *arg,
				bool validate, bool probe, SiftPartSpec **spec, MemoryContext *part_cx,
				MemoryContext *p_cx, SiftVmDirtySet **vm_ptr, Size *dead_max,
				uint32 *batch_granules, bool *sparse, uint64 **tids, int *ntids, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		SiftVmDirtySet *vm = palloc0(sizeof(*vm));
		vm->all_dirty = true;
		if (validate)
		{
			SIFT_F2_GATE(SIFT_F2_GATE_CIC_PROBE);
			pgstat_progress_update_param(PROGRESS_CREATEIDX_TUPLES_DONE, 0);
		}
		if (!probe)
		{
			sift_vm_dirty_build(vm, heap);
			*sparse = sift_vac_sparse_collect(vm, callback, arg, tids, ntids);
		}
		*spec = &sift_f2_rel(rel)->spec;
		*part_cx = sift_mem_allocset_create(CurrentMemoryContext, "sift f2 bulkdelete part");
		*p_cx = sift_mem_allocset_create(CurrentMemoryContext, "sift f2 bulkdelete partition");
		*vm_ptr = vm;
		*dead_max =
			Max(64, Min(sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 4, 1) / sizeof(SiftPendDelRec),
						MaxAllocSize / sizeof(SiftPendDelRec)));
		*batch_granules =
			Max(64, Min(SIFT_TID_BATCH_GRANULES,
						(int) (sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 8, 1) / 16384)));
	}
	SIFT_HOST_CATCH();
	return status;
}

SiftStatus
f2e_vac_remap(Relation rel, const SiftPartitionEntry *entry, uint64 version, SiftCdRemapMap **remap,
			  SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		*remap = sift_cdi_remap_load(rel, entry, NULL, version);
	}
	SIFT_HOST_CATCH();
	return status;
}

SiftStatus
f2e_vac_dead(IndexBulkDeleteCallback callback, void *arg, const uint64 *tids, uint8 *dead, Size n,
			 SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		for (Size i = 0; i < n; i++)
		{
			ItemPointerData ip;
			sift_f2_tid_set(&ip, tids[i]);
			dead[i] = callback(&ip, arg);
		}
	}
	SIFT_HOST_CATCH();
	return status;
}

SiftStatus
f2e_vac_sparse(Relation rel, const SiftPartitionEntry *entry, const SiftPartDesc *desc,
			   const SiftCdRemapMap *remap, const uint64 *tids, int n, SiftSparseRecordFn record,
			   void *arg, SiftPart **part, SiftGranuleDesc **dir, const SiftDvMask **masks,
			   SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		sift_vac_sparse_remaps(rel, entry, desc, remap, tids, n, part, dir, masks, record, arg);
	}
	SIFT_HOST_CATCH();
	return status;
}

void
f2e_vac_release(MemoryContext part, MemoryContext partition, SiftVmDirtySet *vm, uint64 *tids,
				Size bytes)
{
	if (tids)
		pfree(tids);
	if (part)
		MemoryContextDelete(part);
	if (partition)
		MemoryContextDelete(partition);
	sift_mem_release_os(bytes);
	if (vm)
	{
		sift_vm_dirty_free(vm);
		pfree(vm);
	}
}

void
f2e_vac_progress(uint64 scanned)
{
	pgstat_progress_update_param(PROGRESS_CREATEIDX_TUPLES_DONE, scanned);
}

SiftStatus
f2e_vac_hash(Relation rel, SiftPart *part, const SiftPartDesc *desc, const SiftGranuleDesc *dir,
			 const SiftDvMask *masks, const SiftCdRemapMap *remap, const uint64 *tids, int first,
			 int end, SiftSparseRecordFn record, void *arg, bool probe, bool sparse, bool *used,
			 uint64 *probes, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		if (!probe)
			part->io_mode = SIFT_IOS_MAINT_SEQ;
		*used = sparse && !part->remote;
		if (*used)
			sift_vac_sparse_probe_hash(rel, part, desc, dir, masks, remap, tids + first,
									   end - first, record, arg, probes);
	}
	SIFT_HOST_CATCH();
	return status;
}

SiftStatus
f2e_bulk_begin(IndexVacuumInfo *info, Relation *irel, Relation *heaprel, SiftErrCtx **ctx,
			   SiftF2Trace **trace, bool *report_progress, bool *custom, bool *track_on,
			   Oid *origin, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		Relation index = info->index;
		*ctx = palloc0(sizeof(**ctx));
		*trace = palloc0(sizeof(**trace));
		*custom = info->report_progress && sift_concurrent_validation_start(info->heaprel, index);
		if (!info->report_progress && !AmAutoVacuumWorkerProcess())
			sift_maint_rel_vacuum_begin(RelationGetRelid(index), true);
		sift_f2_pace_begin();
		sift_f2_trace_begin(*trace, index, SIFT_JOB_VACUUM, false);
		sift_horizon_vacuum_read_begin(index);
		sift_f2_trace_phase(*trace, "bulkdelete");
		*irel = index;
		*heaprel = info->heaprel;
		*report_progress = info->report_progress;
		*track_on = sift_col_track_on(index);
		*origin = info->report_progress ? sift_col_ric_origin(index) : InvalidOid;
	}
	SIFT_HOST_CATCH();
	if (status == SIFT_STATUS_OK)
		sift_errctx_push(*ctx, RelationGetRelid(*irel));
	return status;
}

SiftStatus
f2e_bulk_witness(Relation rel, Relation heap, bool *hearing, bool *valid, Oid *trigger,
				 TransactionId *witness, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		List *own = sift_col_hear_find(rel, true);
		Hear h[2];
		sift_col_hear_read(RelationGetRelid(heap), rel, own, h);
		*hearing = !sift_col_track_deaf(heap);
		*valid = h[0].ok && h[1].ok && h[0].witness == h[1].witness;
		if (*valid)
		{
			*trigger = ((HearTrig *) linitial(own))->oid;
			*witness = h[0].witness;
		}
		list_free_deep(own);
	}
	SIFT_HOST_CATCH();
	return status;
}

SiftStatus
f2e_bulk_validate(Relation rel, Oid origin, Oid trigger, bool track, bool *replaced,
				  SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		sift_f2_trace_step(1, 0);
		SIFT_TEST_GATE(sift_test_build_gate, 20);
		if (sift_f2_scoped(rel))
		{
			Relation heap = table_open(rel->rd_index->indrelid, AccessShareLock);
			SIFT_SCOPE_NOTE_VALIDATED();
			wr_log_older_snaps("scope journal validation");
			sift_scope_journals_validate();
			SIFT_F2_GATE(SIFT_TEST_PHASE_COL_FILL);
			sift_f2_progress_scopes(heap, rel);
			*replaced = sift_f2_scope_validate(heap, rel);
			sift_f2_progress_scopes_done(heap, rel);
			table_close(heap, NoLock);
		}
		wr_log_older_snaps("validation");
		if (track && OidIsValid(origin) && OidIsValid(trigger))
			sift_col_hear_defer_swap(origin, rel);
	}
	SIFT_HOST_CATCH();
	return status;
}

SiftStatus
f2e_bulk_release(Relation rel, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		sift_horizon_vacuum_read_end(rel);
	}
	SIFT_HOST_CATCH();
	return status;
}

SiftStatus
f2e_bulk_end(Relation rel, Relation heap, SiftErrCtx *ctx, SiftF2Trace *trace, bool replaced,
			 bool custom, bool progress, bool success, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		if (success && replaced)
		{
			sift_f2_tail_relocate(rel, sift_f2_store_open(rel),
								  sift_standby_safe_horizon(rel, false),
								  sift_f2_hot_cut(sift_f2_rel(rel)));
			sift_f2_request_tail_if_due(rel);
		}
		sift_f2_trace_end(trace);
		pfree(trace);
		if (success && custom)
			sift_concurrent_validation_arm(heap);
		if (success && !progress)
			SIFT_F2_GATE(SIFT_F2_GATE_VACUUM_BULK_SETTLED);
	}
	SIFT_HOST_CATCH();
	sift_errctx_pop(ctx);
	pfree(ctx);
	return status;
}
