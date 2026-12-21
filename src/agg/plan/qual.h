/*
 * agg/plan/qual.h - WHERE/FILTER compilation, JSON qual lowering, placeholder unwrapping, and constant grouping keys for Sift Aggregate.
 */
#ifndef SIFT_AGG_PLAN_QUAL_H
#define SIFT_AGG_PLAN_QUAL_H

#include "postgres.h"

#include "nodes/pathnodes.h"

struct AggPlan;

/* plan_qual.c: the quals of the index scan; the index holds every row the statement reads; the quals of the statement compiled into p->spec */
extern Expr *sift_agg_index_qual(struct AggPlan *p, Expr *clause);
/* the comparison of one column the clause implies when it is no index qual itself (agg/plan/prednorm.c) */
extern Expr *sift_agg_implied_qual(PlannerInfo *root, Expr *clause);
/* a IS DISTINCT FROM a constant as the tests a clause of the scan says (agg/plan/prednorm.c) */
extern Expr *sift_agg_distinct_tests(const DistinctExpr *d);
extern bool sift_agg_index_complete(const struct AggPlan *p);
extern Expr *sift_agg_guarded_qual(PlannerInfo *root, const RelOptInfo *rel, const RestrictInfo *ri);
extern bool sift_agg_compile_quals(struct AggPlan *p);
/* plan_tid.c: a WHERE clause that bounds ctid by a constant TID narrows the TID range of the spec; false: not one */
extern bool sift_agg_tid_qual(struct AggPlan *p, const RestrictInfo *ri);
/* plan_filter.c: the FILTER clause of an aggregate, as the id (1 on) of a clause of the scan; false when the scan cannot decide it */
extern bool sift_agg_compile_filter(struct AggPlan *p, Expr *filter, int *fclause);
extern Expr *sift_agg_tests_bool_qual(struct AggPlan *p, Expr *clause);

/* placeholder.c */
extern bool sift_agg_placeholder_values(struct AggPlan *p, Node *n, Node **out);
extern bool sift_agg_placeholder_below_join(const Node *n);
extern Node *sift_agg_placeholder_strip(Node *n);
extern Node *sift_agg_placeholder_strip_strict(Node *n);
extern const Node *sift_agg_placeholder_unwrap(const PlannerInfo *root, const Node *n);
extern Node *sift_agg_placeholder_above_join(Node *n);
extern bool sift_agg_placeholder_key(struct AggPlan *p, Node *n, Node **out, bool *unmatched);
extern bool sift_agg_nulled_placeholder(Node *n, PlannerInfo *root);

/* const_keys.c */
extern int	sift_agg_const_keys_number(struct AggPlan *p, int nexprs);
extern bool sift_agg_const_key_groupings(struct AggPlan *p, List **out);
extern bool sift_agg_const_keys_as_written(const struct AggPlan *p);
extern bool sift_agg_const_grouping_ok(const struct AggPlan *p, const GroupingFunc *gf);
extern List *sift_agg_const_keys_output(PlannerInfo *root, List *tlist, List *scan_tlist, List **qual);

/* JSON vars & tests */
extern Expr *sift_agg_plan_json_vars(struct AggPlan *p, const Expr *e, bool values);
extern Var *sift_agg_doc_present_var(const struct AggPlan *p, const Expr *doc, int *att);
extern List *sift_agg_conjuncts(Expr *clause);
extern Expr *sift_agg_plan_json_test(struct AggPlan *p, const Expr *test, bool values);
/* e with each IS [NOT] NULL of a shredded document as the test of its presence leaf (sift_agg_doc_present_var), which the scan reads as a column */
extern Expr *sift_agg_doc_nulls_as_presence(const struct AggPlan *p, Expr *e);
/* agg/jsonb_order.c */
extern bool sift_agg_json_cast_order_ok(struct AggPlan *p);

#endif							/* SIFT_AGG_PLAN_QUAL_H */
