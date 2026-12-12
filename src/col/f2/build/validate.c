#include "postgres.h"

#include "access/heapam.h"
#include "access/htup_details.h"
#include "catalog/pg_type_d.h"
#include "commands/progress.h"
#include "executor/executor.h"
#include "miscadmin.h"
#include "optimizer/optimizer.h"
#include "optimizer/paths.h"
#include "optimizer/plancat.h"
#include "pgstat.h"
#include "port/pg_bitutils.h"
#include "storage/bufmgr.h"
#include "storage/proc.h"
#include "storage/shm_mq.h"
#include "utils/guc.h"
#include "utils/rel.h"
#include "utils/snapmgr.h"
#include "utils/tuplestore.h"

#include "col/f2/f2.h"
#include "col/api/validate.h"
#include "col/f2/col_delta/idx.h"
#include "col/f2/gbuf/gbuf.h"
#include "col/f2/store/store.h"
#include "col/f2/vacuum/vm_capture.h"
#include "core/compat.h"
#include "core/damage.h"
#include "core/memtrack.h"
#include "core/parbuild.h"
#include "table/utility/validate.h"

#define VALIDATE_QUEUE_BYTES (16 * 1024)
#define VALIDATE_BLOCKS_PER_WORD 64

struct SiftF2BuildSnapshot
{
	Size		bytes;
	char		snapshot[FLEXIBLE_ARRAY_MEMBER];
};

typedef struct ValidationPlan
{
	BlockNumber nblocks;
	BlockNumber selected;
	uint64		words[FLEXIBLE_ARRAY_MEMBER];
} ValidationPlan;

typedef struct ValidationShared
{
	SiftParCommon common;
	Size		plan_offset;
	pg_atomic_uint64 next;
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

typedef struct CandidateRows
{
	Tuplestorestate *rows;
	TupleDesc	desc;
} CandidateRows;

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
	sift_concurrent_validation_remember(heap, index, scan);
	return scan;
}

SiftF2BuildSnapshot *
sift_f2_validation_capture(TableScanDesc scan, MemoryContext context)
{
	Snapshot	snapshot = scan->rs_snapshot;
	Size		bytes = EstimateSnapshotSpace(snapshot);
	MemoryContext old = MemoryContextSwitchTo(context);
	SiftF2BuildSnapshot *build = palloc(offsetof(SiftF2BuildSnapshot, snapshot) + bytes);

	build->bytes = bytes;
	SerializeSnapshot(snapshot, build->snapshot);
	MemoryContextSwitchTo(old);
	return build;
}

static Size
plan_size(BlockNumber nblocks)
{
	return offsetof(ValidationPlan, words) + ((uint64) nblocks + 63) / 64 * sizeof(uint64);
}

static uint64
uncertified_word(const SiftVmDirtySet *dirty, BlockNumber first)
{
	if (dirty->all_dirty || first >= dirty->nheap_blocks)
		return UINT64_MAX;
	if (dirty->nheap_blocks - first < VALIDATE_BLOCKS_PER_WORD)
		return dirty->blocks[first / 64] | (UINT64_MAX << (dirty->nheap_blocks - first));
	return dirty->blocks[first / 64];
}

static ValidationPlan *
plan_validation(Relation heap)
{
	BlockNumber nblocks = RelationGetNumberOfBlocks(heap);
	/* check-memory: allow one bit per heap block */
	ValidationPlan *plan = palloc(plan_size(nblocks));
	SiftVmDirtySet current;

	(void) sift_vm_dirty_capture(&current, heap, SIFT_VALIDATION_VM_FLAG, nblocks);
	plan->nblocks = nblocks;
	plan->selected = 0;
	for (uint64 first = 0; first < nblocks; first += VALIDATE_BLOCKS_PER_WORD)
	{
		uint64		word = uncertified_word(&current, first);

		CHECK_FOR_INTERRUPTS();
		if (nblocks - first < VALIDATE_BLOCKS_PER_WORD)
			word &= UINT64_MAX >> (VALIDATE_BLOCKS_PER_WORD - (nblocks - first));
		plan->words[first / 64] = word;
		plan->selected += pg_popcount64(word);
	}
	sift_vm_dirty_free(&current);
	return plan;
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

static bool
scan_range(Relation index, SiftCdiValidation *moves, TableScanDesc scan, TupleTableSlot *slot, Snapshot build, Candidate candidate, void *arg,
		   uint64 *scanned)
{
	BlockNumber root_block = InvalidBlockNumber;
	OffsetNumber roots[MaxHeapTuplesPerPage];

	while (table_scan_getnextslot_tidrange(scan, ForwardScanDirection, slot))
	{
		HeapTuple	tuple = ExecFetchSlotHeapTuple(slot, false, NULL);
		ItemPointerData root = tuple->t_self;
		BlockNumber block = ItemPointerGetBlockNumber(&root);

		CHECK_FOR_INTERRUPTS();
		(*scanned)++;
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
				SIFT_DAMAGE_OTHER_DATA(errmsg("heap-only tuple (%u,%u) has no root in table \"%s\"", block, off, RelationGetRelationName(scan->rs_rd)));
			ItemPointerSetOffsetNumber(&root, roots[off - 1]);
		}
		/* An entry ended after the reference snapshot still covers this root, and so does a row a column delta moved to it. */
		if (sift_cdi_validation_holds(index, moves, sift_f2_tid(&root)))
			continue;
		if (!candidate(tuple, &root, arg))
			return false;
	}
	return true;
}

static void
scan_candidates(Relation heap, Relation index, Snapshot snapshot, const ValidationPlan *plan, Snapshot build,
				Candidate candidate, void *arg, pg_atomic_uint64 *next, pg_atomic_uint64 *total)
{
	TupleTableSlot *slot = table_slot_create(heap, NULL);
	SiftCdiValidation *moves = sift_cdi_validation_begin(snapshot);
	TableScanDesc scan = NULL;
	uint64		scanned = 0;

	for (uint64 base; (base = pg_atomic_fetch_add_u64(next, VALIDATE_BLOCKS_PER_WORD)) < plan->nblocks;)
	{
		uint64		bits = plan->words[base / 64];
		unsigned	progress = pg_popcount64(bits);

		CHECK_FOR_INTERRUPTS();
		while (bits != 0)
		{
			unsigned	first = pg_rightmost_one_pos64(bits);
			uint64		rest = ~(bits >> first);
			unsigned	count = rest != 0 ? pg_rightmost_one_pos64(rest) : VALIDATE_BLOCKS_PER_WORD;
			unsigned	end = first + count;
			ItemPointerData lo,
							hi;

			ItemPointerSet(&lo, base + first, FirstOffsetNumber);
			ItemPointerSet(&hi, base + end - 1, MaxOffsetNumber);
			if (scan == NULL)
				scan = sift_table_beginscan_tidrange(heap, snapshot, &lo, &hi);
			else
				table_rescan_tidrange(scan, &lo, &hi);
			if (!scan_range(index, moves, scan, slot, build, candidate, arg, &scanned))
				goto done;
			bits = end < VALIDATE_BLOCKS_PER_WORD ? bits & (UINT64_MAX << end) : 0;
		}
		if (progress != 0)
			pgstat_progress_parallel_incr_param(PROGRESS_SCAN_BLOCKS_DONE, progress);
	}

done:
	sift_cdi_validation_end(moves);
	ExecDropSingleTupleTableSlot(slot);
	if (scan != NULL)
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

static bool
keep_candidate(HeapTuple tuple pg_attribute_unused(), ItemPointer root, void *arg)
{
	CandidateRows *c = arg;
	Datum		value = Int64GetDatum((int64) sift_f2_tid(root));
	bool		isnull = false;

	tuplestore_putvalues(c->rows, c->desc, &value, &isnull);
	return true;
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
	scan_candidates(w.heap, w.index, w.snapshot, (const ValidationPlan *) ((char *) shared + shared->plan_offset),
					RestoreSnapshot(shared->build), send_candidate, handle, &shared->next, &shared->scanned);
#ifdef SIFT_TESTING
	pg_atomic_fetch_add_u64(&shared->blocks, sift_f2_validation_heap_blocks(w.heap) - blocks);
#endif
	shm_mq_detach(handle);
	sift_par_worker_end(&w);
}

static void
collect_candidates(SiftParLeader *leader, CandidateRows *c)
{
	for (int w = 0; w < leader->pcxt->nworkers_launched; w++)
	{
		shm_mq_handle *handle = shm_mq_attach(queue_at(leader->parts, w), leader->pcxt->seg, leader->pcxt->worker[w].bgwhandle);
		Size		bytes;
		void	   *data;

		while (shm_mq_receive(handle, &bytes, &data, false) == SHM_MQ_SUCCESS)
		{
			int64		tid;
			ItemPointerData root;

			Assert(bytes == sizeof(tid));
			memcpy(&tid, data, sizeof(tid));
			sift_f2_tid_set(&root, tid);
			(void) keep_candidate(NULL, &root, c);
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

/*
 * Sized as the planner sizes a parallel sequential scan of the blocks the plan selected: compute_parallel_worker gives the workers (none below
 * min_parallel_table_scan_size), and they run only when the part of the scan's cpu_tuple_cost they take off the leader (cost_seqscan's divisor)
 * exceeds parallel_setup_cost. A parallel_workers reloption decides for itself, as it does for a parallel CREATE INDEX.
 */
static int
validation_workers(Relation heap, BlockNumber selected)
{
	RelOptInfo *rel = makeNode(RelOptInfo);
	BlockNumber pages;
	double		tuples,
				allvisfrac,
				cpu;
	int			workers;

	rel->reloptkind = RELOPT_BASEREL;
	rel->rel_parallel_workers = RelationGetParallelWorkers(heap, -1);
	workers = compute_parallel_worker(rel, selected, -1, max_parallel_maintenance_workers);
	pfree(rel);
	if (workers == 0 || RelationGetParallelWorkers(heap, -1) != -1)
		return workers;
	estimate_rel_size(heap, NULL, &pages, &tuples, &allvisfrac);
	cpu = (pages > 0 ? tuples / pages : 0) * selected * cpu_tuple_cost;
	return cpu - cpu / sift_par_divisor(workers) > parallel_setup_cost ? workers : 0;
}

static int
validate_parallel(ValidationInsert *ins, Snapshot snapshot, SiftF2BuildSnapshot *build, const ValidationPlan *plan, int workers, uint64 *worker_blocks)
{
	SiftParLeader *leader = sift_par_enter(false);
	Size		offset = MAXALIGN(offsetof(ValidationShared, build) + build->bytes);
	ValidationShared *shared;
	CandidateRows c;
	int			launched;

	if (!sift_par_setup(leader, "sift_f2_validate_worker", workers, offset + plan_size(plan->nblocks),
						(Size) workers * VALIDATE_QUEUE_BYTES, snapshot))
		return 0;
	shared = leader->shared;
	shared->common = (SiftParCommon) {RelationGetRelid(ins->heap), RelationGetRelid(ins->index), true};
	shared->plan_offset = offset;
	pg_atomic_init_u64(&shared->next, 0);
	pg_atomic_init_u64(&shared->scanned, 0);
#ifdef SIFT_TESTING
	pg_atomic_init_u64(&shared->blocks, 0);
#endif
	memcpy(shared->build, build->snapshot, build->bytes);
	memcpy((char *) shared + offset, plan, plan_size(plan->nblocks));
	for (int w = 0; w < workers; w++)
		shm_mq_set_receiver(shm_mq_create(queue_at(leader->parts, w), VALIDATE_QUEUE_BYTES), MyProc);
	if ((launched = sift_par_launch_workers(leader)) == 0)
	{
		sift_par_end(leader);
		return 0;
	}

	/* The leader scans at once, a worker from when it starts: the blocks go to whoever asks first. Only the leader inserts, after leaving parallel mode. */
	PG_TRY();
	{
		c.desc = CreateTemplateTupleDesc(1);
		TupleDescInitEntry(c.desc, 1, NULL, INT8OID, -1, 0);
		sift_tupdesc_finalize(c.desc);
		c.rows = tuplestore_begin_heap(false, false, sift_mem_maint_kb());
		scan_candidates(ins->heap, ins->index, snapshot, plan, RestoreSnapshot(build->snapshot), keep_candidate, &c, &shared->next, &shared->scanned);
		collect_candidates(leader, &c);
		sift_par_wait(leader);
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
	insert_candidates(ins, snapshot, c.rows, c.desc);
	tuplestore_end(c.rows);
	FreeTupleDesc(c.desc);
	return launched;
}

uint64
sift_f2_validate_concurrent(Relation heap, Relation index, IndexInfo *info, Snapshot snapshot, ValidateIndexState *state,
							SiftF2BuildSnapshot *build)
{
	ValidationInsert ins = {.heap = heap,.index = index,.info = info,.state = state,.estate = CreateExecutorState()};
	int			workers = 0;
	uint64		worker_blocks = 0;
	ValidationPlan *plan = plan_validation(heap);
#ifdef SIFT_TESTING
	uint64		blocks = sift_f2_validation_heap_blocks(heap);
#endif

	pgstat_progress_update_param(PROGRESS_SCAN_BLOCKS_TOTAL, plan->selected);
	ins.slot = MakeSingleTupleTableSlot(RelationGetDescr(heap), &TTSOpsHeapTuple);
	ins.expr = GetPerTupleExprContext(ins.estate);
	ins.expr->ecxt_scantuple = ins.slot;
	ins.predicate = ExecPrepareQual(info->ii_Predicate, ins.estate);
	workers = plan->selected == 0 ? 0 : validation_workers(heap, plan->selected);
	if (workers > 0)
		workers = validate_parallel(&ins, snapshot, build, plan, workers, &worker_blocks);
	if (plan->selected != 0 && workers == 0)
	{
		pg_atomic_uint64 next;
		pg_atomic_uint64 scanned;

		pg_atomic_init_u64(&next, 0);
		pg_atomic_init_u64(&scanned, 0);
		scan_candidates(heap, index, snapshot, plan, RestoreSnapshot(build->snapshot), insert_missing, &ins, &next, &scanned);
		state->htups = pg_atomic_read_u64(&scanned);
	}
	pgstat_progress_update_param(PROGRESS_SCAN_BLOCKS_DONE, plan->selected);
#ifdef SIFT_TESTING
	elog(DEBUG1, "sift validation candidates: main_fork_blks=" UINT64_FORMAT " blocks_selected=%u",
		 worker_blocks + sift_f2_validation_heap_blocks(heap) - blocks, plan->selected);
#endif
	pfree(plan);
	elog(DEBUG1, "sift concurrent validation: %d parallel workers, %.0f heap tuples, %.0f missing inserted",
		 workers, state->htups, state->tups_inserted);
	ExecDropSingleTupleTableSlot(ins.slot);
	FreeExecutorState(ins.estate);
	info->ii_ExpressionsState = NIL;
	info->ii_PredicateState = NULL;
	return worker_blocks;
}
