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
/* The same without finishing the heap, so that the groups of one more state can be offered; sift_agg_topk_run_finish then orders it */
extern void sift_agg_topk_run_offer_groups(SiftAggTopKRun *r, SiftAggGroup *g, ExprState *qual, ExprContext *ec, TupleTableSlot *slot);
/* The tuples next gives (values and nulls of the whole tuple) in the same way */
extern void sift_agg_topk_run_stream(SiftAggTopKRun *r, bool (*next) (void *arg, Datum *values, bool *isnull), void *arg, ExprState *qual, ExprContext *ec, TupleTableSlot *slot);
/* A row of a stream the caller builds (agg/topn/rows.h): offered by its sort values, then copied in when wants says so */
extern bool sift_agg_topk_run_wants(SiftAggTopKRun *r, SiftTopKValue value, void *ctx);
extern bool sift_agg_topk_run_wants_compare(SiftAggTopKRun *r, SiftTopKCompare compare, void *ctx);
extern void sift_agg_topk_run_put(SiftAggTopKRun *r, const Datum *values, const bool *isnull);
/* The value of sort column item in the worst row held, when the heap is full */
extern bool sift_agg_topk_run_worst(const SiftAggTopKRun *r, int item, Datum *value, bool *isnull);
extern void sift_agg_topk_run_finish(SiftAggTopKRun *r);
/* The sort a heap past work_mem moved to ends with its files; the rest goes with the memory context */
extern void sift_agg_topk_run_end(SiftAggTopKRun *r);
/* The candidates offered that are not among the best K: refused, or pushed out by a better one */
extern uint64 sift_agg_topk_run_dropped(const SiftAggTopKRun *r);
/* The next best tuple; false after the last */
extern bool sift_agg_topk_run_next(SiftAggTopKRun *r, Datum *values, bool *isnull);

#endif							/* SIFT_AGG_TOPN_TOPK_RUN_H */
