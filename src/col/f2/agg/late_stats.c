/*
 * col/f2/agg/late_stats.c - parallel-merged SIFT_TESTING counters for qual-first
 * aggregate materialization and dict/element-domain nested member processing.
 */
#include "postgres.h"

#ifdef SIFT_TESTING

#include "funcapi.h"
#include "port/atomics.h"
#include "utils/builtins.h"

#include "col/f2/agg/late_stats.h"
#include "core/shm/dsmreg.h"
#include "core/sift.h"

#define SIFT_EXEC_LATE_DSM_NAME	"sift_exec_late_stats_1"

typedef struct SharedExecLateStats
{
	pg_atomic_uint64 v[SIFT_EL_COUNT];
} SharedExecLateStats;

static SharedExecLateStats *shared_stats;
static bool shared_unavailable;
static uint64 local_stats[SIFT_EL_COUNT];

static void
exec_late_dsm_init(SIFT_DSM_INIT_ARGS)
{
	SharedExecLateStats *s = ptr;

	for (int i = 0; i < SIFT_EL_COUNT; i++)
		pg_atomic_init_u64(&s->v[i], 0);
}

static SharedExecLateStats *
exec_late_shared(void)
{
	if (shared_stats != NULL)
		return shared_stats;
	if (shared_unavailable)
		return NULL;
	shared_stats = sift_dsm_try(SIFT_EXEC_LATE_DSM_NAME, sizeof(SharedExecLateStats), exec_late_dsm_init);
	if (shared_stats == NULL)
		shared_unavailable = true;
	return shared_stats;
}

void
sift_exec_late_stat_add(SiftExecLateStatId id, uint64 n)
{
	SharedExecLateStats *s;

	if (n == 0 || id < 0 || id >= SIFT_EL_COUNT)
		return;
	s = exec_late_shared();
	if (s != NULL)
		pg_atomic_fetch_add_u64(&s->v[id], n);
	else
		local_stats[id] += n;
}

PG_FUNCTION_INFO_V1(sift_test_f2_exec_late_stats);

Datum
sift_test_f2_exec_late_stats(PG_FUNCTION_ARGS)
{
	const bool	reset = PG_GETARG_BOOL(0);
	SharedExecLateStats *s = exec_late_shared();
	Datum		vals[SIFT_EL_COUNT];
	bool		isnull[SIFT_EL_COUNT] = {false};
	TupleDesc	tupdesc;

	for (int i = 0; i < SIFT_EL_COUNT; i++)
	{
		uint64		v;

		if (s != NULL)
			v = reset ? pg_atomic_exchange_u64(&s->v[i], 0) : pg_atomic_read_u64(&s->v[i]);
		else
		{
			v = local_stats[i];
			if (reset)
				local_stats[i] = 0;
		}
		vals[i] = Int64GetDatum((int64) v);
	}
	SIFT_INVARIANT(get_call_result_type(fcinfo, NULL, &tupdesc) == TYPEFUNC_COMPOSITE,
				   "return type must be a row type");
	PG_RETURN_DATUM(HeapTupleGetDatum(heap_form_tuple(tupdesc, vals, isnull)));
}

#endif							/* SIFT_TESTING */
