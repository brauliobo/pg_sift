/*
 * agg/plan/unnest.h - unnest and array/jsonb element-test planner helpers for Sift Aggregate.
 */
#ifndef SIFT_AGG_PLAN_UNNEST_H
#define SIFT_AGG_PLAN_UNNEST_H

#include "postgres.h"

#include "nodes/pathnodes.h"

#include "agg/engine.h"

struct AggPlan;

/* the plan reads an unnest whose scan reads the presence of the keys of a document (SiftJsonbOps.unnest_keys): its JSON reads are those tests alone, no scan key */
extern bool sift_agg_plan_unnest_keys(const struct AggPlan *p);
extern bool sift_agg_plan_doc_column(const struct AggPlan *p, const Expr *e, SiftAggCol *out);
extern bool sift_agg_unnest_column(struct AggPlan *p, const Expr *e, SiftAggCol *out);
extern bool sift_agg_unnest_ready(struct AggPlan *p);
extern Aggref *sift_agg_unnest_filter_as_case(const struct AggPlan *p, Aggref *a);
extern bool sift_agg_unnest_compile(struct AggPlan *p, GroupPathExtraData *extra, List *group_exprs);
/* the quals of a relation (RestrictInfo) as the executor of the statement runs them */
extern List *sift_agg_quals_in_order(PlannerInfo *root, List *infos);
extern bool sift_agg_unnest_where_order_unsafe(struct AggPlan *p, List *rinfos);
extern bool sift_agg_unnest_where(struct AggPlan *p);
extern bool sift_agg_unnest_matches_native(const struct AggPlan *p);
/* agg/unnest/exists.c */
extern Expr *sift_agg_unnest_test_qual(const struct AggPlan *p, const Node *conjunct);
extern int	sift_agg_unnest_test_vatt(const struct AggPlan *p, const Expr *e);
extern Expr *sift_agg_tests_split(const struct AggPlan *p, const Expr *e);
extern bool sift_agg_unnest_test_ri(const struct AggPlan *p, const RestrictInfo *ri);
extern List *sift_agg_tests_contains_quals(struct AggPlan *p, const Expr *clause, Expr **rest);
extern double sift_agg_unnest_rows(const struct AggPlan *p, double input_rows);
extern double sift_agg_unnest_floor_groups(const struct AggPlan *p, double input_rows);
extern double sift_agg_unnest_read_share(struct AggPlan *p, double join_rows);
extern bool sift_agg_unnest_native_wins(const struct AggPlan *p, Cost startup_cost);
extern Cost sift_agg_unnest_pairs_cost(struct AggPlan *p, const RelOptInfo *input_rel);
extern void sift_agg_unnest_apply_rel(PlannerInfo *root, RelOptInfo *rel, RangeTblEntry *rte);
extern void sift_agg_unnest_upper_paths(PlannerInfo *root, RelOptInfo *input_rel, RelOptInfo *output_rel, void *extra);

#endif							/* SIFT_AGG_PLAN_UNNEST_H */
