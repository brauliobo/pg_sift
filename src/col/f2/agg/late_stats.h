/*
 * col/f2/agg/late_stats.h - parallel-merged SIFT_TESTING counters for qual-first
 * aggregate materialization and dict/element-domain nested member processing.
 * Completely erased in release builds without SIFT_TESTING.
 */
#ifndef SIFT_COL_F2_AGG_LATE_STATS_H
#define SIFT_COL_F2_AGG_LATE_STATS_H

#include "postgres.h"
#include "utils/jsonb.h"

typedef enum SiftExecLateStatId
{
	SIFT_EL_PAYLOAD_GRANULE_DECODES = 0,
	SIFT_EL_PAYLOAD_COL_FILLS,
	SIFT_EL_REJECTED_GRANULES_SKIPPED,
	SIFT_EL_FILTER_GATED_SKIPS,
	SIFT_EL_MAP_DICT_RESOLUTIONS,
	SIFT_EL_MAP_ELEM_VALUE_DECODES,
	SIFT_EL_PARENT_DETOASTS,
	SIFT_EL_DOC_REREADS,
	SIFT_EL_DOC_REREAD_CACHE_HITS,
	SIFT_EL_COUNT
} SiftExecLateStatId;

#ifdef SIFT_TESTING
extern void sift_exec_late_stat_add(SiftExecLateStatId id, uint64 n);
#define SIFT_EL_ADD(id, n) sift_exec_late_stat_add((id), (uint64) (n))
#else
#define SIFT_EL_ADD(id, n) ((void) 0)
#endif

struct Jsonb;
struct SiftAggStats;
struct SiftAggVet;

typedef struct SiftAggDocCacheEntry
{
	uint64		tid;
	AttrNumber	att;
	bool		isnull;
	Jsonb	   *jb;
} SiftAggDocCacheEntry;

struct SiftAggVet;
struct SiftAggScanStats;
struct SiftGranuleDict;
extern Jsonb *sift_f2_agg_doc_cache_get(struct SiftAggVet *vet, struct SiftAggScanStats *stats,
										MemoryContext batch_cx, SiftAggDocCacheEntry **cache,
										int *cache_n, int *cache_cap,
										bool *has_tid, uint64 *last_tid,
										AttrNumber att, uint64 tid);
extern uint32 sift_f2_agg_dict_resolve_cached(const struct SiftGranuleDict **cache_dict, uint64 *cache_gen,
											  uint32 *cache_code, const struct SiftGranuleDict *dict,
											  uint64 gen, const char *name, uint32 len);

#endif							/* SIFT_COL_F2_AGG_LATE_STATS_H */
