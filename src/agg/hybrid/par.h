/*
 * agg/hybrid/par.h - parallel execution of Sift Hybrid Aggregate across PostgreSQL Gather workers:
 * planner path registration, DSM layout with shared BM25 directory snapshot, block-range morsels,
 * and partial-to-final group combination via agg/par/par.h.
 */
#ifndef SIFT_HYBRID_PAR_H
#define SIFT_HYBRID_PAR_H

#include "postgres.h"

#include "access/parallel.h"
#include "commands/explain.h"
#include "nodes/extensible.h"
#include "nodes/pathnodes.h"

#include "agg/engine.h"
#include "agg/hybrid/hybrid.h"
#include "agg/hybrid/state.h"

typedef struct HybridAggPar HybridAggPar;
typedef void (*HybridParFoldFn) (void *arg, SiftAggGroup *group, BlockNumber blk_lo, BlockNumber blk_hi);

extern void sift_hybrid_agg_add_par_path(PlannerInfo *root, RelOptInfo *rel, RelOptInfo *out, const SiftHybridEst *e, SiftHybridDir dir, double cost,
										 const SiftAggSpec *spec, double groups, List *priv_base, List *exprs, List *scan_tlist, List *having, int ngroup,
										 const CustomPathMethods *methods);

extern HybridAggPar *sift_hybrid_agg_par_new(HybridState *h, const SiftAggSpec *spec, TupleDesc desc, MemoryContext mcx, MemoryContext tuple_cx,
											 HybridParFoldFn fold_morsel, void *fold_arg);
extern Size sift_hybrid_agg_par_estimate(HybridAggPar *par, ParallelContext *pcxt);
extern void sift_hybrid_agg_par_initialize(HybridAggPar *par, ParallelContext *pcxt, void *chunk);
extern void sift_hybrid_agg_par_reinitialize(HybridAggPar *par, ParallelContext *pcxt, void *chunk);
extern void sift_hybrid_agg_par_worker(HybridAggPar *par, void *chunk);
extern bool sift_hybrid_agg_par_attached(const HybridAggPar *par);
extern bool sift_hybrid_agg_par_next(HybridAggPar *par, Datum *values, bool *isnull);
extern void sift_hybrid_agg_par_publish_hybrid(HybridAggPar *par, const SiftHybridStats *hs, uint64 grans_seen, uint64 grans_skipped, const SiftAggScanStats *fs);
extern void sift_hybrid_agg_par_shutdown(HybridAggPar *par);
extern void sift_hybrid_agg_par_rescan(HybridAggPar *par);
extern void sift_hybrid_agg_par_end(HybridAggPar *par);
extern bool sift_hybrid_agg_par_explain(const HybridAggPar *par, ExplainState *es, uint64 *chunks, uint64 *bridge_tids, uint64 *grans_seen, uint64 *grans_skipped,
										uint64 *rows_agg, uint64 *heap_vet_rows);

#endif							/* SIFT_HYBRID_PAR_H */
