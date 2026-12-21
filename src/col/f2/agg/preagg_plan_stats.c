#include "postgres.h"

#ifdef SIFT_TESTING
#include "funcapi.h"

#include "col/f2/agg/preagg_plan_stats.h"
#include "core/host.h"

PG_FUNCTION_INFO_V1(sift_test_preagg_lookup_plan_stats);

Datum
sift_test_preagg_lookup_plan_stats(PG_FUNCTION_ARGS)
{
	const bool	reset = PG_GETARG_BOOL(0);
	Datum		vals[5];
	bool		isnull[5] = {false};
	TupleDesc	tupdesc;

	vals[0] = Int64GetDatum(sift_preagg_lookup_plan_stats.lookup_rel_walks);
	vals[1] = Int64GetDatum(sift_preagg_lookup_plan_stats.lookup_rel_nodes);
	vals[2] = Int64GetDatum(sift_preagg_lookup_plan_stats.lookup_rel_hits);
	vals[3] = Int64GetDatum(sift_preagg_lookup_plan_stats.cand_loads);
	vals[4] = Int64GetDatum(sift_preagg_lookup_plan_stats.cand_hits);
	if (reset)
		memset(&sift_preagg_lookup_plan_stats, 0, sizeof(sift_preagg_lookup_plan_stats));
	SIFT_INVARIANT(get_call_result_type(fcinfo, NULL, &tupdesc) == TYPEFUNC_COMPOSITE,
				   "return type must be a row type");
	return HeapTupleGetDatum(heap_form_tuple(BlessTupleDesc(tupdesc), vals, isnull));
}
#endif
