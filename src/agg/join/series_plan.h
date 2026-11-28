/*
 * agg/join/series_plan.h - the planner of a LATERAL generate_series of the fact row (agg/join/series.h): the relation of the call, the series of the Ext with its bounds as expressions of the
 * columns of the pairs, and its value as the column of the pseudo-dimension SIFT_V6_SERIES_DIM.
 */
#ifndef SIFT_AGG_V6_JOIN_SERIES_PLAN_H
#define SIFT_AGG_V6_JOIN_SERIES_PLAN_H

#include "postgres.h"

#include "agg/join/shape.h"
#include "agg/plan/int.h"

/* rel is generate_series of int4 or int8 bounds that read the fact table alone (or no table), its step a constant other than 0: fn is its call */
extern bool sift_v6_series_rte(PlannerInfo *root, const RelOptInfo *fact, const RelOptInfo *rel, const FuncExpr **fn);
/* The series of p->xseed (made when NULL): its bounds as expressions of the columns of the pairs; false when the pairs cannot carry a column they read */
extern bool sift_v6_series_seed(V6Plan *p, RelOptInfo *rel, const FuncExpr *fn, bool left);
/* v is the value of the series of p: its column, the one of the pseudo-dimension; false for any other column */
extern bool sift_v6_series_column(const V6Plan *p, const Var *v, SiftV6Col *out);
/* The conditions of the series' relation alone (WHERE g > 1) run on the pairs, as the conditions no key says; false for those of the ON clause of a LEFT JOIN, which decide its matches */
extern bool sift_v6_series_quals(SiftV6JoinShape *sh);
/* What making the pairs of the series costs, rows of them */
extern Cost sift_v6_series_cost(double pairs);

#endif							/* SIFT_AGG_V6_JOIN_SERIES_PLAN_H */
