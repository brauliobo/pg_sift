/*
 * agg/plan/union_rollup.h - UNION ALL multi-level rollup fusion into a single GROUPING SETS scan (agg/plan/union_rollup.c).
 */
#ifndef SIFT_AGG_PLAN_UNION_ROLLUP_H
#define SIFT_AGG_PLAN_UNION_ROLLUP_H

#include "nodes/parsenodes.h"

/*
 * Fuses 2+ UNION ALL SELECT branches over the exact same base relation, joins, and WHERE quals,
 * with subset/nested GROUP BY key lists and compatible aggregates, into a single GROUPING SETS Query.
 * Returns whether any UNION ALL node can be (apply=false) or was (apply=true) fused.
 */
extern bool sift_agg_union_rollup(Query *q, bool apply);

#endif							/* SIFT_AGG_PLAN_UNION_ROLLUP_H */
