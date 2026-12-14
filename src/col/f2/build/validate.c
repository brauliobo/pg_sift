#include "postgres.h"
#include "core/progress.h"
#include "core/bounds.h"

#include "access/heapam.h"
#include "access/htup_details.h"
#include "access/visibilitymap.h"
#include "catalog/pg_type_d.h"
#include "commands/progress.h"
#include "commands/tablespace.h"
#include "executor/executor.h"
#include "miscadmin.h"
#include "optimizer/optimizer.h"
#include "optimizer/paths.h"
#include "optimizer/plancat.h"
#include "pgstat.h"
#include "port/pg_bitutils.h"
#include "storage/bufmgr.h"
#include "storage/condition_variable.h"
#include "storage/fd.h"
#include "storage/proc.h"
#include "storage/shm_mq.h"
#include "tcop/tcopprot.h"
#include "utils/guc.h"
#include "utils/rel.h"
#include "utils/snapmgr.h"
#include "utils/tuplestore.h"
#include "utils/wait_event.h"

#include "col/f2/f2.h"
#include "col/api/validate.h"
#include "col/f2/col_delta/idx.h"
#include "col/f2/gbuf/gbuf.h"
#include "col/f2/store/store.h"
#include "col/f2/vacuum/vm_capture.h"
#include "core/compat.h"
#include "core/damage.h"
#include "core/f2/gate.h"
#include "core/limits.h"
#include "core/memtrack.h"
#include "core/parbuild.h"
#include "table/utility/validate.h"

#define VALIDATE_QUEUE_BYTES (16 * 1024)
#define VALIDATE_BLOCKS_PER_WORD 64
#define VALIDATE_WORDS 1024
#define VALIDATE_STORE_KB 256
/* Generation blocks double. Keep two payloads plus 64 KiB for the pointer array, spill buffers and context headers. */
#define VALIDATE_STORE_PAYLOAD_KB ((VALIDATE_STORE_KB - 64) / 2)
#define VALIDATE_PARTICIPANT_KB (64 + 64 + 64 + 16)

struct SiftF2BuildSnapshot
{
	Size		bytes;
	char		snapshot[FLEXIBLE_ARRAY_MEMBER];
};

typedef struct ValidationPlan
{
	slock_t		lock;
	ConditionVariable ready;
	uint32		capacity;
	uint32		nwords;
	uint32		next;
	uint32		end;
	uint32		windows;
	BlockNumber completed;
	BlockNumber selected;
	uint64		words[FLEXIBLE_ARRAY_MEMBER];
} ValidationPlan;

typedef struct ValidationShared
{
	SiftParCommon common;
	Size		plan_offset;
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
	MemoryContext cx;
	Size		peak;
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
plan_size(uint32 capacity)
{
	return offsetof(ValidationPlan, words) + capacity * sizeof(uint64);
}

static uint32
window_size(const ValidationPlan *plan, uint32 start)
{
	return Min(plan->capacity, plan->nwords - start);
}

/* Capture once, before launching workers. Pack directly from the VM buffer into the claim window. */
static ValidationPlan *
plan_validation(Relation heap, File *spill)
{
	sift_phase_visit(sift_resource_id(col_build_validate, plan_validation_visits, count));
	BlockNumber nblocks = RelationGetNumberOfBlocks(heap);
	uint32		nwords = ((uint64) nblocks + 63) / 64;
	uint32		capacity = sift_limit(validation_words, VALIDATE_WORDS);
	ValidationPlan *plan = palloc0(plan_size(capacity));
	Buffer		vm = InvalidBuffer;

	plan->nwords = nwords;
	plan->capacity = capacity;
	SpinLockInit(&plan->lock);
	ConditionVariableInit(&plan->ready);
	if (nwords > capacity)
	{
		PrepareTempTablespaces();
		*spill = OpenTemporaryFile(false);
	}
	for (uint32 start = 0; start < nwords; start += capacity)
	{
		uint32		count = window_size(plan, start);
		Size		bytes = count * sizeof(uint64);

		CHECK_FOR_INTERRUPTS();
		for (uint32 i = 0; i < count; i++)
		{
			BlockNumber base = ((uint64) start + i) * VALIDATE_BLOCKS_PER_WORD;
			uint32		width = Min(nblocks - base, VALIDATE_BLOCKS_PER_WORD);
			uint64		word = 0;

			for (uint32 bit = 0; bit < width; bit++)
				if (!(visibilitymap_get_status(heap, base + bit, &vm) & SIFT_VALIDATION_VM_FLAG))
					word |= UINT64CONST(1) << bit;
			plan->words[i] = word;
			plan->selected += pg_popcount64(word);
		}
		if (*spill >= 0 && FileWrite(*spill, plan->words, bytes, (off_t) start * sizeof(uint64), WAIT_EVENT_BUFFILE_WRITE) != bytes)
			ereport(ERROR, (errcode(ERRCODE_IO_ERROR), errmsg("could not write validation plan: %m")));
	}
	if (BufferIsValid(vm))
		ReleaseBuffer(vm);
	plan->end = *spill < 0 ? nwords : 0;
	plan->windows = plan->end != 0;
	return plan;
}

/* Only the leader refills an exhausted window. A claimant takes a value, never a pointer into the next window. */
static bool
claim_word(ValidationPlan *plan, File spill, BlockNumber *base, uint64 *word)
{
	sift_phase_visit(sift_resource_id(col_build_validate, claim_word_visits, count));
	bool		waiting = false;

	for (;;)
	{
		uint32		pos;

		SpinLockAcquire(&plan->lock);
		pos = plan->next;
		if (pos < plan->end)
		{
			*word = plan->words[pos % plan->capacity];
			*base = pos * VALIDATE_BLOCKS_PER_WORD;
			plan->next++;
		}
		else if (pos < plan->nwords)
		{
			SpinLockRelease(&plan->lock);
			if (spill < 0)
			{
				ConditionVariableSleep(&plan->ready, PG_WAIT_EXTENSION);
				waiting = true;
			}
			else
			{
				uint32		count = window_size(plan, pos);
				Size		bytes = count * sizeof(uint64);

				if (FileRead(spill, plan->words, bytes, (off_t) pos * sizeof(uint64), WAIT_EVENT_BUFFILE_READ) != bytes)
					ereport(ERROR, (errcode(ERRCODE_IO_ERROR), errmsg("could not read validation plan: %m")));
				SpinLockAcquire(&plan->lock);
				plan->end += count;
				plan->windows++;
				SpinLockRelease(&plan->lock);
				ConditionVariableBroadcast(&plan->ready);
			}
			continue;
		}
		SpinLockRelease(&plan->lock);
		if (waiting)
			ConditionVariableCancelSleep();
		return pos < plan->nwords;
	}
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
scan_candidates(Relation heap, Relation index, Snapshot snapshot, ValidationPlan *plan, Snapshot build,
				Candidate candidate, void *arg, File spill, pg_atomic_uint64 *total)
{
	TupleTableSlot *slot = table_slot_create(heap, NULL);
	SiftCdiValidation *moves = sift_cdi_validation_begin(snapshot);
	TableScanDesc scan = NULL;
	uint64		scanned = 0;
	BlockNumber completed = 0;
	BlockNumber base;
	uint64		bits;

	while (claim_word(plan, spill, &base, &bits))
	{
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
		completed += progress;
		sift_progress_build_count(completed, plan->selected);
		if (progress != 0)
			pgstat_progress_parallel_incr_param(PROGRESS_SCAN_BLOCKS_DONE, progress);
	}

done:
	SpinLockAcquire(&plan->lock);
	plan->completed += completed;
	SpinLockRelease(&plan->lock);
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
	Size		bytes;

	tuplestore_putvalues(c->rows, c->desc, &value, &isnull);
	bytes = MemoryContextMemAllocated(c->cx, true);
	c->peak = Max(c->peak, bytes);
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
	scan_candidates(w.heap, w.index, w.snapshot, (ValidationPlan *) ((char *) shared + shared->plan_offset),
					RestoreSnapshot(shared->build), send_candidate, handle, -1, &shared->scanned);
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
	workers = compute_parallel_worker(rel, selected, -1, Min(2, max_parallel_maintenance_workers));
	pfree(rel);
	if (workers == 0 || RelationGetParallelWorkers(heap, -1) != -1)
		return workers;
	estimate_rel_size(heap, NULL, &pages, &tuples, &allvisfrac);
	cpu = (pages > 0 ? tuples / pages : 0) * selected * cpu_tuple_cost;
	return cpu - cpu / sift_par_divisor(workers) > parallel_setup_cost ? workers : 0;
}

/* Membership, decoder, moves and scan state are private. The leader also keeps the serialized build snapshot and, in parallel, the candidate store. */
static Size
validation_bytes(const ValidationPlan *plan, Size build, Size reference, int workers)
{
	Size		local = VALIDATE_PARTICIPANT_KB * 1024 + build + sizeof(SnapshotData);
	Size		bytes = offsetof(SiftF2BuildSnapshot, snapshot) + build + reference + plan_size(plan->capacity) + (workers + 1) * local;

	if (workers)
		bytes += VALIDATE_STORE_KB * 1024 + workers * VALIDATE_QUEUE_BYTES + plan_size(plan->capacity) +
			MAXALIGN(offsetof(ValidationShared, build) + build) + (2 * workers + 1) * reference +
			(debug_query_string ? strlen(debug_query_string) + 1 : 0) + sizeof(SiftParLeader) +
			workers * (sizeof(SnapshotData) + sizeof(BufferUsage) + sizeof(WalUsage));
	return bytes;
}

static int
validate_parallel(ValidationInsert *ins, Snapshot snapshot, SiftF2BuildSnapshot *build, ValidationPlan *plan, File spill, int workers, uint64 *worker_blocks)
{
	SiftParLeader *leader = sift_par_enter(false);
	Size		offset = MAXALIGN(offsetof(ValidationShared, build) + build->bytes);
	ValidationShared *shared;
	CandidateRows c = {0};
	int			launched;

	if (!sift_par_setup(leader, "sift_f2_validate_worker", workers, offset + plan_size(plan->capacity),
						(Size) workers * VALIDATE_QUEUE_BYTES, snapshot))
		return 0;
	shared = leader->shared;
	shared->common = (SiftParCommon) {RelationGetRelid(ins->heap), RelationGetRelid(ins->index), true};
	shared->plan_offset = offset;
	pg_atomic_init_u64(&shared->scanned, 0);
#ifdef SIFT_TESTING
	pg_atomic_init_u64(&shared->blocks, 0);
#endif
	memcpy(shared->build, build->snapshot, build->bytes);
	memcpy((char *) shared + offset, plan, plan_size(plan->end));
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
		ValidationPlan *claims = (ValidationPlan *) ((char *) shared + offset);
		MemoryContext old;

		c.cx = AllocSetContextCreate(CurrentMemoryContext, "sift validation candidates", ALLOCSET_SMALL_SIZES);
		old = MemoryContextSwitchTo(c.cx);
		c.desc = CreateTemplateTupleDesc(1);
		TupleDescInitEntry(c.desc, 1, NULL, INT8OID, -1, 0);
		sift_tupdesc_finalize(c.desc);
		c.rows = tuplestore_begin_heap(false, false, VALIDATE_STORE_PAYLOAD_KB);
		c.peak = MemoryContextMemAllocated(c.cx, true);
		MemoryContextSwitchTo(old);
		scan_candidates(ins->heap, ins->index, snapshot, claims,
						RestoreSnapshot(build->snapshot), keep_candidate, &c, spill, &shared->scanned);
		collect_candidates(leader, &c);
		sift_par_wait(leader);
		plan->windows = claims->windows;
		plan->next = claims->next;
		plan->completed = claims->completed;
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
	elog(DEBUG1, "sift validation store: peak=%zu spill=%d", Max(c.peak, MemoryContextMemAllocated(c.cx, true)), !tuplestore_in_memory(c.rows));
	tuplestore_end(c.rows);
	MemoryContextDelete(c.cx);
	return launched;
}

uint64
sift_f2_validate_concurrent(Relation heap, Relation index, IndexInfo *info, Snapshot snapshot, ValidateIndexState *state,
							SiftF2BuildSnapshot *build)
{
	sift_phase_visit(sift_resource_id(col_build_validate, f2_validate_concurrent_visits, count));
	ValidationInsert ins = {.heap = heap,.index = index,.info = info,.state = state,.estate = CreateExecutorState()};
	int			workers = 0;
	uint64		worker_blocks = 0;
	BufferUsage before = pgBufferUsage;
	WalUsage	wal = pgWalUsage;
	Size		budget = sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 1);
	Size		reference = EstimateSnapshotSpace(snapshot);
	Size		reserved;
	File		spill = -1;
	ValidationPlan *plan = plan_validation(heap, &spill);
#ifdef SIFT_TESTING
	uint64		blocks = sift_f2_validation_heap_blocks(heap);
#endif

	sift_progress_build(index, index, "validate");
	sift_progress_build_count(0, plan->selected);
	pgstat_progress_update_param(PROGRESS_SCAN_BLOCKS_TOTAL, plan->selected);
	pgstat_progress_update_param(PROGRESS_SCAN_BLOCKS_DONE, 0);
	SIFT_F2_GATE(SIFT_F2_GATE_VALIDATE_PLAN);
	ins.slot = MakeSingleTupleTableSlot(RelationGetDescr(heap), &TTSOpsHeapTuple);
	ins.expr = GetPerTupleExprContext(ins.estate);
	ins.expr->ecxt_scantuple = ins.slot;
	ins.predicate = ExecPrepareQual(info->ii_Predicate, ins.estate);
	workers = plan->selected == 0 ? 0 : validation_workers(heap, plan->selected);
	while ((reserved = validation_bytes(plan, build->bytes, reference, workers)) > budget && workers > 0)
		workers--;
	if (reserved > budget)
		ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED),
						errmsg("sift: concurrent validation snapshots exceed the maintenance budget"),
						errdetail("Serial validation requires %zu bytes, but maintenance_work_mem allows %zu bytes.", reserved, budget),
						errhint("Increase maintenance_work_mem for this build.")));
	if (workers > 0)
		workers = validate_parallel(&ins, snapshot, build, plan, spill, workers, &worker_blocks);
	if (plan->selected != 0 && workers == 0)
	{
		pg_atomic_uint64 scanned;

		pg_atomic_init_u64(&scanned, 0);
		scan_candidates(heap, index, snapshot, plan, RestoreSnapshot(build->snapshot), insert_missing, &ins, spill, &scanned);
		state->htups = pg_atomic_read_u64(&scanned);
	}
	pgstat_progress_update_param(PROGRESS_SCAN_BLOCKS_DONE, plan->completed);
	SIFT_F2_GATE(SIFT_F2_GATE_VALIDATE_DONE);
#ifdef SIFT_TESTING
	elog(DEBUG1, "sift validation candidates: main_fork_blks=" UINT64_FORMAT " blocks_selected=%u",
		 worker_blocks + sift_f2_validation_heap_blocks(heap) - blocks, plan->selected);
#endif
	elog(DEBUG1, "sift validation plan: windows=%u words=%u capacity=%u queues=%d store_kb=%d claimed=%u completed=%u selected=%u reserved=%zu budget=%zu",
		 plan->windows, plan->nwords, plan->capacity, workers * VALIDATE_QUEUE_BYTES, workers ? VALIDATE_STORE_KB : 0,
		 plan->next, plan->completed, plan->selected, reserved, budget);
	elog(DEBUG1, "sift validation usage: hits=" INT64_FORMAT " reads=" INT64_FORMAT " dirty=" INT64_FORMAT " written=" INT64_FORMAT
		 " wal=" UINT64_FORMAT " plan_temp=%zu",
		 pgBufferUsage.shared_blks_hit - before.shared_blks_hit, pgBufferUsage.shared_blks_read - before.shared_blks_read,
		 pgBufferUsage.shared_blks_dirtied - before.shared_blks_dirtied, pgBufferUsage.shared_blks_written - before.shared_blks_written,
		 pgWalUsage.wal_bytes - wal.wal_bytes, spill >= 0 ? plan->nwords * sizeof(uint64) : 0);
	if (spill >= 0)
		FileClose(spill);
	pfree(plan);
	elog(DEBUG1, "sift concurrent validation: %d parallel workers, %.0f heap tuples, %.0f missing inserted",
		 workers, state->htups, state->tups_inserted);
	ExecDropSingleTupleTableSlot(ins.slot);
	FreeExecutorState(ins.estate);
	info->ii_ExpressionsState = NIL;
	info->ii_PredicateState = NULL;
	sift_progress_build_end();
	return worker_blocks;
}
