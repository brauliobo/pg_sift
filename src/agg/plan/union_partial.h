/*
 * agg/plan/union_partial.h - an aggregate over the rows of a UNION ALL, `SELECT k, count(*) FROM (SELECT k FROM t WHERE a UNION ALL SELECT k FROM t WHERE b) u GROUP BY k`, is the aggregate
 * of the groups of each arm, `SELECT k, sum(n) FROM (SELECT k, count(*) n FROM t WHERE a GROUP BY k UNION ALL ..) u GROUP BY k`: every arm is a GROUP BY the aggregate scan answers. The keys
 * and the arguments and FILTER conditions of the aggregates are computed by the arms, the WHERE of the query joins the WHERE of each, and the query combines the groups of the arms: a count
 * or an exact sum (of integers or numerics) is the sum of theirs in its own type, a min or a max the min or the max of theirs.
 */
#ifndef SIFT_AGG_PLAN_UNION_PARTIAL_H
#define SIFT_AGG_PLAN_UNION_PARTIAL_H

#include "nodes/parsenodes.h"

#define SIFT_UNION_PARTIAL_MAX_ARMS	64

/* rewrite each level of q (at any depth) that is such an aggregate into the aggregate of the groups of its arms */
extern bool sift_agg_union_partials(Query *q);

#endif							/* SIFT_AGG_PLAN_UNION_PARTIAL_H */
