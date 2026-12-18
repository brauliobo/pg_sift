/*
 * agg/jsonb_check.h - proof of non-raising JSONB casts from table constraints or runtime-checked paths.
 */
#ifndef SIFT_AGG_JSONB_CHECK_H
#define SIFT_AGG_JSONB_CHECK_H

#include "agg/plan/int.h"

extern List *sift_agg_fact_numeric_paths(AggPlan *p);
/*
 * True for a numeric leaf rechecked at execution or a float leaf with a validated CHECK and no unheld exceptions.
 */
extern bool sift_agg_json_check_safe(const AggPlan *p, const SiftAggCol *c);
extern bool sift_agg_json_check_vatt_safe(const AggPlan *p, int attno);

/* Returns a copy of node with proven non-raising JSONB casts replaced by quiet external params of the same type, preserving all other potential errors. */
extern Node *sift_agg_quiet_param(const Node *n);
extern Node *sift_agg_strip_safe_json_casts(AggPlan *p, Node *node);

/* Expected jsonb_typeof() result ("array" or "object") for a JSONB element SRF, or NULL for any other function. */
extern const char *sift_agg_jsonb_srf_want_type(Oid funcid);
/* The range table entry the Var reads, with *stack (the queries from the Var's outward) moved to its level; NULL when the stack or the range table has none */
extern const RangeTblEntry *sift_agg_var_level_rte(const Var *v, List **stack);
/* True when a validated, enforced, inherited-safe CHECK constraint on rel_rte proves column attno[.path...] is NULL or has jsonb_typeof() = want_type. */
extern bool sift_agg_jsonb_rte_path_checked(const RangeTblEntry *rte, AttrNumber attno, const List *path, const char *want_type);
/* True when a validated, enforced, inherited-safe CHECK constraint on fact guarantees expr is NULL or has jsonb_typeof() = want_type. */
extern bool sift_agg_jsonb_expr_typeof_checked(PlannerInfo *root, const RelOptInfo *fact, Index fact_varno, const Expr *expr, const char *want_type);
/* True if q (or any nested subquery/SubLink) has a JSONB element SRF candidate for CHECK stripping. */
extern bool sift_agg_has_jsonb_srf(const Query *q);
/* Strips CHECK-proven JSONB element SRFs from a Query copy (and its subqueries/SubLinks) so CTE raise checks ignore provably non-raising SRFs. */
extern void sift_agg_strip_checked_jsonb_srfs(Query *q, const List *stack, const Query *owner, const Query *body, const char *cte_name);

/* True when a complete sift_col index on relid proves all JSONB casts/SRFs/float8 folds in arm_q/top cannot raise on indexed rows. */
extern bool sift_agg_rel_exact_bounded(Oid relid, Index fact_varno, const Query *arm_q, const Node *arm_quals, const Query *top);
extern bool sift_agg_cte_body_exact_bounded(const Query *top, const List *parents_top_first, const CommonTableExpr *cte);
extern bool sift_agg_unnest_tests_exact_safe(const AggPlan *p);
extern bool sift_agg_test_dim_keys_exact_safe(const AggPlan *p);

#endif							/* SIFT_AGG_JSONB_CHECK_H */
