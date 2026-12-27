/*
 * agg/plan/flat_rewrite.h - the rewrites of a statement before it is planned that let the aggregate scan take it (agg/plan/flat_rewrite.c, agg/plan/invert.c, agg/plan/left_partials.c)
 */
#ifndef SIFT_AGG_PLAN_FLAT_REWRITE_H
#define SIFT_AGG_PLAN_FLAT_REWRITE_H

#include "nodes/bitmapset.h"
#include "nodes/parsenodes.h"

/* in place, at every level: collapse contiguous runs of homogeneous same-key constant OR equalities into = ANY(...) (agg/plan/prednorm.c) */
extern void sift_agg_normalize_or_membership(Query *q);

/* in place, at every level of a SELECT: the LEFT JOIN LATERAL (.. LIMIT 1) that nothing reads is its left side */
extern void sift_agg_drop_unused_laterals(Query *q);

/* in place, at every level: GROUP BY GROUPING SETS of one non-empty set that no GROUPING() reads is that GROUP BY (agg/plan/gsets.c) */
extern void sift_agg_plain_grouping_sets(Query *q);
/* in place, across CTEs and subqueries: prune grouping sets whose omitted grouping key is strictly demanded non-NULL by every consumer (agg/plan/gsets.c) */
extern bool sift_agg_prune_grouping_sets(Query *q);

/* flat_rewrite.c, for agg/plan/invert.c: a query of one table whose rows only its WHERE and GROUP BY pick, whose WHERE cannot raise */
extern bool sift_agg_one_table(const Query *s);

#endif							/* SIFT_AGG_PLAN_FLAT_REWRITE_H */
