/*
 * agg/plan/lateral_union.h - a LATERAL UNION [ALL] of sub-selects without FROM, `JOIN LATERAL (SELECT e1 UNION ALL SELECT e2 ..) c ON true`, gives for each row of its left side one row
 * of each arm (UNION: of each arm whose row no earlier arm gave). It is the sub-select of the arms' numbers, `SELECT CASE a.i WHEN 1 THEN e1 WHEN 2 THEN e2 .. END FROM (VALUES (1), (2) ..) a(i)`,
 * which a UNION keeps only for an arm whose row is distinct from the rows of the arms before it, as the set operation compares them. PostgreSQL pulls that sub-select up: the arms are a small
 * relation the aggregate scan joins to every row, and the outputs expressions of the joined rows. A LATERAL unnest(ARRAY[e1, e2 ..]) of expressions of the row is the UNION ALL of
 * its elements.
 */
#ifndef SIFT_AGG_PLAN_LATERAL_UNION_H
#define SIFT_AGG_PLAN_LATERAL_UNION_H

#include "nodes/parsenodes.h"
#include "nodes/pathnodes.h"
#include "nodes/primnodes.h"

#define SIFT_LATERAL_UNION_MAX_ARMS		64
#define SIFT_LATERAL_UNION_MAX_DISTINCT	512

/* walk n via expression_tree_mutator / fn while maintaining short-circuiting depth *in_short (skipping lateral_union arm-dispatch CASE) */
extern Node *sift_agg_short_mutator(Node *n, Node *(*fn) (Node *, void *), void *ctx, const PlannerInfo *root, int *in_short);

#endif							/* SIFT_AGG_PLAN_LATERAL_UNION_H */
