/*
 * col/f2/l0/stats_test.c - test-only counts of the flushes of the level-0 slabs this backend made (shard_dir.h SiftL0Event): the slabs written out, those of heap references, the cold
 * chains of references a writer flushed before appending, the writes that went straight to level 1, and the hard-cap flushes a writer left to the one already running them.
 */
#include "postgres.h"

#ifdef SIFT_TESTING

#include "funcapi.h"

#include "col/f2/l0/shard_dir.h"
#include "core/host.h"

int64		sift_l0_events[SIFT_L0_NEVENTS];

PG_FUNCTION_INFO_V1(sift_test_f2_l0_stats);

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

#endif							/* SIFT_TESTING */
