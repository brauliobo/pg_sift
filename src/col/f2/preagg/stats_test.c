/*
 * col/f2/preagg/stats_test.c - test-only incremental refresh counters for
 * sift_preagg (erased completely in release builds without SIFT_TESTING).
 */
#include "postgres.h"

#ifdef SIFT_TESTING

#include "funcapi.h"

#include "col/f2/preagg/engine.h"
#include "col/f2/preagg/stats_test.h"
#include "core/sift.h"

SiftPreaggRefreshStats sift_preagg_refresh_stats;

PG_FUNCTION_INFO_V1(sift_test_f2_preagg_refresh_stats);
PG_FUNCTION_INFO_V1(sift_test_f2_preagg_build_stats);
PG_FUNCTION_INFO_V1(sift_test_f2_preagg_dir_stats);

Datum
sift_test_f2_preagg_refresh_stats(PG_FUNCTION_ARGS)
{
	const SiftPreaggRefreshStats snap = sift_preagg_refresh_stats;
	Datum		vals[5] = {
		Int64GetDatum(snap.base_granules_decoded),
		Int64GetDatum(snap.summary_granules_reused),
		Int64GetDatum(snap.lookup_exact_matches),
		Int64GetDatum(snap.summary_only_compaction_merges),
		Int64GetDatum(snap.payload_bytes_written)
	};
	bool		isnull[5] = {false};
	TupleDesc	tupdesc;

	if (PG_GETARG_BOOL(0))
		memset(&sift_preagg_refresh_stats, 0, sizeof(sift_preagg_refresh_stats));
	SIFT_INVARIANT(get_call_result_type(fcinfo, NULL, &tupdesc) == TYPEFUNC_COMPOSITE,
				   "return type must be a row type");
	PG_RETURN_DATUM(HeapTupleGetDatum(heap_form_tuple(tupdesc, vals, isnull)));
}

Datum
sift_test_f2_preagg_build_stats(PG_FUNCTION_ARGS)
{
	const SiftPreaggRefreshStats snap = sift_preagg_refresh_stats;
	const int64 probes = sift_preagg_engine_probes;
	Datum		vals[4] = {
		Int64GetDatum(snap.dict_reverse_lookups),
		Int64GetDatum(probes),
		Int64GetDatum(snap.pred_measure_decodes_skipped),
		Int64GetDatum(snap.pred_measure_decodes_unnecessary)
	};
	bool		isnull[4] = {false};
	TupleDesc	tupdesc;

	if (PG_GETARG_BOOL(0))
	{
		sift_preagg_refresh_stats.dict_reverse_lookups = 0;
		sift_preagg_refresh_stats.pred_measure_decodes_skipped = 0;
		sift_preagg_refresh_stats.pred_measure_decodes_unnecessary = 0;
		sift_preagg_engine_probes = 0;
	}
	SIFT_INVARIANT(get_call_result_type(fcinfo, NULL, &tupdesc) == TYPEFUNC_COMPOSITE,
				   "return type must be a row type");
	PG_RETURN_DATUM(HeapTupleGetDatum(heap_form_tuple(tupdesc, vals, isnull)));
}

Datum
sift_test_f2_preagg_dir_stats(PG_FUNCTION_ARGS)
{
	const SiftPreaggRefreshStats snap = sift_preagg_refresh_stats;
	Datum		vals[4] = {
		Int64GetDatum(snap.prior_payload_opens),
		Int64GetDatum(snap.base_rows_rescanned),
		Int64GetDatum(snap.payload_bytes_written),
		Int64GetDatum(snap.summary_granules_reused)
	};
	bool		isnull[4] = {false};
	TupleDesc	tupdesc;

	if (PG_GETARG_BOOL(0))
	{
		sift_preagg_refresh_stats.prior_payload_opens = 0;
		sift_preagg_refresh_stats.base_rows_rescanned = 0;
		sift_preagg_refresh_stats.payload_bytes_written = 0;
		sift_preagg_refresh_stats.summary_granules_reused = 0;
	}
	SIFT_INVARIANT(get_call_result_type(fcinfo, NULL, &tupdesc) == TYPEFUNC_COMPOSITE,
				   "return type must be a row type");
	PG_RETURN_DATUM(HeapTupleGetDatum(heap_form_tuple(tupdesc, vals, isnull)));
}

#endif							/* SIFT_TESTING */
