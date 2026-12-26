/*
 * agg/topn/topk_run.h - the node's side of ORDER BY .. LIMIT of the groups (agg/group/topk.h): the groups of a SiftAggGroup, or the tuples of a stream (a projection's), offered to the heap of
 * the best K, then handed out best first.
 */
#ifndef SIFT_AGG_TOPN_TOPK_RUN_H
#define SIFT_AGG_TOPN_TOPK_RUN_H

#include "postgres.h"

#include "executor/executor.h"

#include "agg/engine.h"
#include "agg/group/topk.h"

typedef struct SiftAggTopKRun SiftAggTopKRun;

/* desc: the tuple of the node (the keys then the aggregates, as the scan tlist has them) */
extern SiftAggTopKRun *sift_agg_topk_run_new(MemoryContext cx, const SiftAggSpec *spec, TupleDesc desc);
/*
 * Offers every group of g (the node's HAVING qual, if any, is tried on the whole tuple with ec and slot, the scan slot of the node); the groups that a spilled run left in a tuplestore come
 * as tuples.
 */
extern void sift_agg_topk_run_groups(SiftAggTopKRun *r, SiftAggGroup *g, ExprState *qual, ExprContext *ec, TupleTableSlot *slot);
/* The sort a heap past work_mem moved to ends with its files; the rest goes with the memory context */
extern void sift_agg_topk_run_end(SiftAggTopKRun *r);
/* The candidates offered that are not among the best K: refused, or pushed out by a better one */
extern uint64 sift_agg_topk_run_dropped(const SiftAggTopKRun *r);
/* The next best tuple; false after the last */
extern bool sift_agg_topk_run_next(SiftAggTopKRun *r, Datum *values, bool *isnull);

#endif							/* SIFT_AGG_TOPN_TOPK_RUN_H */
