/*
 * agg/group/order.h - the groups of Sift Aggregate in the order the parent sorts by (SiftAggSpec.ord): a sort of the node's tuples by the comparator of each pathkey (its sort operator, collation
 * and nulls order), bounded by work_mem as a Sort is, so that no Sort is planned above the node. The planner side is agg/plan/order.c.
 */
#ifndef SIFT_AGG_GROUP_ORDER_H
#define SIFT_AGG_GROUP_ORDER_H

#include "postgres.h"

#include "commands/explain.h"
#include "executor/tuptable.h"

#include "agg/engine.h"

typedef struct SiftAggOrder SiftAggOrder;

/* the next group of the node into the values and flags of slot (the node's tuple), false after the last */
typedef bool (*SiftAggGroupNext) (void *arg, TupleTableSlot *slot);

struct SiftAggSweep;
struct SiftAggScanSrc;

/* Every group next gives, sorted by spec->ord, or with a sweep the groups of its bands as they come, each band sorted; the sort lives in cx */
extern SiftAggOrder *sift_agg_order_run(MemoryContext cx, const SiftAggSpec *spec, TupleTableSlot *slot, struct SiftAggSweep *sweep, SiftAggGroupNext next, void *arg);
/* The sweep of the groups of the node in the order of its first order key (agg/sweep.h), NULL when it is not to be had */
extern struct SiftAggSweep *sift_agg_order_sweep(const SiftAggSpec *spec, const struct SiftAggScanSrc *src, int nsources, Snapshot snap, SiftAggScanStats *stats, TupleDesc desc);
/* The next group in order into the values and flags of slot: valid until the next call; false after the last */
extern bool sift_agg_order_next(SiftAggOrder *o, TupleTableSlot *slot);
/* The sort and its files end, and the sweep */
extern void sift_agg_order_end(SiftAggOrder *o);
/* EXPLAIN ANALYZE of an ordered node: Group Order, the groups sorted and their keys, the bands of a sweep, and the spills of the group tables */
extern void sift_agg_explain_groups(const SiftAggSpec *spec, const SiftAggOrder *o, uint64 spills, ExplainState *es);

#endif							/* SIFT_AGG_GROUP_ORDER_H */
