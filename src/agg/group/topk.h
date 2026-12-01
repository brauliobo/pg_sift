/*
 * agg/group/topk.h - ORDER BY .. LIMIT K [OFFSET M] of the groups of Sift Aggregate as a heap of the best K = LIMIT + OFFSET of them (CB-4). The groups are not all boxed as Datums and handed to a Sort:
 * a group is offered by the values of its sort columns (made only as far as the first column that tells it from the worst group held), and only a group that stays is copied out whole. The planner side
 * (agg/plan/rewrite.h, sift_agg_topk_paths) adds a path of the same node with the order of the query's ORDER BY, so that no Sort is planned above it.
 */
#ifndef SIFT_AGG_GROUP_TOPK_H
#define SIFT_AGG_GROUP_TOPK_H

#include "postgres.h"

#include "agg/engine.h"
#include "utils/sortsupport.h"

#define SIFT_TOPK_MAX_K		65536
/* the value of the sort column item of the row being offered */
typedef Datum (*SiftTopKValue) (void *ctx, int item, bool *isnull);
typedef int (*SiftTopKCompare) (void *ctx, int item, Datum worst, bool isnull, SortSupport order);

typedef struct SiftGTopK SiftGTopK;

extern Size sift_gtopk_row_bytes(int ncols, Size copied);

/* desc: the columns of a row; items: its sort columns and their order; ties: every row that ties the K-th stays too (after the K, in no order of their own) */
extern SiftGTopK *sift_gtopk_new(MemoryContext cx, uint32 k, TupleDesc desc, int nitems, const SiftAggTopKItem *items, bool ties);
/* whether a row with these sort values would stay: the heap is not full, or the row sorts before (with ties: or with) the worst row held */
extern bool sift_gtopk_wants(SiftGTopK *t, SiftTopKValue value, void *ctx);
extern bool sift_gtopk_wants_compare(SiftGTopK *t, SiftTopKCompare compare, void *ctx);
/* the row (copied) in place of the worst row, or added; only after sift_gtopk_wants said true for it */
extern void sift_gtopk_put(SiftGTopK *t, const Datum *values, const bool *isnull);
/* the rows best first */
extern void sift_gtopk_finish(SiftGTopK *t);
extern uint32 sift_gtopk_count(const SiftGTopK *t);
/* the value of sort column item in the worst row held, when the heap is full (a heap that moved to a sort has none) */
extern bool sift_gtopk_worst(const SiftGTopK *t, int item, Datum *value, bool *isnull);
/* the next row, best first, after sift_gtopk_finish: valid until the next call */
extern bool sift_gtopk_next(SiftGTopK *t, const Datum **values, const bool **isnull);
/* the sort the rows moved to, and its files, end; the rest goes with the memory context */
extern void sift_gtopk_end(SiftGTopK *t);

#endif							/* SIFT_AGG_GROUP_TOPK_H */
