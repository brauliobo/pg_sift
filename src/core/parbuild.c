/*
 * core/parbuild.c - the parallel context of a parallel CREATE INDEX (core/parbuild.h).
 */
#include "postgres.h"

#include "core/progress.h"

#include "access/genam.h"
#include "access/parallel.h"
#include "access/relation.h"
#include "access/table.h"
#include "access/xact.h"
#include "catalog/index.h"
#include "optimizer/optimizer.h"
#include "pgstat.h"
#include "postmaster/bgworker.h"
#include "storage/condition_variable.h"
#include "storage/ipc.h"
#include "tcop/tcopprot.h"
#include "utils/snapmgr.h"
#include "utils/wait_event.h"

#include "core/build_guard.h"
#include "core/host.h"
#include "core/shm/budget.h"
#include "core/parbuild.h"
#include "core/maint/sched.h"
#include "core/shm/dsmreg.h"

#define KEY_SHARED		UINT64CONST(0x5100000000000001)
#define KEY_PARTS		UINT64CONST(0x5100000000000002)
#define KEY_WAL_USAGE	UINT64CONST(0x5100000000000003)
#define KEY_BUFFER_USAGE UINT64CONST(0x5100000000000004)
#define KEY_SNAPSHOT	UINT64CONST(0x5100000000000005)
#define KEY_PROGRESS UINT64CONST(0x5100000000000007)
#define KEY_QUERY_TEXT	UINT64CONST(0x5100000000000006)

#ifdef SIFT_TESTING
int			sift_test_par_workers = 0;
#endif

SiftParLeader *
sift_par_enter(bool concurrent)
{
	SiftParLeader *ldr = palloc0(sizeof(SiftParLeader));

	ldr->snapshot = concurrent ? RegisterSnapshot(GetTransactionSnapshot()) : SnapshotAny;
	EnterParallelMode();
	return ldr;
}

bool
sift_par_setup(SiftParLeader *ldr, const char *worker, int nworkers, Size shared_size, Size parts_size, Snapshot snapshot)
{
	ParallelContext *pcxt = ldr->pcxt = CreateParallelContext("pg_sift", worker, nworkers);
	Size		snaplen = snapshot ? EstimateSnapshotSpace(snapshot) : 0;
	SiftProgressHandle progress = sift_progress_plan(nworkers);
	int			nkeys = 4 + (progress.slot >= 0) + (snaplen != 0) + (debug_query_string != NULL);

	if (progress.slot >= 0)
		shm_toc_estimate_chunk(&pcxt->estimator, sizeof(progress));
	shm_toc_estimate_chunk(&pcxt->estimator, shared_size);
	shm_toc_estimate_chunk(&pcxt->estimator, parts_size);
	shm_toc_estimate_chunk(&pcxt->estimator, mul_size(sizeof(WalUsage), nworkers));
	shm_toc_estimate_chunk(&pcxt->estimator, mul_size(sizeof(BufferUsage), nworkers));
	if (snaplen)
		shm_toc_estimate_chunk(&pcxt->estimator, snaplen);
	if (debug_query_string)
		shm_toc_estimate_chunk(&pcxt->estimator, strlen(debug_query_string) + 1);
	shm_toc_estimate_keys(&pcxt->estimator, nkeys);
	InitializeParallelDSM(pcxt);
	if (pcxt->seg == NULL)
	{
		sift_progress_launched(0);
		sift_par_end(ldr);
		return false;
	}
	if (progress.slot >= 0)
	{
		SiftProgressHandle *key = shm_toc_allocate(pcxt->toc, sizeof(progress));

		*key = progress;
		shm_toc_insert(pcxt->toc, KEY_PROGRESS, key);
	}
	ldr->shared = shm_toc_allocate(pcxt->toc, shared_size);
	ldr->parts = shm_toc_allocate(pcxt->toc, parts_size);
	ldr->walusage = shm_toc_allocate(pcxt->toc, mul_size(sizeof(WalUsage), nworkers));
	ldr->bufferusage = shm_toc_allocate(pcxt->toc, mul_size(sizeof(BufferUsage), nworkers));
	shm_toc_insert(pcxt->toc, KEY_SHARED, ldr->shared);
	shm_toc_insert(pcxt->toc, KEY_PARTS, ldr->parts);
	shm_toc_insert(pcxt->toc, KEY_WAL_USAGE, ldr->walusage);
	shm_toc_insert(pcxt->toc, KEY_BUFFER_USAGE, ldr->bufferusage);
	if (snaplen)
	{
		char	   *snap = shm_toc_allocate(pcxt->toc, snaplen);

		SerializeSnapshot(snapshot, snap);
		shm_toc_insert(pcxt->toc, KEY_SNAPSHOT, snap);
	}
	if (debug_query_string)
	{
		char	   *query = shm_toc_allocate(pcxt->toc, strlen(debug_query_string) + 1);

		strcpy(query, debug_query_string);
		shm_toc_insert(pcxt->toc, KEY_QUERY_TEXT, query);
	}
	return true;
}

double
sift_par_divisor(int nworkers)
{
	double		divisor = Max(nworkers, 1);

	if (nworkers > 0 && parallel_leader_participation)
		divisor = nworkers + Max(1.0 - 0.3 * nworkers, 0.0);
	return divisor;
}

int
sift_par_launch_workers(SiftParLeader *ldr)
{
	SiftParCommon *common = ldr->shared;

	ldr->paced = sift_f2_pace_capture(&common->pace);
	LaunchParallelWorkers(ldr->pcxt);
	sift_progress_launched(ldr->pcxt->nworkers_launched);
#ifdef SIFT_TESTING
	sift_test_par_workers = ldr->pcxt->nworkers_launched;
	if (sift_test_par_workers > 0)
		elog(DEBUG1, "sift test: launched %d PG parallel helpers", sift_test_par_workers);
#endif
	ldr->aux_workers = ldr->pcxt->nworkers_launched;
	sift_maint_aux_workers(ldr->aux_workers);
	return ldr->pcxt->nworkers_launched;
}

bool
sift_par_launch(SiftParLeader *ldr, const char *what, Relation index, int nworkers, SiftParMember *phase)
{
	ParallelContext *pcxt = ldr->pcxt;
	volatile bool attached = false;

	SIFT_INVARIANT(phase == NULL || phase->joined, "parallel build: leader must join the barrier before launch");
	PG_TRY();
	{
		if (sift_par_launch_workers(ldr) != 0)
		{
#ifdef SIFT_TESTING
			if (sift_test_dsm_fail != NULL && strstr(sift_test_dsm_fail, "parallel_attach") != NULL)
			{
				QueryCancelPending = true;
				InterruptPending = true;
			}
#endif
			sift_progress_wait(WAIT_EVENT_BGWORKER_STARTUP);
			WaitForParallelWorkersToAttach(pcxt);
			sift_progress_wait(0);
			ereport(DEBUG1, errmsg("building %s index \"%s\" with %d parallel workers", what, RelationGetRelationName(index),
								   pcxt->nworkers_launched));
			if (pcxt->nworkers_launched < nworkers)
				ereport(DEBUG1, errmsg("%s index \"%s\": %d of the %d parallel workers requested could not be launched", what,
									   RelationGetRelationName(index), nworkers - pcxt->nworkers_launched, nworkers));
			attached = true;
		}
		else
			ereport(DEBUG1, errmsg("building %s index \"%s\" without parallel workers: none could be launched", what,
								   RelationGetRelationName(index)));
	}
	PG_FINALLY();
	{
		if (!attached)
		{
			if (phase != NULL)
				sift_par_barrier_leave(phase);
			sift_par_end(ldr);
		}
	}
	PG_END_TRY();
	return attached;
}

void
sift_par_wait(SiftParLeader *ldr)
{
	sift_progress_wait(WAIT_EVENT_PARALLEL_FINISH);
	WaitForParallelWorkersToFinish(ldr->pcxt);
	sift_progress_wait(0);
	sift_maint_aux_workers(-ldr->aux_workers);
	ldr->aux_workers = 0;
	uint64		worker_wal = 0;

	sift_progress_pause();
	for (int w = 0; w < ldr->pcxt->nworkers_launched; w++)
	{
		InstrAccumParallelQuery(&ldr->bufferusage[w], &ldr->walusage[w]);
		worker_wal += ldr->walusage[w].wal_bytes;
	}
	if (ldr->paced && worker_wal > 0)
		sift_f2_pace_advance_wal(worker_wal);
	sift_progress_resume();
}

void
sift_par_terminate(SiftParLeader *ldr)
{
	for (int w = 0; w < ldr->pcxt->nworkers_launched; w++)
		TerminateBackgroundWorker(ldr->pcxt->worker[w].bgwhandle);
}

void
sift_par_stop(SiftParLeader *ldr)
{
	HOLD_INTERRUPTS();
	sift_par_terminate(ldr);
	for (int w = 0; w < ldr->pcxt->nworkers_launched; w++)
		(void) WaitForBackgroundWorkerShutdown(ldr->pcxt->worker[w].bgwhandle);
	RESUME_INTERRUPTS();
}

void
sift_par_end(SiftParLeader *ldr)
{
	Snapshot snapshot = ldr->snapshot;

	ConditionVariableCancelSleep();
	sift_maint_aux_workers(-ldr->aux_workers);
	ldr->aux_workers = 0;
	if (ldr->pcxt != NULL)
		DestroyParallelContext(ldr->pcxt);
	ExitParallelMode();
	if (IsMVCCSnapshot(snapshot))
		UnregisterSnapshot(snapshot);
}

void
sift_par_worker_begin(SiftParWorker *w, shm_toc *toc)
{
	SiftParCommon *common;
	char	   *snap;

	sift_parallel_check_build();
	snap = shm_toc_lookup(toc, KEY_SNAPSHOT, true);
	w->toc = toc;
	w->shared = shm_toc_lookup(toc, KEY_SHARED, false);
	w->parts = shm_toc_lookup(toc, KEY_PARTS, false);
	common = w->shared;
	w->heaplock = common->heaplock != NoLock ? common->heaplock :
		(common->isconcurrent ? ShareUpdateExclusiveLock : ShareLock);
	/*
	 * The build's own lock, which the leader holds already (group locking grants it to the worker without an xid): the index is being created or rebuilt in the transaction of the
	 * leader. A merge of segments outside a build must not come here: a worker cannot take AccessExclusiveLock on an index the leader does not hold, nor assign an xid
	 * ("cannot assign transaction IDs during a parallel operation"); the merge workers below read under AccessShareLock and the leader holds the exclusive lock.
	 */
	w->indexlock = common->indexlock != NoLock ? common->indexlock :
		(common->isconcurrent ? RowExclusiveLock : AccessExclusiveLock);
	debug_query_string = shm_toc_lookup(toc, KEY_QUERY_TEXT, true);
	pgstat_report_activity(STATE_RUNNING, debug_query_string);
	if (!OidIsValid(common->heaprelid))
	{
		/* the merge of segments, or a check: the leader holds the index or the sift_table, which the worker reads */
		w->heap = NULL;
		w->index = relation_open(common->indexrelid, AccessShareLock);
		w->indexlock = AccessShareLock;
		w->info = NULL;
	}
	else if (!OidIsValid(common->indexrelid))
	{
		/* the load of a table: the leader holds the lock of an insert */
		w->heaplock = common->heaplock != NoLock ? common->heaplock : RowExclusiveLock;
		w->heap = table_open(common->heaprelid, w->heaplock);
		w->index = NULL;
		w->info = NULL;
	}
	else
	{
		w->heap = table_open(common->heaprelid, w->heaplock);
		if (common->heaprelid == common->indexrelid)
		{
			/* maintenance parallel build on a sift_table (heap == summaries): open once under leader-compatible lock */
			w->index = w->heap;
			w->indexlock = NoLock;
			w->info = NULL;
		}
		else
		{
			w->index = index_open(common->indexrelid, w->indexlock);
			w->info = BuildIndexInfo(w->index);
			w->info->ii_Concurrent = common->isconcurrent;
		}
	}
	w->restored = snap != NULL;
	w->snapshot = snap ? RegisterSnapshot(RestoreSnapshot(snap)) : SnapshotAny;
	InstrStartParallelQuery();
	sift_f2_pace_attach_parallel(&common->pace);
	SiftProgressHandle *key = shm_toc_lookup(toc, KEY_PROGRESS, true);

	if (key)
		sift_progress_attach(*key, ParallelWorkerNumber + 1);
}

void
sift_par_worker_end(SiftParWorker *w)
{
	sift_f2_pace_detach_parallel();
	sift_progress_detach();
	InstrEndParallelQuery(&((BufferUsage *) shm_toc_lookup(w->toc, KEY_BUFFER_USAGE, false))[ParallelWorkerNumber],
						  &((WalUsage *) shm_toc_lookup(w->toc, KEY_WAL_USAGE, false))[ParallelWorkerNumber]);
	if (w->restored)
		UnregisterSnapshot(w->snapshot);
	if (w->index && w->index != w->heap)
		relation_close(w->index, w->indexlock);
	if (w->heap)
		table_close(w->heap, w->heaplock);
}

static SiftParMember *members;

static void
members_exit(int code, Datum arg)
{
	while (members != NULL)
		sift_par_barrier_leave(members);
}

void
sift_par_barrier_init(SiftParBarrier *b)
{
	BarrierInit(&b->barrier, 0);
	pg_atomic_init_u32(&b->joined, 0);
	pg_atomic_init_u32(&b->aborted, 0);
	ConditionVariableInit(&b->joined_cv);
}

void
sift_par_barrier_join(SiftParMember *m, SiftParBarrier *b, ParallelContext *pcxt)
{
	static bool hooked;

	*m = (SiftParMember) {.b = b,.pcxt = pcxt,.joined = true};
	if (pcxt == NULL)
	{
		if (!hooked)
			sift_shm_register_before_exit(members_exit, 0);
		hooked = true;
		m->next = members;
		members = m;
	}
	(void) BarrierAttach(&b->barrier);
	pg_atomic_fetch_add_u32(&b->joined, 1);
	ConditionVariableBroadcast(&b->joined_cv);
}

static bool
aborted(SiftParMember *m)
{
	return pg_atomic_read_u32(&m->b->aborted) != 0;
}

/* The leader's: the participant that aborted sends its error, which the wait for the workers raises */
static void
raise_abort(SiftParMember *m)
{
	ParallelContext *pcxt = m->pcxt;

	Assert(pcxt != NULL);
	sift_par_barrier_leave(m);
	WaitForParallelWorkersToFinish(pcxt);
	ereport(ERROR, errcode(ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE), errmsg("a participant of a parallel build stopped without an error"),
			errhint("More details may be available in the server log; run the statement again."));
}

void
sift_par_barrier_await(SiftParMember *m, int nparticipants, uint32 wait_event)
{
	SiftParBarrier *b = m->b;

	sift_progress_wait(wait_event);
	ConditionVariablePrepareToSleep(&b->joined_cv);
	while (pg_atomic_read_u32(&b->joined) < (uint32) nparticipants && !aborted(m))
		ConditionVariableSleep(&b->joined_cv, wait_event);
	ConditionVariableCancelSleep();
	sift_progress_wait(0);
	if (aborted(m))
		raise_abort(m);
}

bool
sift_par_barrier_arrive(SiftParMember *m, uint32 wait_event)
{
	if (!aborted(m))
	{
		sift_progress_wait(wait_event);
		(void) BarrierArriveAndWait(&m->b->barrier, wait_event);
		sift_progress_wait(0);
	}
	return !aborted(m);
}

void
sift_par_barrier_lead(SiftParMember *m, uint32 wait_event)
{
	if (!sift_par_barrier_arrive(m, wait_event))
		raise_abort(m);
}

void
sift_par_barrier_finish(SiftParMember *m)
{
	for (SiftParMember **at = &members; *at != NULL; at = &(*at)->next)
		if (*at == m)
		{
			*at = m->next;
			break;
		}
	m->joined = false;
	BarrierDetach(&m->b->barrier);
}

void
sift_par_barrier_leave(SiftParMember *m)
{
	if (!m->joined)
		return;
	ConditionVariableCancelSleep();
	(void) pg_atomic_exchange_u32(&m->b->aborted, 1);
	ConditionVariableBroadcast(&m->b->joined_cv);
	sift_par_barrier_finish(m);
}
