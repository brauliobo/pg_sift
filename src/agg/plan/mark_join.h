/*
 * agg/plan/mark_join.h - Mark-Join and correlated COUNT subquery unnesting.
 *
 * Rewrites subqueries that PostgreSQL cannot pull up into native semi/anti joins into LEFT JOINs
 * against grouped/deduplicated subqueries so they execute inside the vectorized SiftBatch
 * SiftHashJoin / SiftAggregate pipeline instead of tuple-at-a-time SubPlan loops:
 * - EXISTS / NOT EXISTS inside OR, CASE, or SELECT (Mark-Join -> LEFT JOIN + IS NOT NULL);
 * - x IN (SELECT y FROM ...) inside non-negated WHERE OR / CASE (Mark-Join -> LEFT JOIN + IS NOT NULL);
 * - Correlated scalar (SELECT count(...) FROM t WHERE t.k = outer.k) -> LEFT JOIN + COALESCE(c, 0).
 */
#ifndef SIFT_AGG_PLAN_MARK_JOIN_H
#define SIFT_AGG_PLAN_MARK_JOIN_H

#include "postgres.h"

#include "nodes/parsenodes.h"

extern bool sift_agg_mark_join_unnest(Query *q, bool apply);

#endif							/* SIFT_AGG_PLAN_MARK_JOIN_H */
