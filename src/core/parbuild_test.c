/*
 * core/parbuild_test.c - test-only SQL function of the barrier of the phases of a parallel build (core/parbuild.h), compiled only with SIFT_TESTING and registered by the pg_sift_test
 * extension. The leader and two workers join a SiftParBarrier and pass two phases; in each scenario one participant stops:
 *   ok      no one stops: both workers pass both phases
 *   error   worker 0 raises before its first arrival: the leader raises its error and passes no phase without it
 *   ghost   worker 0 is cancelled in its wait at the first phase, its arrival counted: worker 1, arriving after it left, does not pass the phase without the leader
 *   fatal   worker 0 exits (FATAL) once joined: the exit of its process leaves the barrier, and the leader raises its error
 *   cancel  the leader is cancelled while it waits for the workers to join, which wait for it until the end of the context stops them: it leaves the barrier and ends
 *           the context with no sleep left prepared on its memory
 */
#include "postgres.h"

#ifdef SIFT_TESTING

#include "access/parallel.h"
#include "access/xact.h"
#include "miscadmin.h"
#include "pgstat.h"
#include "storage/latch.h"
#include "utils/builtins.h"
#include "utils/wait_event.h"

#include "core/parbuild.h"

#define KEY_TEST	UINT64CONST(0x5100000000000101)
#define WORKERS		2

typedef enum Scenario
{
	OK,
	ERROR_JOINED,
	GHOST,
	FATAL_JOINED,
	CANCEL
} Scenario;

static const char *const scenarios[] = {"ok", "error", "ghost", "fatal", "cancel"};

typedef struct BarrierTest
{
	SiftParBarrier b;
	Scenario	scenario;
	pg_atomic_uint32 passed;	/* phases the workers passed */
	pg_atomic_uint32 first_gone;	/* worker 0 left the barrier */
	pg_atomic_uint32 tested;	/* worker 1 tried its first phase */
	pg_atomic_uint32 held;	/* the leader holds its interrupts */
	ConditionVariable cv;
} BarrierTest;

static void
flag(BarrierTest *t, pg_atomic_uint32 *f)
{
	pg_atomic_write_u32(f, 1);
	ConditionVariableBroadcast(&t->cv);
}

static void
await_flag(BarrierTest *t, pg_atomic_uint32 *f)
{
	ConditionVariablePrepareToSleep(&t->cv);
	while (pg_atomic_read_u32(f) == 0)
		ConditionVariableSleep(&t->cv, WAIT_EVENT_PARALLEL_CREATE_INDEX_SCAN);
	ConditionVariableCancelSleep();
}

/* A cancel the next wait of the process takes, as pg_cancel_backend's */
static void
cancel_self(void)
{
	QueryCancelPending = true;
	InterruptPending = true;
	SetLatch(MyLatch);
}

static void
first_worker(BarrierTest *t, SiftParMember *m)
{
	if (t->scenario == ERROR_JOINED)
		ereport(ERROR, errcode(ERRCODE_INTERNAL_ERROR), errmsg("participant 0 of the test failed"));
	if (t->scenario == FATAL_JOINED)
		ereport(FATAL, errcode(ERRCODE_ADMIN_SHUTDOWN), errmsg("participant 0 of the test exited"));
	if (t->scenario == GHOST)
	{
		await_flag(t, &t->held);
		cancel_self();
	}
	if (sift_par_barrier_arrive(m, WAIT_EVENT_PARALLEL_CREATE_INDEX_SCAN))
		pg_atomic_fetch_add_u32(&t->passed, 1);
	if (sift_par_barrier_arrive(m, WAIT_EVENT_PARALLEL_CREATE_INDEX_SCAN))
		pg_atomic_fetch_add_u32(&t->passed, 1);
}

static void
second_worker(BarrierTest *t, SiftParMember *m)
{
	if (t->scenario == GHOST)
		await_flag(t, &t->first_gone);
	if (sift_par_barrier_arrive(m, WAIT_EVENT_PARALLEL_CREATE_INDEX_SCAN))
		pg_atomic_fetch_add_u32(&t->passed, 1);
	flag(t, &t->tested);
	if (sift_par_barrier_arrive(m, WAIT_EVENT_PARALLEL_CREATE_INDEX_SCAN))
		pg_atomic_fetch_add_u32(&t->passed, 1);
}

PGDLLEXPORT void sift_test_par_barrier_worker(dsm_segment *seg, shm_toc *toc);

void
sift_test_par_barrier_worker(dsm_segment *seg, shm_toc *toc)
{
	BarrierTest *t = shm_toc_lookup(toc, KEY_TEST, false);
	SiftParMember m;

	if (t->scenario == CANCEL)
	{
		await_flag(t, &t->tested);
		return;
	}
	sift_par_barrier_join(&m, &t->b, NULL);
	PG_TRY();
	{
		if (ParallelWorkerNumber == 0)
			first_worker(t, &m);
		else
			second_worker(t, &m);
		sift_par_barrier_finish(&m);
	}
	PG_FINALLY();
	{
		sift_par_barrier_leave(&m);
		if (ParallelWorkerNumber == 0)
			flag(t, &t->first_gone);
	}
	PG_END_TRY();
}

static Scenario
scenario_of(const char *name)
{
	for (int s = 0; s < lengthof(scenarios); s++)
		if (strcmp(name, scenarios[s]) == 0)
			return (Scenario) s;
	ereport(ERROR, errcode(ERRCODE_INVALID_PARAMETER_VALUE), errmsg("unknown barrier scenario \"%s\"", name));
}

/* The leader: in the ghost scenario it arrives only once worker 1 tried its phase, its interrupts held before worker 0 fails so that the error of worker 0 waits until then */
static void
lead(BarrierTest *t, SiftParMember *m)
{
	if (t->scenario == GHOST)
	{
		HOLD_INTERRUPTS();
		flag(t, &t->held);
		await_flag(t, &t->tested);
		RESUME_INTERRUPTS();
		ereport(NOTICE, errmsg("phases passed without the leader: %u", pg_atomic_read_u32(&t->passed)));
	}
	if (t->scenario == CANCEL)
		cancel_self();
	sift_par_barrier_await(m, WORKERS + 1, WAIT_EVENT_PARALLEL_CREATE_INDEX_SCAN);
	sift_par_barrier_lead(m, WAIT_EVENT_PARALLEL_CREATE_INDEX_SCAN);
	sift_par_barrier_lead(m, WAIT_EVENT_PARALLEL_CREATE_INDEX_SCAN);
	sift_par_barrier_finish(m);
}

PG_FUNCTION_INFO_V1(sift_test_par_barrier);

Datum
sift_test_par_barrier(PG_FUNCTION_ARGS)
{
	ParallelContext *pcxt;
	BarrierTest *t;
	SiftParMember m = {0};
	uint32		passed = 0;

	EnterParallelMode();
	pcxt = CreateParallelContext("pg_sift", "sift_test_par_barrier_worker", WORKERS);
	shm_toc_estimate_chunk(&pcxt->estimator, sizeof(BarrierTest));
	shm_toc_estimate_keys(&pcxt->estimator, 1);
	InitializeParallelDSM(pcxt);
	t = shm_toc_allocate(pcxt->toc, sizeof(BarrierTest));
	*t = (BarrierTest) {.scenario = scenario_of(text_to_cstring(PG_GETARG_TEXT_PP(0)))};
	sift_par_barrier_init(&t->b);
	pg_atomic_init_u32(&t->passed, 0);
	pg_atomic_init_u32(&t->first_gone, 0);
	pg_atomic_init_u32(&t->tested, 0);
	pg_atomic_init_u32(&t->held, 0);
	ConditionVariableInit(&t->cv);
	shm_toc_insert(pcxt->toc, KEY_TEST, t);
	sift_par_barrier_join(&m, &t->b, pcxt);
	PG_TRY();
	{
		LaunchParallelWorkers(pcxt);
		WaitForParallelWorkersToAttach(pcxt);
		if (pcxt->nworkers_launched != WORKERS)
			ereport(ERROR, errcode(ERRCODE_INSUFFICIENT_RESOURCES), errmsg("the barrier test needs %d parallel workers", WORKERS));
		lead(t, &m);
		WaitForParallelWorkersToFinish(pcxt);
		passed = pg_atomic_read_u32(&t->passed);
	}
	PG_FINALLY();
	{
		sift_par_barrier_leave(&m);
		DestroyParallelContext(pcxt);
		ExitParallelMode();
	}
	PG_END_TRY();
	PG_RETURN_INT32((int32) passed);
}

#endif							/* SIFT_TESTING */
