/*
 * agg/gen/sort.h - the inputs of the DISTINCT, ORDER BY and WITHIN GROUP aggregates of Sift Aggregate (agg/gen/gen.h): one tuplesort for each aggregate of (the number of the group's sort,
 * the arguments that vary), ordered by the number and the sort keys of the call as nodeAgg orders the input of such an aggregate (the sort operator, the input collation and the
 * NULLS FIRST/LAST of each key; DISTINCT sorts on its own list, which starts with the ORDER BY keys). The memory is work_mem; a larger input goes to disk. DISTINCT drops an input
 * equal to the one before it in the same group.
 */
#ifndef SIFT_AGG_GEN_SORT_H
#define SIFT_AGG_GEN_SORT_H

#include "agg/gen/gen.h"

typedef struct AggGenSort AggGenSort;

extern AggGenSort *agg_gen_sort_begin(AggGenAgg *ga, MemoryContext cx, int mem_kb);
/* an input of group sid: its arguments (the constants of the call are not kept) */
extern void agg_gen_sort_put(AggGenSort *s, uint32 sid, const Datum *args, const bool *nulls);
extern void agg_gen_sort_put_weighted(AggGenSort *s, uint32 sid, const Datum *args, const bool *nulls, int64 count);
/* every group of the sort in turn goes through the transition function, then the final function; accs[sid] is the state of group sid */
extern void agg_gen_sort_drain(AggGen *gen, AggGenAgg *ga, AggAcc **accs, uint32 nsid);
/* WITHIN GROUP of one argument: every input of the sort, in the order of the groups, as a pair of count 1 */
extern void agg_gen_sort_each(AggGenSort *s, AggPairFn fn, void *arg);
extern void agg_gen_sort_end(AggGenSort *s);

#endif							/* SIFT_AGG_GEN_SORT_H */
