/*
 * col/f2/agg/dict_stats_test.c - test-only SQL function for dictionary-domain
 * decode and execution counters (erased completely in release builds without
 * SIFT_TESTING).
 */
#include "postgres.h"

#ifdef SIFT_TESTING

#include "funcapi.h"

#include "col/granule/dict_stats.h"
#include "core/sift.h"

SiftExecDictStats sift_exec_dict_stats;

PG_FUNCTION_INFO_V1(sift_test_exec_dict_stats);

Datum
sift_test_exec_dict_stats(PG_FUNCTION_ARGS)
{
	const SiftExecDictStats snap = sift_exec_dict_stats;
	Datum		vals[6] = {
		Int64GetDatum((int64) snap.code_u32_decodes),
		Int64GetDatum((int64) snap.code_i64_temps),
		Int64GetDatum((int64) snap.str_view_allocs),
		Int64GetDatum((int64) snap.group_batches),
		Int64GetDatum((int64) snap.dist_batches),
		Int64GetDatum((int64) snap.shared_batches)
	};
	bool		isnull[6] = {false};
	TupleDesc	tupdesc;

	if (PG_GETARG_BOOL(0))
		memset(&sift_exec_dict_stats, 0, sizeof(sift_exec_dict_stats));
	SIFT_INVARIANT(get_call_result_type(fcinfo, NULL, &tupdesc) == TYPEFUNC_COMPOSITE,
				   "return type must be a row type");
	PG_RETURN_DATUM(HeapTupleGetDatum(heap_form_tuple(tupdesc, vals, isnull)));
}

#endif							/* SIFT_TESTING */
