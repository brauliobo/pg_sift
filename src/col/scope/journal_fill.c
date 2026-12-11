#include "postgres.h"

#include "access/genam.h"
#include "access/heapam.h"
#include "access/htup_details.h"
#include "access/table.h"
#include "catalog/index.h"
#include "catalog/pg_operator_d.h"
#include "catalog/pg_type_d.h"
#include "commands/progress.h"
#include "executor/tuptable.h"
#include "miscadmin.h"
#include "nodes/bitmapset.h"
#include "pgstat.h"
#include "storage/bufmgr.h"
#include "storage/proc.h"
#include "storage/shm_mq.h"
#include "utils/guc.h"
#include "utils/tuplesort.h"
#include "utils/tuplestore.h"

#include "col/scope/journal_fill.h"
#include "col/scope/scope.h"
#include "core/compat.h"
#include "core/damage.h"
#include "core/memtrack.h"
#include "core/parbuild.h"

#define JOURNAL_QUEUE_BYTES (64 * 1024)

typedef struct JournalIndex
{
	Relation	rel;
	IndexInfo  *info;
	Tuplesortstate *tids;
	AttrNumber	lanes[2];
	int64		next;
	bool		present[MaxHeapTuplesPerPage];
} JournalIndex;

typedef struct JournalScan
{
	SiftParCommon common;
	BlockNumber	blocks;
	int			workers;
	int			nattrs;
	AttrNumber	attrs[FLEXIBLE_ARRAY_MEMBER];
} JournalScan;

typedef struct JournalFill
{
	Relation	heap;
	JournalIndex *indexes;
	int			nindexes;
	BlockNumber	page;
} JournalFill;

typedef bool (*JournalRow)(TupleTableSlot *slot, void *arg);

PGDLLEXPORT void sift_scope_journal_worker(dsm_segment *seg, shm_toc *toc);

static bool
collect_tid(ItemPointer tid, void *arg)
{
	tuplesort_putdatum(arg, Int64GetDatum(itemptr_encode(tid)), false);
	return false;
}

static void
read_index(Relation heap, JournalIndex *j, int work_kb)
{
	IndexVacuumInfo ivinfo = {.index = j->rel, .heaprel = heap, .report_progress = true,
		.estimated_count = true, .message_level = DEBUG2, .num_heap_tuples = heap->rd_rel->reltuples};

	j->info = BuildIndexInfo(j->rel);
	j->info->ii_Concurrent = true;
	j->tids = tuplesort_begin_datum(INT8OID, Int8LessOperator, InvalidOid, false, work_kb, NULL, TUPLESORT_NONE);
	pfree(index_bulk_delete(&ivinfo, NULL, collect_tid, j->tids));
	tuplesort_performsort(j->tids);
}

static void
read_index_page(JournalIndex *j, BlockNumber page)
{
	memset(j->present, 0, sizeof(j->present));
	while (j->next != PG_INT64_MAX)
	{
		ItemPointerData tid;
		Datum		value;
		bool		isnull;

		if (j->next != 0)
		{
			itemptr_decode(&tid, j->next);
			if (ItemPointerGetBlockNumber(&tid) > page)
				break;
			if (ItemPointerGetBlockNumber(&tid) == page)
				j->present[ItemPointerGetOffsetNumber(&tid) - 1] = true;
		}
		j->next = tuplesort_getdatum(j->tids, true, false, &value, &isnull, NULL) ? DatumGetInt64(value) : PG_INT64_MAX;
	}
}

static bool
fill_row(TupleTableSlot *slot, void *arg)
{
	JournalFill *fill = arg;
	ItemPointerData tid;
	bool		isnull;
	BlockNumber	page;
	OffsetNumber off;

	CHECK_FOR_INTERRUPTS();
	itemptr_decode(&tid, DatumGetInt64(slot_getattr(slot, 1, &isnull)));
	page = ItemPointerGetBlockNumber(&tid);
	off = ItemPointerGetOffsetNumber(&tid);
	for (int i = 0; i < fill->nindexes; i++)
	{
		JournalIndex *j = &fill->indexes[i];
		Datum		values[2];
		bool		nulls[2];

		if (fill->page != page)
			read_index_page(j, page);
		if (j->present[off - 1])
			continue;
		for (int k = 0; k < 2; k++)
			values[k] = slot_getattr(slot, j->lanes[k], &nulls[k]);
		index_insert(j->rel, values, nulls, &tid, fill->heap, UNIQUE_CHECK_NO, false, j->info);
		j->present[off - 1] = true;
	}
	if (fill->page != page)
		pgstat_progress_update_param(PROGRESS_SCAN_BLOCKS_DONE, page);
	fill->page = page;
	return true;
}

static TupleDesc
row_desc(Relation heap, const JournalScan *plan)
{
	TupleDesc	desc = CreateTemplateTupleDesc(plan->nattrs + 1);

	TupleDescInitEntry(desc, 1, NULL, INT8OID, -1, 0);
	for (int i = 0; i < plan->nattrs; i++)
	{
		Form_pg_attribute att = TupleDescAttr(RelationGetDescr(heap), plan->attrs[i] - 1);

		TupleDescInitEntry(desc, i + 2, NULL, att->atttypid, att->atttypmod, att->attndims);
	}
	sift_tupdesc_finalize(desc);
	return desc;
}

static uint64
scan_journal_rows(Relation heap, Snapshot snap, const JournalScan *plan, BlockNumber first, BlockNumber end, JournalRow consume, void *arg)
{
	TableScanDesc scan = table_beginscan_strat(heap, snap, 0, NULL, true, false);
	TupleTableSlot *in = table_slot_create(heap, NULL);
	TupleDesc	desc = row_desc(heap, plan);
	TupleTableSlot *out = MakeSingleTupleTableSlot(desc, &TTSOpsVirtual);
	BlockNumber	root_page = InvalidBlockNumber;
	OffsetNumber roots[MaxHeapTuplesPerPage];
	uint64		rows = 0;

	heap_setscanlimits(scan, first, end - first);
	while (table_scan_getnextslot(scan, ForwardScanDirection, in))
	{
		HeapTuple	tuple = ExecFetchSlotHeapTuple(in, false, NULL);
		ItemPointerData root = tuple->t_self;

		CHECK_FOR_INTERRUPTS();
		rows++;
		if (HeapTupleIsHeapOnly(tuple))
		{
			BlockNumber page = ItemPointerGetBlockNumber(&root);
			OffsetNumber off = ItemPointerGetOffsetNumber(&root);

			if (root_page != page)
			{
				Buffer		buf = ((HeapScanDesc) scan)->rs_cbuf;

				LockBuffer(buf, BUFFER_LOCK_SHARE);
				heap_get_root_tuples(BufferGetPage(buf), roots);
				LockBuffer(buf, BUFFER_LOCK_UNLOCK);
				root_page = page;
			}
			if (!OffsetNumberIsValid(roots[off - 1]))
				SIFT_DAMAGE_OTHER_DATA(errmsg("heap-only tuple (%u,%u) has no root in table \"%s\"", page, off, RelationGetRelationName(heap)));
			ItemPointerSetOffsetNumber(&root, roots[off - 1]);
		}
		ExecClearTuple(out);
		out->tts_values[0] = Int64GetDatum(itemptr_encode(&root));
		out->tts_isnull[0] = false;
		for (int i = 0; i < plan->nattrs; i++)
			out->tts_values[i + 1] = slot_getattr(in, plan->attrs[i], &out->tts_isnull[i + 1]);
		ExecStoreVirtualTuple(out);
		if (!consume(out, arg))
			break;
	}
	ExecDropSingleTupleTableSlot(out);
	FreeTupleDesc(desc);
	ExecDropSingleTupleTableSlot(in);
	table_endscan(scan);
	return rows;
}

static void *
queue_at(void *parts, int worker)
{
	return (char *) parts + (Size) worker * JOURNAL_QUEUE_BYTES;
}

static BlockNumber
range_start(const JournalScan *plan, int worker)
{
	return (uint64) plan->blocks * worker / plan->workers;
}

static bool
send_row(TupleTableSlot *slot, void *arg)
{
	MinimalTuple tuple = ExecCopySlotMinimalTuple(slot);
	shm_mq_result status = shm_mq_send(arg, tuple->t_len, tuple, false, false);

	pfree(tuple);
	return status == SHM_MQ_SUCCESS;
}

void
sift_scope_journal_worker(dsm_segment *seg, shm_toc *toc)
{
	SiftParWorker w;
	JournalScan *plan;
	shm_mq	   *queue;
	shm_mq_handle *handle;
	int			worker = ParallelWorkerNumber;

	sift_par_worker_begin(&w, toc);
	plan = w.shared;
	queue = queue_at(w.parts, worker);
	shm_mq_set_sender(queue, MyProc);
	handle = shm_mq_attach(queue, seg, NULL);
	(void) scan_journal_rows(w.heap, w.snapshot, plan, range_start(plan, worker), range_start(plan, worker + 1), send_row, handle);
	shm_mq_detach(handle);
	sift_par_worker_end(&w);
}

static uint64
collect_rows(SiftParLeader *leader, Tuplestorestate *rows, TupleTableSlot *slot)
{
	uint64		examined = 0;

	for (int w = 0; w < leader->pcxt->nworkers_launched; w++)
	{
		shm_mq_handle *handle = shm_mq_attach(queue_at(leader->parts, w), leader->pcxt->seg, leader->pcxt->worker[w].bgwhandle);
		Size		bytes;
		void	   *data;

		while (shm_mq_receive(handle, &bytes, &data, false) == SHM_MQ_SUCCESS)
		{
			MinimalTuple tuple = palloc(bytes);

			memcpy(tuple, data, bytes);
			ExecStoreMinimalTuple(tuple, slot, true);
			tuplestore_puttupleslot(rows, slot);
			examined++;
		}
		ExecClearTuple(slot);
		shm_mq_detach(handle);
	}
	return examined;
}

/* Split the snapshot's block range in order so the leader can merge against the
 * journals' sorted TIDs. A partial launch leaves a suffix for the leader. */
static int
fill_parallel(JournalFill *fill, JournalScan *plan, Snapshot snap, int work_kb, uint64 *examined)
{
	int			workers = plan->workers;
	SiftParLeader *leader = sift_par_enter(false);
	Size		plansize = offsetof(JournalScan, attrs) + (Size) plan->nattrs * sizeof(AttrNumber);
	Tuplestorestate *rows = tuplestore_begin_heap(false, false, work_kb);
	TupleDesc	desc = row_desc(fill->heap, plan);
	TupleTableSlot *slot = MakeSingleTupleTableSlot(desc, &TTSOpsMinimalTuple);
	int			launched = 0;

	if (sift_par_setup(leader, "sift_scope_journal_worker", workers, plansize, mul_size(workers, JOURNAL_QUEUE_BYTES), snap))
	{
		memcpy(leader->shared, plan, plansize);
		for (int w = 0; w < workers; w++)
			shm_mq_set_receiver(shm_mq_create(queue_at(leader->parts, w), JOURNAL_QUEUE_BYTES), MyProc);
		if (sift_par_launch(leader, "scope journal validation", fill->indexes[0].rel, workers, NULL))
		{
			PG_TRY();
			{
				launched = leader->pcxt->nworkers_launched;
				*examined = collect_rows(leader, rows, slot);
				sift_par_wait(leader);
			}
			PG_FINALLY();
			{
				sift_par_end(leader);
			}
			PG_END_TRY();
		}
	}
	while (tuplestore_gettupleslot(rows, true, false, slot))
		(void) fill_row(slot, fill);
	ExecDropSingleTupleTableSlot(slot);
	FreeTupleDesc(desc);
	tuplestore_end(rows);
	return launched;
}

static void
fill_journals(Relation heap, const List *journals, Snapshot snap)
{
	int			n = list_length(journals);
	JournalIndex *indexes = palloc0_array(JournalIndex, n);
	Bitmapset  *attrs = NULL;
	JournalScan *plan;
	int			att = -1;
	JournalFill fill = {heap, indexes, n, InvalidBlockNumber};
	int			work_kb = sift_mem_maint_kb() / (n + 1);
	int			launched = 0;
	uint64		rows = 0;
	BlockNumber first = 0;

	foreach_oid(oid, journals)
	{
		JournalIndex *j = &indexes[foreach_current_index(oid)];
		Form_pg_index info;

		j->rel = index_open(oid, RowExclusiveLock);
		info = j->rel->rd_index;
		for (int k = 0; k < 2; k++)
			attrs = bms_add_member(attrs, info->indkey.values[k]);
		pgstat_progress_update_param(PROGRESS_CREATEIDX_PHASE, PROGRESS_CREATEIDX_PHASE_VALIDATE_IDXSCAN);
		read_index(heap, j, work_kb);
	}
	plan = palloc0(offsetof(JournalScan, attrs) + mul_size(bms_num_members(attrs), sizeof(AttrNumber)));
	plan->nattrs = bms_num_members(attrs);
	for (int i = 0; i < plan->nattrs; i++)
		plan->attrs[i] = att = bms_next_member(attrs, att);
	for (int i = 0; i < n; i++)
		for (int k = 0; k < 2; k++)
			indexes[i].lanes[k] = bms_member_index(attrs, indexes[i].rel->rd_index->indkey.values[k]) + 2;
	bms_free(attrs);
	plan->common = (SiftParCommon) {RelationGetRelid(heap), linitial_oid(journals), true};
	plan->blocks = RelationGetNumberOfBlocks(heap);
	if (!RelationUsesLocalBuffers(heap) && !IsInParallelMode() && !IsSubTransaction())
		plan->workers = Min(plan->blocks, (BlockNumber) Min(max_parallel_workers, max_parallel_maintenance_workers));
	pgstat_progress_update_param(PROGRESS_CREATEIDX_PHASE, PROGRESS_CREATEIDX_PHASE_VALIDATE_TABLESCAN);
	pgstat_progress_update_param(PROGRESS_SCAN_BLOCKS_TOTAL, plan->blocks);
	pgstat_progress_update_param(PROGRESS_SCAN_BLOCKS_DONE, 0);
	if (plan->workers > 0)
	{
		launched = fill_parallel(&fill, plan, snap, work_kb, &rows);
		first = range_start(plan, launched);
	}
	if (first < plan->blocks)
		rows += scan_journal_rows(heap, snap, plan, first, plan->blocks, fill_row, &fill);
	pgstat_progress_update_param(PROGRESS_SCAN_BLOCKS_DONE, plan->blocks);
	elog(DEBUG1, "sift scope journal validation: pairs_heap_scans=%d workers_launched=%d rows_examined=" UINT64_FORMAT " journals=%d",
		 plan->blocks != 0, launched, rows, n);
	for (int i = 0; i < n; i++)
	{
		JournalIndex *j = &indexes[i];

		tuplesort_end(j->tids);
		index_insert_cleanup(j->rel, j->info);
		index_close(j->rel, NoLock);
	}
}

void
sift_scope_journal_fill(Oid heapid, const List *journals, Snapshot snap)
{
	Relation	heap = table_open(heapid, NoLock);
	Oid			uid;
	int			sec;
	int			nest;
	MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "scope journal validation");
	MemoryContext parent = MemoryContextSwitchTo(cx);

	GetUserIdAndSecContext(&uid, &sec);
	SetUserIdAndSecContext(heap->rd_rel->relowner, sec | SECURITY_RESTRICTED_OPERATION);
	nest = NewGUCNestLevel();
	RestrictSearchPath();
	sift_col_journal_validating = true;
	PG_TRY();
	{
		fill_journals(heap, journals, snap);
	}
	PG_FINALLY();
	{
		sift_col_journal_validating = false;
		AtEOXact_GUC(false, nest);
		SetUserIdAndSecContext(uid, sec);
	}
	PG_END_TRY();
	MemoryContextSwitchTo(parent);
	MemoryContextDelete(cx);
	table_close(heap, NoLock);
}
