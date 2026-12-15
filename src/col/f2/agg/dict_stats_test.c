/*
 * col/f2/agg/dict_stats_test.c - test-only SQL function for dictionary-domain
 * decode and execution counters (erased completely in release builds without
 * SIFT_TESTING).
 */
#include "postgres.h"

#ifdef SIFT_TESTING

#include "funcapi.h"

#include "col/dict_stats.h"
#include "col/f2/preagg/stats_test.h"
#include "core/sift.h"

SiftExecDictStats sift_exec_dict_stats;

PG_FUNCTION_INFO_V1(sift_test_exec_dict_stats);

Datum
sift_test_exec_dict_stats(PG_FUNCTION_ARGS)
{
	const SiftExecDictStats snap = sift_exec_dict_stats;
	const int64 vals[6] = {
		(int64) snap.code_u32_decodes,
		(int64) snap.code_i64_temps,
		(int64) snap.str_view_allocs,
		(int64) snap.group_batches,
		(int64) snap.dist_batches,
		(int64) snap.shared_batches
	};

	if (PG_GETARG_BOOL(0))
		memset(&sift_exec_dict_stats, 0, sizeof(sift_exec_dict_stats));
	return sift_test_return_i64_row(fcinfo, vals, 6);
}

#endif							/* SIFT_TESTING */
