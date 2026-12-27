#include "postgres.h"
#include "postgres/pg_storage.h"
#include "datatype/timestamp.h"
#include "utils/timestamp.h"
#include "table/f2/ffi.h"
#include "core/pg.h"
#include "core/store/ops.h"
#include "access/parallel.h"
#include "access/relation.h"
#include "access/table.h"
#include "access/xact.h"
#include "commands/progress.h"
#include "commands/vacuum.h"
#include "common/hashfn.h"
#include "fmgr.h"
#include "nodes/value.h"
#include "pgstat.h"
#include "postmaster/autovacuum.h"
#include "storage/buffile.h"
#include "storage/condition_variable.h"
#include "storage/fd.h"
#include "storage/lmgr.h"
#include "storage/proc.h"
#include "storage/sharedfileset.h"
#include "utils/inval.h"
#include "utils/resowner.h"
#include "utils/snapmgr.h"
#include "utils/wait_event.h"
#include "col/ffi.h"
#include "col/f2/journal.h"
#include "col/granule/filter.h"
#include "col/f2/f2.h"
#include "col/f2/ffi.h"
#include "col/f2/cube/int.h"
#include "col/skip/skip.h"
#include "col/f2/tier/ffi.h"
#include "col/f2/part/ffi.h"
#include "core/ffi.h"
#include "core/f2/ffi.h"
#include "core/limits.h"
#include "core/runtime.h"
#include "core/scan_types.h"
#include "core/sift.h"
#include "postgres/ffi.h"
#include "miscadmin.h"
#include "storage/bufmgr.h"
#include "utils/memutils.h"
#include "utils/rel.h"
#include "col/f2/preagg/ffi.h"
#include "col/f2/meta.h"
#include "core/cachebudget.h"
#include "core/f2/meta.h"
#include "core/maint/ffi.h"

#define CIC_SNAPSHOT_LOG_MS 5000
#define SIFT_TID_BATCH_GRANULES 1024
#ifdef SIFT_TESTING
#define PROBE_IO_STREAM_ON sift_test_io_read_stream
#else
#define PROBE_IO_STREAM_ON true
#endif
typedef struct HpStreamState {
	const SiftProbeEntry *entries;
	int n, pos;
} HpStreamState;

extern uint32 sift_f2s3_hp_stream_next_rs(const SiftProbeEntry *e, int n, int *pos, int *s,
										  int *cnt);
extern int sift_f2s3_hp_same_tid_end_rs(const SiftProbeEntry *e, int i, int end);
void sift_hot_walk_begin(SiftHotWalk *w, Page page, OffsetNumber root) {
	*w = (SiftHotWalk){.page = page, .next = root, .prior = InvalidTransactionId};
}
HeapTupleHeader sift_hot_walk_next(SiftHotWalk *w) {
	ItemId lp = NULL;
	HeapTupleHeader tuple;
	if (w->next && w->next <= PageGetMaxOffsetNumber(w->page))
		lp = PageGetItemId(w->page, w->next);
	if (lp && !w->hops && ItemIdIsRedirected(lp)) {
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
	if (HeapTupleHeaderIsHotUpdated(tuple)) {
		w->next = ItemPointerGetOffsetNumber(&tuple->t_ctid);
		w->prior = HeapTupleHeaderGetUpdateXid(tuple);
	}

	return tuple;
}
static BlockNumber hp_stream_next(ReadStream *s pg_attribute_unused(), void *cd, void *pbd) {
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
	while (gone && (t = sift_hot_walk_next(&w))) {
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
	for (int i = 0; i < nv; i++) {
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
	SIFT_LEAF_TRY(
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
		if (skip_visible) {
			if (!*sift_table_out) {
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
	); }

void sift_f2s3_hp_end(SiftVmDirtySet *vm_ptr, Tuplesortstate *ordered, uint64 vm_pages_start, uint64 heap_pages, uint64 batches, Size freed_extra, uint64 *vm_pages_out) {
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
	if (vm_ptr) {
		freed_extra += ((Size) vm_ptr->nheap_blocks + 7) / 8;
		sift_vm_dirty_free(vm_ptr);
		pfree(vm_ptr);
	}
	if (ordered)
		tuplesort_end(ordered);
	sift_mem_release_os(freed_extra);
}
SiftStatus sift_f2s3_hp_tuplesort_put_try(Tuplesortstate *ordered, int64 val, SiftErrBuf *err) { SIFT_LEAF_TRY(tuplesort_putdatum(ordered, Int64GetDatum(val), false)); }
SiftStatus sift_f2s3_hp_tuplesort_sort_try(Tuplesortstate *ordered, SiftErrBuf *err) { SIFT_LEAF_TRY(tuplesort_performsort(ordered)); }
SiftStatus sift_f2s3_hp_tuplesort_reset_try(Tuplesortstate *ordered, SiftErrBuf *err) { SIFT_LEAF_TRY(tuplesort_reset(ordered)); }
SiftStatus sift_f2s3_hp_tuplesort_next_try(Tuplesortstate *ordered, bool *has_out, int64 *val_out, SiftErrBuf *err) { SIFT_LEAF_TRY(
		Datum value;
		bool isnull;
		*has_out = tuplesort_getdatum(ordered, true, false, &value, &isnull, NULL);
		*val_out = *has_out ? DatumGetInt64(value) : 0;
	); }

SiftStatus sift_f2s3_hp_vm_check_try(Relation heap, BlockNumber blk, Buffer *vm_buf_inout, bool *visible_out, SiftErrBuf *err) { SIFT_LEAF_TRY(
		*visible_out =
			(visibilitymap_get_status(heap, blk, vm_buf_inout) & SIFT_VALIDATION_VM_FLAG) != 0;
	); }

void sift_f2s3_hp_release_buf(Buffer buf) {
	if (BufferIsValid(buf))
		ReleaseBuffer(buf);
}
typedef struct RowEnds {
	TransactionId xmin;
	TransactionId xmax;
	CommandId cmin;
	CommandId cmax;
} RowEnds;
static bool probe_row_ends(Relation heap, uint64 tid, RowEnds *ends) { return sift_tbl_ops(heap)->row_ends(heap, tid, &ends->xmin, &ends->cmin, &ends->xmax, &ends->cmax); }
SiftStatus sift_f2s3_hp_ended_try(Relation heap, uint64 tid, TransactionId *xmin_out, CommandId *cmin_out, SiftPendDelRec *del_out, bool *ended_out, SiftErrBuf *err) { SIFT_LEAF_TRY(
		RowEnds ends = {0};
		bool found = probe_row_ends(heap, tid, &ends);

		*ended_out = found && TransactionIdIsNormal(ends.xmax) && !TransactionIdDidAbort(ends.xmax);
		if (*ended_out) {
			*xmin_out = ends.xmin;
			*cmin_out = TransactionIdIsCurrentTransactionId(ends.xmin) ? ends.cmin : 0;
			*del_out = (SiftPendDelRec){
				tid, ends.xmax, TransactionIdIsCurrentTransactionId(ends.xmax) ? ends.cmax : 0};
		}
	); }

SiftStatus sift_f2s3_hp_row_gone_try(Relation heap, TransactionId oldest, uint64 tid, SiftPendDelRec *rec_out, bool *gone_out, SiftErrBuf *err) { SIFT_LEAF_TRY(
		RowEnds ends = {0};
		bool found = probe_row_ends(heap, tid, &ends);

		*gone_out = found && TransactionIdIsValid(ends.xmax) &&
					!TransactionIdIsInProgress(ends.xmax) && !TransactionIdDidAbort(ends.xmax) &&
					!(TransactionIdIsCurrentTransactionId(ends.xmax) &&
					  ends.cmax >= GetCurrentCommandId(false));
		if (*gone_out) {
			bool keep = TransactionIdIsNormal(ends.xmax) &&
						!TransactionIdIsCurrentTransactionId(ends.xmax) &&
						!TransactionIdPrecedes(ends.xmax, oldest);
			*rec_out = (SiftPendDelRec){tid, keep ? ends.xmax : InvalidTransactionId, 0};
		}
	); }

SiftStatus sift_f2s3_hp_build_gate_21_try(SiftErrBuf *err) { SIFT_LEAF_TRY(SIFT_TEST_GATE(sift_test_build_gate, 21)); }
SiftStatus sift_f2s3_hp_apply_batch_try(SiftHeapProbeDeadBatch apply, void *arg, const SiftProbeDeadHit *hits, int nhits, SiftErrBuf *err) { SIFT_LEAF_TRY(apply(arg, hits, nhits)); }
SiftStatus sift_f2s3_wr_aminsert_try(Relation index, Datum *values, bool *isnull, ItemPointer heap_tid, Relation heap, IndexUniqueCheck check_unique, bool index_unchanged, IndexInfo *index_info, bool *ret_out, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		SiftStageBy by = sift_stage_by(GetCurrentTransactionId(), GetCurrentCommandId(true));
		if (check_unique != UNIQUE_CHECK_EXISTING)
			sift_f2_journal_added(index, heap, values, isnull, heap_tid);
		by.unchanged = index_unchanged &&
					   !(heap->trigdesc && heap->trigdesc->trig_update_before_row) &&
					   index_info->ii_Predicate == NIL;
		if (check_unique != UNIQUE_CHECK_NO) {
			if (by.unchanged)
				sift_f2_track_note_unchanged(index, heap_tid);
			*ret_out = sift_f2_unique_insert(index, heap, values, isnull, heap_tid, check_unique,
											 index_info);
		}
		else {
			by.provisional = index_info->ii_CheckedUnchanged && sift_col_track_on(index);
			sift_f2_stage_row(index, values, isnull, heap_tid, by);
			*ret_out = false;
		}
	); }

uint64 sift_f2s3_wr_overlay_rows(uint64 part_rows) { return sift_f2s_overlay_rows(part_rows); }
SiftStatus sift_f2s3_wr_amvacuumcleanup_try(IndexVacuumInfo *info, IndexBulkDeleteResult *stats, IndexBulkDeleteResult **res_out, SiftErrBuf *err) {
	SIFT_LEAF_TRY(*res_out = sift_f2_vacuum_run(info, stats, SIFT_F2_VACUUM_CLEANUP));
}

typedef void (*ProbeRecord)(void *, uint32, uint32, SiftPendDelRec);
SiftStatus f2e_probe_open(Relation heap, HpStreamState *state, Buffer boundary, ReadStream **stream, BufferAccessStrategy *strategy, int *carried, SiftErrBuf *err) { SIFT_LEAF_TRY(
		if (BufferIsValid(boundary)) {
			hp_stream_next(NULL, state, NULL);
			*carried = state->pos;
		}
		if (state->pos < state->n) {
			*strategy = GetAccessStrategy(BAS_BULKREAD);
			if (*strategy && PROBE_IO_STREAM_ON)
				*stream = read_stream_begin_relation(
					READ_STREAM_MAINTENANCE | SIFT_READ_STREAM_BATCHING, *strategy, heap,
					MAIN_FORKNUM, hp_stream_next, state, 2 * sizeof(int));
		}
	); }

void f2e_probe_close(ReadStream *stream, BufferAccessStrategy strategy) {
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
	SIFT_LEAF_TRY(
		Buffer buf = InvalidBuffer;
		int span[2] = {0};
		CHECK_FOR_INTERRUPTS();
		*retained = boundary;
		*remaining = 0;
		if (carried) {
			buf = boundary;
			span[1] = carried;
			*retained = InvalidBuffer;
		}
		else if (stream) {
			void *data = NULL;
			buf = read_stream_next_buffer(stream, &data);
			if (BufferIsValid(buf))
				memcpy(span, data, sizeof(span));
		}
		else {
			BlockNumber blk = hp_stream_next(NULL, state, span);
			if (BlockNumberIsValid(blk))
				buf = ReadBufferExtended(heap, MAIN_FORKNUM, blk, RBM_NORMAL, strategy);
		}
		*found = BufferIsValid(buf);
		if (*found) {
			int end = span[0] + span[1];
			*pages = !carried;
			LockBuffer(buf, BUFFER_LOCK_SHARE);
			for (int i = span[0], nx; i < end; i = nx) {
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
	); }

SiftStatus
f2e_vac_prepare(Relation rel, Relation heap, IndexBulkDeleteCallback callback, void *arg,
				bool validate, bool probe, SiftPartSpec **spec, MemoryContext *part_cx,
				MemoryContext *p_cx, SiftVmDirtySet **vm_ptr, Size *dead_max,
				uint32 *batch_granules, bool *sparse, uint64 **tids, int *ntids, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		SiftVmDirtySet *vm = palloc0(sizeof(*vm));
		vm->all_dirty = true;
		if (validate) {
			SIFT_F2_GATE(SIFT_F2_GATE_CIC_PROBE);
			pgstat_progress_update_param(PROGRESS_CREATEIDX_TUPLES_DONE, 0);
		}
		if (!probe) {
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
	); }

SiftStatus f2e_vac_remap(Relation rel, const SiftPartitionEntry *entry, uint64 version, SiftCdRemapMap **remap, SiftErrBuf *err) { SIFT_LEAF_TRY(*remap = sift_cdi_remap_load(rel, entry, NULL, version)); }

SiftStatus
f2e_vac_dead(IndexBulkDeleteCallback callback, void *arg, const uint64 *tids, uint8 *dead, Size n,
			 SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		for (Size i = 0; i < n; i++) {
			ItemPointerData ip;
			sift_f2_tid_set(&ip, tids[i]);
			dead[i] = callback(&ip, arg);
		}
	); }

SiftStatus
f2e_vac_sparse(Relation rel, const SiftPartitionEntry *entry, const SiftPartDesc *desc,
			   const SiftCdRemapMap *remap, const uint64 *tids, int n, SiftSparseRecordFn record,
			   void *arg, SiftPart **part, SiftGranuleDesc **dir, const SiftDvMask **masks,
			   SiftErrBuf *err)
{
	SIFT_LEAF_TRY(sift_vac_sparse_remaps(rel, entry, desc, remap, tids, n, part, dir, masks, record, arg));
}
void f2e_vac_release(MemoryContext part, MemoryContext partition, SiftVmDirtySet *vm, uint64 *tids, Size bytes) {
	if (tids)
		pfree(tids);
	if (part)
		MemoryContextDelete(part);
	if (partition)
		MemoryContextDelete(partition);
	sift_mem_release_os(bytes);
	if (vm) {
		sift_vm_dirty_free(vm);
		pfree(vm);
	}
}
void f2e_vac_progress(uint64 scanned) { pgstat_progress_update_param(PROGRESS_CREATEIDX_TUPLES_DONE, scanned); }

SiftStatus
f2e_vac_hash(Relation rel, SiftPart *part, const SiftPartDesc *desc, const SiftGranuleDesc *dir,
			 const SiftDvMask *masks, const SiftCdRemapMap *remap, const uint64 *tids, int first,
			 int end, SiftSparseRecordFn record, void *arg, bool probe, bool sparse, bool *used,
			 uint64 *probes, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		if (!probe)
			part->io_mode = SIFT_IOS_MAINT_SEQ;
		*used = sparse && !part->remote;
		if (*used)
			sift_vac_sparse_probe_hash(rel, part, desc, dir, masks, remap, tids + first,
									   end - first, record, arg, probes);
	); }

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
SiftStatus f2e_bulk_witness(Relation rel, Relation heap, bool *hearing, bool *valid, Oid *trigger, TransactionId *witness, SiftErrBuf *err) {
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		List *own = sift_col_hear_find(rel, true);
		Hear h[2];
		sift_col_hear_read(RelationGetRelid(heap), rel, own, h);
		*hearing = !sift_col_track_deaf(heap);
		*valid = h[0].ok && h[1].ok && h[0].witness == h[1].witness;
		if (*valid) {
			*trigger = ((HearTrig *) linitial(own))->oid;
			*witness = h[0].witness;
		}
		list_free_deep(own);
	}
	SIFT_HOST_CATCH();
	return status;
}
SiftStatus f2e_bulk_validate(Relation rel, bool *replaced, SiftErrBuf *err) { SIFT_LEAF_TRY(
		sift_f2_trace_step(1, 0);
		SIFT_TEST_GATE(sift_test_build_gate, 20);
		if (sift_f2_scoped(rel)) {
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
	); }

SiftStatus f2e_bulk_release(Relation rel, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_horizon_vacuum_read_end(rel)); }
SiftStatus f2e_bulk_end(Relation rel, Relation heap, SiftErrCtx *ctx, SiftF2Trace *trace, bool replaced, bool custom, bool progress, bool success, SiftErrBuf *err) {
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		if (success && replaced) {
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

static inline void sift_scope_spill_init(SiftScopeSpill *s, BufFile *file, MemoryContext mcxt, const char *name) {
	sift_scope_spill_init_blk(s, file, mcxt, name, sift_limit(scope_spill_blk, SIFT_SCOPE_SPILL_BLK),
							  SIFT_SCOPE_SPILL_SLOTS_DEFAULT);
}

#define PG_LEAF(signature, ...) \
    extern signature; signature { SiftStatus status; SIFT_HOST_TRY(error, status) { __VA_ARGS__ } SIFT_HOST_CATCH(); return status; }

PG_LEAF(SiftStatus sift_f2s_pg_call_added_cube(int64 i0, void *p0, void *p1, void *p2, void *p3, uint64 *out_u1,
											   SiftErrBuf *error),
		bool (*fn)(void *, int64, SiftScopeSpan, SiftScopeCubeAcc *);
		memcpy(&fn, &p0, sizeof(fn));
		(*out_u1) = fn(p1, i0, *(const SiftScopeSpan *) p2, (SiftScopeCubeAcc *) p3);)
PG_LEAF(SiftStatus sift_f2s_pg_owns(int64 i0, int64 i1, void *p0, uint64 *out_u1, SiftErrBuf *error), (*out_u1) = ((SiftF2Scope *) p0)->entity.owns(((SiftF2Scope *) p0)->entity.arg, i0, i1);)
PG_LEAF(SiftStatus sift_f2s_pg_alloc_set_context_create_internal(void *p0, void *p1, uint64 u1, void **out_p2,
																 SiftErrBuf *error),
		(*out_p2) = (u1 != 0 ? AllocSetContextCreateInternal((MemoryContext) p0, (const char *) p1,
															 ALLOCSET_SMALL_SIZES)
							 : sift_mem_allocset_create((MemoryContext) p0, (const char *) p1));)
PG_LEAF(SiftStatus sift_f2s_pg_mem_allocset_exact_create(void *p0, void *p1, void **out_p2, SiftErrBuf *error), (*out_p2) = sift_mem_allocset_exact_create((MemoryContext) p0, (const char *) p1);)
PG_LEAF(SiftStatus sift_f2s_pg_cache_create_context_in(void *p0, void **out_p2, SiftErrBuf *error), (*out_p2) = sift_cache_create_context_in(CurrentMemoryContext, (const char *) p0);)
PG_LEAF(SiftStatus sift_f2s_pg_mem_delete_release(void *p0, SiftErrBuf *error), sift_mem_delete_release((MemoryContext) p0);)
PG_LEAF(SiftStatus sift_f2s_pg_memory_context_delete(void *p0, SiftErrBuf *error), MemoryContextDelete((MemoryContext) p0);)
PG_LEAF(SiftStatus sift_f2s_pg_memory_context_reset(void *p0, SiftErrBuf *error), MemoryContextReset((MemoryContext) p0);)
PG_LEAF(SiftStatus sift_f2s_pg_memory_context_alloc_huge(uint64 u1, uint64 u2, void **out_p0, SiftErrBuf *error),
		void *p = sift_pg_resize_huge(CurrentMemoryContext, NULL, (Size) u1);
		if (u2 != 0)
			memset(p, 0, (Size) u1);
		(*out_p0) = p;)
PG_LEAF(SiftStatus sift_f2s_pg_repalloc_huge(void *p0, uint64 u1, void **out_p0, SiftErrBuf *error), (*out_p0) = sift_pg_resize_huge(CurrentMemoryContext, p0, (Size) u1);)
PG_LEAF(SiftStatus sift_f2s_pg_mem_alloc(void *p0, void *p1, uint64 u1, void **out_p2, SiftErrBuf *error),
		(*out_p2) = p0 != NULL ? sift_mem_alloc((SiftMemTracker *) p0, (MemoryContext) p1, (Size) u1)
							   : MemoryContextAlloc((MemoryContext) p1, (Size) u1);)
PG_LEAF(SiftStatus sift_f2s_pg_mem_init(int64 i0, void *p0, void *p1, SiftErrBuf *error), sift_mem_init((SiftMemTracker *) p0, (const char *) p1, CurrentMemoryContext, true, SIFT_BUDGET_MAINT_MEM, 1, (int) i0);)
PG_LEAF(SiftStatus sift_f2s_pg_mem_init_sub(void *p0, void *p1, void *p2, uint64 u1, SiftErrBuf *error), sift_mem_init_sub((SiftMemTracker *) p0, (const char *) p1, (MemoryContext) p2, false, (Size) u1);)
PG_LEAF(SiftStatus sift_f2s_pg_mem_used_fuse_par_merge_worker(void *p0, uint64 *out_u1, SiftErrBuf *error), (*out_u1) = (uint64) sift_mem_used((SiftMemTracker *) p0);)
PG_LEAF(SiftStatus sift_f2s_pg_mem_end(void *p0, SiftErrBuf *error), sift_mem_end((SiftMemTracker *) p0);)
PG_LEAF(SiftStatus sift_f2s_pg_init_string_info(void *p0, SiftErrBuf *error), initStringInfo((StringInfo) p0);)
PG_LEAF(SiftStatus sift_f2s_pg_explain_property_uinteger(void *p0, void *p1, uint64 u1, SiftErrBuf *error), ExplainPropertyUInteger((const char *) p1, NULL, u1, (ExplainState *) p0);)
PG_LEAF(SiftStatus sift_f2s_pg_explain_property_text(void *p0, void *p1, void *p2, SiftErrBuf *error), ExplainPropertyText((const char *) p1, (const char *) p2, (ExplainState *) p0);)
PG_LEAF(SiftStatus sift_f2s_pg_explain_open_group(void *p0, void *p1, SiftErrBuf *error), ExplainOpenGroup((const char *) p1, (const char *) p1, true, (ExplainState *) p0);)
PG_LEAF(SiftStatus sift_f2s_pg_explain_close_group(void *p0, void *p1, SiftErrBuf *error), ExplainCloseGroup((const char *) p1, (const char *) p1, true, (ExplainState *) p0);)
PG_LEAF(SiftStatus sift_f2s_pg_spool_new_file(void *p0, void *p1, void **out_p3, SiftErrBuf *error),
		MemoryContext old = p0 != NULL ? MemoryContextSwitchTo((MemoryContext) p0) : NULL;
		(*out_p3) = BufFileCreateTemp(false);
		if (old != NULL)
			MemoryContextSwitchTo(old);
		if (p1 != NULL)(void) sift_mem_used((SiftMemTracker *) p1);)
PG_LEAF(SiftStatus sift_f2s_pg_fs_create(void *p0, void *p1, void *p2, uint64 u1, void **out_p3, SiftErrBuf *error),
		MemoryContext old = p0 != NULL ? MemoryContextSwitchTo((MemoryContext) p0) : NULL;
		FileSet *fs = u1 != 0 ? &((SharedFileSet *) p1)->fs : (FileSet *) p1;
		(*out_p3) = BufFileCreateFileSet(fs, (const char *) p2);
		if (old != NULL) MemoryContextSwitchTo(old);)
PG_LEAF(SiftStatus sift_f2s_pg_fs_open(void *p0, void *p1, void *p2, uint64 u1, void **out_p3, SiftErrBuf *error),
		MemoryContext old = p0 != NULL ? MemoryContextSwitchTo((MemoryContext) p0) : NULL;
		FileSet *fs = u1 != 0 ? &((SharedFileSet *) p1)->fs : (FileSet *) p1;
		(*out_p3) = BufFileOpenFileSet(fs, (const char *) p2, O_RDONLY, false);
		if (old != NULL) MemoryContextSwitchTo(old);)
PG_LEAF(SiftStatus sift_f2s_pg_buffile_write(void *p0, void *p1, uint64 u1, SiftErrBuf *error), BufFileWrite((BufFile *) p0, p1, (Size) u1);)
PG_LEAF(SiftStatus sift_f2s_pg_buf_file_read_exact(void *p0, void *p1, uint64 u1, SiftErrBuf *error), BufFileReadExact((BufFile *) p0, p1, (Size) u1);)
PG_LEAF(SiftStatus sift_f2s_pg_buf_file_export_file_set(void *p0, uint64 u1, SiftErrBuf *error),
		BufFile *volatile p = *(BufFile **) p0;
		if (u1 == 2 && p != NULL)
			BufFileExportFileSet(p);
			if (u1 == 1)
			sift_buffile_close_unwind(&p);
		else if (p != NULL || u1 == 0)
			sift_buffile_close(&p);
		*(BufFile **) p0 = p;)
PG_LEAF(SiftStatus sift_f2s_pg_file_set_create(void *p0, void *p1, int64 *out_i0, SiftErrBuf *error), (*out_i0) = FileSetCreate((FileSet *) p0, (const char *) p1);)
PG_LEAF(SiftStatus sift_f2s_pg_file_set_open(void *p0, void *p1, int64 *out_i0, SiftErrBuf *error), (*out_i0) = FileSetOpen((FileSet *) p0, (const char *) p1, O_RDONLY);)
PG_LEAF(SiftStatus sift_f2s_pg_check_for_interrupts(int64 i0, int64 i1, void *p0, uint64 u1, uint64 u3,
													SiftErrBuf *error),
		CHECK_FOR_INTERRUPTS();
		if (u3 != 0 ? (FileWrite((File) i0, p0, (Size) u1, (off_t) i1, WAIT_EVENT_BUFFILE_WRITE) != (int) u1)
					: (FileRead((File) i0, p0, (Size) u1, (off_t) i1, WAIT_EVENT_BUFFILE_READ) != (int) u1))
			ereport(ERROR, (errcode(ERRCODE_IO_ERROR), errmsg(u3 != 0 ? "could not write scope pair page: %m"
																	  : "could not read scope pair page: %m")));)
PG_LEAF(SiftStatus sift_f2s_pg_scope_spill_init(void *p0, void *p1, void *p2, SiftErrBuf *error),
		SiftScopeSpill *w = (SiftScopeSpill *) p0;
		sift_scope_spill_init(w, (BufFile *) p1, (MemoryContext) p2, "scope summary");)
PG_LEAF(SiftStatus sift_f2s_pg_scope_spill_append(void *p0, void *p1, uint64 u1, SiftErrBuf *error),
		SiftScopeSpill *w = (SiftScopeSpill *) p0;
		sift_scope_spill_append(w, p1, u1);)
PG_LEAF(SiftStatus sift_f2s_pg_scope_spill_seal(void *p0, SiftErrBuf *error),
		SiftScopeSpill *w = (SiftScopeSpill *) p0;
		sift_scope_spill_seal(w);)
PG_LEAF(SiftStatus sift_f2s_pg_scope_spill_seek(void *p0, uint64 u1, SiftErrBuf *error),
		SiftScopeSpill *w = (SiftScopeSpill *) p0;
		sift_scope_spill_seek(w, u1);)
PG_LEAF(SiftStatus sift_f2s_pg_scope_spill_position(void *p0, void *p1, uint64 u1, SiftErrBuf *error),
		SiftScopeSpill *w = (SiftScopeSpill *) p0;
		sift_scope_spill_position(w, (BufFile *) p1, u1);)
PG_LEAF(SiftStatus sift_f2s_pg_scope_spill_read(void *p0, void *p1, uint64 u1, uint64 u2, SiftErrBuf *error),
		SiftScopeSpill *w = (SiftScopeSpill *) p0;
		sift_scope_spill_read(w, u1, u2, p1);)
PG_LEAF(SiftStatus sift_f2s_pg_scope_spill_free(void *p0, SiftErrBuf *error),
		SiftScopeSpill *w = (SiftScopeSpill *) p0;
		sift_scope_spill_free(w);)
PG_LEAF(SiftStatus sift_f2s_pg_colz_require(int64 i0, void *p0, SiftErrBuf *error), sift_colz_require((int) i0, (const char *) p0);)
PG_LEAF(SiftStatus sift_f2s_pg_opt_stream_verify_v2(void *p0, void *p1, uint64 u1, uint64 *out_u2, SiftErrBuf *error), (*out_u2) = sift_opt_stream_verify_v2((const SiftScopeSection *) p0, (const SiftScopeSection *) p1, (uint32) u1);)
PG_LEAF(SiftStatus sift_f2s_pg_spool_write(void *p0, void *p1, uint64 u1, SiftErrBuf *error), sift_spool_write((SiftSpool *) p0, p1, (Size) u1);)
PG_LEAF(SiftStatus sift_f2s_pg_spool_rewind(void *p0, SiftErrBuf *error), sift_spool_rewind((SiftSpool *) p0);)
PG_LEAF(SiftStatus sift_f2s_pg_spool_read(void *p0, void *p1, uint64 u1, SiftErrBuf *error), sift_spool_read((SiftSpool *) p0, p1, (Size) u1);)
PG_LEAF(SiftStatus sift_f2s_pg_spool_budget(uint64 u1, void **out_p0, SiftErrBuf *error), (*out_p0) = sift_spool_budget((Size) u1);)
PG_LEAF(SiftStatus sift_f2s_pg_spool_close(void *p0, SiftErrBuf *error), sift_spool_close((SiftSpool *) p0);)
PG_LEAF(
	SiftStatus sift_f2s_pg_xid_to_fxid(int64 i0, void *p0, void *p1, void *p2, void *p3, void *p4, uint64 u1,
									   uint64 u2, uint64 u3, uint64 u4, uint64 u5, SiftErrBuf *error),
	Relation rel = (Relation) p0;
	SiftSecFill fill;
	SiftSecInput sec = {.tag = (uint16) u2, .flags = (uint16) u3, .data = p1, .len = u4, .fill_arg = p3};
	SiftPartIn in = {.part_gen = u1,
					 .granule_rows = SIFT_GRANULE_ROWS,
					 .inline_extent_cap = -1,
					 .min_xid = sift_xid_to_fxid(FrozenTransactionId),
					 .max_xid = sift_xid_to_fxid(FrozenTransactionId),
					 .bulk_tail = u5 != 0};
	if (i0 < 0) {
		memcpy(&fill, &p2, sizeof(fill));
		sec.fill = fill;
		in.sections = &sec;
		in.nsections = 1;
		*(SiftPartDesc *) p4 = sift_part_write(rel, &in);
	} else {
		BufferAccessStrategy ring = GetAccessStrategy(BAS_BULKWRITE), prev = sift_maint_ring;
		SiftPartDesc d = {0};
		in.flags = SIFT_PART_FLAG_SCOPE;
		in.nrows = (uint32) u2;
		in.sections = (const SiftSecInput *) p1;
		in.nsections = (int) i0;
		sift_maint_ring = ring;
		PG_TRY();
		{
			d = sift_part_write(rel, &in);
		}
		PG_CATCH();
		{
			sift_maint_ring = prev;
			FreeAccessStrategy(ring);
			sift_fsm_note_orphans(&rel->rd_locator);
			PG_RE_THROW();
		}
		PG_END_TRY();
		sift_maint_ring = prev;
		FreeAccessStrategy(ring);
		*(SiftPartDesc *) p2 = d;
	})
PG_LEAF(SiftStatus sift_f2s_pg_part_set_read_page_w5a_part_set_read_page(void *p0, void *p1, uint64 u1, uint64 u2,
																		 void **out_p1, uint64 *out_u2,
																		 SiftErrBuf *error),
		*out_u2 = u2;
		*out_p1 = p1;
		SiftPart *part = (SiftPart *) p0;
		if (u1 != 0)(((*out_p1) = part->read_page), ((*out_u2) = part->read_page_mask),
					 sift_part_set_read_page(part, palloc0(sizeof(*part->read_page)), 0));
		else sift_part_set_read_page(part, (SiftPartReadPage *) (*out_p1), (uint8) (*out_u2));)
PG_LEAF(SiftStatus sift_f2s_pg_manifest_new_gen(void *p0, uint64 u1, uint64 *out_u2, SiftErrBuf *error), (*out_u2) = sift_manifest_new_gen((Relation) p0, u1);)
PG_LEAF(SiftStatus sift_f2s_pg_manifest_read_parts(void *p0, void *p1, int64 *out_i0, void **out_p2,
												   SiftErrBuf *error),
		int np = 0;
		(*out_p2) = sift_manifest_read_parts((Relation) p0, (const SiftPartitionEntry *) p1, &np);
		(*out_i0) = np;)
PG_LEAF(SiftStatus sift_f2s_pg_manifest_read_range(void *p0, void *p1, SiftErrBuf *error), *(SiftManifestRead *) p1 = sift_manifest_read_range((Relation) p0, NULL, NULL);)
PG_LEAF(SiftStatus sift_f2s_pg_tail_write_preferred(int64 i0, void *p0, void *p1, void *p2, void *p3,
													SiftErrBuf *error),
		void (*cb)(void *);
		memcpy(&cb, &p2, sizeof(cb));
		sift_tail_write_preferred((Relation) p0, (const SiftExtent *) p1, (int) i0, cb, p3);)
PG_LEAF(SiftStatus sift_f2s_pg_horizon_u64(void *p0, uint64 *out_u1, SiftErrBuf *error), (*out_u1) = U64FromFullTransactionId(sift_horizon((Relation) p0));)
PG_LEAF(SiftStatus sift_f2s_pg_horizon_vacuum_read_begin(void *p0, SiftErrBuf *error), sift_horizon_vacuum_read_begin((Relation) p0);)
PG_LEAF(SiftStatus sift_f2s_pg_xact_touch_bridge_pin_rel(void *p0, uint64 *out_u1, uint64 *out_u2,
														 SiftErrBuf *error),
		Relation rel = (Relation) p0;
		sift_xact_touch();
		sift_horizon_vacuum_read_pin(rel);
		memcpy(&(*out_u1), &rel->rd_lockInfo.lockRelId, sizeof(LockRelId));
		(*out_u2) = GetCurrentSubTransactionId();)
PG_LEAF(SiftStatus sift_f2s_pg_horizon_read_guard(void *p0, uint64 *out_u1, SiftErrBuf *error), (*out_u1) = sift_horizon_read_guard((Relation) p0);)
PG_LEAF(SiftStatus sift_f2s_pg_vacuum_delay_point(SiftErrBuf *error), sift_vacuum_delay_point();)
PG_LEAF(SiftStatus sift_f2s_pg_f2_pace_pay(SiftErrBuf *error), sift_f2_pace_pay();)

/*
 * host_pg/f2_pg_prims.c - Canonical thin PostgreSQL leaf primitives shared by
 * Format 2 Rust orchestration modules (storage, compact, vacuum, tier, store,
 * scan, journal, tail, cache, check, root, and SIFT_TESTING SQL harnesses).
 *
 * Strictly thin SIFT_HOST_TRY wrappers around PG/manifest/lock/horizon leaf
 * APIs: zero domain logic, zero orchestration loops, zero state machines.
 */



SiftStatus sift_f2_pg_ledger_has_src_try(const SiftDerivedLedger *prev, uint64 src_gen,
										 bool *has_out, SiftErrBuf *err);
SiftStatus sift_f2_pg_u64set_add_try(SiftU64Set *set, uint64 val, SiftErrBuf *err);
SiftStatus sift_f2_pg_xform_read_root_try(Relation rel, SiftTransformRootView *rv_out,
										  bool *ok_out, SiftErrBuf *err);
void sift_f2_pg_xform_root_free(SiftTransformRootView *rv);
void sift_f2_pg_xform_visit(int tag);

SiftStatus sift_f2_pg_mf_read_parts_try(Relation rel, const SiftPartitionEntry *e,
										SiftPartDesc **out, int *np_out, SiftErrBuf *err);
SiftStatus sift_f2_pg_mf_read_range_try(Relation rel, const uint8 *lo, const uint8 *hi,
										SiftManifestRead *out, SiftErrBuf *err);
SiftStatus sift_f2_pg_mf_commit_update_try(Relation rel, uint64 part_id, const uint8 *key_lo,
										   const SiftPartDesc *update, const SiftPartDesc *expect,
										   int nupdate, const SiftExtent *release, int nrelease,
										   SiftErrBuf *err);
SiftStatus sift_f2_pg_horizon_vac_begin_try(Relation rel, SiftErrBuf *err);
SiftStatus sift_f2_pg_vac_delay_point_try(SiftErrBuf *err);
SiftStatus sift_f2_pg_meta_manifest_version_try(Relation rel, uint64 *ver_out, SiftErrBuf *err);
bool sift_f2_pg_maint_step_budget_spent(void);
SiftStatus sift_f2_pg_check_interrupts_try(SiftErrBuf *err);

SiftStatus sift_f2_pg_mf_read_parts_try(Relation rel, const SiftPartitionEntry *e, SiftPartDesc **out, int *np_out, SiftErrBuf *err) {
	SiftStatus	st;

	*out = NULL;
	*np_out = 0;
	SIFT_HOST_TRY(err, st)
	{
		*out = sift_manifest_read_parts(rel, e, np_out);
	}
	SIFT_HOST_CATCH();
	return st;
}
SiftStatus sift_f2_pg_mf_read_range_try(Relation rel, const uint8 *lo, const uint8 *hi, SiftManifestRead *out, SiftErrBuf *err) {
	SiftStatus	st;

	memset(out, 0, sizeof(*out));
	SIFT_HOST_TRY(err, st)
	{
		*out = sift_manifest_read_range(rel, lo, hi);
	}
	SIFT_HOST_CATCH();
	return st;
}
SiftStatus sift_f2_pg_mf_commit_update_try(Relation rel, uint64 part_id, const uint8 *key_lo, const SiftPartDesc *update, const SiftPartDesc *expect, int nupdate, const SiftExtent *release, int nrelease, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		SiftManifestEdit ed = {
			.part_id = part_id,
			.key_lo = key_lo,
			.update_parts = update,
			.expect_parts = expect,
			.nupdate = nupdate,
			.release = release,
			.nrelease = nrelease
		};

		sift_manifest_commit(rel, &ed);
	); }

SiftStatus sift_f2_pg_horizon_vac_begin_try(Relation rel, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_horizon_vacuum_read_begin(rel)); }
SiftStatus sift_f2_pg_vac_delay_point_try(SiftErrBuf *err) { SIFT_LEAF_TRY(sift_vacuum_delay_point()); }
SiftStatus sift_f2_pg_meta_manifest_version_try(Relation rel, uint64 *ver_out, SiftErrBuf *err) {
	SiftStatus	st;

	*ver_out = 0;
	SIFT_HOST_TRY(err, st)
	{
		*ver_out = sift_col_meta_read(rel).manifest_version;
	}
	SIFT_HOST_CATCH();
	return st;
}
bool sift_f2_pg_maint_step_budget_spent(void) { return sift_maint_step_spent(sift_f2_step_budget()); }
SiftStatus sift_f2_pg_check_interrupts_try(SiftErrBuf *err) { SIFT_LEAF_TRY(CHECK_FOR_INTERRUPTS()); }
SiftStatus sift_f2_pg_ledger_has_src_try(const SiftDerivedLedger *prev, uint64 src_gen, bool *has_out, SiftErrBuf *err) { SIFT_LEAF_TRY(
		if (prev == NULL || sift_derived_record(prev, src_gen) != NULL)
			*has_out = true;
		else {
			int			pos = sift_derived_lower(prev, src_gen);
			SiftDerivedRecord tmp;

			*has_out = sift_derived_next_record(prev, src_gen, &pos, &tmp);
		}
	); }

SiftStatus sift_f2_pg_u64set_add_try(SiftU64Set *set, uint64 val, SiftErrBuf *err) { SIFT_LEAF_TRY((void) sift_u64set_add(set, val)); }
SiftStatus sift_f2_pg_xform_read_root_try(Relation rel, SiftTransformRootView *rv_out, bool *ok_out, SiftErrBuf *err) { SIFT_LEAF_TRY(*ok_out = sift_transform_read_root(rel, rv_out)); }
void sift_f2_pg_xform_root_free(SiftTransformRootView *rv) { sift_transform_root_free(rv); }

void
sift_f2_pg_xform_visit(int tag)
{
#ifdef SIFT_TESTING
	switch (tag) {
		case 1:
			sift_phase_visit(sift_resource_id(col_compact_transform_log, resolve_preagg_visits, count));
			break;
		case 2:
			sift_phase_visit(sift_resource_id(col_compact_transform_log, source_gens_visits, count));
			break;
		case 3:
			sift_phase_visit(sift_resource_id(col_compact_transform_log, to_scope_log_visits, count));
			break;
		case 4:
			sift_phase_visit(sift_resource_id(col_compact_transform_log, has_folded_visits, count));
			break;
		default:
			break;
	}
#else
	(void) tag;
#endif
}
