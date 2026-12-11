#include "postgres.h"

#include "access/heapam.h"
#include "access/htup_details.h"
#include "catalog/pg_type_d.h"
#include "commands/progress.h"
#include "executor/executor.h"
#include "miscadmin.h"
#include "pgstat.h"
#include "storage/bufmgr.h"
#include "storage/proc.h"
#include "storage/shm_mq.h"
#include "utils/guc.h"
#include "utils/snapmgr.h"
#include "utils/tuplestore.h"

#include "col/f2/f2.h"
#include "col/api/validate.h"
#include "col/f2/col_delta/idx.h"
#include "col/f2/gbuf/gbuf.h"
#include "col/f2/store/store.h"
#include "core/compat.h"
#include "core/damage.h"
#include "core/memtrack.h"
#include "core/parbuild.h"
#include "table/utility/validate.h"

#define VALIDATE_QUEUE_BYTES (16 * 1024)
#define VALIDATE_PROGRESS_BLOCKS 64

typedef struct ValidationShared
{
	SiftParCommon common;
	Size		scan_offset;
	pg_atomic_uint64 scanned;
#ifdef SIFT_TESTING
	pg_atomic_uint64 blocks;
#endif
	char		build[FLEXIBLE_ARRAY_MEMBER];
} ValidationShared;

typedef struct ValidationInsert
{
	Relation	heap;
	Relation	index;
	IndexInfo  *info;
	ValidateIndexState *state;
	EState	   *estate;
	ExprContext *expr;
	ExprState  *predicate;
	TupleTableSlot *slot;
} ValidationInsert;

typedef bool (*Candidate)(HeapTuple tuple, ItemPointer root, void *arg);

PGDLLEXPORT void sift_f2_validate_worker(dsm_segment *seg, shm_toc *toc);

TableScanDesc
sift_f2_concurrent_build_scan(Relation heap, Relation index, TableScanDesc scan)
{
	if (scan == NULL)
	{
		Snapshot snapshot = RegisterSnapshot(GetTransactionSnapshot());

		scan = sift_table_beginscan(heap, snapshot, 0, NULL);
		scan->rs_flags |= SO_TEMP_SNAPSHOT;
	}
	sift_concurrent_validation_remember(heap, index, scan->rs_snapshot);
	return scan;
}

/*
 * The session lock protects the original xmin from VACUUM between snapshots.
 * An overflowing snapshot cannot rely on pg_subtrans after Phase 1 has committed.
 */
static bool
possibly_missing(HeapTupleHeader tuple, Snapshot build)
{
	TransactionId xmin = HeapTupleHeaderGetRawXmin(tuple);

	return xmin == FrozenTransactionId || (!HeapTupleHeaderXminFrozen(tuple) && (build->suboverflowed ? !TransactionIdPrecedes(xmin, build->xmin) : XidInMVCCSnapshot(xmin, build)));
}

#ifdef SIFT_TESTING
uint64
sift_f2_validation_heap_blocks(Relation heap)
{
	return pgstat_should_count_relation(heap) ? heap->pgstat_info->counts.blocks_fetched : 0;
}
#endif

static void
scan_candidates(Relation heap, Relation index, TableScanDesc scan, Snapshot build, Candidate candidate, void *arg, pg_atomic_uint64 *total)
{
	TupleTableSlot *slot = table_slot_create(heap, NULL);
	SiftCdiValidation *moves = sift_cdi_validation_begin(scan->rs_snapshot);
	BlockNumber block_seen = InvalidBlockNumber;
	BlockNumber root_block = InvalidBlockNumber;
	OffsetNumber roots[MaxHeapTuplesPerPage];
	uint32		progress = 0;
	uint64		scanned = 0;

	while (table_scan_getnextslot(scan, ForwardScanDirection, slot))
	{
		HeapTuple	tuple = ExecFetchSlotHeapTuple(slot, false, NULL);
		ItemPointerData root = tuple->t_self;
		BlockNumber block = ItemPointerGetBlockNumber(&root);

		CHECK_FOR_INTERRUPTS();
		scanned++;
		if (block != block_seen)
		{
			block_seen = block;
			if (++progress == VALIDATE_PROGRESS_BLOCKS)
			{
				pgstat_progress_parallel_incr_param(PROGRESS_SCAN_BLOCKS_DONE, progress);
				progress = 0;
			}
		}
		if (!possibly_missing(tuple->t_data, build))
			continue;
		if (HeapTupleIsHeapOnly(tuple))
		{
			OffsetNumber off = ItemPointerGetOffsetNumber(&root);

			if (root_block != block)
			{
				Buffer buf = ((BufferHeapTupleTableSlot *) slot)->buffer;

				LockBuffer(buf, BUFFER_LOCK_SHARE);
				heap_get_root_tuples(BufferGetPage(buf), roots);
				LockBuffer(buf, BUFFER_LOCK_UNLOCK);
				root_block = block;
			}
			if (!OffsetNumberIsValid(roots[off - 1]))
				SIFT_DAMAGE_OTHER_DATA(errmsg("heap-only tuple (%u,%u) has no root in table \"%s\"", block, off, RelationGetRelationName(heap)));
			ItemPointerSetOffsetNumber(&root, roots[off - 1]);
		}
		/* An entry ended after the reference snapshot still covers this root, and so does a row a column delta moved to it. */
		if (sift_cdi_validation_holds(index, moves, sift_f2_tid(&root)))
			continue;
		if (!candidate(tuple, &root, arg))
			break;
	}
	sift_cdi_validation_end(moves);
	ExecDropSingleTupleTableSlot(slot);
	table_endscan(scan);
	pg_atomic_fetch_add_u64(total, scanned);
}

static bool
insert_missing(HeapTuple tuple, ItemPointer root, void *arg)
{
	ValidationInsert *ins = arg;
	Datum		values[INDEX_MAX_KEYS];
	bool		isnull[INDEX_MAX_KEYS];
	MemoryContext old;

	ResetExprContext(ins->expr);
	old = MemoryContextSwitchTo(ins->expr->ecxt_per_tuple_memory);
	ExecStoreHeapTuple(tuple, ins->slot, false);
	if (ins->predicate != NULL && !ExecQual(ins->predicate, ins->expr))
		goto done;
	FormIndexDatum(ins->info, ins->slot, ins->estate, values, isnull);
	index_insert(ins->index, values, isnull, root, ins->heap,
				 ins->info->ii_Unique ? UNIQUE_CHECK_YES : UNIQUE_CHECK_NO, false, ins->info);
	ins->state->tups_inserted++;

done:
	ExecClearTuple(ins->slot);
	MemoryContextSwitchTo(old);
	return true;
}

static bool
send_candidate(HeapTuple tuple pg_attribute_unused(), ItemPointer root, void *arg)
{
	int64		tid = (int64) sift_f2_tid(root);

	return shm_mq_send(arg, sizeof(tid), &tid, false, false) == SHM_MQ_SUCCESS;
}

static void *
queue_at(void *queues, int worker)
{
	return (char *) queues + (Size) worker * VALIDATE_QUEUE_BYTES;
}

void
sift_f2_validate_worker(dsm_segment *seg, shm_toc *toc)
{
	SiftParWorker w;
	ValidationShared *shared;
	shm_mq	   *queue;
	shm_mq_handle *handle;
#ifdef SIFT_TESTING
	uint64		blocks;
#endif

	sift_par_worker_begin(&w, toc);
	shared = w.shared;
	queue = queue_at(w.parts, ParallelWorkerNumber);
	shm_mq_set_sender(queue, MyProc);
	handle = shm_mq_attach(queue, seg, NULL);
#ifdef SIFT_TESTING
	blocks = sift_f2_validation_heap_blocks(w.heap);
#endif
	scan_candidates(w.heap, w.index, sift_table_beginscan_parallel(w.heap, (ParallelTableScanDesc) ((char *) shared + shared->scan_offset)),
					RestoreSnapshot(shared->build), send_candidate, handle, &shared->scanned);
#ifdef SIFT_TESTING
	pg_atomic_fetch_add_u64(&shared->blocks, sift_f2_validation_heap_blocks(w.heap) - blocks);
#endif
	shm_mq_detach(handle);
	sift_par_worker_end(&w);
}

static void
collect_candidates(SiftParLeader *leader, Tuplestorestate *rows, TupleDesc desc)
{
	bool		isnull = false;

	for (int w = 0; w < leader->pcxt->nworkers_launched; w++)
	{
		shm_mq_handle *handle = shm_mq_attach(queue_at(leader->parts, w), leader->pcxt->seg, leader->pcxt->worker[w].bgwhandle);
		Size		bytes;
		void	   *data;

		while (shm_mq_receive(handle, &bytes, &data, false) == SHM_MQ_SUCCESS)
		{
			int64		tid;
			Datum		value;

			Assert(bytes == sizeof(tid));
			memcpy(&tid, data, sizeof(tid));
			value = Int64GetDatum(tid);
			tuplestore_putvalues(rows, desc, &value, &isnull);
		}
		shm_mq_detach(handle);
	}
}

static void
insert_candidates(ValidationInsert *ins, Snapshot snapshot, Tuplestorestate *rows, TupleDesc desc)
{
	TupleTableSlot *slot = MakeSingleTupleTableSlot(desc, &TTSOpsMinimalTuple);
	TupleTableSlot *heap_slot = table_slot_create(ins->heap, NULL);
	IndexFetchTableData *fetch = sift_table_index_fetch_begin(ins->heap);

	while (tuplestore_gettupleslot(rows, true, false, slot))
	{
		bool		isnull,
					again = false;
		ItemPointerData root,
					tid;

		CHECK_FOR_INTERRUPTS();
		sift_f2_tid_set(&root, DatumGetInt64(slot_getattr(slot, 1, &isnull)));
		tid = root;
		if (!table_index_fetch_tuple(fetch, &tid, snapshot, heap_slot, &again, NULL))
			SIFT_DAMAGE_OTHER_DATA(errmsg("validation tuple (%u,%u) is missing in table \"%s\"",
										  ItemPointerGetBlockNumber(&root), ItemPointerGetOffsetNumber(&root), RelationGetRelationName(ins->heap)));
		(void) insert_missing(ExecFetchSlotHeapTuple(heap_slot, false, NULL), &root, ins);
		ExecClearTuple(slot);
	}
	table_index_fetch_end(fetch);
	ExecDropSingleTupleTableSlot(heap_slot);
	ExecDropSingleTupleTableSlot(slot);
}

static int
validate_parallel(ValidationInsert *ins, Snapshot snapshot, char *build, Size build_bytes, int workers, uint64 *worker_blocks)
{
	SiftParLeader *leader = sift_par_enter(false);
	Size		offset = MAXALIGN(offsetof(ValidationShared, build) + build_bytes);
	ValidationShared *shared;
	ParallelBlockTableScanDesc scan;
	TupleDesc	desc;
	Tuplestorestate *rows;
	int			launched;

	if (!sift_par_setup(leader, "sift_f2_validate_worker", workers, offset + table_parallelscan_estimate(ins->heap, snapshot),
						(Size) workers * VALIDATE_QUEUE_BYTES, NULL))
		return 0;
	shared = leader->shared;
	shared->common = (SiftParCommon) {RelationGetRelid(ins->heap), RelationGetRelid(ins->index), true};
	shared->scan_offset = offset;
	pg_atomic_init_u64(&shared->scanned, 0);
#ifdef SIFT_TESTING
	pg_atomic_init_u64(&shared->blocks, 0);
#endif
	memcpy(shared->build, build, build_bytes);
	scan = (ParallelBlockTableScanDesc) ((char *) shared + offset);
	table_parallelscan_initialize(ins->heap, (ParallelTableScanDesc) scan, snapshot);
	pgstat_progress_update_param(PROGRESS_SCAN_BLOCKS_TOTAL, scan->phs_nblocks);
	for (int w = 0; w < workers; w++)
		shm_mq_set_receiver(shm_mq_create(queue_at(leader->parts, w), VALIDATE_QUEUE_BYTES), MyProc);
	if (!sift_par_launch(leader, "sift_col validation", ins->index, workers, NULL))
		return 0;
	launched = leader->pcxt->nworkers_launched;

	/* Workers read both relations. Only the leader inserts, after leaving parallel mode. */
	PG_TRY();
	{
		desc = CreateTemplateTupleDesc(1);
		TupleDescInitEntry(desc, 1, NULL, INT8OID, -1, 0);
		sift_tupdesc_finalize(desc);
		rows = tuplestore_begin_heap(false, false, sift_mem_maint_kb());
		collect_candidates(leader, rows, desc);
		sift_par_wait(leader);
		pgstat_progress_update_param(PROGRESS_SCAN_BLOCKS_DONE, scan->phs_nblocks);
		ins->state->htups = pg_atomic_read_u64(&shared->scanned);
#ifdef SIFT_TESTING
		*worker_blocks = pg_atomic_read_u64(&shared->blocks);
#endif
	}
	PG_FINALLY();
	{
		sift_par_end(leader);
	}
	PG_END_TRY();
	insert_candidates(ins, snapshot, rows, desc);
	tuplestore_end(rows);
	FreeTupleDesc(desc);
	return launched;
}

uint64
sift_f2_validate_concurrent(Relation heap, Relation index, IndexInfo *info, Snapshot snapshot, ValidateIndexState *state,
							char *build, Size build_bytes)
{
	ValidationInsert ins = {.heap = heap,.index = index,.info = info,.state = state,.estate = CreateExecutorState()};
	int			workers = 0;
	uint64		worker_blocks = 0;

	ins.slot = MakeSingleTupleTableSlot(RelationGetDescr(heap), &TTSOpsHeapTuple);
	ins.expr = GetPerTupleExprContext(ins.estate);
	ins.expr->ecxt_scantuple = ins.slot;
	ins.predicate = ExecPrepareQual(info->ii_Predicate, ins.estate);
	if (max_parallel_maintenance_workers > 0)
		workers = validate_parallel(&ins, snapshot, build, build_bytes, max_parallel_maintenance_workers, &worker_blocks);
	if (workers == 0)
	{
		TableScanDesc scan = sift_table_beginscan(heap, snapshot, 0, NULL);
		BlockNumber blocks = ((HeapScanDesc) scan)->rs_nblocks;
		pg_atomic_uint64 scanned;

		pg_atomic_init_u64(&scanned, 0);
		pgstat_progress_update_param(PROGRESS_SCAN_BLOCKS_TOTAL, blocks);
		scan_candidates(heap, index, scan, RestoreSnapshot(build), insert_missing, &ins, &scanned);
		pgstat_progress_update_param(PROGRESS_SCAN_BLOCKS_DONE, blocks);
		state->htups = pg_atomic_read_u64(&scanned);
	}
	elog(DEBUG1, "sift concurrent validation: %d parallel workers, %.0f heap tuples, %.0f missing inserted",
		 workers, state->htups, state->tups_inserted);
	ExecDropSingleTupleTableSlot(ins.slot);
	FreeExecutorState(ins.estate);
	info->ii_ExpressionsState = NIL;
	info->ii_PredicateState = NULL;
	return worker_blocks;
}
