/*
 * col/dict_stats.h - test-only counters for dictionary-domain decoding
 * and execution (erased in release builds without SIFT_TESTING).
 */
#ifndef SIFT_COL_DICT_STATS_H
#define SIFT_COL_DICT_STATS_H

#include "core/host.h"

#ifdef SIFT_TESTING

typedef struct SiftExecDictStats
{
	uint64		code_u32_decodes;
	uint64		code_i64_temps;
	uint64		str_view_allocs;
	uint64		group_batches;
	uint64		dist_batches;
	uint64		shared_batches;
} SiftExecDictStats;

extern SiftExecDictStats sift_exec_dict_stats;

#define SIFT_EXEC_DICT_STAT_INC(field) (__atomic_fetch_add(&sift_exec_dict_stats.field, 1, __ATOMIC_RELAXED))
#define SIFT_EXEC_DICT_STAT_ADD(field, n) (sift_exec_dict_stats.field += (uint64) (n))

#else

#define SIFT_EXEC_DICT_STAT_INC(field) ((void) 0)
#define SIFT_EXEC_DICT_STAT_ADD(field, n) ((void) 0)

#endif							/* SIFT_TESTING */

#endif							/* SIFT_COL_DICT_STATS_H */
