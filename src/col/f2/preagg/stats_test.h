#ifndef SIFT_PREAGG_STATS_TEST_H
#define SIFT_PREAGG_STATS_TEST_H

#ifdef SIFT_TESTING

#include "fmgr.h"
#include "utils/relcache.h"

struct SiftPartDesc;
extern Datum sift_test_return_i64_row(FunctionCallInfo fcinfo, const int64 *vals, int n);
extern void sift_test_for_each_manifest_part(Relation rel,
											 void (*fn) (Relation rel, uint32 part_id, const struct SiftPartDesc *pd, void *arg),
											 void *arg);

typedef struct SiftPreaggRefreshStats
{
	int64		base_granules_decoded;
	int64		summary_granules_reused;
	int64		lookup_exact_matches;
	int64		summary_only_compaction_merges;
	int64		payload_bytes_written;
	int64		dict_reverse_lookups;
	int64		pred_measure_decodes_skipped;
	int64		pred_measure_decodes_unnecessary;
	int64		prior_payload_opens;
	int64		base_rows_rescanned;
	int64		dep_postings_decoded;
	int64		logical_slices_changed;
	int64		intermediate_cube_remaps;
	int64		contrib_children_merged;
	int64		contrib_tree_fallbacks;
	int64		unchanged_payload_bytes_rewritten;
	int64		blocks_read;
	int64		blocks_pruned;
	int64		stream_bytes_decoded;
	int64		svec_dict32_batches;
	int64		raw_cube_reads;
	int64		deps_sec_validations;
	int64		rdep_payload_evals;
	int64		rdep_parts_written;
} SiftPreaggRefreshStats;

extern SiftPreaggRefreshStats sift_preagg_refresh_stats;

#define SIFT_PREAGG_STAT_ADD(field, n) (sift_preagg_refresh_stats.field += (int64) (n))

#else

#define SIFT_PREAGG_STAT_ADD(field, n) ((void) 0)

#endif							/* SIFT_TESTING */

#endif							/* SIFT_PREAGG_STATS_TEST_H */
