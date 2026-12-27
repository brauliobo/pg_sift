/*
 * agg/plan/unnest.h - unnest and array/jsonb element-test planner helpers for Sift Aggregate.
 */
#ifndef SIFT_AGG_PLAN_UNNEST_H
#define SIFT_AGG_PLAN_UNNEST_H

#include "postgres.h"

#include "nodes/pathnodes.h"

#include "agg/engine.h"

struct AggPlan;

extern bool sift_agg_unnest_column(struct AggPlan *p, const Expr *e, SiftAggCol *out);
/* the quals of a relation (RestrictInfo) as the executor of the statement runs them */
extern List *sift_agg_quals_in_order(PlannerInfo *root, List *infos);
extern bool sift_agg_unnest_test_ri(const struct AggPlan *p, const RestrictInfo *ri);

#endif							/* SIFT_AGG_PLAN_UNNEST_H */
