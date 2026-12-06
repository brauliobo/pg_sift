/*
 * agg/plan/join.h - star/dimension join and equivalence-class planner helpers for Sift Aggregate.
 */
#ifndef SIFT_AGG_PLAN_JOIN_H
#define SIFT_AGG_PLAN_JOIN_H

#include "postgres.h"

#include "nodes/pathnodes.h"

#include "agg/engine.h"
#include "agg/ext.h"

struct AggPlan;

/* The base relations of a join relation: its relids without the joins of the query */
extern Relids sift_agg_plan_base_relids(PlannerInfo *root, RelOptInfo *rel);
/* The path of a join: child_paths are the plans of the dimensions, whose cost and that of the join come on top of the scan's */
extern void sift_agg_add_join_path(struct AggPlan *p, List *group_exprs, List *having, List *child_paths, Cost extra_startup, Cost extra_total, double pg_rows);
extern double sift_agg_reported_groups(const struct AggPlan *p, List *group_exprs, double groups);

/* The columns the planners of joins answer for plan.c: false when the expression is not one of theirs */
extern bool sift_agg_star_column(struct AggPlan *p, const Expr *e, SiftAggCol *out);
extern bool sift_agg_star_joined_col(struct AggPlan *p, Expr *e, bool key, SiftAggCol *out);
/* the class equates expressions of the query: a sort key (GROUP BY, ORDER BY) is a class of its one expression, which joins nothing */
extern bool sift_agg_ec_equates(const EquivalenceClass *ec);
extern bool sift_agg_std_ec_ops(const EquivalenceClass *ec);
/* The pieces of the planner of a star join that the planner of the other joins (agg/join/plan.h) reuses */
extern bool sift_agg_key_types_agree(Oid ftype, Oid dtype, Oid inputcollid);
extern bool sift_agg_key_type_ok(Oid typid);
extern bool sift_agg_in_target(const RelOptInfo *rel, const Var *v);
extern bool sift_agg_dim_rel_readable(PlannerInfo *root, RelOptInfo *rel);
extern bool sift_agg_dim_rel_ok(PlannerInfo *root, RelOptInfo *rel, int ndims);
extern bool sift_agg_dim_rel_passes(PlannerInfo *root, RelOptInfo *rel, int ndims, SiftAggJoinMode mode, bool on_pairs);
extern void sift_agg_star_upper_paths(PlannerInfo *root, RelOptInfo *input_rel, RelOptInfo *output_rel, GroupPathExtraData *extra, List *group_exprs, double *charge, Relids cut);
extern void sift_agg_star_rows_paths(PlannerInfo *root, RelOptInfo *input_rel, RelOptInfo *output_rel, uint32 k, Relids cut);

#endif							/* SIFT_AGG_PLAN_JOIN_H */
