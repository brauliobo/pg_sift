/*
 * col/f2/l0/stats_test.c - test-only counts of the flushes of the level-0 slabs this backend made (shard_dir.h SiftL0Event): the slabs written out, those of heap references, the cold
 * chains of references a writer flushed before appending, the writes that went straight to level 1, and the hard-cap flushes a writer left to the one already running them.
 */
#include "postgres.h"

#ifdef SIFT_TESTING

#include "executor/instrument.h"
#include "funcapi.h"
#include "utils/builtins.h"
#include "utils/fmgrprotos.h"

#include "col/f2/cache.h"
#include "col/f2/l0/shard_dir.h"
#include "col/f2/test_int.h"
#include "core/host.h"

int64		sift_l0_events[SIFT_L0_NEVENTS];

PG_FUNCTION_INFO_V1(sift_test_f2_l0_stats);
PG_FUNCTION_INFO_V1(sift_test_f2_l0_plan_probe);

/* (reset): the counts since the last reset, which a true reset starts again after reading */
Datum
sift_test_f2_l0_stats(PG_FUNCTION_ARGS)
{
	Datum		d[SIFT_L0_NEVENTS];
	bool		nulls[SIFT_L0_NEVENTS] = {false};
	TupleDesc	desc;

	SIFT_INVARIANT(get_call_result_type(fcinfo, NULL, &desc) == TYPEFUNC_COMPOSITE, "return type must be a row type");
	for (int i = 0; i < SIFT_L0_NEVENTS; i++)
		d[i] = Int64GetDatum(sift_l0_events[i]);
	if (PG_GETARG_BOOL(0))
		memset(sift_l0_events, 0, sizeof(sift_l0_events));
	PG_RETURN_DATUM(HeapTupleGetDatum(heap_form_tuple(desc, d, nulls)));
}

Datum
sift_test_f2_l0_plan_probe(PG_FUNCTION_ARGS)
{
	Relation	rel = f2t_open_index(fcinfo, AccessShareLock);
	const SiftPlanSnapshot *plan = sift_plan_cache_get(rel, CurrentMemoryContext);
	bool		before = sift_plan_has_l0(rel, &plan, CurrentMemoryContext);
	uint64		version = plan->manifest_version;
	const BufferUsage io = pgBufferUsage;
	int64		blocks;
	bool		after;

	(void) sift_plan_has_l0(rel, &plan, CurrentMemoryContext);
	blocks = pgBufferUsage.shared_blks_hit - io.shared_blks_hit +
		pgBufferUsage.shared_blks_read - io.shared_blks_read;
	if (PG_GETARG_INT64(1) != 0)
		DirectFunctionCall1(pg_advisory_xact_lock_int8, PG_GETARG_DATUM(1));
	after = sift_plan_has_l0(rel, &plan, CurrentMemoryContext);
	index_close(rel, NoLock);
	PG_RETURN_TEXT_P(cstring_to_text(psprintf("%d|" UINT64_FORMAT "|%d|" UINT64_FORMAT "|" INT64_FORMAT,
												before, version, after, plan->manifest_version, blocks)));
}

#endif							/* SIFT_TESTING */
