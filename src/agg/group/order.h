/*
 * agg/group/order.h - the groups of Sift Aggregate in the order the parent sorts by (SiftV6Spec.ord): a sort of the node's tuples by the comparator of each pathkey (its sort operator, collation
 * and nulls order), bounded by work_mem as a Sort is, so that no Sort is planned above the node. The planner side is agg/plan/order.c.
 */
#ifndef SIFT_AGG_V6_GROUP_ORDER_H
#define SIFT_AGG_V6_GROUP_ORDER_H

#include "postgres.h"

#include "commands/explain.h"
#include "executor/tuptable.h"

#include "agg/engine.h"

typedef struct SiftV6Order SiftV6Order;

/* the next group of the node into the values and flags of slot (the node's tuple), false after the last */
typedef bool (*SiftV6GroupNext) (void *arg, TupleTableSlot *slot);

struct SiftV6Sweep;
struct SiftV6ScanSrc;

/* Every group next gives, sorted by spec->ord, or with a sweep the groups of its bands as they come, each band sorted; the sort lives in cx */
extern SiftV6Order *sift_v6_order_run(MemoryContext cx, const SiftV6Spec *spec, TupleTableSlot *slot, struct SiftV6Sweep *sweep, SiftV6GroupNext next, void *arg);
/* The sweep of the groups of the node in the order of its first order key (agg/sweep.h), NULL when it is not to be had */
extern struct SiftV6Sweep *sift_v6_order_sweep(const SiftV6Spec *spec, const struct SiftV6ScanSrc *src, int nsources, Snapshot snap, SiftV6ScanStats *stats, TupleDesc desc);
/* The next group in order into the values and flags of slot: valid until the next call; false after the last */
extern bool sift_v6_order_next(SiftV6Order *o, TupleTableSlot *slot);
/* The sort and its files end, and the sweep */
extern void sift_v6_order_end(SiftV6Order *o);
/* EXPLAIN ANALYZE of an ordered node: Group Order, the groups sorted and their keys, the bands of a sweep, and the spills of the group tables */
extern void sift_v6_explain_groups(const SiftV6Spec *spec, const SiftV6Order *o, uint64 spills, ExplainState *es);

#endif							/* SIFT_AGG_V6_GROUP_ORDER_H */
