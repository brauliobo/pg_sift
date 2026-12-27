/*
 * agg/plan/qual.h - WHERE/FILTER compilation, JSON qual lowering, placeholder unwrapping, and constant grouping keys for Sift Aggregate.
 */
#ifndef SIFT_AGG_PLAN_QUAL_H
#define SIFT_AGG_PLAN_QUAL_H

#include "postgres.h"

#include "nodes/pathnodes.h"

struct AggPlan;

extern Expr *sift_agg_guarded_qual(PlannerInfo *root, const RelOptInfo *rel, const RestrictInfo *ri);

/* JSON vars & tests */
extern Expr *sift_agg_plan_json_vars(struct AggPlan *p, const Expr *e, bool values);
/* agg/jsonb_order.c */
extern bool sift_agg_json_cast_order_ok(struct AggPlan *p);

#endif							/* SIFT_AGG_PLAN_QUAL_H */
