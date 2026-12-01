/*
 * agg/plan/distinct_scope.h - SELECT DISTINCT over scoped/joined facts rewritten to GROUP BY (agg/plan/distinct_scope.c).
 */
#ifndef SIFT_AGG_PLAN_DISTINCT_SCOPE_H
#define SIFT_AGG_PLAN_DISTINCT_SCOPE_H

#include "nodes/parsenodes.h"

/*
 * Rewrites plain SELECT DISTINCT (not DISTINCT ON, no window/SRF/agg/GROUP BY) over joined/scoped fact tables
 * to an equivalent GROUP BY with 0 aggregates so UPPERREL_GROUP_AGG (Sift Scope Scan / Sift Scope Summary /
 * Sift Aggregate) handles it. Preserves ORDER BY, LIMIT, and NULL equality semantics.
 */
extern bool sift_agg_distinct_semi_scope(Query *q, bool apply);

#endif							/* SIFT_AGG_PLAN_DISTINCT_SCOPE_H */
