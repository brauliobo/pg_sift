#include "postgres.h"
#include "core/bounds.h"

#include "access/parallel.h"
#include "miscadmin.h"
#include "storage/lmgr.h"
#include "storage/lwlock.h"
#include "utils/memutils.h"

#include "col/f2/gbuf/gbuf.h"
#include "col/f2/vacuum/parallel.h"
#include "core/maint/options.h"
#include "core/memtrack.h"
#include "core/parbuild.h"
#include "core/horizon.h"
#include "core/shm/dsmreg.h"
#include "table/f2/vac_runs.h"

#define SIFT_MAINT_COMMIT_TRANCHE	"sift_f2_maint_commit"

static int
maint_commit_tranche(void)
{
	static int	tranche = 0;

	if (tranche <= 0)
		tranche = sift_tranche_shared(SIFT_MAINT_COMMIT_TRANCHE);
	return tranche;
}

static LWLock *maint_par_commit_lock;

bool
sift_maint_par_commit_lock(void)
{
	if (maint_par_commit_lock == NULL)
		return false;
	LWLockAcquire(maint_par_commit_lock, LW_EXCLUSIVE);
	return true;
}

void
sift_maint_par_commit_unlock(uint32 holdoff)
{
	if (maint_par_commit_lock == NULL)
		return;
	InterruptHoldoffCount = Max(InterruptHoldoffCount, holdoff + 1);
	LWLockRelease(maint_par_commit_lock);
}

typedef struct MaintQueue
{
	SiftParCommon common;
	pg_atomic_uint32 next;
	int			slice_kb;
	int			commit_tranche;
	LWLock		commit_lock;
} MaintQueue;

static void
drain(Relation rel, MaintQueue *queue, SiftMaintWindow *window)
{
	sift_phase_visit(sift_resource_id(core_maint_partition, drain_visits, count));
	SiftF2Store *store = sift_f2_store_open(rel);
	bool		table = rel->rd_index == NULL;
	MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift partition compaction");
	LOCKMODE	mode = sift_maint_step_lock(SIFT_MK_COMPACT_PART, window->entries[0].part_id);
	LWLock	   *prev_commit_lock = maint_par_commit_lock;
	int			saved;

	LockRelation(rel, mode);
	saved = sift_maint_set_slice_kb(queue->slice_kb);
	maint_par_commit_lock = &queue->commit_lock;
	PG_TRY();
	{
		for (;;)
		{
			uint32		i = pg_atomic_fetch_add_u32(&queue->next, 1);

			if (i >= window->n)
				break;
			CHECK_FOR_INTERRUPTS();
			if (table)
			{
				MemoryContext old = MemoryContextSwitchTo(cx);
				bool deferred = sift_vac_settle(rel, store, &window->entries[i], window->horizon, window->raw,
												window->target, window->aggressive, window->keep_dead, &(uint64) {UINT64_MAX});

				window->steps[i] = deferred ? SIFT_MSTEP_DEFERRED : SIFT_MSTEP_DONE;
				MemoryContextSwitchTo(old);
			}
			else
				window->steps[i] = sift_compact_foreground(rel, &store->spec, &window->entries[i], window->horizon,
													  window->cut, cx, UINT64_MAX, &window->written[i],
													  false, window->backpressure, NULL);
			MemoryContextReset(cx);
		}
	}
	PG_FINALLY();
	{
		maint_par_commit_lock = prev_commit_lock;
		(void) sift_maint_set_slice_kb(saved);
		UnlockRelation(rel, mode);
	}
	PG_END_TRY();
	MemoryContextDelete(cx);
}

PGDLLEXPORT void sift_maint_partition_worker(dsm_segment *seg, shm_toc *toc);

void
sift_maint_partition_worker(dsm_segment *seg, shm_toc *toc)
{
	SiftParWorker w;

	sift_par_worker_begin(&w, toc);
	sift_tranche_register(((MaintQueue *) w.shared)->commit_tranche, SIFT_MAINT_COMMIT_TRANCHE);
	if (w.heap)
	{
		sift_f2_pin_cache_off(true);
		sift_horizon_vacuum_read_begin(w.heap);
		drain(w.heap, w.shared, w.parts);
		sift_horizon_vacuum_read_end(w.heap);
		sift_f2_pin_cache_off(false);
	}
	else
		drain(w.index, w.shared, w.parts);
	sift_par_worker_end(&w);
}

bool
sift_maint_window(Relation rel, SiftMaintWindow *window)
{
	int			n = Min(window->n, max_parallel_maintenance_workers);
	Size		budget = sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 1);
	Size		reserved = sizeof(MaintQueue) + 2 * sizeof(*window);
	SiftParLeader *leader;
	MaintQueue *queue;

	n = Min(n, max_parallel_workers + 1);
	n = Min(n, (int) ((budget - Min(budget, reserved)) / SIFT_MEM_MIN_MAINT_BYTES));
	if (n < 2 || IsInParallelMode() || RelationUsesLocalBuffers(rel))
		return false;
	leader = sift_par_enter(false);
	if (!sift_par_setup(leader, "sift_maint_partition_worker", n - 1, sizeof(MaintQueue), sizeof(*window), NULL))
	{
		pfree(leader);
		return false;
	}
	queue = leader->shared;
	queue->common = rel->rd_index ? (SiftParCommon) {.indexrelid = RelationGetRelid(rel)} :
		(SiftParCommon) {.heaprelid = RelationGetRelid(rel)};
	queue->slice_kb = (budget - reserved) / n / 1024;
	queue->commit_tranche = maint_commit_tranche();
	LWLockInitialize(&queue->commit_lock, queue->commit_tranche);
	pg_atomic_init_u32(&queue->next, 0);
	memcpy(leader->parts, window, sizeof(*window));
	bool launched = sift_par_launch(leader, "maintenance", rel, n - 1, NULL);

	if (launched)
	{
		PG_TRY();
		{
			drain(rel, queue, leader->parts);
			sift_par_wait(leader);
			memcpy(window, leader->parts, sizeof(*window));
		}
		PG_FINALLY();
		{
			sift_par_end(leader);
		}
		PG_END_TRY();
	}
	pfree(leader);
	return launched;
}

bool
sift_maint_index_window(Relation rel, SiftMaintWindow *window, const SiftPartitionEntry *entries, int remaining)
{
	sift_phase_visit(sift_resource_id(core_maint_partition, index_window_visits, count));
	int			n = 0;

	/* High-delta folds spend a single allowance in manifest order. */
	while (n < Min(remaining, SIFT_MAINT_WINDOW) && !(entries[n].flags & SIFT_PARTENTRY_HAS_COL_DELTA))
		n++;
	window->n = Max(n, 1);
	if (n < 2)
		return false;
	memcpy(window->entries, entries, n * sizeof(*entries));
	memset(window->written, 0, n * sizeof(uint64));
	return sift_maint_window(rel, window);
}
