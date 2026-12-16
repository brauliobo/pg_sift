/*
 * agg/explain.h - the EXPLAIN lines of Sift Aggregate that name what the scan reads (agg/explain.c)
 */
#ifndef SIFT_AGG_EXPLAIN_H
#define SIFT_AGG_EXPLAIN_H

#include "postgres.h"

#include "commands/explain.h"
#include "utils/relcache.h"

#include "agg/budget.h"
#include "agg/engine.h"
#include "agg/ext.h"
#include "core/store/ops.h"

/* Filters (the quals of the scan: the index's and the batches') and Search (the text query of a sift index) of the scan of heap, read through index (NULL for a sift_table) */
extern void sift_agg_explain_reads(const SiftAggSpec *spec, Relation heap, Relation index, ExplainState *es);
/* Group Keys: the columns the groups are of, when the statement names them as they are, and the keys the scan computes from a column as `column: expression`, with the calendar step a key keeps its value over */
extern void sift_agg_explain_grouping(const SiftAggSpec *spec, List *keys, ExplainState *es);
extern void sift_agg_explain_group_keys(CustomScanState *css, List *ancestors, const SiftAggSpec *spec, ExplainState *es);
/* EXPLAIN ANALYZE: the grouping sets summed from the one the scan updates (agg/group/sets.c) */
extern void sift_agg_explain_sets(const SiftAggSpec *spec, ExplainState *es);
/* VERBOSE: the columns whose COUNT(DISTINCT) the scan counts as the rows they name (SAGG_COUNT_ROWS), with no set of values */
extern void sift_agg_explain_rows_counted(const SiftAggSpec *spec, ExplainState *es);
/* the same for the keys of the stream aggregate (ints: the oid of its source, the range table index of the relation and whether the source is a sift_table): columns, and the bins it computes */
extern void sift_agg_explain_stream_keys(const List *ints, const List *keys, ExplainState *es);
/* Aggregates: the aggregates the scan runs (a CASE of an aggregate as its FILTER), as the statement names their columns */
extern void sift_agg_explain_pushed_aggs(CustomScanState *css, List *ancestors, ExplainState *es);
/* Lookup Joins: the relations the plans of the dimensions of a star join read; rows_shared: the rows of their tables the leader of a parallel scan shared with its workers */
extern void sift_agg_explain_lookup_joins(CustomScanState *css, const SiftAggExt *ext, uint64 rows_shared, ExplainState *es);
/* the Lookup Joins line of a node whose children are the plans of its lookups, all joined as mode */
extern void sift_agg_explain_join_names(List *children, SiftAggJoinMode mode, ExplainState *es);

/* an expression of a statement being planned as the statement names its relations: the columns of every relation of its range table (prefix: qualified by their relation) */
extern char *sift_agg_deparse_planning(PlannerInfo *root, Node *e, bool prefix);

/* Partitions: the partitions the scan reads and those pruned, and whether it gives the groups of each when its rows end (SiftAggSpec.part_finish) */
extern void sift_agg_explain_parts(const SiftAggSpec *spec, ExplainState *es);

/* Pre-aggregate: the derived preaggregate index that answered or was planned for the statement */
extern void sift_agg_explain_preagg(const SiftAggSpec *spec, const SiftAggScanStats *stats, ExplainState *es);

/* Top-N: the sort keys and the limit of the groups (the spec of the aggregate scan, when it gives the best groups in order) */
extern void sift_agg_explain_topn_groups(const SiftAggSpec *spec, ExplainState *es);

/*
 * Unnest, Map Keys and Unnest Value: the lateral columnar unnest of the scan, the members of documents it reads by a path (SiftAggSpec.jmembers) as
 * `attname['key'] type, ..`, and the array whose values it reads (desc: the attributes of the host)
 */
extern void sift_agg_explain_doc_reads(const SiftAggSpec *spec, TupleDesc desc, ExplainState *es);

/*
 * The counters of a run of the Format 2.0 engine for EXPLAIN (ANALYZE): every worker counts in a struct of its own, with no atomic in a loop, and the leader merges
 * them once at the end of the scan; sift_agg_explain prints them as the compact lines of the plan.
 */
typedef struct SiftAggExplainStats
{
	uint64		parts_scanned, parts_pruned_key, parts_pruned_time, l0_slabs_read;
	SiftDeltaStats coverage;
	uint64		global_rollups_used, unmerged_delta_parts;
	uint64		grans_scanned, grans_pruned_zone, grans_pruned_bloom, grans_pruned_skip, grans_pruned_search, grans_pruned_dict, grans_pruned_tid, grans_pruned_router, grans_preagg, grans_preagg_delta, grans_preagg_super, grans_preagg_net, grans_except_read, grans_reread, src_filters, point_rows;
	uint64		bytes_compressed, bytes_decoded;
	SiftScanCacheStats cache;
	Oid			planned_preagg_oid, actual_preagg_oid;
	int16		actual_preagg_cube;
	bool		derived_preagg_used, actual_preagg_cube_set;
	uint64		cfilt_grans_total, cfilt_grans_hit;
	uint64		cfilt_dict, cfilt_rle, cfilt_forbit, cfilt_delta, cfilt_fsst, cfilt_alp;
	uint64		late_mat_early_exits, late_mat_saved_bytes, sparse_decodes, adapt_reorders;
	uint64		window_granules, window_parts, window_batches;
	uint64		grans_threaded, grans_replayed;
	uint64		aio_batches, aio_blocks;
	uint64		sip_probes, sip_passed, sip_grans_pruned, sip_bytes;
	uint64		bm25_hits, hybrid_col_grans;
	uint64		peak_mem_bytes, budget_mem_bytes, spill_count, spill_bytes, spill_partitions;
	uint64		mem_comp_peak[SIFT_AMEM_COUNT];
	uint64		scope_l2_hits, scope_topk_ring_rows, scope_topk_spill_rows, heap_vet_rows, log_vet_rows;
	uint64		heap_vet_blocks, heap_rows_dead, heap_vet_why[SIFT_VET_NWHY];	/* EXPLAIN (SIFT): what the rows checked against the heap read and why */
	const char *group_mode;		/* Grouping method measured during execution */
	const char *par_strategy;	/* a parallel node: the strategy the planner chose; the counters are those of the participants once the node has shut down (par_ran) */
	uint64		par_morsels_stolen, par_radix_parts, par_partial_recs, par_partial_bytes;
	bool		par_ran, par_escalated;
	const char *fallback_reason;	/* NULL, or why a faster path was not taken */
	int64		dict_shared_hits, dict_shared_misses;	/* VERBOSE: the segment dictionaries the backend copied from shared memory, and parsed itself, while the node ran (agg/stats.h) */
	uint64		dict_mat_elems, xtest_elems_tested, dim_probes;	/* VERBOSE: unnest work counters */
} SiftAggExplainStats;

extern const char *sift_agg_explain_parallel_strategy(int strategy);
extern void sift_agg_explain(ExplainState *es, const SiftAggExplainStats *st, const char *simd, int workers_launched, int workers_planned);
/* the counters of a scan (the granules it read, pruned and answered, the rows a point directory named and those it vetted with the heap) as EXPLAIN (ANALYZE) prints them */
extern void sift_agg_explain_scan_stats(const SiftAggScanStats *s, SiftAggExplainStats *ex);
/* EXPLAIN (SIFT): the heap blocks, dead rows and reasons of the rows a scan checked against the heap, as the property Heap Checks (text) or one property each */
extern void sift_agg_explain_heap_checks(ExplainState *es, uint64 blocks, uint64 dead, const uint64 *why);

#endif							/* SIFT_AGG_EXPLAIN_H */
