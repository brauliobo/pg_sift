/*
 * agg/par/node.h - the parallel Sift Aggregate as exec.c sees it: an opaque node state and the callbacks of a parallel custom scan it forwards to. exec.c cannot include agg/par/par.h (the headers of the
 * executor and those of the hash tables declare the same comparison operators), so what it needs of the run is here, as plain values.
 */
#ifndef SIFT_AGG_PAR_NODE_H
#define SIFT_AGG_PAR_NODE_H

#include "postgres.h"

#include "access/parallel.h"
#include "utils/rel.h"
#include "utils/snapshot.h"

#include "agg/engine.h"
#include "agg/scan_src.h"

typedef struct SiftAggParNode SiftAggParNode;

/* What EXPLAIN prints of a parallel node: the strategy the planner chose, and once the node has shut down what its participants did */
typedef struct SiftAggParSummary
{
	const char *strategy;
	bool		ran;
	bool		escalated;
	uint64		morsels_stolen;
	uint64		radix_parts;
	uint64		partial_recs;
	uint64		partial_bytes;
	uint64		rows_scanned;
	uint64		grans_scanned;
	uint64		grans_pruned_zone;
	uint64		grans_pruned_bloom;
	uint64		grans_pruned_skip;
	uint64		grans_pruned_search;
	uint64		grans_pruned_dict;
	uint64		grans_pruned_tid;
	uint64		grans_pruned_router;
	uint64		l0_slabs_read;
	uint64		bytes_compressed;
	uint64		bytes_decoded;
	SiftScanCacheStats cache;
	uint64		coverage_direct;
	uint64		coverage_parts;
	uint64		coverage_granules;
	uint64		coverage_residual;
	uint64		grans_preagg;
	uint64		grans_preagg_delta;
	uint64		grans_preagg_super;
	uint64		grans_preagg_net;
	uint64		grans_except_read;
	uint64		point_rows;
	uint64		heap_reread_rows;
	uint64		heap_vet_rows;
	uint64		log_vet_rows;
	uint64		heap_rows_dead;
	uint64		heap_vet_blocks;
	uint64		heap_vet_why[SIFT_VET_NWHY];
	uint64		aio_batches;
	uint64		aio_blocks;
	uint64		topk_dropped;
	uint64		workers;
	uint64		dirty_rows;
} SiftAggParSummary;

/* star: the lookup tables of the joins of the scan (NULL: none), which the leader reads once and the workers map from the shared block */
extern SiftAggParNode *sift_agg_par_node_begin(const SiftAggSpec *spec, TupleDesc desc, const SiftAggScanSrc *sources, int nsources, struct SiftAggStarRun *star, Snapshot snap, MemoryContext mcx,
											 MemoryContext tuple_cx);
/* false: there is no shared block (a Gather with no workers makes none), or the leader runs the scan alone (SiftAggParDsmHdr.alone): the node runs as a serial one */
extern bool sift_agg_par_node_attached(const SiftAggParNode *pn);
extern void sift_agg_par_node_set_alone(SiftAggParNode *pn, bool alone);
extern Size sift_agg_par_node_estimate(SiftAggParNode *pn, ParallelContext *pcxt);
extern void sift_agg_par_node_initialize(SiftAggParNode *pn, ParallelContext *pcxt, void *chunk);
extern void sift_agg_par_node_reinitialize(SiftAggParNode *pn, ParallelContext *pcxt, void *chunk);
extern void sift_agg_par_node_worker(SiftAggParNode *pn, void *chunk);
extern void sift_agg_par_node_shutdown(SiftAggParNode *pn);
extern bool sift_agg_par_node_next(SiftAggParNode *pn, Datum *values, bool *isnull);
extern void sift_agg_par_node_rows(SiftAggParNode *pn, struct SiftAggRows *rows, SiftAggScanStats *stats);
extern void sift_agg_par_node_end(SiftAggParNode *pn);
extern void sift_agg_par_node_summary(const SiftAggParNode *pn, SiftAggParSummary *out);
/* The rows of the lookup tables the leader shared with the workers through the block */
extern uint64 sift_agg_par_node_lookup_rows(const SiftAggParNode *pn);

/* What the participants of the scan counted, added to the counters of EXPLAIN (ANALYZE) */
struct SiftAggExplainStats;
extern void sift_agg_par_node_explain(const SiftAggParNode *par, struct SiftAggExplainStats *ex);
extern const char *sift_agg_par_strategy_name(int strategy);

#endif							/* SIFT_AGG_PAR_NODE_H */
