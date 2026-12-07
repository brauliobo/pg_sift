/*
 * agg/jsonb_check.h - validated table CHECK constraints proving a JSONB map or path read cannot raise a syntax error.
 */
#ifndef SIFT_AGG_JSONB_CHECK_H
#define SIFT_AGG_JSONB_CHECK_H

#include "agg/plan/int.h"

/*
 * True when col reads a JSONB member/leaf as float4/float8, a validated enforced CHECK constraint guarantees every value at that key/map is a JSON number or null, and the store confirms zero unheld exceptions on that leaf.
 */
extern bool sift_agg_json_check_safe(const AggPlan *p, const SiftAggCol *c);
extern bool sift_agg_json_check_vatt_safe(const AggPlan *p, int attno);

/* Returns a copy of node with CHECK+paths_exact-safe JSONB casts replaced by null constants of the same type, preserving all other potential errors. */
extern Node *sift_agg_strip_safe_json_casts(AggPlan *p, Node *node);

/* Expected jsonb_typeof() result ("array" or "object") for a JSONB element SRF, or NULL for any other function. */
extern const char *sift_agg_jsonb_srf_want_type(Oid funcid);
/* True when a validated, enforced, inherited-safe CHECK constraint on rel_rte proves column attno[.path...] is NULL or has jsonb_typeof() = want_type. */
extern bool sift_agg_jsonb_rte_path_checked(const RangeTblEntry *rte, AttrNumber attno, const List *path, const char *want_type);
/* True when a validated, enforced, inherited-safe CHECK constraint on fact guarantees expr is NULL or has jsonb_typeof() = want_type. */
extern bool sift_agg_jsonb_expr_typeof_checked(PlannerInfo *root, const RelOptInfo *fact, Index fact_varno, const Expr *expr, const char *want_type);
/* Strips CHECK-proven JSONB element SRFs from a Query copy (and its subqueries/SubLinks) so CTE raise checks ignore provably non-raising SRFs. */
extern void sift_agg_strip_checked_jsonb_srfs(Query *q, const List *stack, const Query *owner, const Query *body, const char *cte_name);

#endif							/* SIFT_AGG_JSONB_CHECK_H */
