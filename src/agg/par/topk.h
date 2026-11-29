/*
 * agg/par/topk.h - ORDER BY .. LIMIT of the groups inside a participant of the parallel Sift Aggregate. The groups a participant finishes (the partitions it claims hold every record of
 * their keys, so their accumulators are final) are offered to the heap of the best K = LIMIT + OFFSET of agg/topn/topk_run.h by their sort values: the Datums of the keys are made only for
 * the groups that stay. Only those K tuples leave through the Gather, which the Sort above it orders again with the K of every other participant.
 */
#ifndef SIFT_AGG_PAR_TOPK_H
#define SIFT_AGG_PAR_TOPK_H

#include "postgres.h"

#include "agg/engine.h"
#include "agg/par/par.h"

typedef struct SiftAggParTopK SiftAggParTopK;

extern SiftAggParTopK *sift_agg_par_topk_new(MemoryContext cx, const SiftAggSpec *spec, TupleDesc desc);
/* The heap the run of the participant offers its groups to */
extern SiftAggTopKRun *sift_agg_par_topk_heap(const SiftAggParTopK *t);
/* The best groups of the participant, best first; the first call runs r to its end */
extern bool sift_agg_par_topk_next(SiftAggParTopK *t, SiftAggParRun *r, Datum *values, bool *isnull);
extern void sift_agg_par_topk_end(SiftAggParTopK *t);

#endif							/* SIFT_AGG_PAR_TOPK_H */
